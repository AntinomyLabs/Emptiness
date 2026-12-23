//! One message, and the answer on the standard output.

use std::io::{self, Read};

use emptiness_core::{End, Event, agent, bash};

use crate::ended;
use crate::format::{advice, dollars, short};
use crate::host::Host;

pub async fn headless(mut host: Host, mut message: String) -> Result<(), String> {
    if message.is_empty() {
        io::stdin().read_to_string(&mut message).map_err(|e| e.to_string())?;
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
        let turn = std::pin::pin!(host.agent.turn(&message));
        tokio::select! {
            end = turn => end.map_err(|e| e.to_string())?,
            _ = ended() => return Err("interrupted".into()),
        }
    };
    // A command that the model waited for until the end, and did not mean to leave behind.
    bash::kill_running();
    while let Ok(event) = host.feed.events.try_recv() {
        if let Event::Declined(why) = event {
            eprintln!("[{why}]");
        }
    }
    match end {
        End::Done => {
            println!("{}", host.agent.last_answer().unwrap_or_default());
            let m = host.agent.meter();
            eprintln!("[{} rounds, {} tokens of context, {}]", m.round, short(m.context), dollars(m.cost));
            let running = host.agent.running();
            if !running.is_empty() {
                eprintln!("[still running: {running}]");
            }
            Ok(())
        }
        End::Interrupted => Err("interrupted".into()),
        End::Stopped { why, remedy } => {
            Err([why.as_str()].into_iter().chain(remedy.map(advice)).collect::<Vec<_>>().join("\n"))
        }
    }
}
