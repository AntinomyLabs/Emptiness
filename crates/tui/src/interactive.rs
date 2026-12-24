//! The session in the terminal: what the person does, and what follows from it.

use std::io::{self, IsTerminal};

use emptiness_core::session::home;
use emptiness_core::{End, bash};

use crate::app::Action;
use crate::host::Host;
use crate::options::Options;
use crate::ui::{Raw, Ui};
use crate::{commands, editor, ended, guess};

pub async fn interactive(mut host: Host, options: Options) -> Result<(), String> {
    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        return Err("this is not a terminal; use -p".into());
    }
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        bash::kill_running();
        Raw::leave();
        default(panic);
    }));
    let raw = Raw::enter().map_err(|e| e.to_string())?;
    let result = tokio::select! {
        result = run(&mut host, options) => result.map_err(|e| e.to_string()),
        _ = ended() => Ok(()),
    };
    // After an error nobody has decided about the commands that are running.
    if result.is_err() {
        bash::kill_running();
    }
    host.agent.leave_turn();
    drop(raw);
    result.and(host.agent.keep_cost().map_err(|e| e.to_string()))
}

async fn run(host: &mut Host, options: Options) -> io::Result<()> {
    let mut ui = Ui::new(&host.agent)?;
    ui.app.load_history(home().join("history.jsonl"));
    if options.resume {
        commands::take_up(&mut ui, host);
    } else {
        commands::show_opening(&mut ui, host);
    }
    commands::look_for_models(&mut ui, host);
    let mut message = Some(options.message).filter(|m| !m.trim().is_empty());
    if options.choose {
        // It is meant for the session that is chosen, so it waits in the input.
        message.take().iter().for_each(|text| ui.app.set_draft(text));
        commands::run(&mut ui, host, "/resume", "").await?;
    }
    loop {
        ui.aside = host.agent.on_the_side();
        let action = match message.take_if(|_| !ui.leaving) {
            _ if ui.leaving => Action::Quit,
            Some(text) => Action::Send(text),
            None => ui.next_action(host.agent.next_end()).await?,
        };
        match action {
            Action::Quit if commands::leave_jobs(&mut ui, host).await? => break,
            Action::Quit => {}
            Action::Send(text) => {
                let done = run_turn(&mut ui, host, &text).await?;
                message = waiting(host);
                if done && message.is_none() && guess::is_on() {
                    guess::ask(&mut ui, host.agent.on_the_side());
                }
            }
            Action::Run(command) => {
                run_command(&mut ui, host, &command).await?;
                message = waiting(host);
            }
            Action::Command(name, rest) => {
                commands::run(&mut ui, host, name, &rest).await?;
                message = waiting(host);
            }
            Action::Compose => {
                let draft = ui.app.draft();
                match ui.release(|| editor::compose(&host.agent, &draft))? {
                    Ok(text) => ui.app.set_draft(&text),
                    Err(e) => ui.app.notice("editor", &e.to_string()),
                }
            }
            Action::Suspend => ui.release(|| {
                // SAFETY: raise only sends a signal to this process, which stops here until it is continued.
                unsafe { libc::raise(libc::SIGTSTP) };
            })?,
        }
    }
    ui.app.clear();
    ui.app.draw()?;
    ui.app.screen.leave_window()?;
    if !host.agent.transcript().is_empty() {
        print!("To continue this session, run emptiness -c\r\n");
    }
    Ok(())
}

/// What was said too late for the turn, as when its last reply was being written, or while a command of the person ran.
fn waiting(host: &Host) -> Option<String> {
    Some(host.agent.inbox.take_all().join("\n\n")).filter(|m| !m.is_empty())
}

async fn run_command(ui: &mut Ui, host: &mut Host, command: &str) -> io::Result<()> {
    ui.app.begin_command(command);
    let cancel = host.agent.cancel.clone();
    let end = ui.drive(&mut host.feed, &cancel, host.agent.run_for_person(command)).await??;
    if end == End::Interrupted {
        ui.app.restore_queued();
    }
    ui.app.sync(&host.agent);
    ui.app.end_turn(end);
    Ok(())
}

/// Says whether the model has come to an end by itself.
async fn run_turn(ui: &mut Ui, host: &mut Host, text: &str) -> io::Result<bool> {
    ui.app.begin_turn(text);
    let cancel = host.agent.cancel.clone();
    let end = ui.drive(&mut host.feed, &cancel, host.agent.turn(text)).await??;
    if end == End::Interrupted {
        ui.app.restore_queued();
    }
    ui.app.sync(&host.agent);
    // After a failure the next request would most likely fail too.
    if matches!(end, End::Done | End::Interrupted) {
        ui.app.rest();
    }
    let done = end == End::Done;
    ui.app.end_turn(end);
    Ok(done)
}
