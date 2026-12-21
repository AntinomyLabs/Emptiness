//! The sandbox of macOS, Seatbelt: a policy that `sandbox-exec` holds a command and everything it starts to.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use tokio::process::Command;

use super::{Mode, Repository, Sandbox};

const POLICY: &str = include_str!("macos.sbpl");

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

/// Bash, held to the policy.
pub(super) fn command(sandbox: &Sandbox, session: &Path, network: bool) -> Command {
    let rules = rules(sandbox, session, network);
    // By its full path: one found through PATH could be anything.
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command.args(["-p", &rules.text]);
    for (i, path) in rules.paths.iter().enumerate() {
        let mut define = OsString::from(format!("-DP{i}="));
        define.push(path);
        command.arg(define);
    }
    command.args(["--", "bash"]);
    command
}

/// The rest of the policy. The last rule that matches decides, so the exceptions come last.
fn rules(sandbox: &Sandbox, session: &Path, network: bool) -> Rules {
    let mut r = Rules { text: POLICY.to_string(), paths: Vec::new() };
    if network {
        r.text += NETWORK;
    } else if !sandbox.ports.is_empty() {
        let each = |port: &u16| format!("(allow network-outbound (remote tcp \"localhost:{port}\"))\n");
        r.text += LOCALHOST;
        r.text.extend(sandbox.ports.iter().map(each));
    }
    let (open, repositories) = sandbox.open();
    for dir in &open {
        r.add("allow file-write*", &[("subpath", dir)]);
    }

    // A sandbox that could change the place its own limits are read from would be none.
    r.add("deny file-write*", &[("subpath", &sandbox.home)]);
    r.add("allow file-write*", &[("subpath", session)]);
    r.add("deny file-write*", &[("subpath", &session.join(".state")), ("subpath", &session.join("outputs"))]);
    r.add("deny file-write-unlink", &[("literal", session)]);
    if sandbox.mode == Mode::Workspace {
        r.add("allow file-write*", &[("subpath", &sandbox.home.join("cache"))]);
    }
    for dir in &open {
        r.add("deny file-write-unlink", &[("literal", dir)]);
    }
    repositories.iter().for_each(|g| protect(g, &mut r));

    // Sign-ins are nothing a command needs.
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let (ant, keychains) = (home.join(".config/anthropic/credentials"), home.join("Library/Keychains"));
    let file = sandbox.home.join("auth.json");
    r.add("deny file-read*", &[("literal", &file), ("subpath", &ant), ("subpath", &keychains)]);
    for program in &sandbox.outside {
        let program = r.path(program);
        r.text += &format!("(allow process-exec* (literal {program}) (with no-sandbox))\n");
    }
    r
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

/// Leaves everything open that commits and branches need, and closes what git runs or takes settings from. The
/// system compares names as the file system does: another spelling of the same name is closed too.
fn protect(repository: &Repository, r: &mut Rules) {
    if !repository.entry.exists() {
        r.add("deny file-write*", &[("subpath", &repository.entry)]);
        return;
    }
    if !repository.entry.is_dir() || repository.entry.is_symlink() {
        r.add("deny file-write*", &[("literal", &repository.entry)]);
    }
    r.add("deny file-write-unlink", &[("literal", &repository.entry)]);
    let own = repository.dirs.iter().map(|dir| (dir, ""));
    // `gitdir` says where a worktree is, which decides whether it is among these.
    for (dir, more) in own.chain(repository.others.iter().map(|dir| (dir, "|gitdir"))) {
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
        for above in dir.ancestors().take_while(|a| Some(*a) != repository.entry.parent()) {
            if repository.common.as_ref().is_some_and(|c| above.starts_with(c)) || above == dir {
                r.add("deny file-write-unlink", &[("literal", above)]);
            }
        }
    }
}
