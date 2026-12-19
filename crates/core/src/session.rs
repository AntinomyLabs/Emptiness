//! Where a session lives, and what its first message says about the place it runs in.
//!
//! ~/.emptiness/sessions/<id>/   transcript.json, outputs/, .state/
//! ~/.emptiness/trace/<id>/      what context edits removed; the model is not told about it

use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::provider::Usage;

#[derive(Debug, Clone)]
pub struct Session {
    pub dir: PathBuf,
    pub trace: PathBuf,
    pub cwd: PathBuf,
}

/// The counters that outlive the process.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Meta {
    pub cwd: PathBuf,
    pub round: u64,
    pub context: u64,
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
    /// The limits of the sandbox as the model last heard them.
    pub limits: String,
}

/// `$EMPTINESS_HOME`, or ~/.emptiness.
pub fn home() -> PathBuf {
    let set = std::env::var_os("EMPTINESS_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    set.unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".emptiness"))
}

impl Session {
    pub fn create(home: &Path, cwd: &Path) -> io::Result<Self> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let id = format!("{:010}-{:06x}", now.as_secs(), now.subsec_nanos() & 0xff_ffff);
        let session = Self::at(home, &id, cwd);
        // What commands print ends up here, secrets included.
        fs::DirBuilder::new().recursive(true).mode(0o700).create(home)?;
        fs::create_dir_all(session.dir.join("outputs"))?;
        fs::create_dir_all(session.dir.join(".state"))?;
        session.save(&Meta { cwd: cwd.to_path_buf(), ..Meta::default() })?;
        Ok(session)
    }

    /// The newest session that was started in `cwd`.
    pub fn last(home: &Path, cwd: &Path) -> Option<Self> {
        let mut ids: Vec<String> = fs::read_dir(home.join("sessions"))
            .ok()?
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        ids.sort();
        ids.iter()
            .rev()
            .map(|id| Self::at(home, id, cwd))
            .find(|s| s.load().cwd == cwd && s.dir.join("transcript.json").exists())
    }

    fn at(home: &Path, id: &str, cwd: &Path) -> Self {
        Self { dir: home.join("sessions").join(id), trace: home.join("trace").join(id), cwd: cwd.to_path_buf() }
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
    pub fn environment(&self, limits: &str) -> String {
        let run = |program: &str, args: &[&str]| {
            let out = Command::new(program).args(args).current_dir(&self.cwd).output().ok()?;
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (out.status.success() && !text.is_empty()).then_some(text)
        };
        let mut lines = vec![format!("directory: {}", self.cwd.display())];
        let root = run("git", &["rev-parse", "--show-toplevel"]).map(PathBuf::from);
        if let Some(root) = &root {
            lines.push(format!("git repository: {}", root.display()));
        }
        lines.push(format!("sandbox: {limits}"));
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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(first.environment("none").contains("project instructions: "));
    }
}
