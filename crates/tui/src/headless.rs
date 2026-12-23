//! One message, and the answer on the standard output.

use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::FileTypeExt;
use std::time::Duration;

use emptiness_core::{End, Event, agent, bash};

use crate::format::{advice, dollars, seconds, short};
use crate::host::Host;
use crate::{ended, say};

/// How long to wait for the first of what comes beside a message. Whoever started this may have left a pipe open that
/// nobody writes to.
const PATIENCE: Duration = Duration::from_secs(3);

pub async fn headless(mut host: Host, mut message: String) -> Result<(), String> {
    if matches!(message.as_str(), "" | "-") {
        message = input()?;
    } else if is_given() {
        if comes_within(PATIENCE) {
            let more = input()?;
            if !more.trim().is_empty() {
                message += &format!("\n\n{more}");
            }
        } else {
            let waited = PATIENCE.as_secs();
            say(&format!("[nothing came through the pipe in {waited} seconds, so the message goes without it]"));
        }
    }
    if message.trim().is_empty() {
        return Err("there is no message".into());
    }
    host.agent.work_alone();
    let mut note = "nobody can answer you in this run, and it has one turn: decide for yourself, and finish the work. \
                    What a finished command has left running, such as a server, goes on when you are done. Only a \
                    command that is not over by then is ended."
        .to_string();
    if let Some(limit) = host.agent.time_limit() {
        let minutes = agent::minutes(limit);
        note += &format!(" The run may take {minutes} minutes in all. Then it is ended, as the work stands.");
    }
    host.agent.note(&note);
    let end = {
        let (mut turn, mut ended) = (std::pin::pin!(host.agent.turn(&message)), std::pin::pin!(ended()));
        loop {
            tokio::select! {
                end = &mut turn => break end.map_err(|e| e.to_string()),
                Some(event) = host.feed.events.recv() => tell(event),
                _ = &mut ended => break Err("interrupted".into()),
            }
        }
    };
    // A command that the model waited for until the end, and did not mean to leave behind.
    bash::kill_running();
    host.agent.leave_turn();
    while let Ok(event) = host.feed.events.try_recv() {
        tell(event);
    }
    match end? {
        End::Done => {
            print_out(&host.agent.last_answer().unwrap_or_default())?;
            let m = host.agent.meter();
            say(&format!("[{} rounds, {} tokens of context, {}]", m.round, short(m.context), dollars(m.cost)));
            let running = host.agent.running();
            if !running.is_empty() {
                say(&format!("[still running: {running}]"));
            }
            Ok(())
        }
        End::Interrupted => Err("interrupted".into()),
        End::Stopped { why, remedy } => {
            Err([why.as_str()].into_iter().chain(remedy.map(advice)).collect::<Vec<_>>().join("\n"))
        }
    }
}

/// What makes someone wait, or gives them another model than they asked for.
fn tell(event: Event) {
    match event {
        Event::Retrying { why, wait } => say(&format!("[retrying in {}: {why}]", seconds(wait).to_lowercase())),
        Event::Declined(why) => say(&format!("[{why}]")),
        _ => {}
    }
}

/// Prints what was asked for. Whoever reads it may have enough, but a full disk is a failure.
pub fn print_out(text: &str) -> Result<(), String> {
    match writeln!(io::stdout(), "{text}") {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(format!("the answer could not be written: {e}")),
        _ => Ok(()),
    }
}

/// All of the standard input. What a command prints there need not be UTF-8.
fn input() -> Result<String, String> {
    let mut bytes = Vec::new();
    io::stdin().read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Whether the standard input is a file or a pipe, which is a socket where some programs make it. A terminal or
/// `/dev/null` has nothing to say.
fn is_given() -> bool {
    let kind = || Some(File::from(io::stdin().as_fd().try_clone_to_owned().ok()?).metadata().ok()?.file_type());
    kind().is_some_and(|kind| kind.is_file() || kind.is_fifo() || kind.is_socket())
}

/// Waits until there is something to read, or nothing more will come.
fn comes_within(time: Duration) -> bool {
    let mut input = libc::pollfd { fd: libc::STDIN_FILENO, events: libc::POLLIN, revents: 0 };
    // SAFETY: it is one entry, and lives as long as the call.
    unsafe { libc::poll(&mut input, 1, time.as_millis() as i32) != 0 }
}
