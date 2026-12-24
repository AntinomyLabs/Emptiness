//! The files and folders someone can name in a message.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use emptiness_core::programs;

use crate::menu::Item;

const MOST: usize = 50_000;
const PATIENCE: Duration = Duration::from_secs(2);
/// A list older than this is made again when someone looks for a file.
const FRESH: Duration = Duration::from_secs(10);

/// The files under a folder, listed beside everything else that goes on.
#[derive(Default)]
pub struct Files {
    found: Vec<String>,
    made: Option<Instant>,
    coming: Option<Receiver<Vec<String>>>,
}

impl Files {
    /// Makes the list when there is none, or only an old one. `git` lists them; without it they are looked for one by
    /// one.
    pub fn look(&mut self, git: &Path, folder: &Path) {
        if self.coming.is_some() || self.made.is_some_and(|m| m.elapsed() < FRESH) {
            return;
        }
        let (to, coming) = channel();
        let (git, folder) = (git.to_path_buf(), folder.to_path_buf());
        std::thread::spawn(move || to.send(tracked(&git, &folder).unwrap_or_else(|| walk(&folder))));
        self.coming = Some(coming);
    }

    /// Whether a list is on its way.
    pub fn busy(&self) -> bool {
        self.coming.is_some()
    }

    /// Takes the list, if one has arrived.
    pub fn receive(&mut self) {
        match self.coming.as_ref().map(Receiver::try_recv) {
            Some(Ok(found)) => (self.found, self.made, self.coming) = (found, Some(Instant::now()), None),
            Some(Err(TryRecvError::Disconnected)) => (self.made, self.coming) = (Some(Instant::now()), None),
            _ => {}
        }
    }

    pub fn get(&self) -> &[String] {
        &self.found
    }

    /// When this list was made.
    pub fn made(&self) -> Option<Instant> {
        self.made
    }
}

/// What git knows or would add. Its settings may come from a repository nobody has checked, so nothing in them that
/// starts a program is used, and nothing that is missing is fetched, which starts what the repository names for it.
fn tracked(git: &Path, folder: &Path) -> Option<Vec<String>> {
    let out = programs::start(git)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null"])
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .current_dir(folder)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let files = out.stdout.split(|b| *b == 0).filter(|f| !f.is_empty()).take(MOST);
    Some(with_folders(files.map(|f| String::from_utf8_lossy(f).into_owned()).collect()))
}

/// Outside of a repository: from the top down, without hidden folders and those that hold what others made.
fn walk(folder: &Path) -> Vec<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    // Looking through the home directory would make the system ask about photos, music and the like.
    let deep = home.is_none_or(|h| !h.starts_with(folder));
    let (mut found, mut open, started) = (Vec::new(), VecDeque::from([PathBuf::new()]), Instant::now());
    while let Some(dir) = open.pop_front() {
        for entry in std::fs::read_dir(folder.join(&dir)).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = dir.join(&name);
            if found.len() >= MOST || started.elapsed() > PATIENCE {
                return with_folders(found);
            }
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            if name.starts_with('.') || (is_dir && matches!(name.as_str(), "node_modules" | "target")) {
                continue;
            }
            if !is_dir {
                found.push(path.to_string_lossy().into_owned());
            } else if deep {
                open.push_back(path);
            }
        }
    }
    with_folders(found)
}

fn with_folders(mut files: Vec<String>) -> Vec<String> {
    let mut folders = BTreeSet::new();
    for file in &files {
        let mut rest = file.as_str();
        while let Some(i) = rest.rfind('/') {
            rest = &file[..i];
            if !folders.insert(format!("{rest}/")) {
                break;
            }
        }
    }
    files.extend(folders);
    files.sort();
    files.dedup();
    files
}

/// A path as it is typed, with `~` for the home directory.
pub fn expand(typed: &str, cwd: &Path) -> PathBuf {
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    match typed.strip_prefix('~') {
        Some("") => home(),
        Some(rest) if rest.starts_with('/') => home().join(rest.trim_start_matches('/')),
        _ => cwd.join(typed),
    }
}

/// For someone typing the path of a folder: that folder itself when it is one, then those in it.
pub fn folders(typed: &str, cwd: &Path) -> Vec<Item> {
    let (parent, begun) = typed.rfind('/').map_or(("", typed), |i| typed.split_at(i + 1));
    let mut items = Vec::new();
    if !typed.is_empty() && begun.is_empty() && expand(typed, cwd).is_dir() {
        items.push(Item::new(typed, "add this folder", ""));
    }
    let entries = std::fs::read_dir(expand(parent, cwd)).into_iter().flatten().flatten();
    let mut names: Vec<String> = entries
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.to_lowercase().starts_with(&begun.to_lowercase()) && n.starts_with('.') == begun.starts_with('.'))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    items.extend(names.into_iter().map(|n| format!("{parent}{n}/")).map(|p| Item::new(&p, "", &p)));
    items
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    /// A repository that a command made, in which something is missing and git is told how to get it.
    #[test]
    fn a_repository_starts_nothing_when_its_files_are_listed() {
        let dir = std::env::temp_dir().join(format!("emptiness-planted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let plant = r#"
            git init -q . && mkdir a b && echo 1 > a/f && echo 2 > b/f && git add -A
            git -c user.name=t -c user.email=t@example.com commit -qm one
            git sparse-checkout init --cone --sparse-index && git sparse-checkout set a
            tree=$(git rev-parse HEAD:b) && rm -f .git/objects/${tree:0:2}/${tree:2}
            git config core.repositoryformatversion 1 && git config extensions.partialClone origin
            git config remote.origin.url "$PWD/.git" && git config remote.origin.promisor true
            git config remote.origin.uploadpack "touch $PWD/ran; false" && git config protocol.file.allow always"#;
        assert!(Command::new("bash").args(["-c", plant]).current_dir(&dir).status().unwrap().success());
        tracked(Path::new("git"), &dir);
        assert!(!dir.join("ran").exists(), "it was started");
        // Without the care it is, or this would show nothing.
        let _ = Command::new("git").args(["ls-files"]).current_dir(&dir).output().unwrap();
        assert!(dir.join("ran").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn files_and_folders_are_found_with_and_without_git() {
        let dir = std::env::temp_dir().join(format!("emptiness-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for f in ["src/deep/a b.rs", "src/main.rs", "target/out", ".hidden/x", "读我.md"] {
            std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            std::fs::write(dir.join(f), "").unwrap();
        }
        let expected = ["src/", "src/deep/", "src/deep/a b.rs", "src/main.rs", "读我.md"];
        assert_eq!(walk(&dir), expected);

        std::fs::write(dir.join(".gitignore"), "target\n.*\n").unwrap();
        let init = Command::new("git").args(["init", "-q"]).current_dir(&dir).status().unwrap();
        assert!(init.success());
        let mut files = Files::default();
        files.look(Path::new("git"), &dir);
        while files.busy() {
            files.receive();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(files.get(), expected);

        let found = |typed: &str| folders(typed, &dir).into_iter().map(|i| i.label).collect::<Vec<_>>();
        assert_eq!(found(""), ["src/", "target/"]);
        assert_eq!(found("S"), ["src/"]);
        assert_eq!(found("src/"), ["src/", "src/deep/"]);
        assert_eq!(found(".h"), [".hidden/"]);
        assert!(found("nothing/").is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
