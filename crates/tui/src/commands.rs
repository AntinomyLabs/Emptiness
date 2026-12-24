//! The commands that begin with a slash, and what they do.

mod models;
mod sandbox;

use std::io;
use std::path::Path;

use crossterm::terminal;
use emptiness_core::agent::from_harness;
use emptiness_core::picture;
use emptiness_core::session::{Past, home};
use emptiness_core::{Job, Mode, Session};

use crate::app::{App, KEYS, OnPick, Unfolded};
use crate::format::{ago, and_files, dollars, names, short, tilde};
use crate::host::{Host, no_session};
use crate::line::{Ink, Line};
use crate::menu::Item;
use crate::screen::Screen;
use crate::ui::Ui;
use crate::{clipboard, editor, guess, recap, settings};

use models::{change_effort, change_model, describe_retirement, log_in, log_out, see_sign_ins, tell_apart};
use sandbox::{change_sandbox, change_workspace, describe_projects, describe_sandbox};

pub use models::look_for_models;

pub const COMMANDS: [(&str, &str); 22] = [
    ("/new", "start a new session"),
    ("/resume", "go back to an earlier session"),
    ("/model", "choose the model"),
    ("/effort", "choose how much the model thinks"),
    ("/context", "see what fills the context; edit opens it"),
    ("/compact", "make the context shorter; say what matters"),
    ("/history", "read everything that happened in the session"),
    ("/copy", "copy the last answer"),
    ("/btw", "talk on the side, even while it works"),
    ("/recap", "say where things stand; off keeps it quiet"),
    ("/guess", "guess your next message; off ends it"),
    ("/mouse", "copy what you mark; again to end it"),
    ("/undo", "take back the last turn, files too"),
    ("/redo", "bring it back"),
    ("/jobs", "see and end what commands left running"),
    ("/workspace", "choose which folders can be changed"),
    ("/sandbox", "choose what commands may do"),
    ("/yolo", "no sandbox, no questions; again to end it"),
    ("/login", "sign in"),
    ("/logout", "remove the stored sign-in"),
    ("/help", "show commands and keys"),
    ("/quit", "leave; emptiness -c comes back"),
];

/// How many messages are printed again when a session is taken up.
const REPLAYED: usize = 50;

/// What people type out of habit.
pub const ALIASES: [(&str, &str); 3] = [("/exit", "/quit"), ("/clear", "/new"), ("/permissions", "/sandbox")];

/// Runs a command. Without anything after their name, many of them show a list to choose from.
pub async fn run(ui: &mut Ui, host: &mut Host, name: &str, rest: &str) -> io::Result<()> {
    ui.app.clear();
    ui.app.draw()?;
    match name {
        "/new" => {
            host.new_session()?;
            ui.app.sync(&host.agent);
            show_opening(ui, host);
        }
        "/resume" => resume_session(ui, host, rest)?,
        "/model" => change_model(ui, host, rest).await?,
        "/effort" => change_effort(ui, host, rest),
        "/context" if rest == "edit" => edit_context(ui, host)?,
        "/context" => show_context(ui, host),
        "/compact" => compact(ui, host, rest).await?,
        "/history" => show_history(ui, host)?,
        "/copy" => copy_answer(ui, host),
        "/btw" => ui.ask_beside(host.agent.on_the_side(), rest),
        "/recap" => look_back(ui, host, rest),
        "/guess" => switch_guess(ui, rest),
        "/mouse" => switch_mouse(ui, host)?,
        "/undo" | "/redo" => take_back(ui, host, name == "/redo"),
        "/jobs" => end_job(ui, host, rest).await,
        "/workspace" => change_workspace(ui, host, rest),
        "/sandbox" => change_sandbox(ui, host, rest),
        "/yolo" => {
            let on = host.agent.sandbox.mode == Mode::Yolo;
            change_sandbox(ui, host, if on { ui.before_yolo.name() } else { "yolo" });
        }
        "/login" => log_in(ui, host, rest).await?,
        "/logout" => log_out(ui, host, rest).await,
        _ => show_help(ui),
    }
    Ok(())
}

/// The first screen of a session.
pub fn show_opening(ui: &mut Ui, host: &Host) {
    let mut notes = vec![describe_sandbox(host)];
    notes.extend(describe_projects(host));
    if !see_sign_ins(ui, host).contains(&host.agent.model.provider) {
        notes.push(format!("Not signed in to {}. Type /login.", host.accounts.provider(&host.agent.model).name()));
    }
    notes.extend(describe_retirement(&host.agent.model));
    ui.app.show_opening(&tilde(&host.cwd), &notes);
}

/// Takes up a session. Unless the person `chose` the model, it keeps the one that answered there: another would have to
/// read all of it again.
pub fn take_up(ui: &mut Ui, host: &mut Host) {
    let chose = std::mem::take(&mut host.names_model);
    let signed_in = see_sign_ins(ui, host);
    let before = host.agent.answered_by().filter(|m| !chose && signed_in.contains(&m.provider));
    host.agent.model = before.unwrap_or(host.usual);
    ui.app.sync(&host.agent);
    show_session(ui, host);
    if host.agent.model.name() != host.usual.name() {
        let (old, new) = tell_apart(&host.agent.model, &host.usual);
        let text = format!("This conversation goes on with {old}, as before, and not with {new}. /model changes that.");
        ui.app.notice("model", &text);
    }
}

/// The end of what was said in a session.
fn show_session(ui: &mut Ui, host: &Host) {
    ui.app.replay(&host.agent.history(), REPLAYED);
    ui.app.fetch_images();
    if let Some(text) = describe_projects(host) {
        ui.app.notice("workspace", &text);
    }
    if let Some(text) = describe_retirement(&host.agent.model) {
        ui.app.notice("model", &text);
    }
}

/// Says where things stand, or whether that is to come by itself.
fn look_back(ui: &mut Ui, host: &Host, rest: &str) {
    match rest {
        "on" | "off" => {
            let before = std::mem::replace(&mut ui.recaps, rest == "on");
            recap::turn(ui.recaps);
            let text = if ui.recaps {
                "Comes after four minutes in which nothing happened."
            } else {
                "Comes only with /recap."
            };
            if ui.recaps == before { ui.app.notice("recap", text) } else { ui.app.note("recap", text) }
        }
        "" if host.agent.transcript().is_empty() => ui.app.notice("recap", "Nothing has been said yet."),
        "" => recap::ask(ui, host.agent.on_the_side(), true),
        _ => ui.app.notice("recap", "/recap, or /recap on or off"),
    }
}

/// Whether the model guesses after a turn what the person says next.
fn switch_guess(ui: &mut Ui, rest: &str) {
    let on = if rest.is_empty() { !guess::is_on() } else { rest == "on" };
    if !matches!(rest, "" | "on" | "off") {
        return ui.app.notice("guess", "/guess on or off");
    }
    let before = guess::is_on();
    guess::turn(on);
    if !on {
        ui.app.forget_guess();
    }
    let text = if on {
        "After a turn the model is asked what you may want to say next. Tab puts that into the input."
    } else {
        "The input stays empty after a turn."
    };
    if on == before { ui.app.notice("guess", text) } else { ui.app.note("guess", text) }
}

fn show_help(ui: &mut Ui) {
    let table = |rows: &[(&str, &str)]| -> String { rows.iter().map(|r| format!("{:<14}{}\n", r.0, r.1)).collect() };
    ui.app.notice("help", &format!("{}\n{}", table(&COMMANDS), table(&KEYS)));
}

/// Asks the person something between two turns. `None` when they would rather not say.
async fn ask(
    ui: &mut Ui,
    host: &mut Host,
    title: &str,
    text: &str,
    choices: &[(char, &str)],
) -> io::Result<Option<char>> {
    host.agent.cancel.reset();
    let (person, cancel) = (host.person.clone(), host.agent.cancel.clone());
    let question = async {
        tokio::select! {
            answer = person.choose(title, text, None, choices) => answer,
            _ = cancel.cancelled() => None,
        }
    };
    ui.drive(&mut host.feed, &cancel, question).await
}

/// Shows the sessions of this directory, or goes back to one.
fn resume_session(ui: &mut Ui, host: &mut Host, id: &str) -> io::Result<()> {
    let past = Session::past(&home(), &host.cwd);
    let name = |s: &Session| s.dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if let Some(chosen) = past.iter().find(|p| name(&p.session) == id) {
        let open = host.agent.transcript().path().starts_with(&chosen.session.dir);
        if !open && let Err(e) = host.open_session(chosen.session.clone()) {
            ui.app.notice("resume", &e.to_string());
            return Ok(());
        }
        ui.app.sync(&host.agent);
        take_up(ui, host);
        return Ok(());
    }
    if past.is_empty() {
        ui.app.notice("resume", &no_session(&Session::all(&home()), &host.cwd));
        return Ok(());
    }
    if !id.is_empty() {
        ui.app.notice("resume", "There is no such session in this folder.");
        return Ok(());
    }
    let here = host.agent.transcript().path().parent().map(Path::to_path_buf);
    let item = |p: &Past| {
        let title = if p.title.is_empty() { "(no title)" } else { &p.title };
        Item::new(ago(p.used), title, name(&p.session)).current(Some(&p.session.dir) == here.as_ref())
    };
    ui.app.show_picker("resume", past.iter().map(item).collect(), true, OnPick::RunCommand("/resume"));
    Ok(())
}

/// Has the model write a summary, which takes the place of most of the context.
async fn compact(ui: &mut Ui, host: &mut Host, focus: &str) -> io::Result<()> {
    ui.app.begin_summary();
    let cancel = host.agent.cancel.clone();
    let end = ui.drive(&mut host.feed, &cancel, host.agent.compact(focus)).await??;
    ui.app.end_work(&host.agent, end);
    Ok(())
}

/// Takes back a turn, or brings it again: what was said, and what it did to files.
fn take_back(ui: &mut Ui, host: &mut Host, again: bool) {
    let (label, outcome) = if again { ("redo", host.agent.redo()) } else { ("undo", host.agent.undo()) };
    let (turn, restored) = match outcome {
        Ok(Some(done)) => done,
        Ok(None) if again => return ui.app.notice(label, "Nothing was taken back."),
        Ok(None) => return ui.app.notice(label, "There is nothing to take back."),
        Err(e) => {
            return ui
                .app
                .notice(label, &format!("It did not work: something needed for it could not be read or written. {e}"));
        }
    };
    ui.app.sync(&host.agent);
    let said: String =
        picture::shown(&turn.message).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(60).collect();
    if turn.context.is_none() && turn.files.is_none() {
        let why = turn.unkept.unwrap_or_default();
        return ui.app.notice(label, &format!("“{said}” stays: nothing was kept from before it. {why}"));
    }
    let done = if again { "back" } else { "taken back" };
    let whole = turn.context.is_some() && turn.unkept.is_none() && restored.kept.is_empty();
    let part = if whole { "" } else { ", but not all of it" };
    ui.app.note(label, &format!("“{said}” is {done}{}{part}.", and_files(&restored.files)));
    let mut more = Vec::new();
    if turn.context.is_none() {
        more.push("What was said stays in the context, because the one before was not kept.".into());
    }
    if !restored.files.is_empty() {
        let when = if again { "after" } else { "before" };
        more.push(format!("These files are as they were {when} it:\n{}", names(&restored.files)));
    }
    if !restored.kept.is_empty() {
        more.push(format!(
            "These stay as they are: they were changed since, are older than that turn, or are too large.\n{}",
            names(&restored.kept)
        ));
    }
    if let Some(why) = &turn.unkept {
        more.push(format!("Other files it may have changed stay as they are. {why}"));
    }
    if !again {
        more.push("/redo brings it back.".into());
        if from_harness(&turn.message).is_none() {
            ui.app.set_draft(&turn.message);
        }
    }
    if !more.is_empty() {
        ui.app.explain(&more.join("\n"));
    }
}

/// Shows what commands have left running, or ends one of them.
async fn end_job(ui: &mut Ui, host: &mut Host, id: &str) {
    if !id.is_empty() && describe_jobs(host).iter().all(|job| job.0 != id) {
        return ui.app.notice("jobs", "That is not running any more.");
    }
    if let Ok(id) = id.parse() {
        let said = host.agent.stop_jobs(&[id]).await.join("\n");
        host.agent.note(&format!("the person ended a job: {said}"));
        ui.app.sync(&host.agent);
        return ui.app.note("jobs", &said);
    }
    let running = describe_jobs(host);
    let items: Vec<Item> = running.into_iter().map(|(id, name, command)| Item::new(name, command, id)).collect();
    if items.is_empty() {
        return ui.app.notice("jobs", "No command has left anything running.");
    }
    ui.app.show_picker("jobs: enter ends one", items, false, OnPick::RunCommand("/jobs"));
}

/// The number of each running job, with its name, and the command that left it.
fn describe_jobs(host: &mut Host) -> Vec<(String, String, String)> {
    let line = |job: &Job| job.command.trim().lines().next().unwrap_or_default().to_string();
    let heads = |job| Job::heads(job).map(move |p| (p.id.to_string(), p.to_string(), line(job)));
    host.agent.jobs().iter().flat_map(heads).collect()
}

/// Before the program is left: what becomes of the jobs. Returns whether to leave.
pub async fn leave_jobs(ui: &mut Ui, host: &mut Host) -> io::Result<bool> {
    let running: Vec<String> =
        describe_jobs(host).into_iter().map(|(_, name, line)| format!("{name}   {line}")).collect();
    if running.is_empty() {
        return Ok(true);
    }
    let choices = match running.len() {
        1 => [('e', "end it"), ('l', "leave it running")],
        _ => [('e', "end them"), ('l', "leave them running")],
    };
    ui.leaving = false;
    let answer = ask(ui, host, "still running", &running.join("\n"), &choices).await?;
    if answer == Some('e') {
        let ids: Vec<i32> = host.agent.jobs().iter().flat_map(Job::heads).map(|p| p.id).collect();
        host.agent.stop_jobs(&ids).await;
    }
    // Someone who wants to leave once more, or whose terminal is gone, is not asked again.
    Ok(answer.is_some() || ui.leaving)
}

/// The last answer as it was written, without the line breaks of the screen.
fn copy_answer(ui: &mut Ui, host: &Host) {
    let Some(answer) = host.agent.last_answer() else {
        return ui.app.notice("copy", "There is no answer yet.");
    };
    let said = match clipboard::copy(&answer) {
        Ok(()) => format!("Copied the last answer, {} characters.", answer.chars().count()),
        Err(e) => e.to_string(),
    };
    ui.app.notice("copy", &said);
}

/// Takes the mouse from the terminal, or gives it back. It is the same at the next start.
fn switch_mouse(ui: &mut Ui, host: &Host) -> io::Result<()> {
    let on = ui.app.screen.window.is_none();
    settings::set("mouse", if on { "on" } else { "off" });
    if !on {
        ui.app.give_mouse_back()?;
        ui.app.note("mouse", "The terminal has it again, and scrolls and marks as it does elsewhere.");
        return Ok(());
    }
    ui.app.screen.clear()?;
    ui.app.take_mouse();
    if host.agent.transcript().is_empty() {
        show_opening(ui, host);
    } else {
        show_session(ui, host);
    }
    ui.app.note("mouse", "Emptiness has it now.");
    ui.app.explain(
        "What you mark is copied when you let go. Two clicks mark a word, three a line, and the wheel scrolls.\n\
         One click opens or closes a thought, an output or a long message, chooses from a list, or puts the cursor in \
         the input.\n\
         The terminal still marks by itself while you hold Option, Shift or Fn. /mouse gives the mouse back to it.",
    );
    Ok(())
}

/// What takes the space: how much of each kind, the largest pieces, and how much of it came from the cache.
fn show_context(ui: &mut Ui, host: &Host) {
    let transcript = host.agent.transcript();
    let m = host.agent.meter();
    let mut parts = host.agent.parts();
    let total = parts.iter().map(|p| p.size).sum::<usize>().max(1);
    let row = |size: usize, kind: &str, text: &str| {
        let share = Line::of(format!("  {:>3}%  ", size * 100 / total), Ink::Full);
        share.with(format!("{:<11}", kind.to_uppercase()), Ink::Mute).with(text, Ink::Dim)
    };
    let size = format!("  {} / {} TOKENS, {} MESSAGES", short(m.context), short(m.window), transcript.items().len());
    let mut lines = vec![
        Line::of("■ CONTEXT", Ink::Full).with(size, Ink::Dim),
        Line::of(format!("  {}", tilde(transcript.path())), Ink::Dim),
    ];
    let mut kinds: Vec<(&str, usize, usize)> = Vec::new();
    for part in &parts {
        match kinds.iter_mut().find(|k| k.0 == part.kind) {
            Some(kind) => (kind.1, kind.2) = (kind.1 + part.size, kind.2 + 1),
            None => kinds.push((part.kind, part.size, 1)),
        }
    }
    kinds.sort_by_key(|k| std::cmp::Reverse(k.1));
    for (kind, size, count) in kinds {
        let tokens = m.context as usize * size / total;
        lines.push(row(size, kind, &format!("{count} of them, about {} tokens", short(tokens as u64))));
    }
    parts.sort_by_key(|p| std::cmp::Reverse(p.size));
    lines.extend([Line::new(), Line::of("  THE LARGEST", Ink::Mute)]);
    lines.extend(parts.iter().take(6).map(|p| row(p.size, p.kind, &p.text)));
    lines.push(Line::new());
    for (label, usage) in [("LAST ROUND", m.last), ("SESSION", m.usage)] {
        if let Some(rate) = usage.hit_rate() {
            let parts = [(usage.cache_read, "read"), (usage.cache_write, "written"), (usage.input, "not cached")];
            let parts = parts.map(|(n, what)| format!("{} {what}", short(n))).join(", ");
            let line = Line::of(format!("  CACHE {rate:>5.1}%  "), Ink::Full).with(format!("{label:<11}"), Ink::Mute);
            lines.push(line.with(parts, Ink::Dim));
        }
    }
    if m.refreshes > 0 {
        let text = format!("{} times during long commands, {}", m.refreshes, dollars(m.refresh_cost));
        lines.push(Line::of("  CACHE KEPT  ", Ink::Full).with(text, Ink::Dim));
    }
    let width = terminal::size().map_or(80, |s| s.0 as usize);
    ui.app.show(lines.into_iter().map(|l| l.cut(width)));
}

/// The whole session in the person's pager, with nothing folded.
fn show_history(ui: &mut Ui, host: &Host) -> io::Result<()> {
    let records = host.agent.history();
    if records.is_empty() {
        ui.app.notice("history", "Nothing has been said yet.");
        return Ok(());
    }
    let width = terminal::size()?.0 as usize;
    let screen = Screen::new(Vec::new(), ui.app.screen.theme, width);
    let mut app = App::new(screen, (width, 0), &host.agent);
    app.unfolded = Unfolded { thoughts: true, commands: true };
    app.replay(&records, usize::MAX);
    let text = app.into_text();
    if let Err(e) = ui.release(|| editor::page(&host.agent, &text))? {
        ui.app.notice("history", &e.to_string());
    }
    Ok(())
}

fn edit_context(ui: &mut Ui, host: &Host) -> io::Result<()> {
    let path = host.agent.transcript().path();
    if !path.exists() {
        ui.app.notice("context", "It is empty.");
    } else if let Err(e) = ui.release(|| editor::edit(&host.agent, path))? {
        ui.app.notice("context", &e.to_string());
    }
    Ok(())
}
