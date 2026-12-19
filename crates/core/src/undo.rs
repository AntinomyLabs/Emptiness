//! Takes back what a turn did to the files of a project.
//!
//! Before a command runs, the files it can be expected to change are put into a git repository of this program's own,
//! and once more when the turn is over. The project's own repository has no part in it. The files are those of the
//! whole project; in a folder full of projects, those of the ones the commands of the turn name.
//!
//! What git would ignore is left out, and so are very large files. A file that someone changed after the turn is never
//! written over.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::changes::paths;
use crate::journal::Record;
use crate::sandbox::{projects, real, too_wide};

const MAX_FILES: usize = 20_000;
const MAX_FILE: u64 = 5 << 20;
const MAX_TOTAL: u64 = 300 << 20;
/// How long listing the files of a folder may take.
const PATIENCE: Duration = Duration::from_secs(3);
/// What others made and nobody wants back, where no `.gitignore` says so.
const IGNORED: &str = "node_modules/\ntarget/\n.venv/\nvenv/\n__pycache__/\n.DS_Store\n";
/// Every file is kept byte for byte, whatever the project's attributes say.
const ATTRIBUTES: &str = "* -text -filter -ident -working-tree-encoding\n";

/// The files around one turn.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    /// Trees in the repository.
    before: String,
    after: String,
    /// When it began, in seconds since 1970.
    since: u64,
    /// What the person had said.
    pub message: String,
}

impl Turn {
    pub fn began(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.since)
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Restored {
    pub files: Vec<PathBuf>,
    /// Those that are not as the turn left them, so that they stay as they are.
    pub kept: Vec<PathBuf>,
}

#[derive(Default)]
pub struct Undo {
    /// The program.
    pub git: PathBuf,
    store: PathBuf,
    /// What this session knows of the files.
    index: PathBuf,
    cwd: PathBuf,
    /// Of this turn: where it began, the paths whose files are known, those below them that were there and are not
    /// kept, and the tree the known ones make.
    since: u64,
    covered: Vec<PathBuf>,
    left_out: HashSet<PathBuf>,
    before: Option<String>,
    /// Why the changes of this turn are not known.
    failed: Option<String>,
    /// Why some files cannot be taken back.
    pub gap: Option<String>,
}

impl Undo {
    pub fn new(home: &Path, trace: &Path, cwd: &Path) -> Self {
        let (store, index) = (home.join("files.git"), trace.join("files.index"));
        Self { git: "git".into(), store, index, cwd: real(cwd), ..Self::default() }
    }

    /// Forgets the turn before.
    pub fn begin(&mut self) {
        self.since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        self.covered.clear();
        self.left_out.clear();
        (self.before, self.failed) = (None, None);
    }

    /// Keeps the files a command may change, as they are now.
    pub fn cover(&mut self, command: &str) {
        if too_wide(&self.cwd) {
            self.gap = Some("This folder is too large to keep track of its files.".into());
        } else if let Err(e) = self.try_cover(command) {
            self.fail(&e);
        }
    }

    fn fail(&mut self, why: &io::Error) {
        let why = format!("The files could not be kept: {why}");
        (self.gap, self.failed) = (Some(why.clone()), Some(why));
    }

    fn try_cover(&mut self, command: &str) -> io::Result<()> {
        self.prepare()?;
        let known = |covered: &[PathBuf], path: &Path| covered.iter().any(|c| path.starts_with(c));
        let mut files = Vec::new();
        let mut new = Vec::new();
        for (folder, named) in self.reach(command) {
            if known(&self.covered, &folder) || known(&new, &folder) {
                continue;
            }
            match self.files_below(&folder).and_then(|found| Ok((self.ignored_in(&found.folders)?, found))) {
                Ok((ignored, found)) => {
                    files.extend(found.files);
                    self.left_out.extend(ignored);
                    new.push(folder);
                }
                Err(_) => {
                    self.gap = Some(format!("{} is too large to keep track of.", self.cwd.join(&folder).display()));
                    // At least the files the command names.
                    let named: Vec<PathBuf> = named.into_iter().filter(|f| !self.cwd.join(f).is_dir()).collect();
                    files.extend(named.iter().cloned());
                    new.extend(named);
                }
            }
        }
        if !new.is_empty() {
            let left_out = self.update(&new, files)?;
            self.left_out.extend(left_out);
            self.before = Some(self.tree(&self.index)?);
            self.covered.extend(new);
        }
        Ok(())
    }

    /// The trees before and after the turn, if it changed something, or why that is not known.
    pub fn finish(&mut self) -> Option<Record> {
        if let Some(why) = self.failed.take() {
            return Some(Record::Unkept { why });
        }
        let before = self.before.take()?;
        let after = (|| {
            let covered = self.covered.clone();
            let mut files = Vec::new();
            for path in &covered {
                files.extend(self.files_below(path)?.files);
            }
            // What was there and is not known would look new, and be deleted when the turn is taken back.
            files.retain(|f| !f.ancestors().any(|above| self.left_out.contains(above)));
            self.update(&covered, files)?;
            self.tree(&self.index)
        })();
        match after {
            Ok(after) if after != before => Some(Record::Changed { before, after, since: self.since }),
            Ok(_) => None,
            Err(e) => {
                self.fail(&e);
                Some(Record::Unkept { why: self.failed.take()? })
            }
        }
    }

    /// What a command can be expected to change, relative to the working directory: folders or files, each with the
    /// paths in it that the command names.
    fn reach(&self, command: &str) -> Vec<(PathBuf, Vec<PathBuf>)> {
        let named = paths(command, &self.cwd).into_iter().filter_map(|p| inside(&self.cwd, &p));
        if self.cwd.join(".git").exists() || projects(&self.cwd).is_empty() {
            return vec![(PathBuf::new(), named.collect())];
        }
        let mut reach: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
        for path in named {
            let Some(first) = path.components().next().map(|c| PathBuf::from(c.as_os_str())) else { continue };
            match reach.iter_mut().find(|(folder, _)| *folder == first) {
                Some((_, named)) => named.push(path),
                None => reach.push((first, vec![path])),
            }
        }
        reach
    }

    /// The files at a path, without those git would ignore.
    fn files_below(&self, path: &Path) -> io::Result<Found> {
        if !fs::symlink_metadata(self.cwd.join(path)).is_ok_and(|m| m.is_dir()) {
            return Ok(Found { files: vec![path.to_path_buf()], folders: Vec::new() });
        }
        let (mut found, mut open) = (Found::default(), vec![path.to_path_buf()]);
        while let Some(folder) = open.pop() {
            for path in self.list(&folder, &[])? {
                // A repository in here is named, not listed.
                if path.as_os_str().as_bytes().ends_with(b"/") { open.push(path) } else { found.files.push(path) }
            }
            if found.files.len() > MAX_FILES {
                return Err(io::Error::other("too many files"));
            }
            found.folders.push(folder);
        }
        Ok(found)
    }

    /// What git ignores in these folders. One that is ignored as a whole stands for everything in it.
    fn ignored_in(&self, folders: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
        let lists = folders.iter().map(|folder| self.list(folder, &["--ignored", "--directory"]));
        Ok(lists.collect::<io::Result<Vec<_>>>()?.concat())
    }

    /// What git finds in a folder, by the rules of the repository it is in.
    fn list(&self, folder: &Path, how: &[&str]) -> io::Result<Vec<PathBuf>> {
        let place = self.cwd.join(folder);
        let git = |top: &Path| {
            let mut git = self.git(&place, &self.store.join("none"));
            git.env("GIT_WORK_TREE", top);
            git
        };
        let ignored = |top: &&Path| git(top).args(["check-ignore", "-q", "."]).status().is_ok_and(|s| s.success());
        // In a folder that is ignored itself, its own rules are all there is to go by.
        let top = place.ancestors().find(|d| d.join(".git").exists()).filter(|top| *top == place || !ignored(top));
        let mut list = git(top.unwrap_or(&place));
        let names = in_time(list.args(["ls-files", "-z", "--others", "--exclude-standard"]).args(how))?;
        Ok(lines(&names).map(|name| folder.join(name)).collect())
    }

    /// Brings what is known of `covered` up to date. `files` are the ones that are there now. Returns those that are
    /// too large, or cannot be read.
    fn update(&self, covered: &[PathBuf], files: Vec<PathBuf>) -> io::Result<Vec<PathBuf>> {
        let listed = output(self.git(&self.cwd, &self.index).args(["ls-files", "-z", "--cached"]), b"")?;
        let known: HashSet<&Path> =
            lines(&listed).map(Path::new).filter(|p| covered.iter().any(|c| p.starts_with(c))).collect();
        let (mut total, mut left_out) = (0, Vec::new());
        let mut paths: Vec<&Path> = known.iter().copied().collect();
        for file in files.iter().filter(|f| !known.contains(f.as_path())) {
            let path = self.cwd.join(file);
            let Ok(m) = fs::symlink_metadata(&path) else { continue };
            // One that could not be read would stop all the others.
            if m.is_symlink() || m.is_file() && m.len() <= MAX_FILE && fs::File::open(&path).is_ok() {
                total += m.len();
                paths.push(file);
            } else {
                left_out.push(file.clone());
            }
        }
        if total > MAX_TOTAL {
            return Err(io::Error::other("the files are too large"));
        }
        self.stage(&self.index, &paths)?;
        Ok(left_out)
    }

    /// Puts the files at `paths` into the index, and takes out those that are gone.
    fn stage(&self, index: &Path, paths: &[&Path]) -> io::Result<()> {
        let update = |how: &[&str], paths: &[&Path]| {
            if paths.is_empty() {
                return Ok(());
            }
            let mut git = self.git(&self.cwd, index);
            output(git.arg("update-index").args(how).args(["-z", "--stdin"]), &joined(paths)).map(drop)
        };
        // Where a link took the place of a folder, the files behind it are others.
        let mut links = HashMap::new();
        let respelled = self.respelled(paths);
        let (gone, here): (Vec<&Path>, Vec<&Path>) =
            paths.iter().partition(|p| respelled.contains(*p) || self.behind_link(p, &mut links));
        update(&["--force-remove"], &gone)?;
        update(&["--add", "--remove", "--replace"], &here)
    }

    /// Paths that are there only because the disk does not tell `A` from `a`: the file has got another name.
    fn respelled<'a>(&self, paths: &[&'a Path]) -> HashSet<&'a Path> {
        let mut alike: HashMap<String, Vec<&Path>> = HashMap::new();
        for path in paths {
            alike.entry(lowercase(path)).or_default().push(path);
        }
        let mut names: HashMap<PathBuf, HashSet<OsString>> = HashMap::new();
        let mut spelled_so = |path: &Path| {
            path.ancestors().filter_map(|p| Some((p.parent()?, p.file_name()?))).all(|(folder, name)| {
                let read = || fs::read_dir(self.cwd.join(folder)).into_iter().flatten().flatten();
                names.entry(folder.into()).or_insert_with(|| read().map(|e| e.file_name()).collect()).contains(name)
            })
        };
        let several = alike.into_values().filter(|paths| paths.len() > 1).flatten();
        several.filter(|path| !spelled_so(path)).collect()
    }

    /// Gives the folders above a file the names they have in its path, where the disk has them in another case.
    fn respell_folders(&self, path: &Path) -> io::Result<()> {
        let mut above = self.cwd.clone();
        for name in path.parent().into_iter().flatten() {
            let wanted = above.join(name);
            let names: Vec<OsString> =
                fs::read_dir(&above).into_iter().flatten().flatten().map(|e| e.file_name()).collect();
            let alike = names.iter().find(|n| lowercase(Path::new(n)) == lowercase(Path::new(name)));
            if let Some(now) = alike.filter(|_| wanted.exists() && !names.iter().any(|n| n == name)) {
                fs::rename(above.join(now), &wanted)?;
            }
            above = wanted;
        }
        Ok(())
    }

    fn behind_link<'a>(&self, path: &'a Path, links: &mut HashMap<&'a Path, bool>) -> bool {
        let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) else { return false };
        if let Some(known) = links.get(folder) {
            return *known;
        }
        let behind = self.behind_link(folder, links) || self.cwd.join(folder).is_symlink();
        links.insert(folder, behind);
        behind
    }

    fn tree(&self, index: &Path) -> io::Result<String> {
        let name = output(self.git(&self.cwd, index).arg("write-tree"), b"")?;
        Ok(String::from_utf8_lossy(&name).trim().to_string())
    }

    /// Makes the files as they were before a turn, or, with `again`, as they were after it.
    pub fn restore(&self, turn: &Turn, again: bool) -> io::Result<Restored> {
        let (from, to) = if again { (&turn.before, &turn.after) } else { (&turn.after, &turn.before) };
        let index = self.index.with_extension("now");
        let git = |args: &[&str]| output(self.git(&self.cwd, &index).args(args), b"");
        let changes = differences(&git(&["diff-tree", "-r", "-z", "--no-renames", from, to])?);

        // How the files are now, as far as the turn touched them.
        git(&["read-tree", from])?;
        self.stage(&index, &changes.iter().map(|c| c.path.as_path()).collect::<Vec<_>>())?;
        let now = self.tree(&index)?;
        let moved = |tree: &str| -> io::Result<HashSet<PathBuf>> {
            Ok(differences(&git(&["diff-tree", "-r", "-z", "--no-renames", tree, &now])?)
                .into_iter()
                .map(|c| c.path)
                .collect())
        };
        let (changed_since, not_there_yet) = (moved(from)?, moved(to)?);

        // A disk that does not tell `A` from `a` has one file under both names.
        let mut spellings: HashMap<String, Vec<&Path>> = HashMap::new();
        for change in &changes {
            spellings.entry(lowercase(&change.path)).or_default().push(&change.path);
        }
        let other_name = |path: &Path| spellings[&lowercase(path)].iter().copied().find(|other| *other != path);

        let blobs: HashSet<&str> = changes.iter().filter_map(|c| c.to.as_deref()).collect();
        let mut restored = Restored::default();
        let mut write = Vec::new();
        for change in changes.iter().filter(|c| not_there_yet.contains(&c.path)) {
            let path = self.cwd.join(&change.path);
            let other = other_name(&change.path).filter(|other| same_file(&path, &self.cwd.join(other)));
            // It is written under one of its names, unless the person changed it under the other.
            if other.is_some_and(|other| match change.to {
                Some(_) => changed_since.contains(other),
                None => !changed_since.contains(&change.path),
            }) {
                continue;
            }
            let safe = match &change.to {
                _ if changed_since.contains(&change.path) => false,
                Some(_) => true,
                // A file that git ignored before the turn looks like a new one. Only what is really new goes.
                None => {
                    again
                        || made_since(&path, turn.began())
                        || change.from.as_deref().is_some_and(|b| blobs.contains(b))
                }
            };
            if !safe {
                restored.kept.push(change.path.clone());
                continue;
            }
            if change.to.is_some() {
                write.push(change.path.as_path());
            } else {
                fs::remove_file(&path)?;
                let folders = path.ancestors().skip(1).take_while(|d| *d != self.cwd && made_since(d, turn.began()));
                let _ = folders.map(fs::remove_dir).take_while(Result::is_ok).count();
            }
            restored.files.push(change.path.clone());
        }
        write.iter().filter(|path| other_name(path).is_some()).try_for_each(|path| self.respell_folders(path))?;
        // Git knows of no rights but that to run a file.
        let rights: Vec<_> = write.iter().map(|p| fs::metadata(self.cwd.join(p)).map(|m| m.permissions())).collect();
        git(&["read-tree", to])?;
        output(self.git(&self.cwd, &index).args(["checkout-index", "-f", "-z", "--stdin"]), &joined(&write))?;
        for (path, rights) in write.iter().zip(rights) {
            let path = self.cwd.join(path);
            if let (Ok(rights), false) = (rights, path.is_symlink()) {
                fs::set_permissions(path, rights)?;
            }
        }
        let _ = fs::remove_file(index);
        Ok(restored)
    }

    fn prepare(&self) -> io::Result<()> {
        if self.store.join("info/attributes").exists() {
            return Ok(());
        }
        let store = self.store.to_string_lossy();
        output(
            Command::new(&self.git).args(["init", "-q", "--bare", "--template=", &store]).stdout(Stdio::null()),
            b"",
        )?;
        fs::create_dir_all(self.store.join("info"))?;
        fs::write(self.store.join("info/exclude"), IGNORED)?;
        fs::write(self.store.join("info/attributes"), ATTRIBUTES)
    }

    /// Git for the files below `folder`. Neither the person's settings nor those of a repository in there count: they
    /// could start programs, outside the sandbox.
    fn git(&self, folder: &Path, index: &Path) -> Command {
        let mut git = Command::new(&self.git);
        for (name, _) in std::env::vars_os().filter(|(name, _)| name.as_bytes().starts_with(b"GIT_")) {
            git.env_remove(name);
        }
        git.env("GIT_DIR", &self.store).env("GIT_WORK_TREE", folder).env("GIT_INDEX_FILE", index);
        git.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").current_dir(folder);
        git
    }
}

/// The turns that can be taken back and those that can be brought again, the next one last.
pub fn turns(records: &[Record]) -> (Vec<Turn>, Vec<Turn>) {
    let (mut done, mut undone, mut message) = (Vec::new(), Vec::new(), "");
    for record in records {
        match record {
            Record::Message { text } => message = text,
            Record::Changed { before, after, since } => {
                let (before, after, message) = (before.clone(), after.clone(), message.to_string());
                done.push(Turn { before, after, since: *since, message });
                undone.clear();
            }
            // Taking back an earlier one would leave this one's changes in between.
            Record::Unkept { .. } => (done, undone) = (Vec::new(), Vec::new()),
            Record::Undone { .. } => undone.extend(done.pop()),
            Record::Redone { .. } => done.extend(undone.pop()),
            _ => {}
        }
    }
    (done, undone)
}

#[derive(Default)]
struct Found {
    files: Vec<PathBuf>,
    /// The folder that was looked through, and the repositories in it.
    folders: Vec<PathBuf>,
}

struct Difference {
    path: PathBuf,
    /// The content before and after; `None` where there was no file.
    from: Option<String>,
    to: Option<String>,
}

/// Reads `:100644 100644 1234… 5678… M`, then the path, each ending with a zero.
fn differences(raw: &[u8]) -> Vec<Difference> {
    let fields: Vec<&OsStr> = lines(raw).collect();
    let read = |[about, path]: &[&OsStr; 2]| {
        let about = about.to_string_lossy();
        let mut blobs = about.split(' ').skip(2).map(|b| Some(b.to_string()).filter(|b| b.bytes().any(|c| c != b'0')));
        Difference { path: path.into(), from: blobs.next().flatten(), to: blobs.next().flatten() }
    };
    fields.as_chunks().0.iter().map(read).collect()
}

fn same_file(a: &Path, b: &Path) -> bool {
    let file = |path| fs::symlink_metadata(path).map(|m| (m.dev(), m.ino())).ok();
    file(a).is_some() && file(a) == file(b)
}

fn lowercase(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn lines(raw: &[u8]) -> impl Iterator<Item = &OsStr> {
    raw.split(|b| *b == 0).filter(|l| !l.is_empty()).map(OsStr::from_bytes)
}

fn joined(paths: &[&Path]) -> Vec<u8> {
    paths.iter().flat_map(|p| [p.as_os_str().as_bytes(), b"\0"].concat()).collect()
}

/// `path` as seen from `folder`, if it is in there.
fn inside(folder: &Path, path: &Path) -> Option<PathBuf> {
    let inner: PathBuf = path.strip_prefix(folder).ok()?.components().filter(|c| *c != Component::CurDir).collect();
    (!inner.components().any(|c| c == Component::ParentDir)).then_some(inner)
}

/// Whether the file is new since then. One that cannot tell its age is not: it would be deleted.
fn made_since(path: &Path, since: SystemTime) -> bool {
    made(path).is_some_and(|t| t >= since)
}

#[cfg(not(target_os = "linux"))]
fn made(path: &Path) -> Option<SystemTime> {
    fs::symlink_metadata(path).and_then(|m| m.created()).ok()
}

/// The standard library does not know this in a program that is linked statically.
#[cfg(target_os = "linux")]
fn made(path: &Path) -> Option<SystemTime> {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: all zeros is a valid `statx`, and both pointers are good for the length of the call.
    let (done, stat) = unsafe {
        let mut stat: libc::statx = std::mem::zeroed();
        let flags = libc::AT_SYMLINK_NOFOLLOW;
        (libc::statx(libc::AT_FDCWD, path.as_ptr(), flags, libc::STATX_BTIME, &mut stat), stat)
    };
    let known = done == 0 && stat.stx_mask & libc::STATX_BTIME != 0;
    known.then(|| UNIX_EPOCH + Duration::new(stat.stx_btime.tv_sec.max(0) as u64, stat.stx_btime.tv_nsec))
}

fn output(command: &mut Command, input: &[u8]) -> io::Result<Vec<u8>> {
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut stdin = child.stdin.take().expect("it was asked for");
    let out = std::thread::scope(|s| {
        // Its answer is read while it is written to: either could fill up.
        s.spawn(move || stdin.write_all(input));
        child.wait_with_output()
    })?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    Err(io::Error::other(String::from_utf8_lossy(&out.stderr).trim().to_string()))
}

/// What a command prints, unless that takes too long.
fn in_time(command: &mut Command) -> io::Result<Vec<u8>> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut stdout = child.stdout.take().expect("it was asked for");
    let (to, read) = channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        to.send(stdout.read_to_end(&mut text).map(|_| text))
    });
    let text = read.recv_timeout(PATIENCE);
    if text.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    match text {
        Ok(text) if status.success() => text,
        Ok(_) => Err(io::Error::other("git could not list the files")),
        Err(_) => Err(io::Error::other("listing the files takes too long")),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    struct Place {
        undo: Undo,
        cwd: PathBuf,
    }

    impl Place {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("emptiness-undo-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let cwd = dir.join("work");
            fs::create_dir_all(dir.join("trace")).unwrap();
            fs::create_dir_all(&cwd).unwrap();
            Self { undo: Undo::new(&dir, &dir.join("trace"), &cwd), cwd: real(&cwd) }
        }
        fn write(&self, path: &str, text: &str) {
            let path = self.cwd.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        fn read(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.cwd.join(path)).ok()
        }
        fn turn(&mut self, commands: &[&str]) -> Option<Turn> {
            self.undo.begin();
            for command in commands {
                self.undo.cover(command);
                let status = Command::new("bash").args(["-c", command]).current_dir(&self.cwd).status().unwrap();
                assert!(status.success(), "{command}");
            }
            let record = self.undo.finish()?;
            turns(&[Record::Message { text: "do it".into() }, record]).0.pop()
        }
        fn names(files: &[PathBuf]) -> Vec<&str> {
            files.iter().map(|f| f.to_str().unwrap()).collect()
        }
        /// What is in a folder, as the disk spells it.
        fn list(&self, folder: &str) -> Vec<String> {
            let entries = fs::read_dir(self.cwd.join(folder)).unwrap().flatten();
            entries.map(|e| e.file_name().into_string().unwrap()).collect()
        }
    }

    #[test]
    fn a_turn_is_taken_back_and_brought_again() {
        let mut p = Place::new("turn");
        p.write("a.txt", "one\r\n");
        p.write("gone/b.txt", "two");
        p.write("old name.txt", "three");
        p.write("run.sh", "echo");
        fs::set_permissions(p.cwd.join("run.sh"), fs::Permissions::from_mode(0o700)).unwrap();
        p.write(".gitattributes", "* text=auto\n");
        symlink("a.txt", p.cwd.join("link")).unwrap();
        // None of these files is named: this is what a formatter or a script does.
        let all = "for f in *.txt; do echo more >> \"$f\"; done; echo exit >> run.sh; rm -r gone link; \
                   mkdir -p new/deep; echo x > new/deep/c; mv 'old name.txt' 'new name.txt'";
        let turn = p.turn(&["true", all]).unwrap();
        assert_eq!(turn.message, "do it");

        let back = p.undo.restore(&turn, false).unwrap();
        assert_eq!(back.kept, Vec::<PathBuf>::new());
        assert_eq!((p.read("a.txt").as_deref(), p.read("gone/b.txt").as_deref()), (Some("one\r\n"), Some("two")));
        assert_eq!((p.read("old name.txt").as_deref(), p.read("new name.txt")), (Some("three"), None));
        assert_eq!(fs::read_link(p.cwd.join("link")).unwrap(), Path::new("a.txt"));
        assert!(!p.cwd.join("new").exists(), "folders the turn made go too");
        assert_eq!(fs::metadata(p.cwd.join("run.sh")).unwrap().permissions().mode() & 0o777, 0o700);

        p.undo.restore(&turn, true).unwrap();
        assert_eq!(p.read("a.txt").as_deref(), Some("one\r\nmore\n"));
        assert!(p.read("new/deep/c").is_some() && p.read("gone/b.txt").is_none() && p.read("old name.txt").is_none());
    }

    #[test]
    fn what_changed_after_the_turn_stays() {
        let mut p = Place::new("since");
        p.write("a", "1");
        p.write("b", "1");
        let turn = p.turn(&["echo 2 > a; echo 2 > b; echo 2 > c; echo 2 > d"]).unwrap();
        p.write("a", "mine");
        p.write("c", "mine");
        fs::remove_file(p.cwd.join("d")).unwrap();
        let back = p.undo.restore(&turn, false).unwrap();
        assert_eq!((Place::names(&back.files), Place::names(&back.kept)), (vec!["b"], vec!["a", "c"]));
        assert_eq!((p.read("a").as_deref(), p.read("b").as_deref()), (Some("mine"), Some("1")));
        assert_eq!(p.read("c").as_deref(), Some("mine"));
    }

    #[test]
    fn a_file_that_was_ignored_is_not_taken_for_a_new_one() {
        let mut p = Place::new("ignored");
        p.write(".gitignore", ".env\n");
        p.write(".env", "SECRET");
        fs::File::create(p.cwd.join("video")).unwrap().set_len(MAX_FILE + 1).unwrap();
        fs::File::create(p.cwd.join("data")).unwrap().set_len(MAX_FILE + 1).unwrap();
        // Two of them get a new file in the place of the old one, as `sed -i` does it.
        let commands = ["echo > .gitignore; echo small > video", "echo NEW > t; mv t .env; echo small > t; mv t data"];
        let turn = p.turn(&commands).unwrap();
        let back = p.undo.restore(&turn, false).unwrap();
        assert_eq!((Place::names(&back.files), back.kept.len()), (vec![".gitignore"], 0));
        assert_eq!((p.read(".env").as_deref(), p.read("data").as_deref()), (Some("NEW\n"), Some("small\n")));
        assert!(p.turn(&["echo KEY=2 > .env; echo 2 > video"]).is_some(), "they are known from now on");
    }

    #[test]
    fn the_rules_of_the_repository_hold_in_a_folder_of_it() {
        let mut p = Place::new("above");
        p.write(".gitignore", ".env\nout/\n");
        p.write("app/.env", "SECRET");
        p.write("app/a", "1");
        p.write("out/app/a", "1");
        assert!(Command::new("git").args(["init", "-q"]).arg(&p.cwd).status().unwrap().success());
        let top = p.cwd.clone();
        // In a folder that is ignored as a whole they would leave nothing to keep.
        for (folder, files) in [("app", vec!["a"]), ("out/app", vec![".env", "a"])] {
            p.cwd = top.join(folder);
            p.undo = Undo::new(top.parent().unwrap(), &top.with_file_name("trace"), &p.cwd);
            let turn = p.turn(&["echo 2 | tee a .env > /dev/null"]).unwrap();
            assert_eq!(Place::names(&p.undo.restore(&turn, false).unwrap().files), files, "{folder}");
            fs::remove_file(top.with_file_name("trace").join("files.index")).unwrap();
        }
    }

    #[test]
    fn a_file_can_get_the_same_name_in_another_case() {
        let mut p = Place::new("case");
        p.write("Src/Button.tsx", "one");
        let commands = ["mv Src/Button.tsx Src/button.tsx; cp Src/button.tsx t; mv t Src/button.tsx", "mv Src src"];
        let turn = p.turn(&commands).unwrap();
        p.undo.restore(&turn, false).unwrap();
        assert_eq!((p.list("Src"), p.read("Src/Button.tsx").as_deref()), (vec!["Button.tsx".into()], Some("one")));
        p.undo.restore(&turn, true).unwrap();
        assert_eq!((p.list("src"), p.read("src/button.tsx").as_deref()), (vec!["button.tsx".into()], Some("one")));
    }

    /// Where the disk takes `A` and `a` for the same, one file has both names.
    #[test]
    #[cfg(target_os = "macos")]
    fn a_folder_with_changes_can_get_the_same_name_in_another_case() {
        let mut p = Place::new("case-folder");
        p.write("src/button.tsx", "one");
        let turn = p.turn(&["mv src Src; echo two > Src/button.tsx; echo > Src/new"]).unwrap();
        let back = p.undo.restore(&turn, false).unwrap();
        assert_eq!((Place::names(&back.files), back.kept.len()), (vec!["Src/new", "src/button.tsx"], 0));
        assert_eq!((p.list(""), p.read("src/button.tsx").as_deref()), (vec!["src".into()], Some("one")));
        p.undo.restore(&turn, true).unwrap();
        assert_eq!((p.list(""), p.read("Src/button.tsx").as_deref()), (vec!["Src".into()], Some("two\n")));

        // What the person wrote since is in the file with either name.
        let turn = p.turn(&["mv Src/button.tsx Src/Button.tsx"]).unwrap();
        p.write("Src/Button.tsx", "mine");
        let back = p.undo.restore(&turn, false).unwrap();
        assert_eq!((p.read("Src/Button.tsx").as_deref(), back.files.len()), (Some("mine"), 0));
        assert_eq!(Place::names(&back.kept), ["Src/Button.tsx"]);
    }

    #[test]
    fn a_turn_whose_files_are_not_known_is_not_passed_over() {
        let mut p = Place::new("unkept");
        p.write("a", "1");
        p.undo.begin();
        p.undo.cover("make");
        fs::write(p.undo.index.with_extension("index.lock"), "").unwrap();
        p.write("a", "2");
        let record = p.undo.finish().unwrap();
        assert!(matches!(record, Record::Unkept { .. }), "{record:?}");
        let before = Record::Changed { before: "a".into(), after: "b".into(), since: 0 };
        assert!(turns(&[before, record]).0.is_empty(), "an earlier turn is not taken back in its place");
    }

    #[test]
    fn a_link_that_took_the_place_of_a_folder_leads_nowhere() {
        let mut p = Place::new("link");
        p.write("dir/file", "inside");
        let outside = p.cwd.with_file_name("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("file"), "outside").unwrap();
        let turn = p.turn(&["rm -r dir && ln -s ../outside dir"]).unwrap();
        p.undo.restore(&turn, false).unwrap();
        assert_eq!(p.read("dir/file").as_deref(), Some("inside"));
        assert_eq!(fs::read_to_string(outside.join("file")).unwrap(), "outside");
        assert!(!p.cwd.join("dir").is_symlink());
    }

    #[test]
    fn in_a_folder_of_projects_only_those_that_are_named_count() {
        let mut p = Place::new("projects");
        for project in ["one", "two"] {
            p.write(&format!("{project}/src/a"), "1");
            p.write(&format!("{project}/.gitignore"), "out/\n");
            p.write(&format!("{project}/out/b"), "1");
            assert!(Command::new("git").args(["init", "-q"]).arg(p.cwd.join(project)).status().unwrap().success());
        }
        // Settings of a repository in there start nothing.
        let hook = format!("[core]\nfsmonitor = \"touch {}; false\"\n", p.cwd.join("ran").display());
        fs::write(p.cwd.join("one/.git/config"), hook).unwrap();
        let commands = ["cd one && echo 2 | tee src/a out/b >/dev/null", "echo 2 > notes.md", "echo 2 | tee */src/a"];
        let turn = p.turn(&commands).unwrap();
        let back = p.undo.restore(&turn, false).unwrap();
        assert_eq!(Place::names(&back.files), ["notes.md", "one/src/a"]);
        assert_eq!((p.read("one/out/b").as_deref(), p.read("two/src/a").as_deref()), (Some("2\n"), Some("2\n")));
        assert!(!p.cwd.join("ran").exists());
    }

    #[test]
    fn turns_are_taken_back_one_after_the_other() {
        let changed = |n: &str| Record::Changed { before: n.into(), after: n.into(), since: 0 };
        let (undone, redone) = (Record::Undone { files: Vec::new() }, Record::Redone { files: Vec::new() });
        let names = |records: &[Record]| {
            let (done, undone) = turns(records);
            let name = |turns: Vec<Turn>| turns.into_iter().map(|t| t.before).collect::<String>();
            (name(done), name(undone))
        };
        let mut records = vec![changed("a"), changed("b"), undone.clone(), undone];
        assert_eq!(names(&records), ("".into(), "ba".into()));
        records.push(redone);
        assert_eq!(names(&records), ("a".into(), "b".into()));
        records.push(changed("c"));
        assert_eq!(names(&records), ("ac".into(), "".into()));
    }
}
