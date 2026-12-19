//! Where commands may write, and what keeps them there.
//!
//! The model's commands run without a question as long as they stay in the workspace: the project the program was
//! started in, folders the person added, and temporary files. Everything can be read, and servers that commands start
//! can be reached on this computer. Writing elsewhere and the network are closed until the person allows them for a
//! command or for the session.
//!
//! The limits are enforced by the system (Seatbelt on macOS) for a command and everything it starts, not by looking at
//! the command. What the program itself relies on stays closed inside the workspace too: a git hook or setting written
//! there would run outside the sandbox the next time the person uses git.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::{programs, variables};

const POLICY: &str = include_str!("sandbox.sbpl");

/// Connections, looking up names, and the system's check of certificates, which Go, Python and Swift rely on. No other
/// Unix socket: Docker's or tmux's would lead out of the sandbox.
const NETWORK: &str = r#"
(allow network* (local ip) (remote ip))
(allow network-outbound (literal "/private/var/run/mDNSResponder"))
(allow mach-lookup (global-name "com.apple.trustd.agent"))
"#;

/// Servers on this computer. They can listen on every address, as many do unasked.
const LOCALHOST: &str = r#"
(allow network-bind (local tcp "*:*"))
(allow network-inbound (local tcp "localhost:*"))
"#;

/// Caches that tools keep in the home directory. Inside the sandbox they get one of their own, which no command outside
/// it ever reads.
const CACHES: [(&str, &str); 5] = [
    ("GOCACHE", "go"),
    ("CLANG_MODULE_CACHE_PATH", "clang"),
    ("npm_config_cache", "npm"),
    ("PIP_CACHE_DIR", "pip"),
    ("UV_CACHE_DIR", "uv"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    ReadOnly,
    Workspace,
    /// No sandbox, and no questions.
    Yolo,
}

impl Mode {
    pub const ALL: [(&'static str, Self); 3] =
        [("read-only", Self::ReadOnly), ("workspace", Self::Workspace), ("yolo", Self::Yolo)];

    pub fn find(name: &str) -> Option<Self> {
        let name = if name.trim() == "off" { "yolo" } else { name.trim() };
        Self::ALL.iter().find(|m| m.0 == name).map(|m| m.1)
    }

    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|m| m.1 == self).map_or("", |m| m.0)
    }
}

/// What a command needs beyond the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Network,
    Full,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sandbox {
    pub mode: Mode,
    pub network: bool,
    /// Where commands can connect to on this computer, see [`crate::ports`]. Without any, they cannot listen either.
    pub ports: Vec<u16>,
    /// The project. `None` where the whole home directory would be one.
    root: Option<PathBuf>,
    added: Vec<PathBuf>,
    /// Programs that run without it, whatever command starts them.
    pub outside: Vec<PathBuf>,
    /// This program's own directory, with every session and the sign-ins.
    home: PathBuf,
}

impl Sandbox {
    pub fn new(mode: Mode, home: &Path, cwd: &Path) -> Self {
        let cwd = real(cwd);
        let root = cwd.ancestors().find(|d| d.join(".git").exists() && !too_wide(d)).unwrap_or(&cwd).to_path_buf();
        Self {
            mode,
            network: false,
            ports: Vec::new(),
            root: Some(root).filter(|r| !too_wide(r)),
            added: Vec::new(),
            outside: Vec::new(),
            home: real(home),
        }
    }

    /// Whether this system has a sandbox to offer.
    pub fn supported() -> bool {
        cfg!(target_os = "macos")
    }

    /// The folders commands may write in, the project first.
    pub fn workspace(&self) -> Vec<&Path> {
        self.root.iter().chain(&self.added).map(PathBuf::as_path).collect()
    }

    pub fn add(&mut self, dir: &Path) -> Result<PathBuf, String> {
        let dir = fs::canonicalize(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        if !dir.is_dir() {
            return Err(format!("{} is not a folder", dir.display()));
        }
        if too_wide(&dir) {
            return Err(format!("{} holds your whole home directory; add a folder inside it", dir.display()));
        }
        if !self.workspace().iter().any(|d| dir.starts_with(d)) {
            self.added.push(dir.clone());
        }
        Ok(dir)
    }

    /// Takes back a folder that was added. The project itself stays.
    pub fn remove(&mut self, dir: &Path) -> Result<PathBuf, String> {
        let dir = real(dir);
        let before = self.added.len();
        self.added.retain(|d| *d != dir);
        if self.added.len() < before { Ok(dir) } else { Err(format!("{} was not added", dir.display())) }
    }

    /// Whether the person has to be asked before a command gets this.
    pub fn lacks(&self, access: Access) -> bool {
        self.mode != Mode::Yolo && !(access == Access::Network && self.network)
    }

    /// The programs in a command that the person could let out, or has let out.
    pub fn programs(&self, command: &str) -> Vec<PathBuf> {
        programs::named(command, &self.writable())
    }

    /// A program to be started outside the sandbox without asking.
    pub fn program(&self, name: &str) -> PathBuf {
        programs::trusted(name, &self.writable()).unwrap_or_else(|| Path::new("/usr/bin").join(name))
    }

    /// `PATH` for what the person starts outside the sandbox: their editor, for example.
    pub fn path(&self) -> OsString {
        std::env::join_paths(programs::trusted_folders(&self.writable())).unwrap_or_default()
    }

    /// Where commands can write, in the project or beside it.
    fn writable(&self) -> Vec<PathBuf> {
        let temporary = [PathBuf::from("/private/tmp"), real(&std::env::temp_dir())];
        self.workspace().into_iter().map(Path::to_path_buf).chain(temporary).collect()
    }

    /// The limits, as the model is told about them.
    pub fn describe(&self) -> String {
        let limits = self.limits();
        if self.mode == Mode::Yolo || self.outside.is_empty() {
            return limits;
        }
        let programs: Vec<String> = self.outside.iter().map(|p| format!("{p:?}")).collect();
        format!("{limits} Only {} runs outside the sandbox, in any command and without access.", programs.join(", "))
    }

    fn limits(&self) -> String {
        let network = if self.network {
            "The network is open."
        } else {
            "No network, except that commands reach the servers they start, on localhost."
        };
        let list = |dirs: &[&Path]| dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(", ");
        match self.mode {
            Mode::Yolo => "none, commands have all the rights of the person".into(),
            Mode::ReadOnly => {
                format!("commands can read files but write only your context file and $TMPDIR. {network}")
            }
            Mode::Workspace => {
                let dirs = self.workspace();
                let place = if dirs.is_empty() { String::new() } else { format!("{}, ", list(&dirs)) };
                format!(
                    "commands can read files, and write in {place}temporary directories and your context file. \
                     Git's config and hooks are read-only. {network}"
                )
            }
        }
    }

    /// `line` for bash, held to the limits unless `access` lifts them. No command gets the sign-ins of this program.
    pub fn command(&self, line: &str, access: Option<Access>, session: &Path) -> io::Result<Command> {
        let mut command = if self.mode == Mode::Yolo || access == Some(Access::Full) {
            Command::new(self.program("bash"))
        } else {
            self.held(access, session)?
        };
        command.args(["-lc", line]);
        for (name, _) in variables::sign_ins() {
            command.env_remove(name);
        }
        Ok(command)
    }

    /// Bash inside the sandbox.
    fn held(&self, access: Option<Access>, session: &Path) -> io::Result<Command> {
        if !Self::supported() {
            return Err(io::Error::other("there is no sandbox for this system"));
        }
        let session = real(session);
        let rules = self.rules(&session, self.network || access == Some(Access::Network));
        // By its full path: one found through PATH could be anything.
        let mut command = Command::new("/usr/bin/sandbox-exec");
        command.args(["-p", &rules.text]);
        for (i, path) in rules.paths.iter().enumerate() {
            let mut define = OsString::from(format!("-DP{i}="));
            define.push(path);
            command.arg(define);
        }
        command.args(["--", "bash"]);
        if self.mode == Mode::ReadOnly {
            let tmp = session.join("tmp");
            fs::create_dir_all(&tmp)?;
            command.env("TMPDIR", tmp);
        } else {
            for (variable, name) in CACHES {
                let dir = self.home.join("cache").join(name);
                fs::create_dir_all(&dir)?;
                command.env(variable, dir);
            }
        }
        Ok(command)
    }

    /// The rest of the policy. The last rule that matches decides, so the exceptions come last.
    fn rules(&self, session: &Path, network: bool) -> Rules {
        let mut r = Rules { text: POLICY.to_string(), paths: Vec::new() };
        if network {
            r.text += NETWORK;
        } else if !self.ports.is_empty() {
            let each = |port: &u16| format!("(allow network-outbound (remote tcp \"localhost:{port}\"))\n");
            r.text += LOCALHOST;
            r.text.extend(self.ports.iter().map(each));
        }
        let mut open: Vec<PathBuf> = Vec::new();
        let mut repositories = Vec::new();
        if self.mode == Mode::Workspace {
            open.extend(self.workspace().iter().map(|d| d.to_path_buf()));
            let writable = self.writable();
            repositories = open.iter().map(|d| Repository::at(d, &writable)).collect();
            open.extend(repositories.iter().filter(|g| g.belongs).filter_map(|g| g.common.clone()));
            // A folder full of projects: theirs are protected too, but a `.git` in there opens nothing.
            let full: Vec<&PathBuf> = open.iter().filter(|d| !d.join(".git").exists()).collect();
            repositories.extend(full.into_iter().flat_map(|d| projects(d)).map(|d| Repository::at(&d, &writable)));
            open.extend([PathBuf::from("/private/tmp"), real(&std::env::temp_dir())]);
            open.retain(|d| !too_wide(d));
        }
        for dir in &open {
            r.add("allow file-write*", &[("subpath", dir)]);
        }

        // A sandbox that could change the place its own limits are read from would be none.
        r.add("deny file-write*", &[("subpath", &self.home)]);
        r.add("allow file-write*", &[("subpath", session)]);
        r.add("deny file-write*", &[("subpath", &session.join(".state")), ("subpath", &session.join("outputs"))]);
        r.add("deny file-write-unlink", &[("literal", session)]);
        if self.mode == Mode::Workspace {
            r.add("allow file-write*", &[("subpath", &self.home.join("cache"))]);
        }
        for dir in &open {
            r.add("deny file-write-unlink", &[("literal", dir)]);
        }
        repositories.iter().for_each(|g| g.protect(&mut r));

        // Sign-ins are nothing a command needs.
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let (ant, keychains) = (home.join(".config/anthropic/credentials"), home.join("Library/Keychains"));
        let file = self.home.join("auth.json");
        r.add("deny file-read*", &[("literal", &file), ("subpath", &ant), ("subpath", &keychains)]);
        for program in &self.outside {
            let program = r.path(program);
            r.text += &format!("(allow process-exec* (literal {program}) (with no-sandbox))\n");
        }
        r
    }
}

struct Rules {
    text: String,
    /// Named in the text as P0, P1 and so on, which spares them any quoting.
    paths: Vec<PathBuf>,
}

impl Rules {
    fn path(&mut self, path: &Path) -> String {
        let at = self.paths.iter().position(|p| p == path).unwrap_or_else(|| {
            self.paths.push(path.to_path_buf());
            self.paths.len() - 1
        });
        format!("(param \"P{at}\")")
    }

    fn add(&mut self, rule: &str, paths: &[(&str, &Path)]) {
        for (kind, path) in paths {
            let path = self.path(path);
            self.text += &format!("({rule} ({kind} {path}))\n");
        }
    }
}

/// What belongs to git in a folder of the workspace.
struct Repository {
    /// `.git` in the folder, whether it exists or not.
    entry: PathBuf,
    /// Where it leads: the repository, and the one it shares its objects with when it is a linked worktree.
    dirs: Vec<PathBuf>,
    /// What the repository keeps about other worktrees, where commands cannot write to the worktree itself.
    others: Vec<PathBuf>,
    common: Option<PathBuf>,
    /// Whether the repository knows the folder. A `.git` file can name any repository there is.
    belongs: bool,
}

impl Repository {
    fn at(folder: &Path, writable: &[PathBuf]) -> Self {
        let entry = folder.join(".git");
        let dir = match fs::read_to_string(&entry) {
            Ok(text) => text.strip_prefix("gitdir:").and_then(|d| fs::canonicalize(folder.join(d.trim())).ok()),
            Err(_) => fs::canonicalize(&entry).ok(),
        };
        let shared = |dir: &PathBuf| {
            let path = fs::read_to_string(dir.join("commondir")).ok();
            path.and_then(|p| fs::canonicalize(dir.join(p.trim())).ok()).unwrap_or_else(|| dir.clone())
        };
        let common = dir.as_ref().map(shared).filter(|c| c.join("HEAD").is_file() && c.join("objects").is_dir());
        let belongs = dir.as_ref().is_some_and(|dir| {
            let back = fs::read_to_string(dir.join("gitdir")).ok();
            folder.ancestors().any(|a| dir.starts_with(a.join(".git")))
                || back.is_some_and(|b| real(&dir.join(b.trim())) == real(&entry))
        });
        let mut dirs: Vec<PathBuf> = dir.into_iter().chain(common.clone()).collect();
        dirs.dedup();
        // Other worktrees take settings from their own folder in here. Where a command can write to the worktree itself
        // that protects nothing, and the model could not remove one it has made.
        let worktrees = common.iter().filter_map(|c| fs::read_dir(c.join("worktrees")).ok()).flatten().flatten();
        let others = worktrees.map(|e| e.path()).filter(|other| {
            let place = fs::read_to_string(other.join("gitdir")).map(|path| real(&other.join(path.trim())));
            !dirs.contains(other) && !place.is_ok_and(|place| writable.iter().any(|dir| place.starts_with(dir)))
        });
        Self { others: others.collect(), entry, dirs, common, belongs }
    }

    /// Leaves everything open that commits and branches need, and closes what git runs or takes settings from. The
    /// system compares names as the file system does: another spelling of the same name is closed too.
    fn protect(&self, r: &mut Rules) {
        if !self.entry.exists() {
            r.add("deny file-write*", &[("subpath", &self.entry)]);
            return;
        }
        if !self.entry.is_dir() || self.entry.is_symlink() {
            r.add("deny file-write*", &[("literal", &self.entry)]);
        }
        r.add("deny file-write-unlink", &[("literal", &self.entry)]);
        let own = self.dirs.iter().map(|dir| (dir, ""));
        // `gitdir` says where a worktree is, which decides whether it is among these.
        for (dir, more) in own.chain(self.others.iter().map(|dir| (dir, "|gitdir"))) {
            let (path, base) = (r.path(dir), dir.file_name().unwrap_or_default().to_string_lossy());
            let pattern = |c: char| match c {
                _ if c.is_ascii_alphanumeric() => c.to_string(),
                _ if c.is_ascii() => ".".into(),
                _ => "[^/]+".into(),
            };
            let base: String = base.chars().map(pattern).collect();
            r.text += &format!(
                "(deny file-write* (require-all (subpath {path}) \
                 (regex #\"/{base}/(modules/(.*/)?)?(config|config[.]worktree|commondir|hooks{more})(/|$)\")))\n"
            );
            // Moving a folder above them would move them out of reach of these rules.
            for above in dir.ancestors().take_while(|a| Some(*a) != self.entry.parent()) {
                if self.common.as_ref().is_some_and(|c| above.starts_with(c)) || above == dir {
                    r.add("deny file-write-unlink", &[("literal", above)]);
                }
            }
        }
    }
}

/// The repositories directly in a folder.
pub fn projects(folder: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|e| e.path()).filter(|d| !d.is_symlink() && d.join(".git").exists()).collect()
}

/// The home directory, or something around it: with that as a workspace there would be no limit worth the name.
pub(crate) fn too_wide(dir: &Path) -> bool {
    let home = real(Path::new(&std::env::var_os("HOME").unwrap_or_default()));
    dir.parent().is_none() || home.starts_with(dir)
}

/// The path without links, as the sandbox sees it. What does not exist yet is kept as it is.
pub(crate) fn real(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if parent != path => real(parent).join(name),
        _ => path.to_path_buf(),
    })
}
