//! Repositories below the top of a project. Commands may make some and work in them, so the system's sandbox leaves
//! them open. But git takes settings from those too, and programs to run with all the rights of the person: a plain
//! `git status` in the project does so for every repository that its index links to.
//!
//! What commands did to them is looked at afterwards, and what would start a program is taken back.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use super::{Mode, Sandbox, real};
use crate::programs;
use crate::undo::{in_time, output};

/// How deep in a folder repositories are looked for. One that another links to is found anywhere.
const DEPTH: usize = 3;
/// How many are asked for their links at the same time.
const AT_ONCE: usize = 16;
const MAX_FILE: u64 = 16 << 20;

/// Settings that start nothing, by their section and their last word. They are what git, and the tools around it, write
/// by themselves or are told every day. All others are taken for dangerous: git learns new ones.
const HARMLESS: [(&str, &str); 19] = [
    (
        "core",
        "repositoryformatversion filemode bare logallrefupdates ignorecase precomposeunicode symlinks autocrlf eol \
         safecrlf quotepath sparsecheckout sparsecheckoutcone longpaths compression untrackedcache",
    ),
    ("extensions", "objectformat compatobjectformat refstorage worktreeconfig relativeworktrees partialclone"),
    ("index", "sparse version"),
    ("user", "name email signingkey useconfigonly"),
    ("commit", "gpgsign verbose"),
    ("init", "defaultbranch"),
    ("pull", "rebase ff"),
    ("push", "default autosetupremote followtags"),
    ("fetch", "prune prunetags"),
    ("merge", "ff conflictstyle"),
    ("rebase", "autostash autosquash"),
    ("rerere", "enabled"),
    ("branch", "remote merge rebase pushremote description gh-merge-base vscode-merge-base"),
    ("remote", "url pushurl fetch push mirror prune prunetags tagopt promisor partialclonefilter gh-resolved"),
    ("submodule", "url active branch recurse"),
    ("gc", "auto"),
    ("color", "ui"),
    ("advice", "detachedhead addembeddedrepo"),
    ("lfs", "repositoryformatversion"),
];

/// The repositories in the folders that commands may write in, as they are known to be in order.
#[derive(Debug)]
pub struct Nested {
    git: PathBuf,
    folders: Vec<PathBuf>,
    /// By what makes a folder one: `.git` in it, or `HEAD` where it is itself what `.git` would be.
    known: BTreeMap<PathBuf, Repository>,
}

impl Nested {
    /// Takes them as they are now.
    pub fn look(sandbox: &Sandbox) -> Self {
        let mut nested =
            Self { git: sandbox.program("git"), folders: Self::folders(sandbox), known: BTreeMap::default() };
        nested.known = nested.find();
        nested
    }

    fn folders(sandbox: &Sandbox) -> Vec<PathBuf> {
        let open = if sandbox.mode == Mode::Workspace { sandbox.workspace() } else { Vec::new() };
        open.into_iter().map(Path::to_path_buf).collect()
    }

    /// Whether commands may write in the same folders as when these were looked for.
    pub fn is_of(&self, sandbox: &Sandbox) -> bool {
        self.folders == Self::folders(sandbox)
    }

    /// Takes back what commands did since the last look, where git would start a program for it. Says what that was.
    pub fn check(&mut self) -> Vec<String> {
        let (mut said, mut bad) = (Vec::new(), Vec::new());
        let mut now = self.find();
        for entry in now.keys() {
            // Read anew: it may share its settings with one that was put in order just now.
            let repository = Repository::at(entry);
            // The same settings somewhere else are those of a copy, of a linked worktree, or of one that was moved.
            if self.known.values().any(|known| known.settings == repository.settings) {
                continue;
            }
            let why = self.starts(&repository);
            if why.is_empty() {
                continue;
            }
            let done = self.take_back(entry, &repository).or_else(|_| {
                unlock(entry);
                self.take_back(entry, &repository)
            });
            let done = done.unwrap_or_else(|e| format!("this could not be taken back: {e}"));
            said.push(format!("{} has {}; {done}", entry.display(), why.join(", ")));
            bad.push(repository.settings);
        }
        if !said.is_empty() {
            now = self.find();
            now.retain(|_, repository| !bad.contains(&repository.settings)); // or they would be known from now on
        }
        self.known = now;
        said
    }

    /// All there are, and those they link to.
    fn find(&self) -> BTreeMap<PathBuf, Repository> {
        let mut found = BTreeMap::new();
        let mut next: Vec<PathBuf> = self.folders.iter().flat_map(|folder| below(folder)).collect();
        while !next.is_empty() {
            next.retain(|place| {
                let new: Vec<PathBuf> = entries(place).into_iter().filter(|entry| !found.contains_key(entry)).collect();
                let any = !new.is_empty();
                found.extend(new.into_iter().map(|entry| (entry.clone(), Repository::at(&entry))));
                any
            });
            let links = |some: &[PathBuf]| -> Vec<PathBuf> {
                std::thread::scope(|scope| {
                    let asked: Vec<_> = some.iter().map(|place| scope.spawn(|| self.links(place))).collect();
                    asked.into_iter().flat_map(|links| links.join().unwrap_or_default()).collect()
                })
            };
            next = next.chunks(AT_ONCE).flat_map(links).collect();
        }
        found
    }

    /// The folders that the index of a repository says are others. Nothing in its settings that starts a program is used.
    fn links(&self, place: &Path) -> Vec<PathBuf> {
        let mut git = programs::git(&self.git);
        git.env("GIT_NO_LAZY_FETCH", "1").args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null"]);
        let list = in_time(git.args(["ls-files", "-z", "--stage"]).current_dir(place)).unwrap_or_default();
        let links = list.split(|b| *b == 0).filter(|line| line.starts_with(b"160000 "));
        let paths = links.filter_map(|line| line.splitn(2, |b| *b == b'\t').nth(1));
        paths.filter_map(|path| inside(place, Path::new(OsStr::from_bytes(path)))).collect()
    }

    /// What in the settings of a repository would start a program, or could.
    fn starts(&self, repository: &Repository) -> Vec<String> {
        let mut found = Vec::new();
        for (name, file) in &repository.settings {
            let Some(Content { text, .. }) = file else {
                found.push(format!("{} that cannot be read", name.display()));
                continue;
            };
            if name.starts_with("hooks") {
                found.push(name.display().to_string());
                continue;
            }
            let mut git = programs::git(&self.git);
            match output(git.args(["config", "--file", "-", "--list", "--name-only", "-z"]), text) {
                Ok(keys) => {
                    let keys = keys.split(|b| *b == 0).filter(|key| !key.is_empty()).map(String::from_utf8_lossy);
                    found.extend(keys.filter(|key| !is_harmless(key)).map(String::from));
                }
                Err(_) => found.push(format!("{} that git cannot read", name.display())),
            }
        }
        found.sort();
        found.dedup();
        found
    }

    /// Gives a repository the settings back that it had. One that had none it could have back is turned off: nothing in
    /// it is lost.
    fn take_back(&self, entry: &Path, now: &Repository) -> io::Result<String> {
        let whole = |r: &Repository| r.own == entry && r.common == entry && r.settings.values().all(Option::is_some);
        if let Some(before) = self.known.get(entry).filter(|before| whole(before))
            && now.own == entry
            && !entry.is_symlink()
        {
            before.put_back()?;
            return Ok("it has its settings from before again".into());
        }
        // Without its `HEAD` a folder is no repository for git. Where `.git` only leads to one, it goes itself.
        let entry = &if entry.is_dir() && !entry.is_symlink() { entry.join("HEAD") } else { entry.to_path_buf() };
        let name = entry.file_name().unwrap_or_default().to_string_lossy();
        let mut names = (1..).map(|n| if n == 1 { format!("{name}-off") } else { format!("{name}-off-{n}") });
        let free = names.find(|name| entry.with_file_name(name).symlink_metadata().is_err()).unwrap_or_default();
        fs::rename(entry, entry.with_file_name(&free))?;
        Ok(format!("its {name} is {free} now, so that git does not use it"))
    }
}

/// Where a repository takes its settings from, and what they are.
#[derive(Debug)]
struct Repository {
    own: PathBuf,
    /// The one it shares its objects with, when it is a linked worktree.
    common: PathBuf,
    /// By their names in there. `None` for one that cannot be read.
    settings: BTreeMap<PathBuf, Option<Content>>,
}

#[derive(Debug, PartialEq)]
struct Content {
    mode: u32,
    text: Vec<u8>,
}

impl Repository {
    /// Finds its way as git does, to the letter: another way would lead to other settings.
    fn at(entry: &Path) -> Self {
        let place = entry.parent().unwrap_or(entry);
        let line = |file: Content| {
            let end = file.text.iter().rposition(|b| !matches!(b, b'\n' | b'\r')).map_or(0, |last| last + 1);
            PathBuf::from(OsStr::from_bytes(&file.text[..end]))
        };
        let own = if entry.ends_with("HEAD") {
            place.to_path_buf()
        } else if entry.is_dir() {
            entry.to_path_buf()
        } else {
            let leads = read(entry).flatten().and_then(|mut file| {
                file.text = file.text.strip_prefix(b"gitdir: ")?.to_vec();
                Some(place.join(line(file)))
            });
            leads.unwrap_or_else(|| entry.to_path_buf())
        };
        let common = read(&own.join("commondir")).flatten().map_or_else(|| own.clone(), |file| own.join(line(file)));
        let mut settings = BTreeMap::new();
        for (folder, name) in [(&common, "config"), (&own, "config.worktree")] {
            settings.extend(read(&folder.join(name)).map(|file| (name.into(), file)));
        }
        for hook in hooks(&common) {
            let name = Path::new("hooks").join(hook.file_name().unwrap_or_default());
            settings.extend(read(&hook).map(|file| (name, file)));
        }
        Self { own, common, settings }
    }

    /// Makes the settings what they are here. A link that took the place of one is removed, and not followed.
    fn put_back(&self) -> io::Result<()> {
        let folder = self.own.join("hooks");
        let hooks = if folder.is_symlink() { vec![folder] } else { hooks(&self.own) };
        let others = ["config", "config.worktree", "commondir"].map(|name| self.own.join(name));
        for path in hooks.into_iter().chain(others) {
            match path.symlink_metadata() {
                Ok(m) if m.is_dir() => fs::remove_dir_all(path)?,
                Ok(_) => fs::remove_file(path)?,
                Err(_) => {}
            }
        }
        for (name, file) in &self.settings {
            let (path, Some(file)) = (self.own.join(name), file) else { continue };
            fs::create_dir_all(path.parent().unwrap_or(&self.own))?;
            let mut new = File::options().write(true).create_new(true).mode(file.mode).open(path)?;
            new.write_all(&file.text)?;
        }
        Ok(())
    }
}

/// Makes what is taken back open to changes again, where a command has closed it. No link is followed.
fn unlock(entry: &Path) {
    let inside = ["HEAD", "config", "config.worktree", "commondir", "hooks"].map(|name| entry.join(name));
    let mut paths: Vec<&Path> = entry.parent().into_iter().chain([entry]).collect();
    paths.extend(inside.iter().map(PathBuf::as_path));
    paths.retain(|path| path.symlink_metadata().is_ok_and(|m| !m.is_symlink()));
    if cfg!(target_os = "macos") {
        let _ = programs::start("/usr/bin/chflags").args(["-h", "0"]).args(&paths).output();
        let _ = programs::start("/bin/chmod").args(["-h", "-N"]).args(&paths).output();
    }
    for path in paths.into_iter().filter(|path| path.is_dir()) {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
    }
}

/// The hooks that git would run: programs, and not the examples it brings along.
fn hooks(common: &Path) -> Vec<PathBuf> {
    let files = fs::read_dir(common.join("hooks")).into_iter().flatten().flatten().map(|entry| entry.path());
    let runs = |path: &PathBuf| fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    files.filter(|path| path.extension() != Some(OsStr::new("sample")) && runs(path)).collect()
}

/// A file, if there is one: `Some(None)` where it cannot be read, or is something else, which could keep a reader waiting.
fn read(path: &Path) -> Option<Option<Content>> {
    fs::metadata(path).ok()?;
    let read = || {
        let file = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(path).ok()?;
        let about = file.metadata().ok().filter(|m| m.is_file() && m.len() <= MAX_FILE)?;
        let mut text = Vec::new();
        file.take(MAX_FILE).read_to_end(&mut text).ok()?;
        Some(Content { mode: about.permissions().mode() & 0o777, text })
    };
    Some(read())
}

/// What makes a folder a repository for git: `.git`, or that it holds what a `.git` does. Without `HEAD` neither counts.
fn entries(place: &Path) -> Vec<PathBuf> {
    let there = |path: &PathBuf| path.symlink_metadata().is_ok();
    let bare = there(&place.join("HEAD")) && (place.join("objects").is_dir() || there(&place.join("commondir")));
    let whole = |git: &PathBuf| there(git) && (!git.is_dir() || there(&git.join("HEAD")));
    let mut entries: Vec<PathBuf> = Some(place.join(".git")).filter(whole).into_iter().collect();
    entries.extend(bare.then(|| place.join("HEAD")));
    entries
}

/// A folder and those in it, down to [`DEPTH`]. Behind a link there is nothing.
fn below(folder: &Path) -> Vec<PathBuf> {
    let (mut all, mut begin) = (vec![folder.to_path_buf()], 0);
    for _ in 0..DEPTH {
        let end = all.len();
        for at in begin..end {
            let entries = fs::read_dir(&all[at]).into_iter().flatten().flatten();
            let folders = entries.filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && e.file_name() != ".git");
            all.extend(folders.map(|e| e.path()));
        }
        begin = end;
    }
    all
}

/// Where a link of an index leads, if that is a folder in the same place. An index can name any path.
fn inside(place: &Path, path: &Path) -> Option<PathBuf> {
    let plain = path.components().all(|part| matches!(part, Component::Normal(_)));
    let full = place.join(path);
    let elsewhere = || full.ancestors().take_while(|above| *above != place).any(Path::is_symlink);
    (plain && !elsewhere()).then(|| real(&full))
}

fn is_harmless(key: &str) -> bool {
    let Some((section, rest)) = key.split_once('.') else { return false };
    // Between the two there can be a name, such as that of a branch.
    let last = rest.rsplit('.').next().unwrap_or(rest);
    HARMLESS.iter().any(|(name, words)| *name == section && words.split_whitespace().any(|word| word == last))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_settings_that_start_nothing_are_harmless() {
        for yes in ["core.bare", "user.name", "remote.origin.url", "branch.feature/a.b.merge", "submodule.lib.url"] {
            assert!(is_harmless(yes), "{yes}");
        }
        for no in [
            "core.fsmonitor",
            "core.hookspath",
            "core.sshcommand",
            "core.worktree",
            "include.path",
            "includeif.gitdir:/.path",
            "filter.url.clean",
            "remote.origin.uploadpack",
            "submodule.lib.update",
            "alias.name",
            "bare",
        ] {
            assert!(!is_harmless(no), "{no}");
        }
    }
}
