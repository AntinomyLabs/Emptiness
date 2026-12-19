//! Runs what the model asks for, inside the sandbox unless the person allows more.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Agent, Event};
use crate::bash;
use crate::changes::Snapshot;
use crate::journal::{Finished, Record};
use crate::ports;
use crate::provider::Call;
use crate::sandbox::Access;

const INTERRUPTED: &str = "[not run: interrupted by the person]";
const ONLY_PROGRAMS: &str = "\n[only the programs that were let out ran outside the sandbox. If the rest of the \
                             command needs to leave it too, send the same command again, and the person is asked]";

/// What became of a call, with the text the model reads about it.
enum Outcome {
    /// The command ran. Whether it did well is in the text.
    Ran(String),
    NotRun(String),
    /// The person stopped it, and with it everything after it.
    Stopped(&'static str),
}

impl Agent {
    /// Runs the calls in order: one may depend on what the one before it did. Returns the results, and whether the
    /// person stopped them.
    pub(super) async fn run_calls(&mut self, calls: Vec<Call>) -> io::Result<(Value, bool)> {
        let mut results = Vec::new();
        let mut stopped = false;
        for (i, call) in calls.into_iter().enumerate() {
            let outcome = match &call.input {
                _ if stopped => Outcome::Stopped(INTERRUPTED),
                Ok(input) => self.run_command(input, i + 1).await,
                Err(why) => Outcome::NotRun(why.clone()),
            };
            let (text, failed) = match outcome {
                Outcome::Ran(text) => (text, false),
                Outcome::NotRun(why) => (why, true),
                Outcome::Stopped(why) => {
                    stopped = true;
                    (why.into(), true)
                }
            };
            let mut result = json!({"type": "tool_result", "tool_use_id": call.id, "content": text});
            if failed {
                result["is_error"] = true.into();
            }
            results.push(result);
        }
        Ok((results.into(), stopped))
    }

    /// Runs one command, the `number`th of this round.
    async fn run_command(&mut self, input: &bash::Input, number: usize) -> Outcome {
        let access = match self.permission(input).await {
            Ok(access) => access,
            Err(outcome) => {
                let (command, description) = (input.command.clone(), input.description.clone());
                let result = "not run".into();
                self.log(Record::Command(Finished { command, description, result, ..Finished::default() }));
                return outcome;
            }
        };
        let stopped = self.stop_jobs(&input.stop).await;
        self.keep_files(&input.command).await;
        self.look_at_ports(&input.command).await;
        let path = bash::output_path(&self.session.dir, self.meta.round, number);
        self.emit(Event::Started {
            command: input.command.clone(),
            description: input.description.clone(),
            output: path.clone(),
        });
        let before = Snapshot::take(&input.command, &self.session.cwd, &self.unseen());
        let started = Instant::now();
        let line = with_programs(self.session.home(), &input.command);
        let result = match self.sandbox.command(&line, access, &self.session.dir) {
            Ok(mut command) => {
                command.current_dir(&self.session.cwd).env("EMPTINESS_SESSION", &self.session.dir);
                let cancel = self.cancel.clone();
                self.keeping_cache(bash::run(command, input.timeout_s, &path, &cancel)).await
            }
            Err(e) => Err(e),
        };
        let finish = |result: String, ok: bool, took: Duration| {
            let done = Finished {
                command: input.command.clone(),
                description: input.description.clone(),
                result,
                ok,
                access: input.access.and(access),
                seconds: took.as_secs_f64(),
                last: if ok { Vec::new() } else { bash::last_lines(&path, 3) },
                changes: before.changes(),
                output: Some(path.clone()),
                stopped: stopped.clone(),
            };
            self.log(Record::Command(done.clone()));
            self.emit(Event::Finished(done));
        };
        match result {
            Ok(Some(mut out)) => {
                let label = match (out.timed_out, out.code) {
                    (true, _) => "timeout".into(),
                    (_, Some(code)) => format!("exit {code}"),
                    (_, None) => "signal".into(),
                };
                finish(label, out.code == Some(0) && !out.timed_out, out.took);
                if !stopped.is_empty() {
                    out.text = format!("[{}]\n{}", stopped.join("; "), out.text);
                }
                let sandboxed = self.sandbox.lacks(Access::Full) && access != Some(Access::Full);
                if input.access == Some(Access::Full) && access.is_none() && out.code != Some(0) {
                    out.text += ONLY_PROGRAMS;
                } else if sandboxed && out.code != Some(0) {
                    out.text += &self.why_blocked(&input.command, &out.text);
                }
                let left = self.remember_job(&input.command, out.session).await;
                Outcome::Ran(out.text + &left.unwrap_or_default())
            }
            Ok(None) => {
                finish("stopped".into(), false, started.elapsed());
                Outcome::Stopped("[interrupted by the person before this finished]")
            }
            Err(e) => {
                finish("not run".into(), false, Duration::ZERO);
                Outcome::NotRun(format!("bash could not be started: {e}"))
            }
        }
    }

    /// What in the sandbox may have made a command fail, with what to do about it. Only a hint for the model.
    fn why_blocked(&mut self, command: &str, output: &str) -> String {
        let blocked = looks_blocked(output);
        if blocked && command.contains("kill") {
            let running = self.running();
            if !running.is_empty() {
                return format!("\n[only `stop` ends what an earlier command left running: {running}]");
            }
        }
        let sandbox = &self.sandbox;
        let closed = |port: &u16| *port >= 1024 && !sandbox.network && !sandbox.ports.contains(port);
        if output.contains("onnect")
            && let Some(port) = ports::numbers(&format!("{command} {output}")).find(closed)
        {
            return format!(
                "\n[commands reach only their own servers, and port {port} is none they are expected at, or in use by \
                 another program; if the command needs it, ask with access network]"
            );
        }
        let hint = "\n[the sandbox may have stopped this; if the command needs it, ask with access]";
        if blocked { hint.into() } else { String::new() }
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
            return Ok(input.access);
        };
        let programs = if access == Access::Full { self.sandbox.programs(&input.command) } else { Vec::new() };
        let held = programs.iter().find(|p| !self.sandbox.outside.contains(p)).cloned();
        if access == Access::Full {
            if self.allowed.contains(&input.command) {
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
        if held.is_some() {
            choices.insert(1, ('p', &program));
        }
        let (person, cancel) = (self.person.clone(), self.cancel.clone());
        let question = person.choose(title, &input.reason, Some(&input.command), &choices);
        let answer = self.keeping_cache(async {
            tokio::select! {
                answer = question => Some(answer),
                _ = cancel.cancelled() => None,
            }
        });
        let granted = match answer.await {
            None => return Err(Outcome::Stopped(INTERRUPTED)),
            Some(Some('y')) => Some(access),
            Some(Some('p')) => {
                self.sandbox.outside.extend(held);
                self.tried_inside.insert(input.command.clone());
                None
            }
            Some(Some('a')) => {
                match access {
                    Access::Network => self.sandbox.network = true,
                    Access::Full => drop(self.allowed.insert(input.command.clone())),
                }
                Some(access)
            }
            Some(_) => return Err(Outcome::NotRun("[not run: the person said no]".into())),
        };
        self.note_limits();
        self.emit(Event::Allowed(self.sandbox.clone()));
        Ok(granted)
    }
}

/// The command, with this program's own folder among those where programs are looked for. Set in the environment it
/// would be lost: on some systems a login shell sets all of them anew.
fn with_programs(home: &Path, command: &str) -> String {
    let folder = home.join("bin").display().to_string().replace('\'', r"'\''");
    format!("PATH='{folder}':$PATH; {command}")
}

/// Whether a failed command reads as if the sandbox was the reason. Only a hint for the model.
fn looks_blocked(output: &str) -> bool {
    let signs =
        ["peration not permitted", "EPERM", "ould not resolve host", "nodename nor servname", "PermissionError"];
    signs.iter().any(|s| output.contains(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_found_whatever_the_login_shell_does() {
        let home = std::env::temp_dir().join(format!("emptiness-it's home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("bin")).unwrap();
        let mine = home.join("bin/mine");
        std::fs::write(&mine, "#!/bin/sh\necho $1\n").unwrap();
        std::fs::set_permissions(&mine, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        std::fs::write(home.join(".bash_profile"), "PATH=/usr/bin:/bin\n").unwrap();
        let line = with_programs(&home, "mine found; false");
        let out = std::process::Command::new("bash").args(["-lc", &line]).env("HOME", &home).output().unwrap();
        assert_eq!((String::from_utf8_lossy(&out.stdout).as_ref(), out.status.code()), ("found\n", Some(1)));
    }
}
