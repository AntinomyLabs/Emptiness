//! The commands that begin with a slash, and what they do.

use std::io::{self, Stdout};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossterm::terminal;
use emptiness_core::agent::{Loss, WORTH_A_WORD, from_harness};
use emptiness_core::picture;
use emptiness_core::provider::{Provider, old};
use emptiness_core::sandbox::projects;
use emptiness_core::session::{Past, home};
use emptiness_core::{EFFORTS, End, Job, Mode, Model, Session, models};
use futures_util::future::join_all;

use crate::app::{App, KEYS, OnPick, Unfolded};
use crate::format::{ago, and_files, dollars, names, program_name, short, tilde};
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
        "/login" => match find_provider(host, rest) {
            Some(provider) => {
                if sign_in(ui, host, &*provider).await? {
                    use_first_of(ui, host, &*provider);
                }
            }
            None => list_providers(ui, host, "/login"),
        },
        "/logout" => match find_provider(host, rest) {
            Some(provider) => {
                match host.accounts.sign_out(&*provider).await {
                    Ok(said) => ui.app.note("sign-in", &format!("{}: {said}", provider.name())),
                    Err(why) => ui.app.notice("sign-in", &why),
                }
                see_sign_ins(ui, host);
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
    if !see_sign_ins(ui, host).contains(&host.agent.model.provider) {
        notes.push(format!("Not signed in to {}. Type /login.", host.accounts.provider(&host.agent.model).name()));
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
            let now = Model::find(&model.name()).filter(|now| now.retires != model.retires);
            move |app: &mut App<Stdout>| {
                if let Some(text) = now.as_ref().and_then(describe_retirement) {
                    app.notice("model", &text);
                }
            }
        });
    }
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

async fn change_model(ui: &mut Ui, host: &mut Host, name: &str) -> io::Result<()> {
    if name.is_empty() {
        let used = host.agent.model.name();
        let there = see_sign_ins(ui, host);
        let names: Vec<_> = host.accounts.providers().iter().map(|p| (p.id(), p.name())).collect();
        let items = move || list_models(&names, &there, &used);
        ui.app.show_picker("model", items(), true, OnPick::RunCommand("/model"));
        ui.app.note_on_picker("dollars per million tokens");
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
    let model = match picked {
        Some(Ok(model)) => model,
        Some(Err(why)) => {
            ui.app.notice("model", &why);
            return Ok(());
        }
        None => return Ok(()),
    };
    let answer = confirm_model(ui, host, &model).await?;
    let anew = answer == Some('s');
    let goes = anew || answer == Some('y');
    // Without a sign-in nothing could be asked of it, now or at the next start.
    let provider = host.accounts.provider(&model);
    let ready = goes && (host.accounts.source(&*provider).is_some() || sign_in(ui, host, &*provider).await?);
    if anew || !ready {
        ui.app.restore_queued(); // typed while the model was looked for, and meant for it
    }
    if !ready {
        return Ok(());
    }
    if anew {
        host.new_session()?;
    }
    use_model(ui, host, model);
    if anew {
        show_opening(ui, host);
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
    ui.app.end_turn(End::Done);
    Ok(picked)
}

/// The models by their providers, those with a sign-in first.
fn list_models(names: &[(&str, &str)], there: &[&str], used: &str) -> Vec<Item> {
    let mut models = models();
    models.sort_by_key(|m| !there.contains(&m.provider));
    let item = |m: &Model| {
        let provider = names.iter().find(|name| name.0 == m.provider).map_or(m.provider, |name| name.1);
        let note = if there.contains(&m.provider) { "" } else { "not signed in" };
        Item::new(m.id, price(m), m.name()).current(m.name() == used).under(provider, note)
    };
    models.iter().map(item).collect()
}

/// Looks up who there is a sign-in for. With several of them the status line says which one it is.
fn see_sign_ins(ui: &mut Ui, host: &Host) -> Vec<&'static str> {
    let there: Vec<_> = host.accounts.signed_in().iter().map(|p| p.id()).collect();
    ui.app.names_provider = there.len() > 1;
    there
}

/// In the middle of a conversation another model has to read all of it again. The person decides whether that is worth
/// it: `y` is to switch, `s` to do so in a new session.
async fn confirm_model(ui: &mut Ui, host: &mut Host, model: &Model) -> io::Result<Option<char>> {
    // It is in use already, or nobody could go back to the one before.
    let there = see_sign_ins(ui, host);
    let is_choice = |loss: &Loss| host.agent.model.name() != model.name() && there.contains(&loss.from.provider);
    let Some(loss) = host.agent.loss_with(model).filter(is_choice) else { return Ok(Some('y')) };
    let (old, new) = tell_apart(&loss.from, model);
    let choices = [
        ('n', &*format!("go on with {old}")),
        ('s', &format!("start a new session with {new}")),
        ('y', "switch in this conversation anyway"),
    ];
    let text = what_a_switch_costs(&new, &loss);
    let answer = ask(ui, host, "you are about to switch the model", &text, &choices).await?;
    // Another one may be chosen already that was not used yet.
    if answer == Some('n') && host.agent.model.name() != loss.from.name() {
        use_model(ui, host, loss.from);
    }
    Ok(answer)
}

/// Without the maker, which gateways put before it.
fn short_name(model: &Model) -> &'static str {
    model.id.rsplit('/').next().unwrap_or(model.id)
}

/// Two models by their short names, and with their providers where those are the same.
fn tell_apart(one: &Model, other: &Model) -> (String, String) {
    let same = short_name(one) == short_name(other);
    let name = |m: &Model| if same { format!("{} via {}", short_name(m), m.provider) } else { short_name(m).into() };
    (name(one), name(other))
}

fn what_a_switch_costs(new: &str, loss: &Loss) -> String {
    let price = |cost: f64| if cost < 0.0005 { "less than $0.001".into() } else { format!("about {}", dollars(cost)) };
    let costs = loss
        .costs
        .map(|(stay, switch)| format!(", and the next request costs {} instead of {}", price(switch), price(stay)));
    format!(
        "Not recommended in the middle of a conversation. The cache is lost: {new} has to read all {} tokens again{}. \
         Better start a new session with it.",
        short(loss.tokens),
        costs.unwrap_or_default()
    )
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

fn use_model(ui: &mut Ui, host: &mut Host, model: Model) {
    let before = std::mem::replace(&mut host.agent.model, model);
    host.usual = model;
    settings::set("model", &name_to_keep(&model));
    ui.app.sync(&host.agent);
    if before.name() != model.name() {
        let provider = host.accounts.provider(&model);
        let via = if ui.app.names_provider { format!(" via {}", provider.name()) } else { String::new() };
        ui.app.note("model", &format!("Now {}{via}.", short_name(&model)));
    }
}

/// Without the provider where that is clear: version 0.1.0 does not know the longer names, and would take another model.
fn name_to_keep(model: &Model) -> String {
    let is_clear = Model::find(model.id).is_some_and(|found| found.name() == model.name());
    if is_clear { model.id.into() } else { model.name() }
}

fn price(m: &Model) -> String {
    let end = m.retires.map_or_else(String::new, |day| format!("; out of service on {day}"));
    if !m.has_price() {
        return format!("price not known here, so its costs are not counted{end}");
    }
    let peak = if m.peak_hours.is_empty() { "" } else { "; twice that at peak hours" };
    let long = m.long_from.map_or_else(String::new, |most| format!("; more with over {} of context", short(most)));
    format!("{} in, {} out{peak}{long}{end}", dollars(m.input), dollars(m.output))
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
            if changed {
                ui.app.note("effort", &format!("Now {effort}."));
            }
            host.agent.effort = effort;
            ui.app.sync(&host.agent);
            if let Some(price) = price {
                ui.app.explain(&price);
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

/// Asks for a sign-in. Says whether there is one now.
async fn sign_in(ui: &mut Ui, host: &mut Host, provider: &dyn Provider) -> io::Result<bool> {
    let cancel = host.agent.cancel.clone();
    ui.app.begin_wait("SIGNING IN");
    let outcome = ui.drive(&mut host.feed, &cancel, host.accounts.sign_in(provider, &host.person)).await?;
    ui.app.end_turn(End::Done);
    let there = see_sign_ins(ui, host);
    match &outcome {
        Some(Ok(said)) => ui.app.note("sign-in", said),
        Some(Err(said)) => ui.app.notice("sign-in", said),
        None => {}
    }
    Ok(there.contains(&provider.id()))
}

/// Whoever signs in for the first time wants to use it.
fn use_first_of(ui: &mut Ui, host: &mut Host, provider: &dyn Provider) {
    if !see_sign_ins(ui, host).contains(&host.agent.model.provider)
        && let Some(first) = models().into_iter().find(|m| m.provider == provider.id())
    {
        use_model(ui, host, first);
    }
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

/// Shows the folders commands may write in, adds one or takes one back.
fn change_workspace(ui: &mut Ui, host: &mut Host, rest: &str) {
    let (what, dir) = rest.split_once(' ').unwrap_or((rest, ""));
    let dir = dir.trim();
    let path = files::expand(dir, &host.cwd);
    let later = if host.agent.sandbox.mode == Mode::ReadOnly { ", after /sandbox workspace" } else { "" };
    let said = match what {
        "add" if dir.is_empty() => return ui.app.set_draft("/workspace add ~/"),
        "add" => host.agent.sandbox.add(&path).map(|d| format!("Commands can write in {}{later}.", tilde(&d))),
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
    match said {
        Ok(said) => ui.app.note("workspace", &said),
        Err(why) => ui.app.notice("workspace", &why),
    }
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Lets the person choose what holds the commands, or changes it.
fn change_sandbox(ui: &mut Ui, host: &mut Host, rest: &str) {
    let before = describe_sandbox(host);
    let words: Vec<&str> = rest.split_whitespace().collect();
    let changed: String = match words.as_slice() {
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
                items.push(if host.agent.may_search() {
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
        ["network", on @ ("on" | "off")] => {
            host.agent.sandbox.network = *on == "on";
            if *on == "on" { "Commands can use the network." } else { "Asks before commands use the network." }.into()
        }
        ["search", on @ ("on" | "off")] => {
            host.agent.let_search(*on == "on");
            host.search = host.agent.sandbox.search;
            settings::set("search", if *on == "on" { "on" } else { "ask" });
            match *on {
                "on" => "The model can search the web, through parallel.ai.",
                _ if host.agent.sandbox.asks_to_search() => "Asks from now on before the model searches the web.",
                _ => "Asks before the model searches the web, but only once the network is closed.",
            }
            .into()
        }
        ["programs", "in"] => {
            host.agent.sandbox.outside.clear();
            "Every program runs in the sandbox again.".into()
        }
        [name] if Mode::find(name).is_some() => match pick_mode(Some(name)) {
            Ok(mode) => {
                let before = std::mem::replace(&mut host.agent.sandbox.mode, mode);
                if before != Mode::Yolo {
                    ui.before_yolo = before;
                }
                describe_limits(host)
            }
            Err(why) => return ui.app.notice("sandbox", &why),
        },
        _ => {
            return ui.app.notice(
                "sandbox",
                "/sandbox read-only, workspace or yolo\n/sandbox network on or off\n/sandbox search on or off",
            );
        }
    };
    ui.app.sync(&host.agent);
    match describe_sandbox(host) {
        now if now == before => ui.app.notice("sandbox", &now),
        _ => ui.app.note("sandbox", &changed),
    }
}

/// What commands may do, in a sentence or two for the person.
fn describe_sandbox(host: &Host) -> String {
    let mut limits = describe_limits(host);
    if host.agent.may_search() && host.agent.sandbox.mode != Mode::Yolo {
        limits += " Searches the web through parallel.ai.";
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_stand_under_their_providers_and_those_with_a_sign_in_come_first() {
        let names = [("claude", "Claude"), ("vercel", "Vercel AI Gateway")];
        let used = "vercel:deepseek/deepseek-v4.1-flash-1214";
        let items = list_models(&names, &["vercel"], used);
        assert_eq!(items[0].group, ("Vercel AI Gateway".into(), String::new()));
        assert_eq!(items.iter().filter(|i| i.current).map(|i| &*i.value).collect::<Vec<_>>(), [used]);
        let claude = items.iter().find(|i| i.value == "claude:claude-opus-5-6").unwrap();
        assert_eq!(claude.group, ("Claude".into(), "not signed in".into()));
        // Every provider has one heading, however the models are sorted.
        let mut groups: Vec<_> = items.iter().map(|i| &i.group).collect();
        groups.dedup();
        assert_eq!(groups.len(), groups.iter().collect::<std::collections::HashSet<_>>().len());
    }

    #[test]
    fn a_switch_in_the_middle_is_told_with_its_price() {
        let mut loss = Loss { from: models()[0], tokens: 133_200, costs: Some((0.0004, 0.0133)) };
        let text = what_a_switch_costs("gpt-6-luna", &loss);
        assert!(
            text.contains("read all 133.2K tokens again") && text.contains("about $0.013 instead of less than $0.001."),
            "{text}"
        );
        let names = |one: &str, other: &str| tell_apart(&Model::find(one).unwrap(), &Model::find(other).unwrap());
        assert_eq!(names("opus", "vercel:1214"), ("claude-opus-5-6".into(), "deepseek-v4.1-flash-1214".into()));
        assert_eq!(names("opus", "opus").0, "claude-opus-5-6 via claude");
        loss.costs = None;
        assert!(what_a_switch_costs("mine", &loss).contains("tokens again. Better"));
    }
}
