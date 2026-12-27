mod app;
mod browser;
mod clipboard;
mod commands;
mod diff;
mod editor;
mod files;
mod format;
mod graphics;
mod guess;
mod headless;
mod highlight;
mod host;
mod images;
mod input;
mod interactive;
mod line;
mod markdown;
mod menu;
mod motion;
mod opening;
mod options;
mod recap;
mod screen;
mod settings;
mod tail;
mod theme;
mod thumbnail;
mod ui;
mod window;

use std::ffi::OsString;
use std::io::{self, ErrorKind, Write};
use std::process::ExitCode;

use emptiness_core::{bash, helpers, variables};
use tokio::signal::unix::{SignalKind, signal};

use headless::headless;
use host::Host;
use interactive::interactive;

fn main() -> ExitCode {
    let name = std::env::args_os().next().unwrap_or_default();
    if let Some(run) = helpers::called(&name.to_string_lossy()) {
        return help(arguments().and_then(|args| run(&args)));
    }
    // SAFETY: there is no other thread yet.
    unsafe { variables::hide_sign_ins() };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
    let result = runtime.map_err(|e| e.to_string()).and_then(|runtime| {
        let result = runtime.block_on(async {
            let Some(options) = options::parse().await? else { return Ok(()) };
            let host = Host::new(&options)?;
            if options.print { headless(host, options.message).await } else { interactive(host, options).await }
        });
        runtime.shutdown_background(); // the thread that reads keys may be waiting for one
        result
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => fail(&why),
    }
}

/// What this program has done under another name, for a command of the model.
fn help(outcome: Result<String, String>) -> ExitCode {
    match outcome {
        Ok(done) => {
            let _ = writeln!(io::stdout(), "{done}"); // whoever reads it may have enough
            ExitCode::SUCCESS
        }
        Err(why) => {
            say(&why);
            ExitCode::FAILURE
        }
    }
}

fn fail(why: &str) -> ExitCode {
    say(&format!("emptiness: {why}"));
    ExitCode::FAILURE
}

/// A line beside the answer, on the standard error. Nobody may be there to read it.
fn say(text: &str) {
    let _ = writeln!(io::stderr(), "{text}");
}

/// What follows the name of the program.
fn arguments() -> Result<Vec<String>, String> {
    let text = |arg: OsString| arg.into_string().map_err(|arg| format!("{} is not UTF-8", arg.display()));
    std::env::args_os().skip(1).map(text).collect()
}

/// Resolves when the process is asked to end. The running command has to be ended with it.
async fn ended() {
    tokio::select! {
        _ = asked(SignalKind::hangup()) => {}
        _ = asked(SignalKind::terminate()) => {}
        _ = asked(SignalKind::interrupt()) => {}
    }
    bash::kill_running();
}

/// Resolves with a signal. Never if it was ignored from the start, as after `nohup`: then it is not meant for this one.
async fn asked(kind: SignalKind) {
    // SAFETY: all zeros is a valid `sigaction`, and without a new one the call only fills it in.
    let before = unsafe {
        let mut before: libc::sigaction = std::mem::zeroed();
        libc::sigaction(kind.as_raw_value(), std::ptr::null(), &mut before);
        before.sa_sigaction
    };
    if before == libc::SIG_IGN {
        return std::future::pending().await;
    }
    signal(kind).expect("signal handlers can be installed").recv().await;
}

/// Prints what was asked for. Whoever reads it may have enough, but a full disk is a failure.
pub fn print_out(text: &str) -> Result<(), String> {
    match writeln!(io::stdout(), "{text}") {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(format!("the answer could not be written: {e}")),
        _ => Ok(()),
    }
}
