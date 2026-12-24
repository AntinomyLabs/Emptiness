//! Runs what the model asks for, inside the sandbox unless the person allows more.

use std::ffi::OsString;
use std::future::pending;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fs, io};

use serde_json::{Value, json};
use tokio::process::Command;

use super::long::{Long, enough};
use super::{Agent, End, Event};
use crate::bash;
use crate::changes::Snapshot;
use crate::journal::{Finished, Record};
use crate::message::RAN;
use crate::picture;
use crate::programs;
use crate::provider::Call;
use crate::sandbox::{Access, Mode, Sandbox, Search};
use crate::search;
use crate::session::Session;

const INTERRUPTED: &str = "[not run: interrupted by the person]";
/// Said and offered before the first search of a session.
pub(super) const SEARCHES: &str = "wants to search the web";
pub(super) const SENT_TO: &str =
    "What it looks for is sent to parallel.ai, a search service. The network stays closed to commands.";
pub(super) const TO_SEARCH: [(char, &str); 2] = [('y', "allow searches in this session"), ('n', "no")];
pub(super) const SAID_NO: &str = "[not run: the person said no]";
const NOT_YET: &str = "[not run: what the call before it waited for goes on]";
const ONLY_PROGRAMS: &str = "\n[only the programs that were let out ran outside the sandbox. If the rest of the \
                             command needs to leave it too, send the same command again, and the person is asked]";
const BY_PATH: &str = "\n[outside the sandbox no program is found by its name in a folder that commands can write in, \
                       such as a virtual environment of the project: name it by its path]";

const BY_PATTERN: &str = "\n[pkill -f and pgrep -f look at whole command lines: a pattern that is written in this command \
                          also matches the shell that runs it]";

/// How much the person sees of the output of their own command.
const PERSONS_ROWS: usize = 30;

/// What became of a call, with the text the model reads about it.
pub(super) enum Outcome {
    /// The command ran. Whether it did well is in the text. The images are those it was to show.
    Ran(String, Vec<PathBuf>),
    /// It is not over yet, and what comes after it may need it.
    GoesOn(String),
    NotRun(String),
    /// The person stopped it, and with it everything after it.
    Stopped(String),
}

impl Agent {
    /// Runs the calls in order: one may depend on what the one before it did. Returns the results, and whether the
    /// person stopped them.
    pub(super) async fn run_calls(&mut self, calls: Vec<Call>) -> io::Result<(Value, bool)> {
        let mut results = Vec::new();
        let (mut stopped, mut goes_on) = (false, false);
        for (i, call) in calls.into_iter().enumerate() {
            self.call.clone_from(&call.id);
            let outcome = match &call.input {
                _ if stopped => Outcome::Stopped(INTERRUPTED.into()),
                _ if goes_on => Outcome::NotRun(NOT_YET.into()),
                Ok(input) => self.run_call(input, i + 1).await,
                Err(why) => Outcome::NotRun(why.clone()),
            };
            let news = match outcome {
                Outcome::Ran(..) | Outcome::GoesOn(_) => {
                    self.ended_meanwhile().await.map(|text| format!("\n\n{text}")).unwrap_or_default()
                }
                _ => String::new(),
            };
            let (content, failed) = match outcome {
                Outcome::Ran(text, pictures) => (with_pictures(text + &news, &pictures), false),
                Outcome::GoesOn(text) => {
                    goes_on = true;
                    ((text + &news).into(), false)
                }
                Outcome::NotRun(why) => (why.into(), true),
                Outcome::Stopped(why) => {
                    stopped = true;
                    (Value::from(why), true)
                }
            };
            results.push(result(&call, content, failed));
        }
        self.call.clear();
        Ok((results.into(), stopped))
    }

    /// How long a call waits, for a command or for what an earlier one left running.
    pub(super) fn patience(&self, input: &bash::Input) -> Duration {
        input.timeout_s.map_or(self.settings.patience, |most| self.settings.patience.min(Duration::from_secs(most)))
    }

    /// Runs the command of a call, once what it waits for has ended. What that printed is told whatever comes of the
    /// command: nobody tells it again.
    async fn run_call(&mut self, input: &bash::Input, number: usize) -> Outcome {
        let Some(id) = input.wait else { return self.run_command(input, number).await };
        let waited = match self.wait_for(id, input).await {
            Outcome::Ran(text, _) if !(input.has_no_command() && input.stop.is_empty()) => text + "\n",
            outcome => return outcome,
        };
        let mut outcome = self.run_command(input, number).await;
        let (Outcome::Ran(text, _) | Outcome::GoesOn(text) | Outcome::NotRun(text) | Outcome::Stopped(text)) =
            &mut outcome;
        text.insert_str(0, &waited);
        outcome
    }

    /// Runs one command, the `number`th of this round.
    async fn run_command(&mut self, input: &bash::Input, number: usize) -> Outcome {
        let access = match self.permission(input).await {
            Ok(access) => access,
            Err(outcome) => {
                let (command, description) = (input.command.clone(), input.description.clone());
                let (call, result) = (self.call.clone(), "not run".into());
                self.log(Record::Command(Finished { call, command, description, result, ..Finished::default() }));
                return outcome;
            }
        };
        let stopped = self.end_jobs(&input.stop).await;
        self.keep_files(&input.command).await;
        let path = bash::output_path(&self.session.dir, self.meta.round, number);
        match self.execute(input, access, &path, &stopped, false).await {
            Ok(Some((mut out, pictures))) => {
                if !stopped.is_empty() {
                    out.text = format!("[{}]\n{}", stopped.join("; "), out.text);
                }
                let outside = access == Some(Access::Full) && self.sandbox.lacks(Access::Full);
                let sandboxed = self.sandbox.lacks(Access::Full) && !outside;
                if input.access == Some(Access::Full) && access.is_none() && out.failed() {
                    out.text += ONLY_PROGRAMS;
                } else if sandboxed {
                    let (blocked, spared) = (looks_blocked(&out.text), self.spared(&input.command, &out));
                    if out.failed() && !(blocked && spared.is_some()) {
                        out.text += &self.why_blocked(&input.command, &out.text);
                    }
                    out.text += &spared.unwrap_or_default();
                } else if outside && out.text.contains("command not found") {
                    out.text += BY_PATH;
                }
                // Elsewhere they leave out the programs that they were started by.
                if cfg!(target_os = "linux") && out.by_signal() && matches_command_lines(&input.command) {
                    out.text += BY_PATTERN;
                }
                let left = self.remember_job(&input.command, out.session).await;
                match out.rest {
                    Some(running) => {
                        self.long.push(Long { command: input.command.clone(), running });
                        Outcome::GoesOn(out.text + &self.meanwhile(out.session))
                    }
                    None => Outcome::Ran(out.text + &left.unwrap_or_default(), pictures),
                }
            }
            Ok(None) => Outcome::Stopped("[interrupted by the person before this finished]".into()),
            Err(e) => Outcome::NotRun(format!("bash could not be started: {e}")),
        }
    }

    /// Runs a command of the person: it needs no permission, and no sandbox. The model reads about it with their next
    /// message.
    pub async fn run_for_person(&mut self, command: &str) -> io::Result<End> {
        self.cancel.reset();
        let input = bash::Input { command: command.into(), description: "run by you".into(), ..bash::Input::default() };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let path = self.session.dir.join("outputs").join(format!("person_{now}.txt"));
        let (said, end) = match self.execute(&input, Some(Access::Full), &path, &[], true).await {
            Ok(Some((out, _))) => {
                let left = self.remember_job(command, out.session).await;
                (out.text + &left.unwrap_or_default(), End::Done)
            }
            Ok(None) => ("[stopped by the person]".into(), End::Interrupted),
            Err(e) => return Ok(End::stopped(format!("bash could not be started: {e}"))),
        };
        let ran = format!("{RAN}. All it printed is in {}:\n$ {command}\n{said}", for_model(&path));
        self.meta.told.ran.push(ran);
        self.session.save(&self.meta)?;
        Ok(end)
    }

    /// Runs a command that may run, and reports its beginning and its end. Returns the pictures it added to the session
    /// too, and `None` when the person stopped it.
    async fn execute(
        &mut self,
        input: &bash::Input,
        access: Option<Access>,
        path: &Path,
        stopped: &[String],
        by_person: bool,
    ) -> io::Result<Option<(bash::Output, Vec<PathBuf>)>> {
        self.emit(Event::Started {
            command: input.command.clone(),
            description: input.description.clone(),
            output: path.to_path_buf(),
        });
        let before =
            Snapshot::take(&input.command, &self.session.cwd, &self.unseen(), self.sandbox.hidden(&self.session.dir));
        let images = self.session.images();
        let had = picture::in_folder(&images);
        let started = Instant::now();
        // A command can have moved these folders away, and without them nothing would run any more.
        for folder in [Some(&*self.session.cwd), path.parent()].into_iter().flatten() {
            let _ = fs::create_dir_all(folder);
        }
        // The person has their own programs, wherever they are.
        let found_in = self.sandbox.path_for(access.filter(|_| !by_person));
        let outcome = match ready(&self.sandbox, &self.session, &input.command, access, found_in) {
            Ok(command) => {
                let (cancel, enough) = (self.cancel.clone(), enough(self.patience(input), self.inbox.clone()));
                let enough = async {
                    if by_person {
                        pending().await // whoever runs it themself sees it, and can stop it
                    }
                    enough.await;
                };
                let (searches, session, refused) =
                    (self.searches.clone(), self.session.dir.clone(), self.no_search(access));
                let running = bash::run(command, enough, path, &cancel);
                self.keeping_cache(searches.during(&session, refused, running)).await
            }
            Err(e) => Err(e),
        };
        let (result, ok, took) = match &outcome {
            Ok(Some(out)) => (out.result(), !out.failed(), out.took),
            Ok(None) => ("stopped".into(), false, started.elapsed()),
            Err(_) => ("not run".into(), false, Duration::ZERO),
        };
        let mut last = match (by_person, ok) {
            (true, _) => bash::last_lines(path, PERSONS_ROWS),
            (false, true) => Vec::new(),
            (false, false) => bash::last_lines(path, 3),
        };
        if let (true, Ok(Some(out))) = (by_person, &outcome)
            && out.text.lines().filter(|l| !l.trim().is_empty()).count() > last.len() + 1
        {
            last.insert(0, format!("… all of it is in {}", path.display()));
        }
        let text = outcome.as_ref().ok().and_then(Option::as_ref).map_or("", |out| &out.text);
        let pictures = picture::added(text, &images, &had);
        let done = Finished {
            call: self.call.clone(),
            command: input.command.clone(),
            description: input.description.clone(),
            result,
            ok,
            access: input.access.and(access),
            seconds: took.as_secs_f64(),
            last,
            changes: before.changes(),
            output: Some(path.to_path_buf()),
            pictures: pictures.clone(),
            stopped: stopped.to_vec(),
        };
        self.log(Record::Command(done.clone()));
        self.emit(Event::Finished(done));
        Ok(outcome?.map(|out| (out, pictures)))
    }

    /// What in the sandbox may have made a command fail, with what to do about it. Only a hint for the model.
    fn why_blocked(&self, command: &str, output: &str) -> String {
        let here = |text: &str| ["localhost", "127.0.0.1", "[::1]"].iter().any(|name| text.contains(name));
        let refused = output.contains("onnect") && (here(command) || here(output));
        if refused && !self.sandbox.network && cfg!(target_os = "linux") {
            return "\n[commands share a localhost of their own: they reach the servers that commands started, and none of \
                    this computer's. If the command needs one of those, ask with access network]"
                .into();
        }
        let hint = "\n[the sandbox may have stopped this; if the command needs it, ask with access]";
        if looks_blocked(output) { hint.into() } else { String::new() }
    }

    /// Where changes to files are nothing the person has to see: temporary files, and the context, whose edits are
    /// reported on their own.
    fn unseen(&self) -> Vec<PathBuf> {
        let temporary = ["/tmp".into(), "/private/tmp".into(), std::env::temp_dir()];
        let elsewhere = temporary.into_iter().filter(|dir: &PathBuf| !self.session.cwd.starts_with(dir));
        elsewhere.chain([self.session.dir.clone()]).collect()
    }

    /// What a command may do beyond the sandbox. The person decides about that.
    async fn permission(&mut self, input: &bash::Input) -> Result<Option<Access>, Outcome> {
        let Some(access) = input.access.filter(|a| self.sandbox.lacks(*a)) else {
            if self.sandbox.asks_to_search() && programs::starts(&input.command, search::NAME) {
                self.permission_to_search(input).await?;
            }
            return Ok(input.access);
        };
        let programs = if access == Access::Full { self.sandbox.programs(&input.command) } else { Vec::new() };
        let held = programs.iter().find(|p| !self.sandbox.outside.contains(p)).cloned();
        if access == Access::Full {
            if self.sandbox.mode != Mode::ReadOnly && self.allowed.contains(&input.command) {
                return Ok(Some(access));
            }
            // All it names is out already. Only when that was not enough the person is asked, the next time.
            if !programs.is_empty() && held.is_none() && self.tried_inside.insert(input.command.clone()) {
                return Ok(None);
            }
        }
        if !self.person.is_there() {
            let why = "[not run: it needs more than the sandbox gives, and there is nobody to ask]";
            return Err(Outcome::NotRun(why.into()));
        }
        let (title, session) = match access {
            Access::Network => ("needs the network", "open it for this session"),
            Access::Full => ("needs to leave the sandbox", "always allow this exact command in this session"),
        };
        let name = held.as_deref().and_then(Path::file_name).unwrap_or_default().to_string_lossy();
        let program = format!("let only {name} out, whenever it runs in this session");
        let mut choices = vec![('y', "allow once"), ('a', session), ('n', "no")];
        if access == Access::Full && self.sandbox.mode == Mode::ReadOnly {
            choices.remove(1); // it would not hold
        }
        if held.is_some() {
            choices.insert(1, ('p', &program));
        }
        let granted = match self.ask_person(title, &input.reason, &input.command, &choices).await? {
            'y' => Some(access),
            'p' => {
                self.sandbox.outside.extend(held);
                self.tried_inside.insert(input.command.clone());
                None
            }
            'a' => {
                match access {
                    Access::Network => self.sandbox.network = true,
                    Access::Full => drop(self.allowed.insert(input.command.clone())),
                }
                Some(access)
            }
            _ => return Err(Outcome::NotRun(SAID_NO.into())),
        };
        self.note_limits();
        self.emit(Event::Allowed(self.sandbox.clone()));
        Ok(granted)
    }

    /// The first search of a session. What it asks for leaves this computer.
    async fn permission_to_search(&mut self, input: &bash::Input) -> Result<(), Outcome> {
        if !self.may_search() {
            if !self.person.is_there() {
                return Err(Outcome::NotRun("[not run: it searches the web, and there is nobody to ask]".into()));
            }
            if self.ask_person(SEARCHES, SENT_TO, &input.command, &TO_SEARCH).await? != 'y' {
                return Err(Outcome::NotRun(SAID_NO.into()));
            }
        }
        self.let_search(true);
        self.emit(Event::Allowed(self.sandbox.clone()));
        Ok(())
    }

    /// Asks about a command. Another key than those of the choices means that there was no answer.
    async fn ask_person(
        &mut self,
        title: &str,
        text: &str,
        command: &str,
        choices: &[(char, &str)],
    ) -> Result<char, Outcome> {
        let (person, cancel) = (self.person.clone(), self.cancel.clone());
        let question = person.choose(title, text, Some(command), choices);
        let answer = self.keeping_cache(async {
            tokio::select! {
                answer = question => Ok(answer.unwrap_or_default()),
                _ = cancel.cancelled() => Err(Outcome::Stopped(INTERRUPTED.into())),
            }
        });
        answer.await
    }

    /// Whether the person has allowed searches in this session, in the work or on the side.
    pub fn may_search(&self) -> bool {
        self.sandbox.search == Search::On || self.searching.load(Ordering::Relaxed)
    }

    /// Why a command cannot search the web, where it cannot. Nobody is asked again who has allowed it on the side.
    pub(super) fn no_search(&self, access: Option<Access>) -> Option<&'static str> {
        self.sandbox.no_search(access).filter(|_| !self.may_search())
    }

    /// Whether the model searches from now on without anybody being asked.
    pub fn let_search(&mut self, yes: bool) {
        self.sandbox.search = if yes { Search::On } else { Search::Ask };
        self.searching.store(yes, Ordering::Relaxed);
    }
}

/// What the model reads about a call.
pub(super) fn result(call: &Call, content: Value, failed: bool) -> Value {
    let mut result = json!({"type": "tool_result", "tool_use_id": call.id, "content": content});
    if failed {
        result["is_error"] = true.into();
    }
    result
}

/// What a command printed, with the pictures it was to show.
pub(super) fn with_pictures(text: String, pictures: &[PathBuf]) -> Value {
    if pictures.is_empty() {
        return text.into();
    }
    let shown = pictures.iter().map(|path| picture::block(path));
    [json!({"type": "text", "text": text})].into_iter().chain(shown).collect()
}

/// A command that can start, with what it may do and where its programs are found.
pub(super) fn ready(
    sandbox: &Sandbox,
    session: &Session,
    command: &str,
    access: Option<Access>,
    found_in: OsString,
) -> io::Result<Command> {
    let line = with_programs(session.home(), &found_in.to_string_lossy(), command);
    let mut command = sandbox.command(&line, access, &session.dir)?;
    command.current_dir(&session.cwd).env("EMPTINESS_SESSION", &session.dir).env("PATH", found_in);
    Ok(command)
}

/// The command, with programs looked for where this one finds them, and in its own folder. A login shell puts its
/// folders first, or sets all of them anew: then the tools of an image or an active environment would be out of reach.
fn with_programs(home: &Path, path: &str, command: &str) -> String {
    let quoted = |text: &str| text.replace('\'', r"'\''");
    let own = quoted(&home.join("bin").display().to_string());
    let path = if path.is_empty() { String::new() } else { format!("'{}':", quoted(path)) };
    format!("PATH='{own}':{path}$PATH; {command}")
}

/// The file of an output, as a command of the model finds it.
pub(super) fn for_model(output: &Path) -> String {
    format!("$EMPTINESS_SESSION/outputs/{}", output.file_name().unwrap_or_default().to_string_lossy())
}

/// Whether it has a pkill or pgrep that compares whole command lines.
fn matches_command_lines(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().collect();
    let whole = |option: &&str| *option == "--full" || !option.starts_with("--") && option.contains('f');
    words.iter().enumerate().any(|(i, word)| {
        (word.ends_with("pkill") || word.ends_with("pgrep"))
            && words[i + 1..].iter().take_while(|word| word.starts_with('-')).any(whole)
    })
}

/// Whether a failed command reads as if the sandbox was the reason. Only a hint for the model.
pub(super) fn looks_blocked(output: &str) -> bool {
    let signs = [
        "peration not permitted",
        "EPERM",
        "ould not resolve host",
        "nodename nor servname",
        "PermissionError",
        "ead-only file system",
        "etwork is unreachable",
        "emporary failure in name resolution",
    ];
    signs.iter().any(|s| output.contains(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_through_whole_command_lines_is_recognized() {
        for yes in ["pkill -f a.py; b", "x && pkill -9 -f 'a b'", "kill $(pgrep -f a.py)", "/usr/bin/pkill --full a"] {
            assert!(matches_command_lines(yes), "{yes}");
        }
        for no in ["pkill node", "pkill -TERM node; rm -f log", "grep -f patterns file", "echo pkill"] {
            assert!(!matches_command_lines(no), "{no}");
        }
    }

    #[test]
    fn programs_are_found_whatever_the_login_shell_does() {
        let home = std::env::temp_dir().join(format!("emptiness-it's home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        for (folder, name) in [("bin", "mine"), ("tools", "cc")] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
            let program = home.join(folder).join(name);
            std::fs::write(&program, format!("#!/bin/sh\necho {name} $1\n")).unwrap();
            std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        }
        std::fs::write(home.join(".bash_profile"), "PATH=/usr/bin:/bin\n").unwrap();
        let line = with_programs(&home, &home.join("tools").display().to_string(), "mine found; cc first; false");
        let out = std::process::Command::new("bash").args(["-lc", &line]).env("HOME", &home).output().unwrap();
        assert_eq!(
            (String::from_utf8_lossy(&out.stdout).as_ref(), out.status.code()),
            ("mine found\ncc first\n", Some(1))
        );
    }
}
