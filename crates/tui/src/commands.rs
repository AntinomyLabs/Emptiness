//! The commands that begin with a slash, and what they do.

use std::io::{self, Stdout};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossterm::terminal;
use emptiness_core::agent::{WORTH_A_WORD, from_harness};
use emptiness_core::picture;
use emptiness_core::provider::{Provider, old};
use emptiness_core::sandbox::projects;
use emptiness_core::session::{Past, home};
use emptiness_core::{EFFORTS, End, Job, Mode, Model, Search, Session, models};
use futures_util::future::join_all;

use crate::app::{App, KEYS, OnPick, Unfolded};
use crate::format::{ago, dollars, names, program_name, short, tilde};
use crate::host::{Host, no_session};
use crate::line::{Ink, Line};
use crate::menu::Item;
use crate::options::{ask_for_models, pick_effort, pick_mode, pick_model};
use crate::screen::Screen;
use crate::ui::Ui;
use crate::{clipboard, editor, files, guess, recap, settings};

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
        "/login" => match find_provider(host, rest) {
            Some(provider) => sign_in(ui, host, &*provider).await?,
            None => list_providers(ui, host, "/login"),
        },
        "/logout" => match find_provider(host, rest) {
            Some(provider) => {
                let (Ok(said) | Err(said)) = host.accounts.sign_out(&*provider).await;
                ui.app.notice("sign-in", &said);
            }
            None => list_providers(ui, host, "/logout"),
        },
        _ => show_help(ui),
    }
    Ok(())
}

/// The first screen of a session.
pub fn show_opening(ui: &mut Ui, host: &Host) {
    let mut notes = vec![describe_sandbox(host)];
    notes.extend(describe_projects(host));
    let provider = host.accounts.provider(&host.agent.model);
    if host.accounts.source(&*provider).is_none() {
        notes.push(format!("Not signed in to {}. Type /login.", provider.name()));
    }
    notes.extend(describe_retirement(&host.agent.model));
    ui.app.show_opening(&tilde(&host.cwd), &notes);
}

fn describe_retirement(model: &Model) -> Option<String> {
    Some(format!("{} goes out of service on {}. /model has others.", model.id, model.retires?))
}

/// Looks for new models beside everything else, once a day. Says so if that was the end of the one in use.
pub fn look_for_models(ui: &mut Ui, host: &Host) {
    if old(&home()) {
        let (accounts, model) = (host.accounts.clone(), host.agent.model);
        ui.beside(async move {
            ask_for_models(&accounts).await;
            let now = Model::find(model.id).filter(|now| now.retires != model.retires);
            move |app: &mut App<Stdout>| {
                if let Some(text) = now.as_ref().and_then(describe_retirement) {
                    app.notice("model", &text);
                }
            }
        });
    }
}

/// Goes on with a session: the end of what was said in it.
pub fn show_session(ui: &mut Ui, host: &Host) {
    ui.app.replay(&host.agent.history(), REPLAYED);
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
            ui.recaps = rest == "on";
            recap::turn(ui.recaps);
            let text = if ui.recaps {
                "Comes after four minutes in which nothing happened."
            } else {
                "Comes only with /recap."
            };
            ui.app.notice("recap", text);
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
    guess::turn(on);
    if !on {
        ui.app.forget_guess();
    }
    let text = if on {
        "After a turn the model is asked what you may want to say next. Tab puts that into the input."
    } else {
        "The input stays empty after a turn."
    };
    ui.app.notice("guess", text);
}

fn show_help(ui: &mut Ui) {
    let table = |rows: &[(&str, &str)]| -> String { rows.iter().map(|r| format!("{:<14}{}\n", r.0, r.1)).collect() };
    ui.app.notice("help", &format!("{}\n{}", table(&COMMANDS), table(&KEYS)));
}

async fn change_model(ui: &mut Ui, host: &mut Host, name: &str) -> io::Result<()> {
    if name.is_empty() {
        let used = host.agent.model.id;
        let items = move || {
            let item = |m: &Model| Item::new(m.id, price(m), m.id).current(m.id == used);
            models().iter().map(item).collect()
        };
        ui.app.show_picker("model", items(), true, OnPick::RunCommand("/model"));
        // There may be others by now.
        let accounts = host.accounts.clone();
        ui.beside(async move {
            let silent = ask_for_models(&accounts).await;
            move |app: &mut App<Stdout>| {
                if app.renew_picker("model", items()) && !silent.is_empty() {
                    app.notice("model", &format!("The list may be an older one.\n{}", silent.join("\n")));
                }
            }
        });
        return Ok(());
    }
    let picked = match Model::find(name) {
        Some(model) => Some(Ok(model)),
        None => ask_for_model(ui, host, name).await?,
    };
    match picked {
        Some(Ok(model)) => use_model(ui, host, model),
        Some(Err(why)) => ui.app.notice("model", &why),
        None => return Ok(()),
    }
    let provider = host.accounts.provider(&host.agent.model);
    if host.accounts.source(&*provider).is_none() {
        sign_in(ui, host, &*provider).await?;
    }
    Ok(())
}

/// Looks for a model that is not known yet. `None` when the person did not want to wait.
async fn ask_for_model(ui: &mut Ui, host: &mut Host, name: &str) -> io::Result<Option<Result<Model, String>>> {
    let cancel = host.agent.cancel.clone();
    cancel.reset();
    ui.app.begin_wait("ASKING FOR MODELS");
    let asked = async {
        tokio::select! {
            picked = pick_model(name, &host.accounts) => Some(picked),
            _ = cancel.cancelled() => None,
        }
    };
    let picked = ui.drive(&mut host.feed, &cancel, asked).await?;
    if !matches!(picked, Some(Ok(_))) {
        ui.app.restore_queued(); // it was meant for the new model, so no other gets it
    }
    ui.app.end_turn(if picked.is_some() { End::Done } else { End::Interrupted });
    Ok(picked)
}

fn use_model(ui: &mut Ui, host: &mut Host, model: Model) {
    host.agent.model = model;
    settings::set("model", model.id);
    ui.app.sync(&host.agent);
}

fn price(m: &Model) -> String {
    let end = m.retires.map_or_else(String::new, |day| format!("; out of service on {day}"));
    if !m.has_price() {
        return format!("price not known here, so its costs are not counted{end}");
    }
    let peak = if m.peak_hours.is_empty() { "" } else { "; twice that at peak hours" };
    let long = m.long_from.map_or_else(String::new, |most| format!("; more with over {} of context", short(most)));
    format!("{} in, {} out per million tokens{peak}{long}{end}", dollars(m.input), dollars(m.output))
}

fn change_effort(ui: &mut Ui, host: &mut Host, level: &str) {
    let model = &host.agent.model;
    if level.is_empty() {
        let notes = ["for simple tasks", "for most tasks", "thinks longer", "for hard tasks", "slow and expensive"];
        let levels = EFFORTS.iter().zip(notes).filter(|(level, _)| model.efforts.contains(level));
        let now = model.effort(&host.agent.effort);
        let default = |level| if level == model.default_effort { "; the default" } else { "" };
        let items = levels
            .map(|(&level, note)| Item::new(level, format!("{note}{}", default(level)), level).current(level == now));
        return ui.app.show_picker("effort", items.collect(), false, OnPick::RunCommand("/effort"));
    }
    match pick_effort(level, model.efforts) {
        Ok(effort) => {
            let changed = model.effort(&host.agent.effort) != effort;
            let price = price_of_new_effort(model, host.agent.meter().context).filter(|_| changed);
            settings::set("effort", &effort);
            host.agent.effort = effort;
            ui.app.sync(&host.agent);
            if let Some(price) = price {
                ui.app.notice("effort", &price);
            }
        }
        Err(why) => ui.app.notice("effort", &why),
    }
}

/// What a change costs where it makes the cache useless.
fn price_of_new_effort(model: &Model, context: u64) -> Option<String> {
    let (read, write) = model.cache_cost(context);
    (!model.effort_inside && context >= WORTH_A_WORD).then(|| {
        format!(
            "This model reads the effort at the beginning of a conversation, so the cache is probably lost: the next \
             request may pay for all {} tokens again, about {} more.",
            short(context),
            dollars(write - read)
        )
    })
}

async fn sign_in(ui: &mut Ui, host: &mut Host, provider: &dyn Provider) -> io::Result<()> {
    let cancel = host.agent.cancel.clone();
    ui.app.begin_wait("SIGNING IN");
    let outcome = ui.drive(&mut host.feed, &cancel, host.accounts.sign_in(provider, &host.person)).await?;
    ui.app.end_turn(End::Done);
    if let Some(Ok(said) | Err(said)) = &outcome {
        ui.app.notice("sign-in", said);
    }
    // Whoever signs in for the first time wants to use it.
    let signed_in = |p: &dyn Provider| host.accounts.source(p).is_some();
    if signed_in(provider)
        && !signed_in(&*host.accounts.provider(&host.agent.model))
        && let Some(first) = models().into_iter().find(|m| m.provider == provider.id())
    {
        use_model(ui, host, first);
    }
    Ok(())
}

fn find_provider(host: &Host, name: &str) -> Option<Arc<dyn Provider>> {
    host.accounts.providers().iter().find(|p| p.id().eq_ignore_ascii_case(name)).cloned()
}

fn list_providers(ui: &mut Ui, host: &Host, command: &'static str) {
    let item = |p: &Arc<dyn Provider>| {
        let source = host.accounts.source(&**p).unwrap_or("not signed in".into());
        Item::new(p.name(), source, p.id()).current(p.id() == host.agent.model.provider)
    };
    let mut items: Vec<Item> = host.accounts.providers().iter().map(item).collect();
    ui.app.show_picker(&command[1..], items.clone(), false, OnPick::RunCommand(command));
    let accounts = host.accounts.clone();
    ui.beside(async move {
        let left = join_all(accounts.providers().iter().map(|p| accounts.balance(&**p))).await;
        for (item, left) in items.iter_mut().zip(left) {
            item.note.extend(left.map(|left| format!("; {left}")));
        }
        move |app: &mut App<Stdout>| {
            app.renew_picker(&command[1..], items);
        }
    });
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
        show_session(ui, host);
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
    if end == End::Interrupted {
        ui.app.restore_queued();
    }
    ui.app.sync(&host.agent);
    ui.app.end_turn(end);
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
    let mut text = format!("“{said}” is {}.", if again { "back" } else { "taken back" });
    if turn.context.is_none() {
        text += " What was said stays in the context, because the one before was not kept.";
    }
    if !restored.files.is_empty() {
        text += &format!(
            " These files are as they were {} it:\n{}",
            if again { "after" } else { "before" },
            names(&restored.files)
        );
    }
    if !restored.kept.is_empty() {
        text += &format!(
            "\nThese stay as they are: they were changed since, are older than that turn, or are too large.\n{}",
            names(&restored.kept)
        );
    }
    if let Some(why) = &turn.unkept {
        text += &format!("\nOther files it may have changed stay as they are. {why}");
    }
    if !again {
        text += "\n/redo brings it back.";
        if from_harness(&turn.message).is_none() {
            ui.app.set_draft(&turn.message);
        }
    }
    ui.app.notice(label, &text);
}

/// Shows what commands have left running, or ends one of them.
async fn end_job(ui: &mut Ui, host: &mut Host, id: &str) {
    if let Ok(id) = id.parse() {
        let said = host.agent.stop_jobs(&[id]).await.join("\n");
        host.agent.note(&format!("the person ended a job: {said}"));
        ui.app.sync(&host.agent);
        return ui.app.notice("jobs", &said);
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
    host.agent.cancel.reset();
    let (person, cancel) = (host.person.clone(), host.agent.cancel.clone());
    let running = running.join("\n");
    let question = async {
        tokio::select! {
            answer = person.choose("still running", &running, None, &choices) => answer,
            _ = cancel.cancelled() => None,
        }
    };
    let answer = ui.drive(&mut host.feed, &cancel, question).await?;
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
        ui.app.notice("mouse", "The terminal has the mouse again: it scrolls and marks as it does elsewhere.");
        return Ok(());
    }
    ui.app.screen.clear()?;
    ui.app.take_mouse();
    if host.agent.transcript().is_empty() {
        show_opening(ui, host);
    } else {
        show_session(ui, host);
    }
    ui.app.notice(
        "mouse",
        "What you mark is copied when you let go. Two clicks mark a word, three a line, and the wheel scrolls.\n\
         One click opens or closes a thought, an output or a long message, chooses from a list, or puts the cursor in \
         the input.\n\
         The terminal still marks by itself while you hold Option, Shift or Fn. /mouse gives the mouse back to it.",
    );
    Ok(())
}

/// Shows the folders commands may write in, adds one or takes one back.
fn change_workspace(ui: &mut Ui, host: &mut Host, rest: &str) {
    let (what, dir) = rest.split_once(' ').unwrap_or((rest, ""));
    let dir = dir.trim();
    let path = files::expand(dir, &host.cwd);
    let said = match what {
        "add" if dir.is_empty() => return ui.app.set_draft("/workspace add ~/"),
        "add" => host.agent.sandbox.add(&path).map(|d| format!("Commands can now write in {}.", tilde(&d))),
        "remove" if !dir.is_empty() => {
            host.agent.sandbox.remove(&path).map(|d| format!("Commands can no longer write in {}.", tilde(&d)))
        }
        "" => {
            let folders = host.agent.sandbox.workspace();
            let project = folders.first().filter(|d| host.cwd.starts_with(d) || canonical(&host.cwd).starts_with(d));
            let mut items: Vec<Item> = folders
                .iter()
                .map(|d| {
                    let name = tilde(d);
                    if Some(d) == project {
                        return Item::new(name, "this project", "");
                    }
                    let value = format!("remove {}", d.display());
                    Item::new(name, "added; enter removes it", value)
                })
                .collect();
            items.push(Item::new("Add a folder", "for as long as the program runs", "add"));
            return ui.app.show_picker("workspace", items, false, OnPick::RunCommand("/workspace"));
        }
        _ => Err("/workspace add DIR\n/workspace remove DIR".into()),
    };
    ui.app.notice("workspace", &said.unwrap_or_else(|why| why));
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Lets the person choose what holds the commands, or changes it.
fn change_sandbox(ui: &mut Ui, host: &mut Host, rest: &str) {
    let words: Vec<&str> = rest.split_whitespace().collect();
    match words.as_slice() {
        [] => {
            let (mode, network) = (host.agent.sandbox.mode, host.agent.sandbox.network);
            let item = |(name, m): (&str, Mode)| {
                let note = match m {
                    Mode::Workspace => "changes files in the workspace, asks about the rest",
                    Mode::ReadOnly => "reads files, changes nothing",
                    Mode::Yolo => "no sandbox and no questions: commands can do anything you can",
                };
                let item = Item::new(name, note, name).current(m == mode);
                if m == Mode::Yolo { item.ink(Ink::Danger) } else { item }
            };
            let mut items: Vec<Item> = Mode::ALL.into_iter().map(item).collect();
            if mode != Mode::Yolo {
                items.push(if network {
                    Item::new("network off", "ask before commands go online", "network off")
                } else {
                    Item::new("network on", "let commands go online without asking", "network on").ink(Ink::Caution)
                });
                items.push(if host.agent.sandbox.search == Search::On {
                    Item::new("search off", "ask before the model searches the web", "search off")
                } else {
                    Item::new("search on", "let the model search the web without asking", "search on")
                });
                let names: Vec<String> = host.agent.sandbox.outside.iter().map(|p| program_name(p)).collect();
                if !names.is_empty() {
                    let note = format!("{} runs in the sandbox again", names.join(", "));
                    items.push(Item::new("programs in", note, "programs in"));
                }
            }
            return ui.app.show_picker("sandbox", items, false, OnPick::RunCommand("/sandbox"));
        }
        ["network", "on"] => host.agent.sandbox.network = true,
        ["network", "off"] => host.agent.sandbox.network = false,
        ["search", "on"] => host.agent.sandbox.search = Search::On,
        ["search", "off"] => host.agent.sandbox.search = Search::Ask,
        ["programs", "in"] => host.agent.sandbox.outside.clear(),
        [name] if Mode::find(name).is_some() => match pick_mode(Some(name)) {
            Ok(mode) => {
                let before = std::mem::replace(&mut host.agent.sandbox.mode, mode);
                if before != Mode::Yolo {
                    ui.before_yolo = before;
                }
            }
            Err(why) => return ui.app.notice("sandbox", &why),
        },
        _ => {
            return ui.app.notice(
                "sandbox",
                "/sandbox read-only, workspace or yolo\n/sandbox network on or off\n/sandbox search on or off",
            );
        }
    }
    ui.app.sync(&host.agent);
    ui.app.notice("sandbox", &describe_sandbox(host));
}

/// What commands may do, in a sentence or two for the person.
fn describe_sandbox(host: &Host) -> String {
    let mut limits = describe_limits(host);
    if host.agent.sandbox.search == Search::On && host.agent.sandbox.mode != Mode::Yolo {
        limits += " The model can search the web.";
    }
    let outside: Vec<String> = host.agent.sandbox.outside.iter().map(|p| program_name(p)).collect();
    if host.agent.sandbox.mode == Mode::Yolo || outside.is_empty() {
        return limits;
    }
    format!("{limits} {} runs outside the sandbox.", outside.join(", "))
}

/// In a folder full of projects the limits are wider than someone may expect.
fn describe_projects(host: &Host) -> Option<String> {
    let count = if host.cwd.join(".git").exists() { 0 } else { projects(&host.cwd).len() };
    (count > 1 && host.agent.sandbox.mode != Mode::ReadOnly).then(|| {
        format!(
            "This folder holds {count} repositories, and commands may change all of them. /undo covers only those a \
             command names. To keep to one project, start in its folder."
        )
    })
}

fn describe_limits(host: &Host) -> String {
    let sandbox = &host.agent.sandbox;
    let here = canonical(&host.cwd);
    let folders = sandbox.workspace();
    let network = if sandbox.network { "The network is open." } else { "Asks before using the network" };
    match (sandbox.mode, folders.as_slice()) {
        (Mode::Yolo, _) => {
            "YOLO: there is no sandbox, and nothing is asked. Commands can do anything you can. /yolo ends it.".into()
        }
        (Mode::ReadOnly, _) if sandbox.network => "Reads files and changes nothing. The network is open.".into(),
        (Mode::ReadOnly, _) => "Reads files and changes nothing. /sandbox workspace allows edits.".into(),
        (Mode::Workspace, []) => {
            "This is your home directory, so nothing in it can be changed. Start in a project folder, or open one with \
             /workspace add DIR."
                .into()
        }
        (Mode::Workspace, all) => {
            let names: Vec<String> =
                all.iter().map(|d| if *d == here { "this folder".into() } else { tilde(d) }).collect();
            let ask =
                if sandbox.network { "Asks before changing anything else." } else { "or changing anything else." };
            format!("Edits files in {}. {network} {ask}", names.join(", "))
        }
    }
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
    ui.app.print(lines.into_iter().map(|l| l.cut(width)));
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
