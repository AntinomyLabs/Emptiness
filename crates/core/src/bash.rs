//! The one tool. Output goes straight to a file, so a command that prints gigabytes costs this process nothing.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::sleep;

use crate::Cancel;
use crate::jobs::alive_in;
use crate::sandbox::Access;

/// How long a call waits for a command. One that takes longer goes on, and the model decides what to do about it.
pub const PATIENCE: Duration = Duration::from_secs(120);
const MAX_TIMEOUT_S: u64 = 86_400;
/// A command that has printed nothing for so long may be stuck, and the model is told. Many are only slow.
const QUIET: Duration = Duration::from_secs(30);
/// In bytes. A command that has printed more most likely never ends, and would fill the disk.
const MOST_PRINTED: u64 = 1 << 30;
/// How much of an output the model is shown. The middle of a longer one is left out: it stays in the file, where the
/// model can look for what it needs, and does not fill the context of every later round.
const SHOWN_BYTES: u64 = 32_000;
/// How far the two parts of it are shortened to end with whole lines.
const LONG_LINE: usize = 1_000;
/// In a longer output the lines are not counted.
const COUNTED_BYTES: u64 = 100_000_000;

/// The process groups of the commands that are running.
static RUNNING: Mutex<Vec<i32>> = Mutex::new(Vec::new());

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub description: String,
    /// How long the call waits, if that is to be shorter. Nothing ends when it is over.
    pub timeout_s: Option<u64>,
    /// What the command needs beyond the sandbox, and why.
    pub access: Option<Access>,
    #[serde(default)]
    pub reason: String,
    /// Processes that earlier commands left running, to be ended before this one begins.
    #[serde(default)]
    pub stop: Vec<i32>,
    /// Something that an earlier command left running, and that has to end before this one begins.
    pub wait: Option<i32>,
}

impl Input {
    /// Tool input streams in as it is written and arrives unchecked, so it is checked here.
    pub fn parse(json: &str) -> Result<Self, String> {
        let input: Self = serde_json::from_str(json).map_err(|e| format!("bash: {e}; the command was not run"))?;
        match input.timeout_s {
            Some(t) if !(1..=MAX_TIMEOUT_S).contains(&t) => {
                Err(format!("bash: timeout_s must be between 1 and {MAX_TIMEOUT_S}; the command was not run"))
            }
            _ if input.has_no_command() && input.wait.is_none() && input.stop.is_empty() => {
                Err("bash: there is no command".into())
            }
            _ => Ok(input),
        }
    }

    /// It is only to wait for something, or to end it.
    pub fn has_no_command(&self) -> bool {
        self.command.trim().is_empty()
    }
}

/// The command in an input that is still being written, as far as it is there.
pub fn unfinished(json: &str) -> String {
    let start =
        json.match_indices("\"command\"").find(|(i, _)| !json[..*i].ends_with('\\')).map(|(i, key)| i + key.len());
    let rest = start.map(|i| json[i..].trim_start().trim_start_matches(':').trim_start());
    let Some(text) = rest.and_then(|r| r.strip_prefix('"')) else { return String::new() };
    let mut escaped = false;
    let end = text.find(|c| {
        let closes = c == '"' && !escaped;
        escaped = c == '\\' && !escaped;
        closes
    });
    let mut text = &text[..end.unwrap_or(text.len())];
    loop {
        match serde_json::from_str(&format!("\"{text}\"")) {
            Ok(command) => return command,
            // The last escape is not complete yet.
            Err(_) => match text.rfind('\\') {
                Some(i) => text = &text[..i],
                None => return String::new(),
            },
        }
    }
}

/// The tool as the model sees it. Every request begins with it, so a session keeps the one it began with, and a field
/// that was in here once has to be understood from then on.
pub fn spec() -> Value {
    let (patience, shown) = (PATIENCE.as_secs(), SHOWN_BYTES);
    json!({
        "name": "bash",
        "description": format!(
            "Run a command with bash -lc in the working directory. Returns stdout and stderr together, and the exit \
             code. A call returns after {patience} seconds at the latest: a command that takes longer goes on. You get \
             what it printed so far and its number, and the rest by itself once it is over. So run a long one as it is, \
             not detached and with no `timeout` before it, and let it print how far it is. Detach only a server, and what has to go on when you are \
             done, logging to a file: nohup CMD > LOG 2>&1 &. What is left running is reported with its number. \
             Of an output over {shown} bytes the middle is left out, and you are told which lines, and where all of it is."
        ),
        "input_schema": {
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "timeout_s": {
                    "type": "integer",
                    "description": format!(
                        "to wait for less than {patience} seconds, as for a command that may hang. It is not killed then, \
                         but goes on: end it with stop when it is of no use."
                    )
                },
                "description": {
                    "type": "string",
                    "description": "what the command does, in a few plain words, in the person's language"
                },
                "stop": {
                    "type": "array",
                    "items": {"type": "integer"},
                    "description": "the numbers of jobs that earlier calls left running, to end them and all they \
                                    started before the command runs. In a sandbox no command can do that itself."
                },
                "wait": {
                    "type": "integer",
                    "description": format!(
                        "the number of something an earlier call left running: first waits for it to end, {patience} \
                         seconds at most, and returns what it printed meanwhile. The command runs only if it has ended. \
                         To do nothing but wait, leave the command empty. A loop in a command may not see it end."
                    )
                },
                "access": {
                    "type": "string",
                    "enum": ["network", "full"],
                    "description": "only for a command that a sandbox would stop: network opens the network, full \
                                    runs it outside"
                },
                "reason": {
                    "type": "string",
                    "description": "with access: why the command needs it, in one short sentence, in the person's language"
                }
            },
            "required": ["command", "description"],
            "additionalProperties": false
        }
    })
}

#[derive(Debug)]
pub struct Output {
    /// What the model reads.
    pub text: String,
    pub code: Option<i32>,
    /// Why the harness ended it, where it did.
    pub killed: Option<&'static str>,
    pub took: Duration,
    /// The number of its session, in which jobs may still be running.
    pub session: i32,
    /// The command itself, when it goes on.
    pub rest: Option<Running>,
}

impl Output {
    /// How it ended, in a word.
    pub fn result(&self) -> String {
        match (&self.rest, self.killed, self.code) {
            (Some(_), ..) => "running".into(),
            (_, Some(why), _) => why.into(),
            (.., Some(code)) => format!("exit {code}"),
            (.., None) => "signal".into(),
        }
    }

    pub fn failed(&self) -> bool {
        self.rest.is_none() && (self.killed.is_some() || self.code != Some(0))
    }

    /// A signal ended it. Where something else had started the shell, such as a sandbox, only the exit code says so.
    pub fn by_signal(&self) -> bool {
        self.rest.is_none() && self.killed.is_none() && self.code.is_none_or(|code| code > 128)
    }
}

/// Runs a command that is ready except for where its output goes, and waits for it until that is `enough`. `None` when
/// it was cancelled.
pub async fn run(
    command: Command,
    enough: impl Future<Output = ()>,
    out: &Path,
    cancel: &Cancel,
) -> io::Result<Option<Output>> {
    match Running::start(command, MAX_TIMEOUT_S, out)?.wait(enough, cancel).await? {
        Waited::For(output) => Ok(Some(output)),
        Waited::Cancelled(running) => {
            kill(running.session);
            let _ = running.ending.await;
            Ok(None)
        }
    }
}

/// Runs a command that is only to look something up: `limit` seconds at most, and no longer than somebody waits for it.
/// Nothing it started stays behind.
pub async fn run_within(command: Command, limit: u64, out: &Path) -> io::Result<Output> {
    struct Ends(i32);
    impl Drop for Ends {
        fn drop(&mut self) {
            if !alive_in(self.0).is_empty() {
                kill(self.0);
            }
        }
    }
    let running = Running::start(command, limit, out)?;
    let _ends = Ends(running.session);
    match running.wait(std::future::pending(), &Cancel::new()).await? {
        Waited::For(output) => Ok(output),
        Waited::Cancelled(_) => Err(io::ErrorKind::Interrupted.into()),
    }
}

/// A command from its start until the model knows how it ended.
#[derive(Debug)]
pub struct Running {
    /// The number of its session, and of the first process in it.
    pub session: i32,
    pub output: PathBuf,
    /// How much of the output the model was shown.
    shown: u64,
    started: Instant,
    ending: JoinHandle<io::Result<Ended>>,
}

#[derive(Debug)]
struct Ended {
    code: Option<i32>,
    /// The one that ended it, where one did.
    signal: i32,
    killed: Option<&'static str>,
    took: Duration,
}

pub enum Waited {
    For(Output),
    Cancelled(Running),
}

impl Running {
    /// It is killed after `limit` seconds, with everything it started.
    fn start(mut command: Command, limit: u64, out: &Path) -> io::Result<Self> {
        let started = Instant::now();
        let file = File::create(out)?;
        command.stdin(Stdio::null()).stdout(file.try_clone()?).stderr(file.try_clone()?);
        // A session of its own: killing it takes everything the command started along, and nothing in it can write to
        // the terminal the interface is drawn on.
        // SAFETY: setsid is async-signal-safe and touches no memory of this process.
        unsafe {
            command.pre_exec(|| if libc::setsid() == -1 { Err(io::Error::last_os_error()) } else { Ok(()) });
        }
        let mut child = command.spawn()?;
        let group = Group::new(child.id());
        let session = group.0;
        // On its own, so that the time limit holds and the end is noticed while nobody waits.
        let ending = tokio::spawn(async move {
            let too_much = async {
                while !file.metadata().is_ok_and(|about| about.len() > MOST_PRINTED) {
                    sleep(Duration::from_secs(1)).await;
                }
            };
            let ended = tokio::select! {
                status = child.wait() => Ok(status?),
                _ = sleep(Duration::from_secs(limit)) => Err("timeout"),
                _ = too_much => Err("too much output"),
            };
            let (status, killed) = match ended {
                Ok(status) => (status, None),
                Err(why) => {
                    group.kill();
                    (child.wait().await?, Some(why))
                }
            };
            let signal = status.signal().unwrap_or(0);
            Ok(Ended { code: status.code(), signal, killed, took: started.elapsed() })
        });
        Ok(Self { session, output: out.into(), shown: 0, started, ending })
    }

    pub fn is_over(&self) -> bool {
        self.ending.is_finished()
    }

    /// Waits for the end until that is `enough`, and returns what was printed since the last time.
    pub async fn wait(mut self, enough: impl Future<Output = ()>, cancel: &Cancel) -> io::Result<Waited> {
        let ended = tokio::select! {
            biased;
            ended = &mut self.ending => Some(ended.map_err(io::Error::other)??),
            _ = cancel.cancelled() => return Ok(Waited::Cancelled(self)),
            _ = enough => None,
        };
        let session = self.session;
        // It ran all the same, and how it ended is worth more than nothing.
        let unread = |e| (format!("[what it printed cannot be read: {e}]"), self.shown);
        let (mut text, shown) = read_shown(&self.output, self.shown).unwrap_or_else(unread);
        self.shown = shown;
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let Some(Ended { code, signal, killed, took }) = ended else {
            let took = self.started.elapsed();
            text += &format!(
                "[not over after {:.0}s{}: it goes on as {session}]",
                took.as_secs_f64(),
                quiet(&self.output, took)
            );
            let output = Output { text, code: None, killed: None, took, session, rest: Some(self) };
            return Ok(Waited::For(output));
        };
        let seconds = took.as_secs_f64();
        text += &match (killed, code) {
            (Some(why), _) => format!("[killed after {seconds:.0}s, with its background jobs: {why}]"),
            (_, Some(code)) => format!("[exit {code}, {seconds:.1}s]"),
            (_, None) => format!("[ended by signal {signal}, {seconds:.1}s]"),
        };
        Ok(Waited::For(Output { text, code, killed, took, session, rest: None }))
    }
}

/// A command and everything it started, registered for as long as it runs. The number is that of its session, and of
/// the first process group in it.
struct Group(i32);

impl Group {
    fn new(leader: Option<u32>) -> Self {
        let group = leader.unwrap_or(0) as i32;
        RUNNING.lock().unwrap().push(group);
        Self(group)
    }

    fn kill(&self) {
        kill(self.0);
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        RUNNING.lock().unwrap().retain(|g| *g != self.0);
    }
}

fn kill(session: i32) {
    if session <= 0 {
        return;
    }
    // SAFETY: plain system calls, about the session that `run` started. Its number is taken until `run` has waited for
    // its first process.
    unsafe { libc::killpg(session, libc::SIGKILL) };
    // Some programs give their children a group of their own, as `timeout` does on Linux. One that is being killed can
    // still start another, so this goes on until none is alive.
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(2) {
        let alive = alive_in(session);
        if alive.is_empty() {
            return;
        }
        alive.iter().for_each(|process| unsafe { _ = libc::kill(process.id, libc::SIGKILL) });
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Ends every running command. Each has a session of its own, so none ends with this process: whoever ends the
/// process calls this first.
pub fn kill_running() {
    if let Ok(groups) = RUNNING.try_lock() {
        groups.iter().for_each(|g| kill(*g));
    }
}

/// The output after its first `from` bytes as the model sees it: all of it, or its two ends and where the rest is. And
/// how much there is by now.
fn read_shown(path: &Path, from: u64) -> io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut read = |from: u64, count: u64| -> io::Result<Vec<u8>> {
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        (&mut file).take(count).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let from = from.min(size); // the command may have emptied the file
    let half = SHOWN_BYTES / 2;
    if size - from <= SHOWN_BYTES {
        return Ok((String::from_utf8_lossy(&read(from, size - from)?).into_owned(), size));
    }
    let (mut first, mut last) = (read(from, half)?, read(size - half, half)?);
    let end = first.iter().rposition(|b| *b == b'\n').map(|i| i + 1).filter(|end| first.len() - end <= LONG_LINE);
    let start = last.iter().position(|b| *b == b'\n').map(|i| i + 1).filter(|start| *start <= LONG_LINE);
    let mut lines = None;
    if let (Some(end), Some(start), true) = (end, start, size <= COUNTED_BYTES) {
        first.truncate(end);
        last.drain(..start);
        let (before, until) = (from + end as u64, size - last.len() as u64);
        let above = lines_in(path, 0, before)?;
        lines = Some((above + 1, above + lines_in(path, before, until)?));
    }
    let bytes = size - from - (first.len() + last.len()) as u64;
    let what = lines.map_or(format!("{bytes} bytes"), |(a, b)| format!("lines {a} to {b} ({bytes} bytes)"));
    let text = format!(
        "{}\n[... {what} left out; all of it: {} ...]\n{}",
        String::from_utf8_lossy(first.strip_suffix(b"\n").unwrap_or(&first)),
        path.display(),
        String::from_utf8_lossy(&last)
    );
    Ok((text, size))
}

/// How many lines end in this part of a file.
fn lines_in(path: &Path, from: u64, to: u64) -> io::Result<usize> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(from))?;
    let (mut part, mut piece, mut lines) = (file.take(to - from), [0; 65536], 0);
    loop {
        match part.read(&mut piece)? {
            0 => return Ok(lines),
            read => lines += piece[..read].iter().filter(|b| **b == b'\n').count(),
        }
    }
}

/// How long a command that has run for so long has printed nothing, if that is worth a word.
fn quiet(output: &Path, ran: Duration) -> String {
    let Ok(file) = output.metadata() else { return String::new() };
    if file.len() == 0 {
        return if ran < QUIET { String::new() } else { ", without any output".into() };
    }
    let since = file.modified().ok().and_then(|at| at.elapsed().ok()).unwrap_or_default();
    if since < QUIET { String::new() } else { format!(", the last output {}s ago", since.as_secs()) }
}

/// The last lines of an output that is still being written, for a display.
pub fn last_lines(path: &Path, count: usize) -> Vec<String> {
    let read = || -> io::Result<Vec<u8>> {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(4096)))?;
        let mut end = Vec::new();
        file.take(4096).read_to_end(&mut end)?;
        Ok(end)
    };
    let end = read().unwrap_or_default();
    let text = String::from_utf8_lossy(&end);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(count)..].iter().map(|l| l.to_string()).collect()
}

pub fn output_path(session: &Path, round: u64, call: usize) -> PathBuf {
    session.join("outputs").join(format!("r{round:04}_{call}.txt"))
}

#[cfg(test)]
mod tests {
    use std::future::pending;

    use super::*;

    fn ready(name: &str, command: &str) -> (Command, PathBuf) {
        let dir = std::env::temp_dir().join(format!("emptiness-bash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut bash = Command::new("bash");
        bash.args(["-c", command]).current_dir(&dir);
        (bash, dir.join(name))
    }

    async fn sh(name: &str, command: &str, cancel: &Cancel) -> Option<Output> {
        let (bash, out) = ready(name, command);
        run(bash, pending(), &out, cancel).await.unwrap()
    }

    #[test]
    fn a_command_can_be_read_while_it_is_written() {
        let whole = r#"{"description": "say \"command\": no", "command": "echo \"hi\"\ncat \u00e9 \ud83d\ude00 \\", "timeout_s": 5}"#;
        let command = "echo \"hi\"\ncat é 😀 \\";
        assert_eq!(unfinished(whole), command);
        for (end, _) in whole.char_indices() {
            assert!(command.starts_with(&unfinished(&whole[..end])), "{}", &whole[..end]);
        }
    }

    #[tokio::test]
    async fn what_nobody_waits_for_any_more_ends() {
        let out = std::env::temp_dir().join(format!("emptiness-bash-within-{}", std::process::id()));
        let started = |line: &str| {
            let mut bash = Command::new("bash");
            bash.args(["-c", line]);
            run_within(bash, 1, &out)
        };
        let session = || std::fs::read_to_string(&out).unwrap().lines().next().unwrap().parse::<i32>().unwrap();
        let waiting = started("echo $$; sleep 60 & sleep 60");
        assert!(tokio::time::timeout(Duration::from_millis(500), waiting).await.is_err());
        assert!(alive_in(session()).is_empty());
        let over = started("echo $$; sleep 60 & exit 3").await.unwrap();
        assert!(over.text.contains("[exit 3") && alive_in(session()).is_empty(), "nor does it leave anything");
        assert_eq!(started("echo $$; sleep 60").await.unwrap().killed, Some("timeout"));
        let _ = std::fs::remove_file(&out);
    }

    #[tokio::test]
    async fn output_and_exit_code() {
        let out = sh("a", "echo out; echo err >&2; exit 3", &Cancel::new()).await.unwrap();
        assert_eq!(out.code, Some(3));
        assert!(out.text.starts_with("out\nerr\n[exit 3, "), "{}", out.text);
    }

    #[tokio::test]
    async fn a_timeout_kills_everything_the_command_started() {
        let started = Instant::now();
        let (bash, out) = ready("b", "(sleep 30; echo late) & sleep 30");
        let out = run_within(bash, 1, &out).await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(out.text.ends_with("[killed after 1s, with its background jobs: timeout]"));
        assert_eq!(out.result(), "timeout");
    }

    #[tokio::test]
    async fn a_command_that_prints_without_end_is_killed() {
        // A gigabyte that takes no room on the disk: nothing is written before its last part.
        let line = "dd if=/dev/zero bs=1048576 count=1 seek=1024 2> /dev/null; sleep 30";
        let out = sh("much", line, &Cancel::new()).await.unwrap();
        assert!(out.text.ends_with("s, with its background jobs: too much output]") && out.failed());
        assert_eq!(out.result(), "too much output");
    }

    #[tokio::test]
    async fn a_job_outlives_its_call() {
        let late = std::env::temp_dir().join(format!("emptiness-bash-{}/ended", std::process::id()));
        sh("e", "nohup sh -c 'sleep 0.5; echo > ended' > /dev/null 2>&1 &", &Cancel::new()).await;
        assert!(!late.exists(), "the call did not wait for its job");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert!(late.exists());
    }

    #[tokio::test]
    async fn a_timeout_kills_jobs_in_a_group_of_their_own() {
        let late = std::env::temp_dir().join(format!("emptiness-bash-{}/late", std::process::id()));
        // `timeout` makes one on Linux. The job starts others all the time, for longer than this test takes.
        let job = "sh -c 'for i in $(seq 50); do (sleep 1; echo > late) & sleep 0.2; done'";
        let (bash, out) = ready("g", &format!("set -m; {job} & wait"));
        assert!(run_within(bash, 1, &out).await.unwrap().killed.is_some());
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = std::fs::remove_file(&late); // the first may have been done by then
        tokio::time::sleep(Duration::from_millis(1300)).await;
        assert!(!late.exists());
    }

    #[test]
    fn a_command_that_printed_nothing_for_long_is_told_from_one_that_does() {
        let path = std::env::temp_dir().join(format!("emptiness-bash-{}-quiet", std::process::id()));
        let file = File::create(&path).unwrap();
        let ran = Duration::from_secs(120);
        assert_eq!(quiet(&path, Duration::from_secs(5)), "", "it has only begun");
        assert_eq!(quiet(&path, ran), ", without any output");
        std::fs::write(&path, "compiling\n").unwrap();
        assert_eq!(quiet(&path, ran), "", "it is at work");
        file.set_modified(std::time::SystemTime::now() - Duration::from_secs(110)).unwrap();
        assert_eq!(quiet(&path, ran), ", the last output 110s ago");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(quiet(&path, ran), "");
    }

    #[tokio::test]
    async fn a_command_that_takes_longer_goes_on_and_can_be_waited_for() {
        let file = std::env::temp_dir().join(format!("emptiness-bash-{}-long", std::process::id()));
        let never = Cancel::new();
        let mut bash = Command::new("bash");
        bash.args(["-c", "echo one; sleep 2; echo two; exit 3"]);
        let wait = async |running: Running, patience_ms| match running
            .wait(sleep(Duration::from_millis(patience_ms)), &never)
            .await
            .unwrap()
        {
            Waited::For(output) => output,
            Waited::Cancelled(_) => panic!("nobody did"),
        };
        let mut out = run(bash, sleep(Duration::from_millis(900)), &file, &never).await.unwrap().unwrap();
        assert!(out.text.starts_with("one\n[not over after 1s: it goes on as "), "{}", out.text);
        assert!(out.result() == "running" && !out.failed());
        out = wait(out.rest.unwrap(), 10).await;
        assert!(out.text.starts_with("[not over after "), "what was shown is not shown again: {}", out.text);
        out = wait(out.rest.unwrap(), 20_000).await;
        assert!(out.text.starts_with("two\n[exit 3, ") && out.failed() && out.rest.is_none(), "{}", out.text);
    }

    #[tokio::test]
    async fn cancelling_returns_at_once() {
        let cancel = Cancel::new();
        let other = cancel.clone();
        let (out, ()) = tokio::join!(sh("c", "sleep 30", &cancel), async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            other.cancel();
        });
        assert!(out.is_none());
    }

    #[tokio::test]
    async fn a_long_output_keeps_its_ends() {
        let out = sh("d", "echo first; yes x | head -c 3000000; echo last", &Cancel::new()).await.unwrap();
        assert!(out.text.len() < SHOWN_BYTES as usize + 500);
        assert!(
            out.text.starts_with("first\n") && out.text.contains("bytes) left out") && out.text.contains("last\n[")
        );
        let out = sh("line", "printf 'first\\n%060000d\\nlast' 0", &Cancel::new()).await.unwrap();
        let left_out = format!("0\n[... {} bytes left out; all of it: ", 60_011 - SHOWN_BYTES);
        assert!(out.text.contains(&left_out), "{}", &out.text[16_000..16_200]);
    }

    /// The limit is in bytes, as the model is told. It stands for tokens, and a Chinese character takes more of them
    /// than a Latin one, as it takes more bytes.
    #[tokio::test]
    async fn chinese_is_cut_between_its_lines() {
        let line = "这一行是中文，用来看截断的地方。";
        let out = sh("chinese", &format!("yes {line} | head -n 1000"), &Cancel::new()).await.unwrap();
        assert!(out.text.len() < SHOWN_BYTES as usize + 500 && !out.text.contains('\u{fffd}'));
        let whole = |l: &&str| **l == *line;
        assert_eq!(out.text.lines().filter(whole).count(), out.text.lines().filter(|l| l.contains("中文")).count());
    }

    /// The model reads what is missing by the numbers of its lines.
    #[tokio::test]
    async fn what_is_left_out_is_named_by_its_lines() {
        let out = sh("lines", "seq 1 20000", &Cancel::new()).await.unwrap();
        let (first, rest) = out.text.split_once("\n[... lines ").unwrap();
        let (range, rest) = rest.split_once(" (").unwrap();
        let (from, to) = range.split_once(" to ").unwrap();
        let (from, to): (u32, u32) = (from.parse().unwrap(), to.parse().unwrap());
        assert_eq!(first.lines().last(), Some(&*(from - 1).to_string()));
        assert_eq!(rest.lines().nth(1), Some(&*(to + 1).to_string()));

        // The same in what was printed after the first part was shown.
        let path = std::env::temp_dir().join(format!("emptiness-bash-{}", std::process::id())).join("lines");
        let already = (1..=9000).map(|n: u32| n.to_string().len() as u64 + 1).sum();
        let text = read_shown(&path, already).unwrap().0;
        let from: u32 = text.split_once("[... lines ").unwrap().1.split_once(' ').unwrap().0.parse().unwrap();
        assert!(text.starts_with("9001\n") && text.contains(&format!("\n{}\n[... lines {from} ", from - 1)));
    }

    #[test]
    fn input_is_checked() {
        assert!(Input::parse(r#"{"command": "ls", "description": "list"}"#).is_ok());
        assert!(Input::parse(r#"{"command": "ls"#).is_err());
        assert!(Input::parse(r#"{"command": " ", "description": "none"}"#).is_err());
        assert_eq!(Input::parse(r#"{"command": "", "wait": 7}"#).unwrap().wait, Some(7));
        assert_eq!(Input::parse(r#"{"command": "", "stop": [7]}"#).unwrap().stop, [7]);
        assert!(Input::parse(r#"{"command": "", "stop": []}"#).is_err());
        assert!(Input::parse(r#"{"command": "ls", "timeout_s": 0}"#).is_err());
        assert!(Input::parse(r#"{"command": "ls", "timeout": 5}"#).is_err());
        assert_eq!(Input::parse(r#"{"command": "ls", "access": "full"}"#).unwrap().access, Some(Access::Full));
        assert!(Input::parse(r#"{"command": "ls", "access": "root"}"#).is_err());
    }
}
