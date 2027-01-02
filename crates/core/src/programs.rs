//! Finding programs: those this one starts itself, and those a command needs to run outside the sandbox, as far as its
//! text tells.
//!
//! The latter are only what the person is offered to let out. The system makes sure that nothing else gets out with
//! them, so a wrong guess opens nothing.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::sandbox::real;
use crate::variables;

/// Programs that start whatever they are told to. To let one out would be to let everything out.
const RUNNERS: [&str; 24] = [
    "bash",
    "zsh",
    "sh",
    "dash",
    "fish",
    "env",
    "xargs",
    "find",
    "sudo",
    "nohup",
    "open",
    "osascript",
    "node",
    "deno",
    "bun",
    "perl",
    "ruby",
    "php",
    "lua",
    "make",
    "cmake",
    "tmux",
    "ssh",
    "expect",
];
/// What came with the system works in the sandbox, or is a tool for every purpose.
const SYSTEM: [&str; 4] = ["/bin", "/sbin", "/usr/bin", "/usr/sbin"];

/// A program that this one starts for itself. It gets no sign-ins: a command can ask the system for the variables that
/// any other program was started with.
pub fn start(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    for (name, _) in variables::sign_ins() {
        command.env_remove(name);
    }
    command
}

/// A program of that name, but none from a folder below one of `writable`: a command could have put it there, to be
/// started outside the sandbox. Such a folder is at the front of `PATH` when a project's virtual environment is active.
pub fn trusted(name: &str, writable: &[PathBuf]) -> Option<PathBuf> {
    let find =
        |dir: PathBuf| Some(dir.join(name)).filter(|program| program.is_file() && !within(&real(program), writable));
    trusted_folders(writable).into_iter().find_map(find)
}

/// The folders of `PATH` without those below one of `writable`.
pub fn trusted_folders(writable: &[PathBuf]) -> Vec<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).filter(|dir| dir.is_absolute() && !within(dir, writable)).collect()
}

fn within(path: &Path, folders: &[PathBuf]) -> bool {
    path.ancestors().any(|above| folders.contains(&real(above)))
}

/// The programs a command starts, without those it makes no sense to offer. What lies below one of `writable` could be
/// replaced by a command, and then something else would get out.
pub fn named(command: &str, writable: &[PathBuf]) -> Vec<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let find = |name: &str| std::env::split_paths(&path).map(|dir| dir.join(name)).find(|p| p.is_file());
    let mut programs = Vec::new();
    for (word, first) in words(command) {
        // With its whole path a program can be named anywhere: in a variable, or in a script that starts it.
        let program = match word.starts_with('/') {
            true => Some(PathBuf::from(word)),
            false if first && !word.contains('/') => find(&word),
            false => None,
        };
        if let Some(program) = program.map(|p| real(&p)).filter(|p| can_go(p, writable) && !programs.contains(p)) {
            programs.push(program);
        }
    }
    programs
}

/// Whether a command starts the program of that name.
pub fn starts(command: &str, name: &str) -> bool {
    words(command).iter().any(|(word, first)| *first && word == name)
}

/// Whether a command is to end processes that it has not started itself. Its own are `%1` or `$!`, so what comes after the
/// first `$!` can be about them.
pub fn kills_others(command: &str) -> bool {
    const BEFORE: [&str; 8] = ["if", "elif", "then", "else", "while", "until", "do", "!"];
    let words = words(command.split("$!").next().unwrap_or_default());
    words.iter().enumerate().any(|(at, (word, first))| {
        let (before, after) = (&words[..at], &words[at + 1..]);
        let kill = matches!(word.as_str(), "kill" | "pkill" | "killall");
        let starts = *first || before.last().is_some_and(|(word, _)| BEFORE.contains(&word.as_str()));
        let whom = after.iter().map(|(word, _)| word).find(|word| !word.starts_with('-'));
        let by_xargs = before.iter().any(|(word, _)| word == "xargs");
        kill && (by_xargs || starts && whom.is_some_and(|whom| !whom.starts_with('%')))
    })
}

fn can_go(program: &Path, writable: &[PathBuf]) -> bool {
    let name = program.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let runs_anything = RUNNERS.contains(&name.as_str()) || name.starts_with("python");
    !runs_anything
        && !SYSTEM.iter().any(|dir| program.starts_with(dir))
        && !writable.iter().any(|dir| program.starts_with(dir))
        && fs::metadata(program).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        && !is_script(program)
}

/// A script is run by another program, which would have to be let out instead.
fn is_script(program: &Path) -> bool {
    let mut start = [0; 2];
    File::open(program).and_then(|mut f| f.read_exact(&mut start)).is_err() || start == *b"#!"
}

/// The words of a command without their quotes, and whether each one is the first of a command. Inside of a heredoc
/// none is.
fn words(command: &str) -> Vec<(String, bool)> {
    let mut words = Vec::new();
    let mut heredoc: Option<String> = None;
    for line in command.lines() {
        if heredoc.as_deref().is_some_and(|end| line.trim() == end) {
            heredoc = None;
            continue;
        }
        split(line, heredoc.is_none(), &mut words);
        if heredoc.is_none() {
            let end = line.split_once("<<").map(|(_, rest)| rest.trim_start_matches(['-', ' ']));
            let end = end.map(|rest| rest.trim_start_matches(['"', '\'']));
            heredoc = end.and_then(|e| e.split(|c: char| !c.is_alphanumeric() && c != '_').next()).map(str::to_string);
            heredoc = heredoc.filter(|end| !end.is_empty());
        }
    }
    words
}

fn split(line: &str, commands: bool, words: &mut Vec<(String, bool)>) {
    let (mut word, mut quote, mut chars) = (String::new(), None, line.chars());
    // Whether the next word begins a command, and whether this one is the value of a variable set before it.
    let (mut first, mut value) = (commands, false);
    let mut end = |word: &mut String, first: &mut bool, value: &mut bool| {
        if !word.is_empty() {
            words.push((std::mem::take(word), *first && !*value));
            *first &= *value;
            *value = false;
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\\' if quote != Some('\'') => word.extend(chars.next()),
            c if quote == Some(c) => quote = None,
            '"' | '\'' if quote.is_none() => quote = Some(c),
            c if quote.is_some() => word.push(c),
            '=' => {
                word.clear();
                value = first;
            }
            ';' | '|' | '&' | '(' | '`' => {
                end(&mut word, &mut first, &mut value);
                (first, value) = (commands, false);
            }
            c if c.is_whitespace() || "<>),[]{}:".contains(c) => end(&mut word, &mut first, &mut value),
            c => word.push(c),
        }
    }
    end(&mut word, &mut first, &mut value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_of_a_command() {
        let first =
            |command: &str| -> Vec<String> { words(command).into_iter().filter(|w| w.1).map(|w| w.0).collect() };
        assert_eq!(first("cd a && X=1 \"my prog\" --a=b | tail -5; (ls)"), ["cd", "my prog", "tail", "ls"]);
        assert_eq!(first("python3 - <<'EOF'\nimport os\nEOF\necho done"), ["python3", "echo"]);
        let all: Vec<String> = words("C=\"/A B/c\"\n/A\\ B/d 'it'").into_iter().map(|w| w.0).collect();
        assert_eq!(all, ["/A B/c", "/A B/d", "it"]);
    }

    #[test]
    fn a_program_is_started_and_not_only_named() {
        for yes in ["search 'a b'", "cd x && search a | head", "for q in a b; do\nsearch $q\ndone", "x=$(search a)"] {
            assert!(starts(yes, "search"), "{yes}");
        }
        for no in ["grep search a", "./search a", "cat <<'E'\nsearch a\nE", "echo 'search a'", "git log --search a"] {
            assert!(!starts(no, "search"), "{no}");
        }
    }

    #[test]
    fn a_command_that_is_to_end_others() {
        for yes in [
            "kill 4711 2>/dev/null || true\npython3 a.py > log 2>&1 &\necho $! > pid",
            "kill \"$(cat pid)\"; sleep 1",
            "[ -f pid ] && kill -9 $(cat pid)",
            "if [ -f pid ]; then kill $old; fi",
            "while kill -0 4711; do sleep 1; done",
            "pkill -f 'a.py' ; true",
            "lsof -ti:8000 | xargs -r kill -9",
        ] {
            assert!(kills_others(yes), "{yes}");
        }
        for no in [
            "python3 a.py & sleep 1; curl localhost:8000; kill $!",
            "python3 a.py &\npid=$!\ncurl localhost:8000\nkill -9 $pid",
            "python3 a.py & curl localhost:8000; kill %1",
            "grep -rn kill src",
            "git commit -m 'kill the server'",
            "cat > a.sh <<'E'\nkill 4711\nE",
        ] {
            assert!(!kills_others(no), "{no}");
        }
    }

    /// Only macOS lets single programs out of the sandbox.
    #[cfg(target_os = "macos")]
    #[test]
    fn only_programs_that_make_sense_are_offered() {
        let dir = real(&std::env::temp_dir()).join(format!("emptiness-programs-{}", std::process::id()));
        let (apps, work) = (dir.join("Some App"), dir.join("work"));
        for folder in [&apps, &work] {
            fs::create_dir_all(folder).unwrap();
        }
        let browser = apps.join("Browser");
        fs::copy("/bin/ls", &browser).unwrap();
        fs::copy("/bin/ls", work.join("mine")).unwrap();
        fs::copy("/bin/ls", apps.join("python3.12")).unwrap();
        fs::write(apps.join("script"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(apps.join("script"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(apps.join("notes.txt"), "text").unwrap();
        let named = |command: String| named(&command, std::slice::from_ref(&work));

        let (app, other) = (browser.display(), apps.display());
        assert_eq!(
            named(format!("cd x\nB=\"{app}\"\n\"$B\" --headless a.html 2>&1 | tail -3")),
            std::slice::from_ref(&browser)
        );
        let python = format!("python3 - <<'EOF'\nimport subprocess\nsubprocess.run(['{app}', '--headless'])\nEOF");
        assert_eq!(named(python), std::slice::from_ref(&browser));
        let mine = work.join("mine");
        let none =
            format!("{} a; '{other}/python3.12' b; '{other}/script'; cat '{other}/notes.txt'; /bin/ls", mine.display());
        assert_eq!(named(none), Vec::<PathBuf>::new());
        fs::remove_dir_all(dir).unwrap();
    }
}
