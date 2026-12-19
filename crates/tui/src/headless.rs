//! One message, and the answer on the standard output.

use std::io::{self, Read};

use emptiness_core::End;
use emptiness_core::transcript::{role, text_of};

use crate::ended;
use crate::format::{dollars, short};
use crate::host::Host;

pub async fn headless(mut host: Host, mut message: String) -> Result<(), String> {
    if message.is_empty() {
        io::stdin().read_to_string(&mut message).map_err(|e| e.to_string())?;
    }
    if message.trim().is_empty() {
        return Err("there is no message".into());
    }
    host.agent
        .note("nobody can answer you in this run, and it has one turn: decide for yourself, and finish the work.");
    let end = {
        let turn = std::pin::pin!(host.agent.turn(&message));
        tokio::select! {
            end = turn => end.map_err(|e| e.to_string())?,
            _ = ended() => return Err("interrupted".into()),
        }
    };
    let answer = host.agent.transcript().items().last().filter(|m| role(m) == "assistant").map(|m| text_of(m));
    match end {
        End::Done => {
            println!("{}", answer.unwrap_or_default());
            let m = host.agent.meter();
            eprintln!("[{} rounds, {} tokens of context, {}]", m.round, short(m.context), dollars(m.cost));
            let running = host.agent.running();
            if !running.is_empty() {
                eprintln!("[still running: {running}]");
            }
            Ok(())
        }
        End::Interrupted => Err("interrupted".into()),
        End::Stopped(why) => Err(why),
    }
}
