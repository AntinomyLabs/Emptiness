//! Where a session lives, and what its first message says about the place it runs in.
//!
//! ~/.emptiness/sessions/<id>/   transcript.json, outputs/, .state/
//! ~/.emptiness/trace/<id>/      the journal, and what context edits removed; the model is not told about it
//! ~/.emptiness/files.git        the context before each turn, and the files around it, see [`crate::undo`]

use std::fs::{self, File, TryLockError};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::jobs::Job;
use crate::picture;
use crate::programs;
use crate::provider::Usage;
use crate::sandbox::Sandbox;

#[derive(Debug, Clone)]
pub struct Session {
    pub dir: PathBuf,
    pub trace: PathBuf,
    pub cwd: PathBuf,
}

pub fn name_of(dir: &Path) -> &str {
    dir.file_name().and_then(|name| name.to_str()).unwrap_or_default()
}

/// The counters that outlive the process.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Meta {
    pub cwd: PathBuf,
    #[serde(flatten)]
    pub told: Told,
    /// The model and effort of the last request, and when it was answered, in seconds since 1970.
    pub asked: String,
    pub answered_at: u64,
    pub round: u64,
    /// The whole session, and its last round.
    pub usage: Usage,
    pub last: Usage,
    /// Everything that was paid, the refreshes included.
    pub cost: f64,
    /// How often the cache was kept alive during a command, and what that cost.
    pub refreshes: u64,
    pub refresh_cost: f64,
    /// Seconds spent working.
    pub seconds: f64,
    /// What commands left running.
    pub jobs: Vec<Job>,
}

/// What is true of the context as it is now. When the person goes back to an earlier one, this goes back with it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Told {
    /// The beginning of the first message, to tell sessions apart.
    pub title: String,
    /// What every request begins with: the program's instructions when the session began. Everything after them is in
    /// the cache only as long as they stay the same, so a newer version of the program does not replace them.
    pub prompt: String,
    /// The program's instructions as the model last heard them.
    pub instructions: String,
    /// The tool, which every request begins with too: as the session began, and as the model last heard of it.
    pub tool: Value,
    pub tool_heard: Value,
    /// The effort when the session began. It is at the beginning of every request as well, see
    /// [`crate::provider::Model::effort_inside`].
    pub effort: String,
    /// Who wrote the last replies.
    pub provider: String,
    /// The model of the last turn that got a reply, as the person chose it, with its provider. Another may have stood in
    /// for it.
    pub model: String,
    /// Its size in tokens.
    pub context: u64,
    /// The limits of the sandbox as the model last heard them.
    pub limits: String,
    /// What the model is told with the next message.
    pub notes: Vec<String>,
    /// The commands the person ran, with what they printed. The model reads them with the next message.
    pub ran: Vec<String>,
    /// Files that are not as this context says. The model is told with the next message.
    pub stale: Vec<String>,
}

/// A session that can be taken up again.
#[derive(Debug, Clone)]
pub struct Past {
    pub session: Session,
    pub title: String,
    pub used: SystemTime,
}

/// `$EMPTINESS_HOME`, or ~/.emptiness. Never a relative path: commands use it from other folders.
pub fn home() -> PathBuf {
    let set = std::env::var_os("EMPTINESS_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = set.unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".emptiness"));
    std::path::absolute(&home).unwrap_or(home)
}

impl Session {
    /// The name of its folder, which no other session has.
    pub fn name(&self) -> &str {
        name_of(&self.dir)
    }

    /// Where the pictures are kept.
    pub fn images(&self) -> PathBuf {
        self.dir.join(picture::FOLDER)
    }

    /// A file of the program itself, which commands can neither read nor change.
    pub fn private(&self, name: &str) -> PathBuf {
        picture::private(&self.images(), name)
    }

    pub fn create(home: &Path, cwd: &Path) -> io::Result<Self> {
        // What commands print ends up here, secrets included.
        fs::DirBuilder::new().recursive(true).mode(0o700).create(home)?;
        fs::create_dir_all(home.join("sessions"))?;
        let session = loop {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
            let id = format!("{:010}-{:06x}", now.as_secs(), now.subsec_nanos() & 0xff_ffff);
            let session = Self::at(home, &id, cwd);
            match fs::create_dir(&session.dir) {
                // Another one began at the same moment.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                made => break made.map(|()| session)?,
            }
        };
        fs::create_dir_all(session.dir.join("outputs"))?;
        fs::create_dir_all(session.dir.join(".state"))?;
        session.save(&Meta { cwd: cwd.to_path_buf(), ..Meta::default() })?;
        Ok(session)
    }

    /// The session belongs to this program for as long as it keeps the file.
    pub fn lock(&self) -> io::Result<File> {
        let file = File::options().create(true).truncate(false).write(true).open(self.dir.join(".state/lock"))?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                // A program that is just ending may have it for a moment longer.
                Err(TryLockError::WouldBlock) if started.elapsed() < Duration::from_millis(500) => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(io::Error::other("this session is open in another window"));
                }
                Err(TryLockError::Error(e)) => return Err(e),
            }
        }
    }

    /// Every session in which something was said, the last used one first.
    pub fn all(home: &Path) -> Vec<Past> {
        let ids = fs::read_dir(home.join("sessions")).into_iter().flatten().flatten();
        let mut all: Vec<Past> = ids
            .filter_map(|e| {
                let mut session = Self::at(home, &e.file_name().into_string().ok()?, Path::new(""));
                let used = fs::metadata(session.dir.join("transcript.json")).and_then(|m| m.modified()).ok()?;
                let Meta { cwd, told, .. } = session.load();
                session.cwd = cwd;
                Some(Past { session, title: told.title, used })
            })
            .collect();
        all.sort_by_key(|p| std::cmp::Reverse(p.used));
        all
    }

    /// Those that were started in `cwd`.
    pub fn past(home: &Path, cwd: &Path) -> Vec<Past> {
        let mut past = Self::all(home);
        past.retain(|p| p.session.cwd == cwd);
        for untitled in past.iter_mut().filter(|p| p.title.is_empty()) {
            untitled.title = first_words(&untitled.session);
        }
        past
    }

    /// The session that was used last in `cwd`.
    pub fn last(home: &Path, cwd: &Path) -> Option<Self> {
        Self::past(home, cwd).into_iter().next().map(|p| p.session)
    }

    fn at(home: &Path, id: &str, cwd: &Path) -> Self {
        Self { dir: home.join("sessions").join(id), trace: home.join("trace").join(id), cwd: cwd.to_path_buf() }
    }

    /// This program's own directory.
    pub fn home(&self) -> &Path {
        self.trace.ancestors().nth(2).unwrap_or(&self.trace)
    }

    pub fn load(&self) -> Meta {
        let raw = fs::read(self.dir.join(".state/meta.json")).unwrap_or_default();
        serde_json::from_slice(&raw).unwrap_or_default()
    }

    pub fn save(&self, meta: &Meta) -> io::Result<()> {
        let tmp = self.dir.join(".state/meta.json.tmp");
        fs::write(&tmp, serde_json::to_vec(meta)?)?;
        fs::rename(tmp, self.dir.join(".state/meta.json"))
    }

    /// Said once, before the person's first message. Instructions in the project are named, not loaded: whether to
    /// read them is the model's decision like any other.
    pub fn environment(&self, sandbox: &Sandbox) -> String {
        let run = |program: &str, args: &[&str]| {
            let out = programs::start(sandbox.program(program)).args(args).current_dir(&self.cwd).output().ok()?;
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (out.status.success() && !text.is_empty()).then_some(text)
        };
        let mut lines = vec![format!("directory: {}", self.cwd.display())];
        let root = run("git", &["rev-parse", "--show-toplevel"]).map(PathBuf::from);
        if let Some(root) = &root {
            lines.push(format!("git repository: {}", root.display()));
        }
        lines.push(format!("sandbox: {}", sandbox.describe()));
        lines.extend(run("uname", &["-srm"]).map(|s| format!("system: {s}")));
        lines.extend(run("date", &["+%Y-%m-%d"]).map(|s| format!("date: {s}")));
        let top = root.as_deref().unwrap_or(&self.cwd);
        for dir in self.cwd.ancestors().take_while(|d| d.starts_with(top)) {
            if let Some(file) = ["AGENTS.md", "CLAUDE.md"].iter().map(|f| dir.join(f)).find(|f| f.is_file()) {
                lines.push(format!("project instructions: {}", file.display()));
            }
        }
        format!("<environment>\n{}\n</environment>\n\n", lines.join("\n"))
    }
}

/// For sessions that have no title: what their context begins with.
fn first_words(session: &Session) -> String {
    let raw = fs::read(session.dir.join("transcript.json")).unwrap_or_default();
    let context: serde_json::Value = serde_json::from_slice(&raw).unwrap_or_default();
    let content = &context["messages"][0]["content"];
    let text = content.as_str().or(content[0]["text"].as_str()).unwrap_or_default();
    let text = text.rsplit_once("</environment>").map_or(text, |t| t.1);
    text.split_whitespace().take(40).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::Mode;

    #[test]
    fn sessions_that_begin_at_the_same_moment_are_not_the_same() {
        let home = std::env::temp_dir().join(format!("emptiness-moment-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let begin = || (0..50).map(|_| Session::create(&home, Path::new("/")).unwrap().dir).collect::<Vec<_>>();
        let all: Vec<PathBuf> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8).map(|_| scope.spawn(begin)).collect();
            threads.into_iter().flat_map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(all.iter().collect::<std::collections::HashSet<_>>().len(), 400);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn the_last_session_is_the_one_of_this_directory() {
        let home = std::env::temp_dir().join(format!("emptiness-home-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let (a, b) = (home.join("a"), home.join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::write(a.join("AGENTS.md"), "x").unwrap();
        let first = Session::create(&home, &a).unwrap();
        assert!(Session::last(&home, &a).is_none(), "nothing has been said in it");
        fs::write(first.dir.join("transcript.json"), "{}").unwrap();
        Session::create(&home, &b).unwrap();
        assert_eq!(Session::last(&home, &a).unwrap().dir, first.dir);
        let old = r#"{"messages": [{"role": "user", "content": [{"type": "text", "text": "<environment>\n</environment>\n\nan  old one"}]}]}"#;
        fs::write(first.dir.join("transcript.json"), old).unwrap();
        assert_eq!(Session::past(&home, &a)[0].title, "an old one");
        let told = Told { title: "fix it".into(), ..Told::default() };
        first.save(&Meta { cwd: a.clone(), told, ..Meta::default() }).unwrap();
        let past = Session::past(&home, &a);
        assert_eq!(past.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["fix it"]);
        // Going back to an older session makes it the last one. Linux keeps the time of a file to some milliseconds only.
        let later = || std::thread::sleep(std::time::Duration::from_millis(20));
        let second = Session::create(&home, &a).unwrap();
        later();
        fs::write(second.dir.join("transcript.json"), "{}").unwrap();
        assert_eq!(Session::last(&home, &a).unwrap().dir, second.dir);
        later();
        fs::write(first.dir.join("transcript.json"), old).unwrap();
        assert_eq!(Session::last(&home, &a).unwrap().dir, first.dir);
        assert!(first.environment(&Sandbox::new(Mode::Yolo, &home, &first.cwd)).contains("project instructions: "));
    }
}
