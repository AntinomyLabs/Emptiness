mod app;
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

use std::io::Write;
use std::process::ExitCode;

use emptiness_core::{bash, helpers, variables};
use tokio::signal::unix::{SignalKind, signal};

use headless::headless;
use host::Host;
use interactive::interactive;

fn main() -> ExitCode {
    let mut args = std::env::args();
    if let Some(run) = args.next().and_then(|name| helpers::called(&name)) {
        return help(run(&args.collect::<Vec<_>>()));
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
            let _ = writeln!(std::io::stdout(), "{done}"); // whoever reads it may have enough
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

fn fail(why: &str) -> ExitCode {
    eprintln!("emptiness: {why}");
    ExitCode::FAILURE
}

/// Resolves when the process is asked to end. The running command has to be ended with it.
async fn ended() {
    let on = |kind| signal(kind).expect("signal handlers can be installed");
    let (mut hangup, mut term, mut int) =
        (on(SignalKind::hangup()), on(SignalKind::terminate()), on(SignalKind::interrupt()));
    tokio::select! {
        _ = hangup.recv() => {}
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    bash::kill_running();
}
