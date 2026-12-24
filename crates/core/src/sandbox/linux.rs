//! The sandbox of Linux, bubblewrap: a view of the file system in which only the workspace can be written. The
//! program's commands share processes of their own, which see and signal none of this computer's others, and without
//! the network a network of their own, with nothing but localhost.
//!
//! Seccomp keeps commands from opening Unix sockets, through which tmux, Docker or the session bus would run things
//! outside. A mount can close a file that is there, but cannot keep one from being made: a command can make a repository
//! where there was none.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::Mutex;
use std::sync::OnceLock;

use tokio::process::Command;

use super::{Mode, Repository, Sandbox};
use crate::programs;

/// By its full path: one found through PATH could be anything.
const BUBBLEWRAP: [&str; 2] = ["/usr/bin/bwrap", "/bin/bwrap"];
/// What git takes settings from, or programs to run.
const SETTINGS: [&str; 4] = ["config", "config.worktree", "commondir", "hooks"];

/// Where the shared files have the /proc of the shared processes: a folder that every /proc has. Bubblewrap itself is not
/// one of these, and needs the other.
const PROCESSES: &str = "/proc/driver";

/// Why there is no sandbox, if bubblewrap is missing or cannot work here.
pub(super) fn missing() -> Option<String> {
    static WHY: OnceLock<Option<String>> = OnceLock::new();
    let why = || {
        let Some(bubblewrap) = bubblewrap() else {
            return Some("the sandbox on Linux is bubblewrap, which is not installed (bwrap)".into());
        };
        match programs::start(bubblewrap).args(["--ro-bind", "/", "/", "--", "true"]).output() {
            Ok(out) if out.status.success() => shared().err().map(|e| format!("no processes of its own: {e}")),
            Ok(out) => Some(format!("bubblewrap does not work here: {}", String::from_utf8_lossy(&out.stderr).trim())),
            Err(e) => Some(format!("bubblewrap does not start: {e}")),
        }
    };
    WHY.get_or_init(why).clone()
}

/// What the program's commands share: processes of their own, and a network of their own while the network is closed to
/// them. A process holds them, as long as this program runs or one of theirs does.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Shared {
    holder: Mutex<Child>,
    /// Closed when this program ends, which tells the holder.
    _told: ChildStdin,
    user: File,
    net: File,
    pid: File,
    /// The files as they are, and [`PROCESSES`], which only the holder can mount.
    files: File,
}

/// The shared processes, and a new holder if the one before has ended, as it should not.
fn shared() -> io::Result<&'static Shared> {
    static SHARED: Mutex<Option<&'static Shared>> = Mutex::new(None);
    let mut shared = SHARED.lock().unwrap();
    if let Some(held) = *shared
        && held.holder.lock().unwrap().try_wait().is_ok_and(|ended| ended.is_none())
    {
        return Ok(held);
    }
    // One that a command is joining may still be in use: none is ever closed.
    let made: &'static Shared = Box::leak(Box::new(share()?));
    *shared = Some(made);
    Ok(made)
}

fn share() -> io::Result<Shared> {
    let bubblewrap = bubblewrap().ok_or(io::ErrorKind::NotFound)?;
    // Its processes are bubblewrap's first and the shell: the others are the commands'. It ends when this program has,
    // and none of theirs is left.
    let wait = format!("echo ready >&2; read -r _; while set -- {PROCESSES}/[0-9]*; [ $# -gt 2 ]; do sleep 5; done");
    let mut holder = programs::start(bubblewrap)
        .args(["--unshare-user", "--unshare-net", "--unshare-pid", "--dev-bind", "/", "/", "--proc", PROCESSES])
        .args(["--info-fd", "1", "--", "sh", "-c", &wait])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let told = holder.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let made = join_holder(&mut holder);
    if made.is_err() {
        let _ = holder.kill();
        let _ = holder.wait();
    }
    let [user, net, pid, files] = made?;
    Ok(Shared { holder: Mutex::new(holder), _told: told, user, net, pid, files })
}

/// Its namespaces, once they can be joined.
fn join_holder(holder: &mut Child) -> io::Result<[File; 4]> {
    // It says where its first process is, in an object that ends the output.
    let (mut info, mut byte) = (Vec::new(), [0]);
    let mut out = holder.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    while info.last() != Some(&b'}') && out.read(&mut byte)? == 1 {
        info.push(byte[0]);
    }
    let pid = serde_json::from_slice::<serde_json::Value>(&info).ok().and_then(|v| v["child-pid"].as_u64());
    let pid = pid.ok_or(io::Error::other("bubblewrap did not say where it is"))?;
    // Its shell runs once they are set up, which is when they can be joined.
    let said = BufReader::new(holder.stderr.take().ok_or(io::ErrorKind::BrokenPipe)?);
    if !said.lines().map_while(Result::ok).any(|line| line == "ready") {
        return Err(io::Error::other("bubblewrap did not start its shell"));
    }
    let open = |kind: &str| File::open(format!("/proc/{pid}/ns/{kind}"));
    Ok([open("user")?, open("net")?, open("pid")?, open("mnt")?])
}

fn bubblewrap() -> Option<&'static str> {
    BUBBLEWRAP.into_iter().find(|path| Path::new(path).is_file())
}

/// Bash, in a view of the file system where only what is open can be written. Later mounts cover earlier ones.
pub(super) fn command(sandbox: &Sandbox, session: &Path, online: bool) -> io::Result<Command> {
    // SAFETY: it only asks who runs this.
    let is_root = unsafe { libc::geteuid() } == 0;
    // Not for root: the kernel shows no new processes to someone who gave root's rights away, as below.
    let apart = sandbox.apart && !is_root;
    let mut m = Mounts::default();
    m.ro(Path::new("/"));
    // Devices of its own: the person's terminals are out of reach.
    m.args(&["--dev", "/dev", "--tmpfs", "/dev/shm"]);
    m.args(if apart { &["--unshare-pid", "--proc", "/proc"] } else { &["--bind", PROCESSES, "/proc"] });
    let (open, repositories) = sandbox.open();
    open.iter().for_each(|dir| m.rw(dir));
    // A sandbox that could change the place its own limits are read from would be none.
    m.ro(&sandbox.home);
    m.rw(session);
    if session.join("outputs").exists() {
        m.ro(&session.join("outputs"));
    }
    if sandbox.mode == Mode::Workspace {
        m.rw(&sandbox.home.join("cache"));
    }
    let (mut kept, mut closed) = (BTreeSet::new(), BTreeSet::new());
    for repository in &repositories {
        protect(repository, &open, &mut kept, &mut closed)?;
    }
    // A mount covers those made inside it before: the outer ones first, and what is closed after what stays open.
    let depth = |path: &&PathBuf| path.components().count();
    let mut kept: Vec<&PathBuf> = kept.iter().collect();
    kept.sort_by_key(depth);
    kept.into_iter().for_each(|dir| m.rw(dir));
    closed.iter().for_each(|path| m.ro(path));
    // An empty folder covers each. One over a file alone would be gone when the file is replaced.
    for dir in sandbox.hidden(session).into_iter().filter(|dir| dir.is_dir()) {
        m.0.extend(["--tmpfs".into(), dir.clone().into(), "--remount-ro".into(), dir.into()]);
    }
    // With root's rights over its mounts a command could open them again, and as the same user as the holder it could
    // reach all files through it. Nobody else has any here, and bubblewrap makes them another user by itself.
    if is_root {
        m.args(&["--unshare-user", "--cap-drop", "ALL"]);
    }
    let mut command = Command::new(bubblewrap().unwrap_or(BUBBLEWRAP[0]));
    command.args(m.0).args(["--", "bash"]);
    confine(&mut command, shared()?, online, apart);
    Ok(command)
}

/// Before bubblewrap starts: the processes of the other commands, the files that show them and, without the network,
/// their network, which bubblewrap cannot join by itself; and no Unix sockets. Whoever has joined processes cannot make
/// new ones for itself, so a command that is to be apart joins none.
#[cfg(target_os = "linux")]
fn confine(command: &mut Command, shared: &'static Shared, online: bool, apart: bool) {
    use std::os::fd::AsRawFd;
    // The processes are joined last: that holds only for those the command starts, which bubblewrap does.
    let namespaces = [
        Some((shared.user.as_raw_fd(), libc::CLONE_NEWUSER)),
        (!online).then_some((shared.net.as_raw_fd(), libc::CLONE_NEWNET)),
        Some((shared.files.as_raw_fd(), libc::CLONE_NEWNS)),
        (!apart).then_some((shared.pid.as_raw_fd(), libc::CLONE_NEWPID)),
    ];
    let filter = kernel::no_unix_sockets();
    // SAFETY: between fork and exec there are only system calls. The handles are never closed.
    unsafe {
        command.pre_exec(move || {
            // Whoever joins other files is at their root.
            let mut folder = [0; libc::PATH_MAX as usize];
            if libc::getcwd(folder.as_mut_ptr(), folder.len()).is_null() {
                return Err(io::Error::last_os_error());
            }
            for (fd, kind) in namespaces.into_iter().flatten() {
                if libc::setns(fd, kind) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if libc::chdir(folder.as_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            kernel::filter(&filter)
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn confine(_: &mut Command, _: &Shared, _: bool, _: bool) {}

/// The filter of system calls. It is set between fork and exec, where nothing may be allocated.
#[cfg(target_os = "linux")]
mod kernel {
    use std::io;

    use libc::sock_filter;

    /// A filter that refuses Unix sockets, and what else could open one: io_uring, and every system call of another
    /// architecture.
    pub fn no_unix_sockets() -> Vec<sock_filter> {
        #[cfg(target_arch = "x86_64")]
        const ARCH: u32 = 0xC000_003E;
        #[cfg(target_arch = "aarch64")]
        const ARCH: u32 = 0xC000_00B7;
        const ALLOW: u32 = 0x7fff_0000;
        const REFUSE: u32 = 0x0005_0000 | libc::EPERM as u32;
        const LOAD: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
        const IS: u16 = 0x15; // BPF_JMP | BPF_JEQ | BPF_K
        const AT_LEAST: u16 = 0x35; // BPF_JMP | BPF_JGE | BPF_K
        const RETURN: u16 = 0x06; // BPF_RET | BPF_K
        let step = |code, jt, jf, k| sock_filter { code, jt, jf, k };
        vec![
            step(LOAD, 0, 0, 4), // the architecture
            step(IS, 0, 6, ARCH),
            step(LOAD, 0, 0, 0),               // the call
            step(AT_LEAST, 4, 0, 0x4000_0000), // x32 on x86_64
            step(IS, 3, 0, libc::SYS_io_uring_setup as u32),
            step(IS, 0, 3, libc::SYS_socket as u32),
            step(LOAD, 0, 0, 16), // its first argument, the family
            step(IS, 0, 1, libc::AF_UNIX as u32),
            step(RETURN, 0, 0, REFUSE),
            step(RETURN, 0, 0, ALLOW),
        ]
    }

    pub fn filter(filter: &[sock_filter]) -> io::Result<()> {
        let program = libc::sock_fprog { len: filter.len() as u16, filter: filter.as_ptr().cast_mut() };
        // SAFETY: the program lives as long as the closure that holds it; the kernel copies it.
        let set = unsafe { libc::syscall(libc::SYS_seccomp, 1, 0, &program) };
        if set == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
}

/// Leaves everything open that commits and branches need, and closes what git runs or takes settings from. A mount
/// cannot be moved, so the folders on the way to one are mounts as well.
fn protect(
    repository: &Repository,
    open: &[PathBuf],
    kept: &mut BTreeSet<PathBuf>,
    closed: &mut BTreeSet<PathBuf>,
) -> io::Result<()> {
    let entry = &repository.entry;
    if !entry.exists() || entry.is_symlink() {
        return Ok(());
    }
    let writable = |dir: &Path| open.iter().any(|o| dir.starts_with(o));
    if entry.is_file() {
        closed.insert(entry.clone());
    } else if writable(entry) {
        kept.insert(entry.clone());
    }
    let own = repository.dirs.iter().flat_map(|dir| with_modules(dir)).map(|dir| (dir, false));
    for (dir, other) in own.chain(repository.others.iter().map(|dir| (dir.clone(), true))) {
        let mut way: Vec<&Path> = dir.ancestors().take_while(|a| Some(*a) != entry.parent()).collect();
        way.retain(|above| repository.common.as_ref().is_some_and(|c| above.starts_with(c)) || *above == dir);
        kept.extend(way.into_iter().filter(|above| writable(above)).map(Path::to_path_buf));
        // A folder of hooks that is closed holds none, as long as it is there.
        let hooks = dir.join("hooks");
        if !other && writable(&dir) && !hooks.exists() {
            fs::create_dir(&hooks)?;
        }
        let names = SETTINGS.into_iter().chain(other.then_some("gitdir"));
        closed.extend(names.map(|name| dir.join(name)).filter(|path| path.exists()));
    }
    Ok(())
}

/// What is in a folder. Behind a link there is nothing: a command can make one that leads out of the workspace.
fn inside(folder: &Path) -> Vec<PathBuf> {
    let entries = if folder.is_symlink() { None } else { fs::read_dir(folder).ok() };
    entries.into_iter().flatten().flatten().map(|e| e.path()).collect()
}

/// A repository, and those of its submodules in it.
fn with_modules(dir: &Path) -> Vec<PathBuf> {
    let mut all = vec![dir.to_path_buf()];
    let mut next = vec![(dir.join("modules"), 0)];
    while let Some((folder, depth)) = next.pop() {
        for sub in inside(&folder).into_iter().filter(|sub| sub.is_dir() && !sub.is_symlink()) {
            if sub.join("HEAD").is_file() {
                next.push((sub.join("modules"), 0));
                all.push(sub);
            } else if depth < 4 {
                next.push((sub, depth + 1)); // a submodule whose name has a slash in it
            }
        }
    }
    all
}

#[derive(Default)]
struct Mounts(Vec<OsString>);

impl Mounts {
    fn bind(&mut self, how: &str, path: &Path) {
        self.0.extend([how.into(), path.into(), path.into()]);
    }

    fn rw(&mut self, path: &Path) {
        self.bind("--bind", path);
    }

    fn ro(&mut self, path: &Path) {
        self.bind("--ro-bind", path);
    }

    fn args(&mut self, args: &[&str]) {
        self.0.extend(args.iter().map(OsString::from));
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn a_link_among_the_submodules_leads_nowhere() {
        let dir = std::env::temp_dir().join(format!("emptiness-modules-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (git, outside) = (dir.join("work/.git"), dir.join("outside"));
        for repository in [&git, &git.join("modules/one"), &git.join("modules/a/two"), &outside.join("theirs")] {
            fs::create_dir_all(repository).unwrap();
            fs::write(repository.join("HEAD"), "").unwrap();
        }
        symlink(&outside, git.join("modules/link")).unwrap();
        symlink(outside.join("theirs"), git.join("modules/repository")).unwrap();
        let mut found = with_modules(&git);
        found.sort();
        assert_eq!(found, [git.clone(), git.join("modules/a/two"), git.join("modules/one")]);
        fs::remove_dir_all(dir).unwrap();
    }
}
