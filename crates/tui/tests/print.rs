//! The program as a script starts it, with `-p`.

#[path = "../../core/tests/mock/mod.rs"]
mod mock;

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use emptiness_core::{Accounts, Agent, Mode, Model, Sandbox, Session};
use mock::{Answer, Mock, bash, now, say};
use serde_json::{Value, json};

const PROGRAM: &str = env!("CARGO_BIN_EXE_emptiness");

/// A folder of its own, with one to work in.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("emptiness-print-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("work")).unwrap();
    dir
}

/// The program in that folder, with nothing of the person who runs the tests.
fn program(name: &str, mock: &Mock) -> Command {
    let dir = folder(name);
    let mut program = Command::new(PROGRAM);
    program.args(["-p", "--yolo"]).current_dir(dir.join("work")).env_clear();
    program.env("PATH", std::env::var_os("PATH").unwrap()).env("HOME", &dir).env("EMPTINESS_HOME", dir.join("home"));
    program.env("ANTHROPIC_BASE_URL", &mock.url).env("ANTHROPIC_API_KEY", "test");
    program.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    program
}

fn says_done() -> Mock {
    Mock::start(Box::new(|_, _| now(vec![say("Done.")])))
}

/// What the program printed: the answer, and what stands beside it.
fn printed(out: &Output) -> (String, String) {
    (String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
}

/// What the person said in the last request.
fn asked(mock: &Mock) -> String {
    let requests = mock.requests.lock().unwrap();
    let said = requests.last().unwrap()["messages"][0]["content"][0]["text"].as_str().unwrap().to_string();
    said.split_once("</environment>\n\n").unwrap().1.into()
}

fn signal(child: &Child, signal: i32) {
    // SAFETY: a plain system call, about a process that was not waited for yet.
    unsafe { libc::kill(child.id() as i32, signal) };
}

#[test]
fn what_comes_through_a_pipe_is_added_to_the_message() {
    let mock = says_done();
    let run = |message: &[&str], input: Stdio| {
        let out = program("input", &mock).args(message).stdin(input).output().unwrap();
        assert_eq!(printed(&out).0, "Done.\n");
        (asked(&mock), printed(&out).1)
    };
    let piped = |text: &[u8]| {
        let (read, mut write) = std::io::pipe().unwrap();
        write.write_all(text).unwrap();
        Stdio::from(read)
    };
    let file = || {
        let path = folder("input-file").join("task.md");
        fs::write(&path, "a task\n").unwrap();
        Stdio::from(File::open(path).unwrap())
    };
    assert_eq!(run(&["review this"], piped(b"a diff\n")).0, "review this\n\na diff\n");
    assert_eq!(run(&["review this"], piped(b"caf\xe9")).0, "review this\n\ncaf\u{fffd}");
    assert_eq!(run(&["review this"], file()).0, "review this\n\na task\n");
    assert_eq!(run(&["-"], piped(b"a task")).0, "a task");
    assert_eq!(run(&[], file()).0, "a task\n", "as a benchmark gives it");
    for nothing in [Stdio::null(), piped(b"")] {
        let (said, beside) = run(&["review this"], nothing);
        assert_eq!((said.as_str(), beside.lines().count()), ("review this", 1), "it did not wait: {beside}");
    }
    // One that stays open, and that nobody writes to.
    let (read, _write) = std::io::pipe().unwrap();
    let (said, beside) = run(&["review this"], read.into());
    assert!(said == "review this" && beside.starts_with("[nothing came through the pipe in 3 seconds"), "{beside}");
}

#[test]
fn whoever_waits_hears_at_once_why() {
    let mock = Mock::start(Box::new(|n, _| match n {
        0 => Answer::Ends(vec![], json!({"stop_reason": "refusal", "stop_details": {"category": "cyber"}})),
        1 => Answer::Error(529, "Overloaded"),
        _ => Answer::Hang("Well"),
    }));
    let begun = Instant::now();
    let mut child = program("waits", &mock).arg("hi").spawn().unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines().map(Result::unwrap);
    assert!(lines.next().unwrap().starts_with("[declined by a safety classifier (cyber); "));
    assert_eq!(lines.next().unwrap(), "[retrying in 1s: Overloaded]");
    assert!(begun.elapsed() < Duration::from_secs(20), "not only when it is over");
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn a_signal_that_was_ignored_from_the_start_ends_nothing() {
    let script = |n, _: &Value| match n % 2 {
        0 => now(vec![bash("t1", "", "sleep 1.5")]),
        _ => now(vec![say("Done.")]),
    };
    for (ignored, sent) in [(true, libc::SIGHUP), (true, libc::SIGINT), (false, libc::SIGHUP), (false, libc::SIGINT)] {
        let mock = Mock::start(Box::new(script));
        let mut program = program("signal", &mock);
        let how = if ignored { libc::SIG_IGN } else { libc::SIG_DFL };
        // SAFETY: `signal` may be called between fork and exec.
        unsafe {
            program.pre_exec(move || {
                libc::signal(sent, how);
                Ok(())
            })
        };
        let mut child = program.arg("hi").spawn().unwrap();
        while mock.requests.lock().unwrap().is_empty() && child.try_wait().unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(10));
        }
        signal(&child, sent);
        let out = child.wait_with_output().unwrap();
        let (answer, beside) = printed(&out);
        assert_eq!((out.status.success(), answer == "Done.\n"), (ignored, ignored), "{sent}: {beside}");
        assert_eq!(beside == "emptiness: interrupted\n", !ignored, "{beside}");
    }
}

#[test]
fn what_a_run_did_until_it_was_ended_can_be_taken_back() {
    let mock = Mock::start(Box::new(|_, _| now(vec![bash("t1", "", "echo 2 > a; sleep 30")])));
    let mut program = program("ended", &mock);
    let work = fs::canonicalize(program.get_current_dir().unwrap()).unwrap();
    let (file, home) = (work.join("a"), work.with_file_name("home"));
    fs::write(&file, "1\n").unwrap();
    let mut child = program.arg("hi").spawn().unwrap();
    while fs::read_to_string(&file).unwrap() != "2\n" && child.try_wait().unwrap().is_none() {
        std::thread::sleep(Duration::from_millis(10));
    }
    signal(&child, libc::SIGTERM);
    assert_eq!(printed(&child.wait_with_output().unwrap()).1, "emptiness: interrupted\n");

    let session = Session::last(&home, &work).unwrap();
    let (sandbox, events) = (Sandbox::new(Mode::Yolo, &home, &work), tokio::sync::mpsc::unbounded_channel().0);
    let (accounts, model) = (Accounts::with(&home, Vec::new()), Model::find("opus").unwrap());
    let mut agent = Agent::new(accounts, session, model, "high", sandbox, events).unwrap();
    assert_eq!(agent.undo().unwrap().unwrap().1.files, [PathBuf::from("a")]);
    assert_eq!(fs::read_to_string(&file).unwrap(), "1\n");
}

#[test]
fn a_reader_that_has_gone_and_an_odd_argument_are_no_panic() {
    let mock = says_done();
    let mut child = program("gone", &mock).arg("hi").spawn().unwrap();
    drop((child.stdout.take(), child.stderr.take()));
    assert!(child.wait().unwrap().success());

    let odd = OsStr::from_bytes(b"caf\xe9.png");
    for name in ["emptiness", "look", "edit"] {
        let out = Command::new(PROGRAM).arg0(name).arg(odd).env_clear().output().unwrap();
        let beside = printed(&out).1;
        assert!(out.status.code() == Some(1) && beside.ends_with("caf\u{fffd}.png is not UTF-8\n"), "{name}: {beside}");
    }
}

#[test]
fn commands_find_a_home_that_was_given_as_a_relative_path() {
    let look = "cd / && ls \"$EMPTINESS_SESSION/transcript.json\" && command -v edit";
    let mock = Mock::start(Box::new(move |n, _| now(vec![if n == 0 { bash("t1", "", look) } else { say("Done.") }])));
    let out = program("relative", &mock).env("EMPTINESS_HOME", "home").arg("hi").output().unwrap();
    assert!(out.status.success());
    let requests = mock.requests.lock().unwrap()[1]["messages"].to_string();
    assert!(requests.contains("work/home/bin/edit") && requests.contains("[exit 0, "), "{requests}");
}
