//! What a command changed in the files it names, for the person to see.
//!
//! With bash as the only tool nothing reports which files are written. The text of a command does: the target of a
//! redirection, the file given to `sed -i`, the path in a Python script. So every path in it is looked at before and
//! after. A file that changes without being named, as by a formatter, is not found this way.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_FILE: u64 = 512 * 1024;
const MAX_TOTAL: usize = 4 * 1024 * 1024;
const MAX_PATHS: usize = 4000;

#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub path: PathBuf,
    /// `None` when the file is new.
    pub before: Option<String>,
    /// `None` when it is gone.
    pub after: Option<String>,
}

enum File {
    Missing,
    Text(String),
    /// Nothing that could be shown.
    Other,
}

impl File {
    fn read(path: &Path) -> Self {
        match fs::metadata(path) {
            Ok(m) if m.is_file() && m.len() <= MAX_FILE => match fs::read(path).map(String::from_utf8) {
                Ok(Ok(text)) if !text.contains('\0') => Self::Text(text),
                _ => Self::Other,
            },
            Ok(_) => Self::Other,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::Missing,
            Err(_) => Self::Other,
        }
    }
}

/// The files a command names, as they are before it runs.
pub struct Snapshot(Vec<(PathBuf, Option<String>)>);

impl Snapshot {
    /// What is below one of `except` is left out.
    pub fn take(command: &str, cwd: &Path, except: &[PathBuf]) -> Self {
        let mut total = 0;
        let mut files = Vec::new();
        for path in paths(command, cwd) {
            if total > MAX_TOTAL || except.iter().any(|dir| path.starts_with(dir)) {
                continue;
            }
            match File::read(&path) {
                File::Text(text) => {
                    total += text.len();
                    files.push((path, Some(text)));
                }
                File::Missing => files.push((path, None)),
                File::Other => {}
            }
        }
        Self(files)
    }

    pub fn changes(&self) -> Vec<Change> {
        let mut seen = HashSet::new();
        let mut changes = Vec::new();
        for (path, before) in &self.0 {
            let after = match File::read(path) {
                File::Text(text) => Some(text),
                File::Missing => None,
                File::Other => continue,
            };
            let real = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            if after != *before && seen.insert(real) {
                changes.push(Change { path: path.clone(), before: before.clone(), after });
            }
        }
        // Moving or copying a file changes nothing in it.
        let moved = |c: &Change| match (&c.before, &c.after) {
            (None, after) => self.0.iter().any(|(_, text)| text == after),
            (before, None) => changes.iter().any(|other| other.after == *before),
            _ => false,
        };
        let keep: Vec<bool> = changes.iter().map(|c| !moved(c)).collect();
        changes.into_iter().zip(keep).filter_map(|(change, keep)| keep.then_some(change)).collect()
    }
}

/// Everything in a command that could be a path, seen from each folder it changes to.
fn paths(command: &str, cwd: &Path) -> Vec<PathBuf> {
    const QUOTES: [char; 3] = ['"', '\'', '`'];
    const ENDS: [char; 10] = ['(', ')', '<', '>', '|', '&', ';', '=', ',', '\\'];
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let from = |dir: &Path, word: &str| match word.strip_prefix("~/").or(word.strip_prefix("$HOME/")) {
        Some(rest) => home.join(rest),
        None => dir.join(word),
    };
    let words: Vec<&str> = command
        .split(|c: char| c.is_whitespace() || QUOTES.contains(&c) || ENDS.contains(&c))
        .filter(|w| !w.is_empty())
        .collect();
    let mut folders = vec![cwd.to_path_buf()];
    for pair in words.windows(2).filter(|pair| pair[0] == "cd") {
        let folder = from(folders.last().unwrap_or(&folders[0]), pair[1]);
        if folder.is_dir() && !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    // In quotes a path can have spaces in it.
    let spaced = command.split(QUOTES).filter(|s| s.contains(' ') && !s.contains('\n') && s.len() < 200);
    let likely = |w: &&str| {
        !w.starts_with('-') && !w.trim_start_matches("$HOME").contains(['$', '*', '?']) && w.len() < 1000 && *w != "/"
    };
    let mut seen = HashSet::new();
    words
        .iter()
        .map(|w| w.trim_end_matches(':'))
        .chain(spaced)
        .filter(likely)
        .flat_map(|word| folders.iter().map(move |dir| from(dir, word)))
        .filter(|path| seen.insert(path.clone()))
        .take(MAX_PATHS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(name: &str, command: &str) -> Vec<(String, Option<String>, Option<String>)> {
        let dir = std::env::temp_dir().join(format!("emptiness-changes-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src/state")).unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(dir.join("my notes.md"), "one\n").unwrap();
        let before = Snapshot::take(command, &dir, &[dir.join("src/state")]);
        assert!(std::process::Command::new("bash").args(["-c", command]).current_dir(&dir).status().unwrap().success());
        let name = |c: &Change| c.path.file_name().unwrap().to_str().unwrap().to_string();
        before.changes().iter().map(|c| (name(c), c.before.clone(), c.after.clone())).collect()
    }

    fn text(s: &str) -> Option<String> {
        Some(s.into())
    }

    #[test]
    fn files_that_a_command_writes_are_found_in_its_text() {
        let main = || text("fn main() {}\n");
        assert_eq!(
            run("new", "cat > a.txt <<'EOF'\nsrc/main.rs\nEOF"),
            [("a.txt".into(), None, text("src/main.rs\n"))]
        );
        assert_eq!(
            run("python", "cd src && python3 -c \"p='main.rs'; s=open(p).read(); open(p,'w').write(s.upper())\""),
            [("main.rs".into(), main(), text("FN MAIN() {}\n"))]
        );
        assert_eq!(
            run("spaces", "echo two >> 'my notes.md'"),
            [("my notes.md".into(), text("one\n"), text("one\ntwo\n"))]
        );
        assert_eq!(run("gone", "rm src/main.rs"), [("main.rs".into(), main(), None)]);
    }

    #[test]
    fn nothing_is_said_about_files_that_stay_the_same() {
        for (name, command) in [
            ("read", "cat src/main.rs; ls -la ."),
            ("moved", "mv src/main.rs src/lib.rs"),
            ("copied", "cp src/main.rs src/lib.rs"),
            ("state", "echo x > src/state/notes"),
            ("binary", "printf 'a\\0b' > data"),
        ] {
            assert_eq!(run(name, command), [], "{command}");
        }
    }
}
