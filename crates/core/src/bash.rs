//! The one tool. Output goes straight to a file, so a command that prints gigabytes costs this process nothing.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::Cancel;
use crate::sandbox::Access;

pub const DEFAULT_TIMEOUT_S: u64 = 120;
const MAX_TIMEOUT_S: u64 = 86_400;
/// How much of an output the model is shown. The middle of a longer one is left out.
const SHOWN_BYTES: u64 = 40_000;

/// The process groups of the commands that are running.
static RUNNING: Mutex<Vec<i32>> = Mutex::new(Vec::new());

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub command: String,
    #[serde(default)]
    pub description: String,
    pub timeout_s: Option<u64>,
    /// What the command needs beyond the sandbox, and why.
    pub access: Option<Access>,
    #[serde(default)]
    pub reason: String,
}

impl Input {
    /// Tool input streams in as it is written and arrives unchecked, so it is checked here.
    pub fn parse(json: &str) -> Result<Self, String> {
        let input: Self = serde_json::from_str(json).map_err(|e| format!("bash: {e}; the command was not run"))?;
        match input.timeout_s {
            Some(t) if !(1..=MAX_TIMEOUT_S).contains(&t) => {
                Err(format!("bash: timeout_s must be between 1 and {MAX_TIMEOUT_S}; the command was not run"))
            }
            _ => Ok(input),
        }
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

/// The tool as the model sees it. Every request begins with it: a change here costs each session its cache once.
pub fn spec() -> Value {
    json!({
        "name": "bash",
        "description": format!(
            "Run a command with bash -lc in the working directory. Returns stdout and stderr together, and the exit \
             code. The command and everything it started is killed after timeout_s seconds (default \
             {DEFAULT_TIMEOUT_S}). Start a job that should outlive the call detached, logging to a file: \
             nohup CMD > LOG 2>&1 &"
        ),
        "input_schema": {
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "timeout_s": {"type": "integer", "description": "the command is stopped after this many seconds"},
                "description": {
                    "type": "string",
                    "description": "what the command does, in a few plain words, in the person's language"
                },
                "access": {
                    "type": "string",
                    "enum": ["network", "full"],
                    "description": "only for a command that the sandbox would stop: network opens the network, full \
                                    runs it without a sandbox. The person is asked first."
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
    pub timed_out: bool,
    pub took: Duration,
}

/// Runs a command that is ready except for where its output goes. `None` when it was cancelled.
pub async fn run(
    mut command: Command,
    timeout_s: Option<u64>,
    out: &Path,
    cancel: &Cancel,
) -> io::Result<Option<Output>> {
    let timeout = Duration::from_secs(timeout_s.unwrap_or(DEFAULT_TIMEOUT_S));
    let started = Instant::now();
    let file = File::create(out)?;
    command.stdin(Stdio::null()).stdout(file.try_clone()?).stderr(file);
    // A session of its own: killing it takes everything the command started along, and nothing in it can write to the
    // terminal the interface is drawn on.
    // SAFETY: setsid is async-signal-safe and touches no memory of this process.
    unsafe {
        command.pre_exec(|| if libc::setsid() == -1 { Err(io::Error::last_os_error()) } else { Ok(()) });
    }
    let mut child = command.spawn()?;
    let group = Group::new(child.id());
    let (status, timed_out) = tokio::select! {
        status = child.wait() => (status?, false),
        _ = tokio::time::sleep(timeout) => {
            group.kill();
            (child.wait().await?, true)
        }
        _ = cancel.cancelled() => {
            group.kill();
            child.wait().await?;
            return Ok(None);
        }
    };
    let took = started.elapsed();
    let mut text = read_shown(out)?;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let code = status.code();
    text += &match (timed_out, code) {
        (true, _) => format!("[killed after {}s, with everything it started]", timeout.as_secs()),
        (_, Some(code)) => format!("[exit {code}, {:.1}s]", took.as_secs_f64()),
        (_, None) => format!("[ended by a signal, {:.1}s]", took.as_secs_f64()),
    };
    Ok(Some(Output { text, code, timed_out, took }))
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
        alive.iter().for_each(|process| unsafe { _ = libc::kill(*process, libc::SIGKILL) });
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The processes of a session, without those that have ended and were not waited for.
#[cfg(target_os = "linux")]
fn alive_in(session: i32) -> Vec<i32> {
    let number = |entry: std::fs::DirEntry| entry.file_name().to_str()?.parse::<i32>().ok();
    let here = |process: &i32| {
        // `7 (name) S 1 7 7 …`: how it is, its parent, its group and its session.
        let about = std::fs::read_to_string(format!("/proc/{process}/stat")).unwrap_or_default();
        let fields: Vec<&str> = about.rsplit(')').next().unwrap_or_default().split_whitespace().take(4).collect();
        matches!(fields[..], [state, _, _, of] if state != "Z" && of == session.to_string())
    };
    std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(number).filter(here).collect()
}

/// The processes of a session. The system has no list to ask for, but says of every number whether it is one; it does
/// not count those that have ended.
#[cfg(not(target_os = "linux"))]
fn alive_in(session: i32) -> Vec<i32> {
    // SAFETY: a plain system call.
    (1..100_000).filter(|process| unsafe { libc::getsid(*process) } == session).collect()
}

/// Ends every running command. Each has a session of its own, so none ends with this process: whoever ends the
/// process calls this first.
pub fn kill_running() {
    if let Ok(groups) = RUNNING.try_lock() {
        groups.iter().for_each(|g| kill(*g));
    }
}

/// The output as the model sees it: all of it, or its two ends and where the rest is.
fn read_shown(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    if size <= SHOWN_BYTES {
        let mut all = Vec::with_capacity(size as usize);
        file.read_to_end(&mut all)?;
        return Ok(String::from_utf8_lossy(&all).into_owned());
    }
    let half = SHOWN_BYTES / 2;
    let mut head = vec![0; half as usize];
    file.read_exact(&mut head)?;
    file.seek(SeekFrom::Start(size - half))?;
    let mut tail = Vec::with_capacity(half as usize);
    file.take(half).read_to_end(&mut tail)?;
    Ok(format!(
        "{}\n[... {} bytes left out; all of it: {} ...]\n{}",
        String::from_utf8_lossy(&head),
        size - 2 * half,
        path.display(),
        String::from_utf8_lossy(&tail)
    ))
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
    use super::*;

    async fn sh(name: &str, command: &str, timeout_s: Option<u64>, cancel: &Cancel) -> Option<Output> {
        let dir = std::env::temp_dir().join(format!("emptiness-bash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut bash = Command::new("bash");
        bash.args(["-c", command]).current_dir(&dir);
        run(bash, timeout_s, &dir.join(name), cancel).await.unwrap()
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
    async fn output_and_exit_code() {
        let out = sh("a", "echo out; echo err >&2; exit 3", None, &Cancel::new()).await.unwrap();
        assert_eq!(out.code, Some(3));
        assert!(out.text.starts_with("out\nerr\n[exit 3, "), "{}", out.text);
    }

    #[tokio::test]
    async fn a_timeout_kills_everything_the_command_started() {
        let started = Instant::now();
        let out = sh("b", "(sleep 30; echo late) & sleep 30", Some(1), &Cancel::new()).await.unwrap();
        assert!(out.timed_out && started.elapsed() < Duration::from_secs(5));
        assert!(out.text.ends_with("[killed after 1s, with everything it started]"));
    }

    /// Detached from the call, but not from its time limit: that is why the model is told what a timeout took along.
    #[tokio::test]
    async fn a_job_outlives_its_call_unless_the_call_runs_out_of_time() {
        let late = |name: &str| std::env::temp_dir().join(format!("emptiness-bash-{}/{name}", std::process::id()));
        let job = |name: &str| format!("nohup sh -c 'sleep 1.5; echo > {name}' > /dev/null 2>&1 &");
        let (ended, out) = (job("ended"), job("out") + " sleep 30");
        let never = Cancel::new();
        tokio::join!(sh("e", &ended, None, &never), sh("f", &out, Some(1), &never));
        assert!(!late("ended").exists(), "the call did not wait for its job");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(late("ended").exists() && !late("out").exists());
    }

    #[tokio::test]
    async fn a_timeout_kills_jobs_in_a_group_of_their_own() {
        let late = std::env::temp_dir().join(format!("emptiness-bash-{}/late", std::process::id()));
        // `timeout` makes one on Linux. The job starts others all the time, for longer than this test takes.
        let job = "sh -c 'for i in $(seq 50); do (sleep 1; echo > late) & sleep 0.2; done'";
        assert!(sh("g", &format!("set -m; {job} & wait"), Some(1), &Cancel::new()).await.unwrap().timed_out);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = std::fs::remove_file(&late); // the first may have been done by then
        tokio::time::sleep(Duration::from_millis(1300)).await;
        assert!(!late.exists());
    }

    #[tokio::test]
    async fn cancelling_returns_at_once() {
        let cancel = Cancel::new();
        let other = cancel.clone();
        let (out, ()) = tokio::join!(sh("c", "sleep 30", None, &cancel), async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            other.cancel();
        });
        assert!(out.is_none());
    }

    #[tokio::test]
    async fn a_long_output_keeps_its_ends() {
        let out = sh("d", "echo first; yes x | head -c 3000000; echo last", None, &Cancel::new()).await.unwrap();
        assert!(out.text.len() < 41_000);
        assert!(out.text.starts_with("first\n") && out.text.contains("bytes left out") && out.text.contains("last\n["));
    }

    #[test]
    fn input_is_checked() {
        assert!(Input::parse(r#"{"command": "ls", "description": "list"}"#).is_ok());
        assert!(Input::parse(r#"{"command": "ls"#).is_err());
        assert!(Input::parse(r#"{"command": "ls", "timeout_s": 0}"#).is_err());
        assert!(Input::parse(r#"{"command": "ls", "timeout": 5}"#).is_err());
        assert_eq!(Input::parse(r#"{"command": "ls", "access": "full"}"#).unwrap().access, Some(Access::Full));
        assert!(Input::parse(r#"{"command": "ls", "access": "root"}"#).is_err());
    }
}
