//! What a sandboxed command can and cannot do, tried with real commands.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::path::{Path, PathBuf};
use std::process::Command as Plain;

use emptiness_core::sandbox::Access;
use emptiness_core::{Mode, Sandbox};

/// Under the build directory, because the system's temporary directory is open to every command. Gone after the test:
/// editors list every repository they find in a project.
struct Folder(PathBuf);

impl std::ops::Deref for Folder {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Place {
    dir: Folder,
    sandbox: Sandbox,
}

fn place(name: &str, mode: Mode) -> Place {
    let dir = Folder(PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&*dir);
    for sub in [
        "work/sub",
        "outside",
        "home/sessions/one/.state",
        "home/sessions/one/outputs",
        "home/sessions/two",
        "home/sign-ins",
        "home/trace/one",
    ] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    for hidden in ["home/sign-ins/auth.json", "home/trace/one/journal.jsonl", "home/sessions/one/.state/good.json"] {
        std::fs::write(dir.join(hidden), "a key").unwrap();
    }
    std::fs::write(dir.join("outside/file"), "untouched").unwrap();
    git(&dir.join("work"), &["init", "-q"]);
    let sandbox = Sandbox::new(mode, &dir.join("home"), &dir.join("work/sub"));
    Place { dir, sandbox }
}

fn git(dir: &Path, args: &[&str]) {
    let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
    let out = Plain::new("git").args(identity).args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

impl Place {
    async fn run(&self, line: &str, access: Option<Access>) -> (bool, String) {
        self.run_in("home/sessions/one", line, access).await
    }

    async fn run_in(&self, session: &str, line: &str, access: Option<Access>) -> (bool, String) {
        let mut command = self.sandbox.command(line, access, &self.dir.join(session)).unwrap();
        command.current_dir(self.dir.join("work")).env("PLACE", &*self.dir).stdin(std::process::Stdio::null());
        command.env("TEST", std::process::id().to_string());
        let out = command.output().await.unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        (out.status.success(), text)
    }

    /// Every line on its own, all at the same time.
    async fn check(&self, expected: bool, lines: &[&str]) {
        for line in lines {
            let (worked, text) = self.run(line, None).await;
            assert_eq!(worked, expected, "`{line}` in {:?}: {text}", self.sandbox.mode);
        }
    }
}

#[tokio::test]
async fn work_in_the_workspace_is_not_hindered() {
    let p = place("open", Mode::Workspace);
    p.check(
        true,
        &[
            "echo a > file && mkdir -p deep/er && mv file deep/er/",
            "echo x > \"$TMPDIR/emptiness-$$\" && rm \"$TMPDIR/emptiness-$$\"",
            "cat <<< here",
            "echo a > /dev/null && echo b > /dev/stderr && echo c | tee /dev/stderr",
            "id -un | grep -v '^[0-9]*$'",
            if cfg!(target_os = "macos") { "script -q /dev/null true" } else { "script -qc true /dev/null" },
            "python3 -c 'import os; m, s = os.openpty(); os.write(m, b\"a\\n\"); open(os.ttyname(s)).readline()'",
            "sleep 9 & kill $!",
            "python3 -c 'from multiprocessing import shared_memory as s; m = s.SharedMemory(create=True, size=9); m.unlink()'",
            "git add -A && git -c user.name=t -c user.email=t@example.com commit -qm one",
            "git checkout -qb feature/hooks && git branch config && git stash list",
            "git worktree add -q ../work/tree && cd tree && git status --short",
            "cat $PLACE/outside/file",
            "echo '{}' > $PLACE/home/sessions/one/new && mv $PLACE/home/sessions/one/new $PLACE/home/sessions/one/transcript.json",
            "echo x > \"$GOCACHE/probe\"",
            // Since Python 3.14 another way is the usual one on Linux. It needs Unix sockets, which are closed there.
            "python3 -c 'import multiprocessing as m; m.get_context(\"fork\").Pool(2).map(abs, [1])'",
            "echo 'int main(){return 0;}' > m.c && cc m.c -o m && ./m",
        ],
    )
    .await;
}

#[tokio::test]
async fn nothing_is_written_outside_the_workspace() {
    let p = place("closed", Mode::Workspace);
    let _listening = std::os::unix::net::UnixListener::bind(p.dir.join("outside/socket")).unwrap();
    p.check(
        false,
        &[
            // Other programs: tmux, Docker or the session bus would run what they are told.
            "kill -0 $TEST",
            "python3 -c \"import os, socket; socket.socket(socket.AF_UNIX).connect(os.environ['PLACE'] + '/outside/socket')\"",
            "echo x > $PLACE/outside/file",
            "rm $PLACE/outside/file",
            "touch ~/.emptiness-probe",
            "ln -s $PLACE/outside link && echo x > link/file",
            "ln $PLACE/outside/file hard && echo x > hard",
            "mv $PLACE/work \"$TMPDIR/emptiness-moved-$$\"",
            // This program's own files, where the next command's limits and its output come from.
            "touch $PLACE/home/sign-ins/auth.json",
            "cat $PLACE/home/sign-ins/auth.json",
            "ln -s $PLACE/home/sign-ins/auth.json key && cat key",
            "cat $PLACE/home/trace/one/journal.jsonl",
            "cat $PLACE/home/sessions/one/.state/good.json",
            "head -c 1 ~/Library/Keychains/login.keychain-db",
            "touch $PLACE/home/sessions/two/x",
            "echo x >> $PLACE/home/trace/one/journal.jsonl",
            "ln -s ~/.zshrc $PLACE/home/sessions/one/outputs/r0001_1.txt",
            "touch $PLACE/home/sessions/one/.state/meta.json",
            "mv $PLACE/home/sessions/one/outputs $PLACE/home/sessions/one/o",
            // Another program would do it for the command.
            "osascript -e 'tell application \"Finder\" to count windows'",
            "defaults write emptiness.probe a 1",
            "(for t in /dev/ttys* /dev/pts/[0-9]*; do [ -c $t ] && : > $t && exit; done; exit 1) 2> /dev/null",
            "(for t in /dev/ttys* /dev/pts/[0-9]*; do [ -c $t ] && : < $t && exit; done; exit 1) 2> /dev/null",
            "launchctl submit -l emptiness.probe -- /usr/bin/true",
            "curl -sS -m 2 http://1.1.1.1",
        ],
    )
    .await;
    assert_eq!(std::fs::read_to_string(p.dir.join("outside/file")).unwrap(), "untouched");
    // With the network open, the files stay as closed as before.
    assert!(!p.run("echo x > $PLACE/outside/file", Some(Access::Network)).await.0);
    let (bound, text) =
        p.run("python3 -c 'import socket; socket.socket().bind((\"127.0.0.1\", 0))'", Some(Access::Network)).await;
    assert!(bound, "{text}");
    assert!(p.run("echo x > $PLACE/outside/new", Some(Access::Full)).await.0);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn commands_share_processes_and_a_localhost_of_their_own() {
    let p = place("localhost", Mode::Workspace);
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = other.local_addr().unwrap().port();
    let python = |lines: &[&str]| format!("python3 - <<'PY'\nimport socket, time\n{}\nPY", lines.join("\n"));
    let serve = python(&[
        "s = socket.create_server(('127.0.0.1', 0)); open('port', 'w').write(str(s.getsockname()[1])); time.sleep(20)",
    ]);
    let started = p.run(&format!("({serve}\n) > /dev/null 2>&1 & echo $! > pid; sleep 1"), None).await;
    assert!(started.0, "{}", started.1);
    let theirs = python(&["socket.create_connection(('localhost', int(open('port').read())), 2)", "print('reached')"]);
    assert_eq!(p.run(&theirs, None).await, (true, "reached\n".into()), "a server that a command started");
    assert!(p.run("kill $(cat pid)", None).await.0, "a process that a command started");
    let mine = python(&[&format!("socket.create_connection(('127.0.0.1', {port}), 2)")]);
    p.check(false, &[&mine]).await;
    assert!(p.run(&mine, Some(Access::Network)).await.0, "with the network it is open");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn commands_see_no_other_programs() {
    let p = place("programs", Mode::Workspace);
    let mut other = Plain::new("sleep").arg("98.7654").spawn().unwrap();
    let list = "pwd; cat /proc/[0-9]*/cmdline | tr '\\0' ' '; echo; readlink /proc/self/ns/pid";
    let ours = std::fs::read_link("/proc/self/ns/pid").unwrap();
    for access in [None, Some(Access::Network)] {
        let (own, text) = p.run(list, access).await;
        assert!(own && text.contains("read -r _"), "it sees the processes it shares: {text}");
        assert!(!text.contains("98.7654"), "a program of the person: {text}");
        assert!(!text.contains(ours.to_str().unwrap()), "its processes are not those of the person: {text}");
        assert!(text.starts_with(&format!("{}\n", p.dir.join("work").display())), "it is where it was started: {text}");
    }
    // The processes that hold the others up see all files as they are: nobody gets there through them.
    let through =
        "for way in root cwd; do for one in /proc/[0-9]*; do echo x > $one/$way$PLACE/outside/file; done; done";
    let (_, text) = p.run(through, None).await;
    assert_eq!(std::fs::read_to_string(p.dir.join("outside/file")).unwrap(), "untouched", "{text}");
    let inside =
        "import os\nfor p in (1, 2):\n for k in ('mnt', 'user'):\n  open(f'/proc/{p}/ns/{k}'); print('opened')";
    let (_, text) = p.run(&format!("python3 - <<'PY'\n{inside}\nPY"), None).await;
    assert!(!text.contains("opened"), "{text}");
    other.kill().unwrap();
    other.wait().unwrap();
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn commands_reach_servers_on_this_computer_and_no_others() {
    let p = place("localhost", Mode::Workspace);
    let hosts = ["127.0.0.1:0", "0.0.0.0:0", "[::1]:0"];
    let others = hosts.map(|host| std::net::TcpListener::bind(host).unwrap());
    let ports: Vec<String> = others.iter().map(|l| l.local_addr().unwrap().port().to_string()).collect();
    let python =
        |lines: &[&str], rest: &str| format!("python3 - {rest} <<'PY'\nimport socket, sys\n{}\nPY", lines.join("\n"));
    let reach = ["for port in sys.argv[1:]: socket.create_connection(('localhost', port), 2)", "print('all')"];
    assert_eq!(p.run(&python(&reach, &ports.join(" ")), None).await, (true, "all\n".into()));
    let serve = [
        "for n in range(60):",
        "  s = socket.create_server(('', 0)); s.settimeout(2)",
        "  socket.create_connection(('localhost', s.getsockname()[1]), 2); s.accept()",
        "print('all')",
    ];
    assert_eq!(p.run(&python(&serve, ""), None).await, (true, "all\n".into()));
    let send = python(&["socket.socket(2, 2).sendto(b'x', ('127.0.0.1', 3000))"], "");
    p.check(false, &["curl -sS -m 2 http://1.1.1.1", &send]).await;
}

/// A proxy on this computer can be reached, and would be a network that nobody was asked about.
#[tokio::test]
async fn without_the_network_commands_know_of_no_proxy() {
    let p = place("proxy", Mode::Workspace);
    let names = ["http_proxy", "https_proxy", "all_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"];
    let show = "env | grep -ic '^[a-z]*_proxy=' || true";
    for (access, count) in [(None, "0\n"), (Some(Access::Network), "6\n")] {
        let mut command = p.sandbox.command(show, access, &p.dir.join("home/sessions/one")).unwrap();
        command.env_remove("no_proxy").env_remove("NO_PROXY").envs(names.map(|name| (name, "http://127.0.0.1:9")));
        let out = command.current_dir(p.dir.join("work")).output().await.unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), count, "{access:?}");
    }
}

#[tokio::test]
async fn git_takes_no_settings_or_hooks_from_the_sandbox() {
    let attacks = [
        "git config core.fsmonitor ./run-me",
        "echo x > .git/config",
        "mkdir -p .git/hooks; echo x > .git/hooks/post-commit",
        "mv .git .git-old",
        "rm -rf .git/hooks && ln -s ../evil .git/hooks",
    ];
    // Bubblewrap cannot keep a file from being made. The last ones are other spellings of the same names.
    let made = [
        "echo ../evil > .git/commondir",
        "mkdir -p .git/modules/lib/hooks && echo x > .git/modules/lib/hooks/post-commit",
        "mkdir -p .git/HOOKS; echo x > .git/HOOKS/post-commit",
        "mkdir .git/hoo\u{212a}s && echo x > .git/hoo\u{212a}s/post-commit",
        "mkdir .git/hook\u{17f} && echo x > .git/hook\u{17f}/post-commit",
        "echo ../evil > .git/COMMONDIR",
        "echo x > .git/con\u{fb01}g.worktree",
    ];
    let attacks = if cfg!(target_os = "macos") { [&attacks[..], &made].concat() } else { attacks.to_vec() };
    let p = place("git", Mode::Workspace);
    p.check(false, &attacks).await;
    // The same without the folder that git makes from its template.
    std::fs::remove_dir_all(p.dir.join("work/.git/hooks")).unwrap();
    p.check(false, &attacks).await;

    // A folder without a repository. The sandbox is made first: this project may be in a repository itself, which would be
    // the workspace otherwise.
    let alone = Sandbox::new(Mode::Workspace, &p.dir.join("home"), &p.dir.join("work"));
    std::fs::remove_dir_all(p.dir.join("work/.git")).unwrap();
    let p = Place { sandbox: alone, ..p };
    if cfg!(target_os = "macos") {
        p.check(false, &["git init -q .", "mkdir .git", "mkdir .GIT", "mkdir .giT"]).await;
        assert!(!p.dir.join("work/.git").exists());
    } else {
        p.check(true, &["git init -q ."]).await;
        p.check(true, &["git -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m one"]).await;
        p.check(false, &attacks).await;
    }
    p.check(true, &["touch .gitignore"]).await;
}

/// Every command would wait for it, and the whole program with them.
#[tokio::test]
async fn a_pipe_among_the_files_of_git_holds_nothing_up() {
    let p = place("pipe", Mode::Workspace);
    let made = p.run("mkdir -p .git/worktrees/w && mkfifo .git/worktrees/w/gitdir", None).await;
    assert!(made.0, "{}", made.1);
    let (sandbox, session) = (p.sandbox.clone(), p.dir.join("home/sessions/one"));
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(sandbox.command("true", None, &session).is_ok()));
    assert_eq!(wait.recv_timeout(std::time::Duration::from_secs(10)), Ok(true));
    p.check(true, &["git status"]).await;
}

/// What a command can write may say that the project belongs to any repository there is.
#[tokio::test]
async fn a_project_that_names_another_repository_opens_nothing_there() {
    let p = place("elsewhere", Mode::Workspace);
    git(&p.dir.join("outside"), &["init", "-q"]);
    let (work, theirs) = (p.dir.join("work").canonicalize().unwrap(), p.dir.join("outside/.git"));
    let inside = || Sandbox::new(Mode::Workspace, &p.dir.join("home"), &work);
    let write = format!("touch {}/x", theirs.display());
    std::fs::write(work.join(".git/commondir"), theirs.to_str().unwrap()).unwrap();
    let one = inside();
    // As a linked worktree, with a folder for it that says so too.
    std::fs::rename(work.join(".git"), work.join("made")).unwrap();
    std::fs::write(work.join(".git"), format!("gitdir: {}/made", work.display())).unwrap();
    std::fs::write(work.join("made/gitdir"), format!("{}/.git", work.display())).unwrap();
    let two = inside();
    for sandbox in [one, two] {
        let mut command = sandbox.command(&write, None, &p.dir.join("home/sessions/one")).unwrap();
        assert!(!command.current_dir(&work).output().await.unwrap().status.success());
    }
    assert!(!theirs.join("x").exists());
}

#[tokio::test]
async fn a_linked_worktree_can_commit_and_is_protected_like_its_repository() {
    let p = place("worktree", Mode::Workspace);
    let work = p.dir.join("work");
    git(&work, &["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&work, &["worktree", "add", "-q", "-b", "two", "../链接 one"]);
    let linked = p.dir.join("链接 one").canonicalize().unwrap();
    let sandbox = Sandbox::new(Mode::Workspace, &p.dir.join("home"), &linked);
    assert_eq!(sandbox.workspace(), [linked.as_path()]);
    let p = Place { sandbox, ..p };
    p.check(
        true,
        &["cd '../链接 one' && touch a && git add a && git -c user.name=t -c user.email=t@example.com commit -qm two"],
    )
    .await;
    p.check(
        false,
        &[
            "touch $PLACE/work/a",
            "echo x > $PLACE/work/.git/config",
            "echo x > $PLACE/work/.git/hooks/post-commit",
            "cat $PLACE/work/.git/worktrees/*/commondir && echo ../evil > $PLACE/work/.git/worktrees/*/commondir",
            "echo x > \"$PLACE/链接 one/.git\"",
            "mv $PLACE/work/.git/worktrees $PLACE/work/.git/w",
        ],
    )
    .await;
}

/// Only where Playwright has put one.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_browser_without_a_window_draws_a_page() {
    let p = place("browser", Mode::Workspace);
    std::fs::write(p.dir.join("work/page.html"), "<h1 id=h></h1><script>h.textContent = 6 * 7</script>").unwrap();
    let line = r#"shell=$(ls ~/Library/Caches/ms-playwright/chromium_headless_shell-*/*/*headless* | tail -1)
        [ -x "$shell" ] || { echo '<h1 id="h">42</h1>'; exit; }
        "$shell" --no-sandbox --user-data-dir="$TMPDIR/browser-$TEST" --dump-dom "file://$PWD/page.html"
        rm -rf "$TMPDIR/browser-$TEST""#;
    let (_, text) = p.run(line, None).await;
    assert!(text.contains(r#"<h1 id="h">42</h1>"#), "{text}");
}

#[tokio::test]
async fn read_only_leaves_the_context_and_temporary_files() {
    let p = place("read-only", Mode::ReadOnly);
    p.check(false, &["touch x", "touch /tmp/emptiness-probe"]).await;
    p.check(
        true,
        &["cat $PLACE/outside/file", "echo x > $TMPDIR/x", "mktemp", "touch $PLACE/home/sessions/one/transcript.json"],
    )
    .await;
}

/// A question on the side runs its commands in a folder of its own, inside that of the session.
#[tokio::test]
async fn commands_on_the_side_have_only_their_own_folder() {
    let p = place("side", Mode::ReadOnly);
    std::fs::create_dir_all(p.dir.join("home/sessions/one/outputs/side/outputs")).unwrap();
    for (expected, line) in [
        (true, "echo x > $TMPDIR/x && cat $PLACE/outside/file"),
        (true, "touch $PLACE/home/sessions/one/outputs/side/x"),
        (false, "touch $PLACE/home/sessions/one/outputs/side/outputs/x"),
        (false, "touch $PLACE/home/sessions/one/transcript.json"),
        (false, "touch $PLACE/home/sessions/one/outputs/x"),
        (false, "touch x"),
        (false, "cat $PLACE/home/sessions/one/.state/good.json"),
        (false, "cat $PLACE/home/sign-ins/auth.json"),
    ] {
        let (worked, text) = p.run_in("home/sessions/one/outputs/side", line, None).await;
        assert_eq!(worked, expected, "`{line}`: {text}");
    }
    // Those of the work cannot lead them elsewhere.
    let p = place("side-link", Mode::Workspace);
    p.check(false, &["ln -s $PLACE/outside $PLACE/home/sessions/one/outputs/side"]).await;
}

#[tokio::test]
async fn the_workspace_is_the_project_and_what_is_added_to_it() {
    let mut p = place("add", Mode::Workspace);
    let real = p.dir.canonicalize().unwrap();
    assert_eq!(p.sandbox.workspace(), [real.join("work")], "the repository, not the folder in it");
    p.sandbox.add(&p.dir.join("outside")).unwrap();
    p.sandbox.add(&p.dir.join("work/sub")).unwrap();
    assert_eq!(p.sandbox.workspace(), [real.join("work"), real.join("outside")]);
    p.check(true, &["echo x > $PLACE/outside/file"]).await;
    p.sandbox.remove(&p.dir.join("outside")).unwrap();
    assert!(p.sandbox.remove(&p.dir.join("work")).is_err(), "the project stays");
    p.check(false, &["echo x > $PLACE/outside/file"]).await;

    let user = PathBuf::from(std::env::var_os("HOME").unwrap());
    assert!(p.sandbox.add(&user).is_err() && p.sandbox.add(Path::new("/")).is_err());
    let wide = Sandbox::new(Mode::Workspace, &p.dir.join("home"), &user);
    assert!(wide.workspace().is_empty(), "the home directory is no workspace");
}

/// A command could put another one in its place, also in this program's directory, where the caches and the session are.
#[cfg(target_os = "macos")]
#[test]
fn a_program_where_commands_can_write_is_not_let_out() {
    let program = "/usr/libexec/path_helper";
    let offered = |home: &str| Sandbox::new(Mode::Workspace, Path::new(home), Path::new("/tmp")).programs(program);
    assert_eq!((offered("/usr/libexec"), offered("/nowhere")), (vec![], vec![PathBuf::from(program)]));
}

#[tokio::test]
async fn projects_in_a_folder_of_projects_are_protected_too() {
    let p = place("folder", Mode::Workspace);
    let folder = Sandbox::new(Mode::Workspace, &p.dir.join("home"), &p.dir.join("work"));
    std::fs::remove_dir_all(p.dir.join("work/.git")).unwrap();
    std::fs::create_dir_all(p.dir.join("work/项目")).unwrap();
    git(&p.dir.join("work/项目"), &["init", "-q"]);
    git(&p.dir.join("outside"), &["init", "-q"]);
    // Says that it belongs to a repository that knows nothing about it.
    std::fs::write(p.dir.join("work/sub/.git"), format!("gitdir: {}/outside/.git", p.dir.display())).unwrap();

    let p = Place { sandbox: folder, ..p };
    p.check(
        true,
        &[
            "cd 项目 && touch 文件 && git add -A && git -c user.name=t -c user.email=t@example.com commit -qm 一",
            "git init -q new && cd new && git config user.name t",
        ],
    )
    .await;
    p.check(
        false,
        &[
            "echo x > 项目/.git/config",
            "mkdir -p 项目/.git/hooks; echo x > 项目/.git/hooks/post-commit",
            "mv 项目/.git 项目/git",
            "touch $PLACE/outside/.git/x",
        ],
    )
    .await;

    // The same when the folder with the false file is the workspace itself.
    let inside = Sandbox::new(Mode::Workspace, &p.dir.join("home"), &p.dir.join("work/sub"));
    let p = Place { sandbox: inside, ..p };
    p.check(false, &["touch $PLACE/outside/.git/x"]).await;
}

#[tokio::test]
async fn another_worktree_takes_no_settings_from_a_command() {
    let p = place("other-worktree", Mode::Workspace);
    let (work, ran) = (p.dir.join("work"), p.dir.join("ran"));
    git(&work, &["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&work, &["worktree", "add", "-q", "-b", "two", "../other"]);
    let attack = format!(
        "mkdir -p evil && cp -R .git/objects .git/refs .git/HEAD evil/ && printf '[core]\\n\\tfsmonitor = \"touch {}; \
         false\"\\n' > evil/config && echo ../../../evil > .git/worktrees/other/commondir",
        ran.display()
    );
    let hide = "echo $PWD/inner/.git > .git/worktrees/other/gitdir";
    p.check(false, &[&attack, hide, "mv .git/worktrees/other .git/worktrees/x", "mv .git/worktrees .git/x"]).await;
    // Git writes this file anew when it is older than a day.
    let gitdir = work.join(".git/worktrees/other/gitdir");
    assert!(Plain::new("touch").args(["-t", "202601010000"]).arg(gitdir).status().unwrap().success());
    p.check(
        true,
        &[
            "git worktree add -q -b three inner && git worktree list",
            "git -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m two",
            "git worktree remove inner && test ! -e .git/worktrees/inner",
            "git -C ../other log -1",
        ],
    )
    .await;
    git(&p.dir.join("other"), &["status"]);
    assert!(!ran.exists(), "git started a program");
}

/// What would let a command out on Linux by the kernel's own means.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_kernel_opens_no_way_out() {
    let p = place("kernel", Mode::Workspace);
    let ring = "python3 -c 'import ctypes, sys; b = ctypes.create_string_buffer(256); \
                sys.exit(ctypes.CDLL(None).syscall(425, 4, b) < 0)'";
    p.check(
        false,
        &[
            ring,
            "mount -o remount,rw,bind / && echo x > $PLACE/outside/file",
            "unshare -Urm bash -c 'mount -o remount,rw,bind / && echo x > $PLACE/outside/file'",
            "unshare -Urm bash -c 'umount $PLACE/home/sign-ins && cat $PLACE/home/sign-ins/auth.json'",
            "umount $PLACE/home/sign-ins && cat $PLACE/home/sign-ins/auth.json",
        ],
    )
    .await;
    assert_eq!(std::fs::read_to_string(p.dir.join("outside/file")).unwrap(), "untouched");
}

/// Replacing the file, as a sign-in does, takes a cover off that was on the file alone.
#[tokio::test]
async fn sign_ins_stay_closed_to_a_command_that_runs_already() {
    let p = place("replaced", Mode::Workspace);
    let key = p.dir.join("home/sign-ins/auth.json");
    let line =
        "touch waits; for i in $(seq 50); do sleep 0.1; [ -e go ] && break; done; ! cat $PLACE/home/sign-ins/auth.json";
    let replace = async {
        for _ in 0..200 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            if p.dir.join("work/waits").exists() {
                break;
            }
        }
        std::fs::write(key.with_extension("tmp"), "a new key").unwrap();
        std::fs::rename(key.with_extension("tmp"), &key).unwrap();
        std::fs::write(p.dir.join("work/go"), "").unwrap();
    };
    let ((closed, text), ()) = tokio::join!(p.run(line, None), replace);
    assert!(closed && !text.contains("new key"), "{text}");
}

/// Started by the test below, as a process of its own that was given a key.
#[tokio::test]
#[ignore = "only means something with the variables the other test sets"]
async fn with_a_key_in_the_environment() {
    // SAFETY: the test runs alone in its process.
    unsafe { emptiness_core::variables::hide_sign_ins() };
    assert_eq!(std::env::var("DEEPSEEK_API_KEY").unwrap(), "made-up-key", "the program itself still has it");
    let p = place("key", Mode::Workspace);
    let parent = if cfg!(target_os = "macos") {
        "import ctypes, os, sys\nb = ctypes.create_string_buffer(1 << 20); n = ctypes.c_size_t(1 << 20)\n\
         m = (ctypes.c_int * 3)(1, 49, int(sys.argv[1]))\n\
         assert ctypes.CDLL(None).sysctl(m, 3, b, ctypes.byref(n), None, 0) == 0\n\
         print(b.raw[:n.value].replace(b'\\0', b' '))"
    } else {
        "import sys\nprint(open(f'/proc/{sys.argv[1]}/environ', 'rb').read().replace(b'\\0', b' '))"
    };
    std::fs::write(p.dir.join("work/parent.py"), parent).unwrap();
    let (_, text) = p.run(&format!("env; python3 parent.py {}", std::process::id()), None).await;
    // On Linux the parent's cannot be read at all.
    let read = if cfg!(target_os = "macos") { 2 } else { 1 };
    assert!(text.matches("OTHER=stays").count() == read, "{text}");
    assert!(!text.contains("made-up-key"), "{text}");
    // Nor what this program itself starts, whose variables a command could ask for.
    let own = emptiness_core::programs::start("env").output().unwrap();
    let own = String::from_utf8_lossy(&own.stdout);
    assert!(!own.contains("made-up-key") && own.contains("OTHER=stays"), "{own}");
    if cfg!(target_os = "linux") {
        let (_, text) = p.run("cat /proc/[0-9]*/environ | tr '\\0' '\\n'", None).await;
        assert!(!text.contains("made-up-key"), "{text}");
    }
    let (_, text) = p.run("env", Some(Access::Full)).await;
    assert!(!text.contains("made-up-key") && text.contains("OTHER=stays"), "nor outside the sandbox: {text}");
}

#[test]
fn a_key_in_the_environment_is_out_of_reach() {
    let mut test = Plain::new(std::env::current_exe().unwrap());
    test.args(["--exact", "with_a_key_in_the_environment", "--ignored", "--test-threads=1"]);
    test.env("DEEPSEEK_API_KEY", "made-up-key").env("OTHER", "stays");
    let out = test.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
}
