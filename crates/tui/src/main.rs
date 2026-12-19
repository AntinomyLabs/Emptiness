mod app;
mod files;
mod input;
mod line;
mod markdown;
mod menu;
mod opening;
mod screen;
mod theme;

use std::io::{self, IsTerminal, Read, Stdout, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{self, EventStream};
use crossterm::{execute, terminal};
use emptiness_core::agent::REFRESH_AFTER;
use emptiness_core::provider::Provider;
use emptiness_core::session::home;
use emptiness_core::transcript::{role, text_of};
use emptiness_core::{
    Accounts, Agent, Cancel, EFFORTS, End, Event, Mode, Model, Person, Question, Sandbox, Session, bash, models,
};
use futures_util::StreamExt;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use app::{Action, App, COMMANDS, KEYS, Then, dollars, short};
use line::{Ink, Line};
use menu::Item;
use screen::Screen;

const USAGE: &str = "\
Emptiness: a coding agent that works through bash and manages its own context

usage: emptiness [options] [message]

  -c, --continue        resume the last session in this directory
  -r, --resume          choose an earlier session of this directory
  -p, --print           print the answer to the message (or standard input) and exit
      --model NAME      opus (default), sonnet, fable, deepseek, or a full model ID
      --effort LEVEL    low, medium, high (default), xhigh, max
      --sandbox MODE    workspace (default): commands write only in the project
                        read-only: they change nothing   off: no limits
      --network         open the network to sandboxed commands
      --add-dir DIR     another folder that commands may write in; can be repeated
  -h, --help
  -V, --version

Inside the sandbox commands run without asking. What needs more is asked about first.

sign in:  /login, or set ANTHROPIC_API_KEY or DEEPSEEK_API_KEY
also:     EMPTINESS_MODEL, EMPTINESS_EFFORT, EMPTINESS_SANDBOX, EMPTINESS_HOME,
          EMPTINESS_THEME=light|dark, EMPTINESS_MOTION=off,
          EMPTINESS_KEEP_CACHE=off (or seconds, 240)";

struct Options {
    message: String,
    /// Go on with the last session, or choose one.
    resume: bool,
    choose: bool,
    print: bool,
    model: Model,
    effort: String,
    keep_cache: Option<Duration>,
    sandbox: Mode,
    network: bool,
    folders: Vec<PathBuf>,
}

fn options() -> Result<Option<Options>, String> {
    let set = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
    let (mut model, mut effort) = (set("EMPTINESS_MODEL"), set("EMPTINESS_EFFORT"));
    let (mut message, mut resume, mut choose, mut print) = (Vec::new(), false, false, false);
    let (mut sandbox, mut network, mut folders) = (set("EMPTINESS_SANDBOX"), false, Vec::new());
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("emptiness {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "-c" | "--continue" => resume = true,
            "-r" | "--resume" => choose = true,
            "-p" | "--print" => print = true,
            "--model" => model = Some(value("--model")?),
            "--effort" => effort = Some(value("--effort")?),
            "--sandbox" => sandbox = Some(value("--sandbox")?),
            "--network" => network = true,
            "--add-dir" => folders.push(value("--add-dir")?.into()),
            "--" => message.extend(args.by_ref()),
            a if a.starts_with('-') && a.len() > 1 => return Err(format!("unknown option {a}; see emptiness --help")),
            _ => message.push(arg),
        }
    }
    if print && choose {
        return Err("--resume asks which session; with --print use --continue".into());
    }
    // What was chosen the last time, or else a model there is a sign-in for.
    let model = match model {
        Some(name) => pick_model(&name)?,
        None => setting("model")
            .and_then(|m| Model::find(&m))
            .or_else(|| Accounts::new(&home()).first_model())
            .unwrap_or(models()[0]),
    };
    let effort = match effort {
        Some(level) => pick_effort(&level, &EFFORTS)?,
        None => setting("effort").and_then(|e| pick_effort(&e, &EFFORTS).ok()).unwrap_or("high".into()),
    };
    Ok(Some(Options {
        message: message.join(" "),
        resume,
        choose,
        print,
        model,
        effort,
        keep_cache: keep_cache(set("EMPTINESS_KEEP_CACHE").as_deref())?,
        sandbox: pick_mode(sandbox.as_deref())?,
        network,
        folders,
    }))
}

/// What was chosen in the program and holds for the next start too.
fn settings() -> serde_json::Map<String, serde_json::Value> {
    let raw = std::fs::read(home().join("settings.json")).unwrap_or_default();
    serde_json::from_slice(&raw).unwrap_or_default()
}

fn setting(name: &str) -> Option<String> {
    settings().get(name)?.as_str().map(str::to_string)
}

/// Going without is better than a model that cannot be switched.
fn remember(name: &str, value: &str) {
    let mut all = settings();
    all.insert(name.into(), value.into());
    let (tmp, to) = (home().join("settings.json.tmp"), home().join("settings.json"));
    let _ =
        std::fs::write(&tmp, format!("{:#}\n", serde_json::Value::from(all))).and_then(|()| std::fs::rename(tmp, to));
}

/// When the prompt cache is refreshed during a long command. It lives for five minutes.
fn keep_cache(value: Option<&str>) -> Result<Option<Duration>, String> {
    match value {
        None => Ok(Some(REFRESH_AFTER)),
        Some("off") => Ok(None),
        Some(seconds) => match seconds.parse() {
            Ok(s @ 1..300) => Ok(Some(Duration::from_secs(s))),
            _ => Err("EMPTINESS_KEEP_CACHE is off, or a number of seconds below 300".into()),
        },
    }
}

/// Without a sandbox for this system the person has to say that they go without.
fn pick_mode(name: Option<&str>) -> Result<Mode, String> {
    let mode =
        name.map_or(Some(Mode::Workspace), Mode::find).ok_or("the sandbox is one of: workspace, read-only, off")?;
    if mode != Mode::Off && !Sandbox::supported() {
        return Err("there is no sandbox for this system yet. Commands would have all your rights: if that is fine, \
                    start with --sandbox off"
            .into());
    }
    Ok(mode)
}

fn model_names() -> String {
    models().iter().map(|m| m.id).collect::<Vec<_>>().join("\n")
}

fn pick_model(name: &str) -> Result<Model, String> {
    let all = model_names();
    Model::find(name).ok_or(format!("there is no model {name:?} here. These are:\n{all}"))
}

fn pick_effort(level: &str, known: &[&str]) -> Result<String, String> {
    let level = level.trim().to_lowercase();
    if known.contains(&level.as_str()) { Ok(level) } else { Err(format!("effort is one of: {}", known.join(", "))) }
}

fn main() -> ExitCode {
    let options = match options() {
        Ok(Some(options)) => options,
        Ok(None) => return ExitCode::SUCCESS,
        Err(why) => return fail(&why),
    };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
    let result = runtime.map_err(|e| e.to_string()).and_then(|runtime| {
        let result = runtime.block_on(async {
            let start = Start::new(&options)?;
            if options.print { headless(start, options.message).await } else { interactive(start, options).await }
        });
        runtime.shutdown_background(); // the thread that reads keys may be waiting for one
        result
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => fail(&why),
    }
}

fn fail(why: &str) -> ExitCode {
    eprintln!("emptiness: {why}");
    ExitCode::FAILURE
}

/// Everything a session needs, to open this one and the ones after `/new`.
struct Start {
    accounts: Accounts,
    cwd: PathBuf,
    sender: UnboundedSender<Event>,
    feed: Feed,
    person: Person,
    agent: Agent,
    network: bool,
}

/// What comes in from work under way.
struct Feed {
    events: UnboundedReceiver<Event>,
    questions: UnboundedReceiver<Question>,
}

impl Start {
    fn new(options: &Options) -> Result<Self, String> {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        let (sender, events) = unbounded_channel();
        let (asks, questions) = unbounded_channel();
        let session = if options.resume {
            Session::last(&home(), &cwd).ok_or("there is no earlier session in this directory")?
        } else {
            Session::create(&home(), &cwd).map_err(|e| format!("{}: {e}", home().display()))?
        };
        let mut sandbox = Sandbox::new(options.sandbox, &home(), &cwd);
        sandbox.network = options.network;
        for folder in &options.folders {
            sandbox.add(folder)?;
        }
        let accounts = Accounts::new(&home());
        let agent = Agent::new(accounts.clone(), session, options.model, &options.effort, sandbox, sender.clone());
        let mut agent = agent.map_err(|e| e.to_string())?;
        agent.refresh_after = options.keep_cache;
        let person = Person::at(asks);
        if !options.print {
            agent.person = person.clone();
        }
        Ok(Self { accounts, cwd, sender, feed: Feed { events, questions }, person, agent, network: options.network })
    }

    /// A new session with the same settings. What was allowed for the old one is over.
    fn renew(&mut self) -> io::Result<()> {
        self.go_to(Session::create(&home(), &self.cwd)?)
    }

    fn go_to(&mut self, session: Session) -> io::Result<()> {
        let old = &self.agent;
        let mut sandbox = old.sandbox.clone();
        sandbox.network = self.network;
        let mut new = Agent::new(self.accounts.clone(), session, old.model, &old.effort, sandbox, self.sender.clone())?;
        (new.refresh_after, new.person) = (old.refresh_after, self.person.clone());
        self.agent = new;
        Ok(())
    }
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

async fn headless(mut start: Start, mut message: String) -> Result<(), String> {
    if message.is_empty() {
        io::stdin().read_to_string(&mut message).map_err(|e| e.to_string())?;
    }
    if message.trim().is_empty() {
        return Err("there is no message".into());
    }
    let end = {
        let turn = std::pin::pin!(start.agent.turn(&message));
        tokio::select! {
            end = turn => end.map_err(|e| e.to_string())?,
            _ = ended() => return Err("interrupted".into()),
        }
    };
    let answer = start.agent.transcript().items().last().filter(|m| role(m) == "assistant").map(|m| text_of(m));
    match end {
        End::Done => {
            println!("{}", answer.unwrap_or_default());
            let m = start.agent.meter();
            eprintln!("[{} rounds, {} tokens of context, {}]", m.round, short(m.context), dollars(m.cost));
            Ok(())
        }
        End::Interrupted => Err("interrupted".into()),
        End::Stopped(why) => Err(why),
    }
}

/// The terminal in raw mode, and back as it was when this goes away.
struct Raw;

impl Raw {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        execute!(io::stdout(), event::EnableBracketedPaste, event::EnableFocusChange)?;
        // Lets a terminal tell Shift+Enter from Enter. Apple's has no such thing.
        if std::env::var("TERM_PROGRAM").as_deref() != Ok("Apple_Terminal") {
            execute!(
                io::stdout(),
                event::PushKeyboardEnhancementFlags(event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            )?;
        }
        Ok(Self)
    }

    fn leave() {
        if std::env::var("TERM_PROGRAM").as_deref() != Ok("Apple_Terminal") {
            let _ = execute!(io::stdout(), event::PopKeyboardEnhancementFlags);
        }
        let _ = execute!(io::stdout(), event::DisableBracketedPaste, event::DisableFocusChange);
        let _ = io::stdout().write_all(b"\x1b[?25h");
        let _ = terminal::disable_raw_mode();
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        Self::leave();
    }
}

async fn interactive(mut start: Start, options: Options) -> Result<(), String> {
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
        result = converse(&mut start, options) => result.map_err(|e| e.to_string()),
        _ = ended() => Ok(()),
    };
    drop(raw);
    result
}

type Ui = App<Stdout>;

async fn converse(start: &mut Start, options: Options) -> io::Result<()> {
    let size = terminal::size().map(|(w, h)| (w as usize, h as usize))?;
    let mut app = App::new(Screen::new(io::stdout(), theme::Theme::detect(), size.0), size, &start.agent);
    app.recall(home().join("history.jsonl"));
    if options.resume {
        app.replay(start.agent.transcript().items());
    } else {
        open(&mut app, start);
    }
    if options.choose {
        command(&mut app, start, "/resume", "")?;
    }
    let mut keys = EventStream::new();
    let mut next = Some(options.message).filter(|m| !m.trim().is_empty());
    loop {
        let action = match next.take() {
            Some(text) => Action::Send(text),
            None => idle(&mut app, &mut keys).await?,
        };
        match action {
            Action::Quit => break,
            Action::Send(text) => {
                if turn(&mut app, start, &mut keys, &text).await? {
                    break;
                }
                // A message can arrive while the last reply is being written.
                let waiting: Vec<String> = start.agent.inbox.lock().unwrap().drain(..).collect();
                next = Some(waiting.join("\n\n")).filter(|m| !m.is_empty());
            }
            Action::Command("/context", what) if what == "edit" => {
                let path = start.agent.transcript().path().to_path_buf();
                let outcome = if path.exists() {
                    aside(&mut app, keys, || editor(&path))?
                } else {
                    Err(io::Error::other("it is empty"))
                };
                keys = EventStream::new();
                if let Err(e) = outcome {
                    app.notice("context", &e.to_string());
                }
            }
            Action::Compose => {
                let draft = app.draft().to_string();
                let outcome = aside(&mut app, keys, || compose(&start.agent, &draft))?;
                keys = EventStream::new();
                match outcome {
                    Ok(text) => app.write_for(&text),
                    Err(e) => app.notice("editor", &e.to_string()),
                }
            }
            Action::Suspend => {
                aside(&mut app, keys, || {
                    // SAFETY: raise only sends a signal to this process, which stops here until it is continued.
                    unsafe { libc::raise(libc::SIGTSTP) };
                })?;
                keys = EventStream::new();
            }
            Action::Command("/login", name) => {
                if login(&mut app, start, &mut keys, &name).await? {
                    break;
                }
            }
            Action::Command("/logout", name) => logout(&mut app, start, &name).await,
            Action::Command("/model", name) if !name.is_empty() => {
                model(&mut app, start, &name);
                let provider = start.accounts.provider(&start.agent.model);
                if start.accounts.source(&*provider).is_none()
                    && login(&mut app, start, &mut keys, provider.id()).await?
                {
                    break;
                }
            }
            Action::Command(name, rest) => command(&mut app, start, name, &rest)?,
        }
    }
    app.screen.clear()?;
    if !start.agent.transcript().is_empty() {
        print!("To continue this session, run emptiness -c\r\n");
    }
    Ok(())
}

fn open(app: &mut Ui, start: &Start) {
    let mut notes = vec![limits(start)];
    let provider = start.accounts.provider(&start.agent.model);
    if start.accounts.source(&*provider).is_none() {
        notes.push(format!("Not signed in to {}. Type /login.", provider.name()));
    }
    app.open(&tilde(&start.cwd), &notes);
}

fn tilde(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute());
    match home.and_then(|h| path.strip_prefix(h).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// What commands may do, in a sentence or two for the person.
fn limits(start: &Start) -> String {
    let sandbox = &start.agent.sandbox;
    let here = std::fs::canonicalize(&start.cwd).unwrap_or_else(|_| start.cwd.clone());
    let folders = sandbox.workspace();
    let network = if sandbox.network { "The network is open." } else { "Asks before using the network" };
    match (sandbox.mode, folders.as_slice()) {
        (Mode::Off, _) => "The sandbox is off: commands run without asking first.".into(),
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

async fn idle(app: &mut Ui, keys: &mut EventStream) -> io::Result<Action> {
    loop {
        let due = draw(app)?;
        tokio::select! {
            event = keys.next() => match event {
                Some(event) => {
                    if let Some(action) = app.terminal(event?)? {
                        return Ok(action);
                    }
                }
                None => return Ok(Action::Quit),
            },
            _ = until(due) => {}
        }
    }
}

/// Shows one turn. Returns whether the person wants to leave.
async fn turn(app: &mut Ui, start: &mut Start, keys: &mut EventStream, text: &str) -> io::Result<bool> {
    app.begin(text);
    let cancel = start.agent.cancel.clone();
    let (end, leave) = attend(app, keys, &mut start.feed, &cancel, start.agent.turn(text)).await?;
    let end = end?;
    if end == End::Interrupted {
        app.take_back();
    }
    app.follow(&start.agent);
    app.end(end);
    Ok(leave)
}

/// Signs in to the provider of this name, or shows which there are. Returns whether the person wants to leave.
async fn login(app: &mut Ui, start: &mut Start, keys: &mut EventStream, name: &str) -> io::Result<bool> {
    let Some(provider) = find_provider(&start.accounts, name) else {
        pick_provider(app, start, "/login");
        return Ok(false);
    };
    let cancel = start.agent.cancel.clone();
    let signing = start.accounts.sign_in(&*provider, &start.person);
    let (outcome, leave) = attend(app, keys, &mut start.feed, &cancel, signing).await?;
    if let Some(Ok(said) | Err(said)) = &outcome {
        app.notice("sign-in", said);
    }
    // Whoever signs in for the first time wants to use it.
    let current = start.accounts.provider(&start.agent.model);
    if start.accounts.source(&*current).is_none()
        && start.accounts.source(&*provider).is_some()
        && let Some(first) = models().into_iter().find(|m| m.provider == provider.id())
    {
        model(app, start, first.id);
    }
    Ok(leave)
}

/// Forgets the sign-in to the provider of this name, or shows which there are.
async fn logout(app: &mut Ui, start: &Start, name: &str) {
    match find_provider(&start.accounts, name) {
        Some(provider) => {
            let (Ok(said) | Err(said)) = start.accounts.sign_out(&*provider).await;
            app.notice("sign-in", &said);
        }
        None => pick_provider(app, start, "/logout"),
    }
}

fn find_provider(accounts: &Accounts, name: &str) -> Option<Arc<dyn Provider>> {
    accounts.providers().iter().find(|p| p.id().eq_ignore_ascii_case(name.trim())).cloned()
}

fn pick_provider(app: &mut Ui, start: &Start, command: &'static str) {
    let current = start.agent.model.provider;
    let item = |p: &Arc<dyn Provider>| {
        let source = start.accounts.source(&**p);
        Item::new(p.name(), source.unwrap_or("not signed in".into()), p.id()).current(p.id() == current)
    };
    let items = start.accounts.providers().iter().map(item).collect();
    app.pick(command.trim_start_matches('/'), items, false, Then::Run(command));
}

/// Keeps the screen and the keys going until `work` is done. Returns what came of it, and whether the person wants to
/// leave.
async fn attend<T>(
    app: &mut Ui,
    keys: &mut EventStream,
    feed: &mut Feed,
    cancel: &Cancel,
    work: impl Future<Output = T>,
) -> io::Result<(T, bool)> {
    let mut leave = false;
    let mut work = std::pin::pin!(work);
    let done = loop {
        let due = draw(app)?;
        tokio::select! {
            biased;
            event = keys.next() => {
                let action = event.transpose()?.map(|e| app.terminal(e)).transpose()?;
                if matches!(action, None | Some(Some(Action::Quit))) {
                    leave = true;
                    cancel.cancel();
                }
            }
            Some(event) = feed.events.recv() => {
                app.event(event);
                while let Ok(event) = feed.events.try_recv() {
                    app.event(event);
                }
            }
            Some(question) = feed.questions.recv() => app.ask(question),
            done = &mut work => break done,
            _ = until(due) => {}
        }
    };
    while let Ok(event) = feed.events.try_recv() {
        app.event(event);
    }
    Ok((done, leave))
}

fn draw(app: &mut Ui) -> io::Result<Option<Instant>> {
    if app.due().is_some_and(|due| due <= Instant::now()) {
        app.draw()?;
    }
    Ok(app.due())
}

async fn until(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due.into()).await,
        None => std::future::pending().await,
    }
}

fn command(app: &mut Ui, start: &mut Start, name: &str, rest: &str) -> io::Result<()> {
    match name {
        "/new" => {
            start.renew()?;
            app.follow(&start.agent);
            open(app, start);
        }
        "/resume" => resume(app, start, rest)?,
        "/copy" => copy_answer(app, start),
        "/context" => context(app, start),
        "/workspace" => workspace(app, start, rest),
        "/sandbox" => sandbox(app, start, rest),
        "/model" if rest.is_empty() => {
            let item = |m: &Model| Item::new(m.id, price(m), m.id).current(*m == start.agent.model);
            app.pick("model", models().iter().map(item).collect(), false, Then::Run("/model"));
        }
        "/effort" if rest.is_empty() => {
            let notes = ["for simple tasks", "for most tasks", "thinks longer", "for hard tasks", "slow and expensive"];
            let (known, now) = (start.agent.model.efforts, start.agent.model.effort(&start.agent.effort));
            let item = |(e, note): (&&str, &str)| Item::new(*e, note, *e).current(*e == now);
            let levels = EFFORTS.iter().zip(notes).filter(|(e, _)| known.contains(e));
            app.pick("effort", levels.map(item).collect(), false, Then::Run("/effort"));
        }
        "/effort" => match pick_effort(rest, start.agent.model.efforts) {
            Ok(effort) => {
                remember("effort", &effort);
                start.agent.effort = effort;
                app.follow(&start.agent);
            }
            Err(why) => app.notice("effort", &why),
        },
        _ => {
            let table = |rows: &[(&str, &str)]| {
                rows.iter().map(|r| format!("{:<14}{}", r.0, r.1)).collect::<Vec<_>>().join("\n")
            };
            let (commands, keys) = (table(&COMMANDS), table(&KEYS));
            app.notice("help", &format!("{commands}\n\n{keys}"));
        }
    }
    Ok(())
}

fn model(app: &mut Ui, start: &mut Start, name: &str) {
    match pick_model(name) {
        Ok(model) => {
            start.agent.model = model;
            remember("model", model.id);
            app.follow(&start.agent);
        }
        Err(why) => app.notice("model", &why),
    }
}

fn price(m: &Model) -> String {
    let peak = if m.peak_hours.is_empty() { "" } else { "; twice that at peak hours" };
    format!("{} in, {} out per million tokens{peak}", dollars(m.input), dollars(m.output))
}

/// Shows the sessions of this directory, or goes back to one.
fn resume(app: &mut Ui, start: &mut Start, id: &str) -> io::Result<()> {
    let past = Session::past(&home(), &start.cwd);
    let name = |s: &Session| s.dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
    if let Some(chosen) = past.iter().find(|p| name(&p.session) == id) {
        start.go_to(chosen.session.clone())?;
        app.follow(&start.agent);
        app.replay(start.agent.transcript().items());
        return Ok(());
    }
    if past.is_empty() || !id.is_empty() {
        app.notice("resume", "There is no earlier session in this directory.");
        return Ok(());
    }
    let here = start.agent.transcript().path().parent().map(Path::to_path_buf);
    let item = |p: &emptiness_core::session::Past| {
        let title = if p.title.is_empty() { "(no title)" } else { &p.title };
        Item::new(ago(p.used), title, name(&p.session)).current(Some(&p.session.dir) == here.as_ref())
    };
    app.pick("resume", past.iter().map(item).collect(), true, Then::Run("/resume"));
    Ok(())
}

fn ago(then: std::time::SystemTime) -> String {
    let minutes = then.elapsed().unwrap_or_default().as_secs() / 60;
    match minutes {
        0 => "just now".into(),
        1..60 => format!("{minutes} min ago"),
        60..1440 => format!("{} h ago", minutes / 60),
        1440..2880 => "yesterday".into(),
        _ => format!("{} days ago", minutes / 1440),
    }
}

/// The last answer as it was written, without the line breaks of the screen.
fn copy_answer(app: &mut Ui, start: &Start) {
    let items = start.agent.transcript().items();
    let answers = items.iter().rev().filter(|m| role(m) == "assistant").map(|m| text_of(m));
    let Some(answer) = answers.into_iter().find(|t| !t.trim().is_empty()) else {
        return app.notice("copy", "There is no answer yet.");
    };
    let said = match copy(&answer) {
        Ok(()) => format!("Copied the last answer, {} characters.", answer.chars().count()),
        Err(e) => e.to_string(),
    };
    app.notice("copy", &said);
}

fn copy(text: &str) -> io::Result<()> {
    // From another computer only the terminal can reach the clipboard of the person.
    if cfg!(target_os = "macos") && std::env::var_os("SSH_CONNECTION").is_none() {
        let mut child = std::process::Command::new("/usr/bin/pbcopy")
            .env("LC_CTYPE", "UTF-8")
            .stdin(std::process::Stdio::piped())
            .spawn()?;
        child.stdin.take().expect("it was asked for").write_all(text.as_bytes())?;
        return child.wait().map(drop);
    }
    write!(io::stdout(), "\x1b]52;c;{}\x07", base64(text.as_bytes()))?;
    io::stdout().flush()
}

fn base64(bytes: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let group = |three: &[u8]| {
        let n = (0..3).fold(0, |n, i| n << 8 | u32::from(three.get(i).copied().unwrap_or(0)));
        let sign = |i: usize| if i > three.len() { '=' } else { SIGNS[(n >> (18 - 6 * i)) as usize & 63] as char };
        [sign(0), sign(1), sign(2), sign(3)]
    };
    bytes.chunks(3).flat_map(group).collect()
}

/// Shows the folders commands may write in, adds one or takes one back.
fn workspace(app: &mut Ui, start: &mut Start, rest: &str) {
    let (what, dir) = rest.split_once(' ').unwrap_or((rest, ""));
    let dir = dir.trim();
    let path = files::expand(dir, &start.cwd);
    let said = match what {
        "add" if dir.is_empty() => return app.write_for("/workspace add ~/"),
        "add" => start.agent.sandbox.add(&path).map(|d| format!("Commands can now write in {}.", tilde(&d))),
        "remove" if !dir.is_empty() => {
            start.agent.sandbox.remove(&path).map(|d| format!("Commands can no longer write in {}.", tilde(&d)))
        }
        "" => {
            let folders = start.agent.sandbox.workspace();
            let project = folders.first().filter(|d| start.cwd.starts_with(d) || real(&start.cwd).starts_with(d));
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
            return app.pick("workspace", items, false, Then::Run("/workspace"));
        }
        _ => Err("/workspace add DIR\n/workspace remove DIR".into()),
    };
    app.notice("workspace", &said.unwrap_or_else(|why| why));
}

fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Lets the person choose what holds the commands, or changes it.
fn sandbox(app: &mut Ui, start: &mut Start, rest: &str) {
    let words: Vec<&str> = rest.split_whitespace().collect();
    match words.as_slice() {
        [] => {
            let (mode, network) = (start.agent.sandbox.mode, start.agent.sandbox.network);
            let item = |(name, m): (&str, Mode)| {
                let note = match m {
                    Mode::Workspace => "changes files in the workspace, asks about the rest",
                    Mode::ReadOnly => "reads files, changes nothing",
                    Mode::Off => "no limits, and no questions",
                };
                Item::new(name, note, name).current(m == mode)
            };
            let mut items: Vec<Item> = Mode::ALL.into_iter().map(item).collect();
            if mode != Mode::Off {
                items.push(if network {
                    Item::new("network off", "ask before commands go online", "network off")
                } else {
                    Item::new("network on", "let commands go online without asking", "network on")
                });
            }
            return app.pick("sandbox", items, false, Then::Run("/sandbox"));
        }
        ["network", "on"] => start.agent.sandbox.network = true,
        ["network", "off"] => start.agent.sandbox.network = false,
        [name] if Mode::find(name).is_some() => match pick_mode(Some(name)) {
            Ok(mode) => start.agent.sandbox.mode = mode,
            Err(why) => return app.notice("sandbox", &why),
        },
        _ => return app.notice("sandbox", "/sandbox workspace, read-only or off\n/sandbox network on or off"),
    }
    app.follow(&start.agent);
    app.notice("sandbox", &limits(start));
}

/// What takes the space: the largest messages, and the file they are in.
fn context(app: &mut Ui, start: &Start) {
    let transcript = start.agent.transcript();
    let items = transcript.items();
    let total: usize = items.iter().map(|m| m.get().len()).sum();
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(items[i].get().len()));
    let mut lines = vec![
        Line::of("■ CONTEXT", Ink::Full).with(format!("  {} MESSAGES", items.len()), Ink::Dim),
        Line::of(format!("  {}", transcript.path().display()), Ink::Dim),
    ];
    for i in order.into_iter().take(8) {
        let share = items[i].get().len() * 100 / total.max(1);
        let v: serde_json::Value = serde_json::from_str(items[i].get()).unwrap_or_default();
        let blocks = v["content"].as_array().cloned().unwrap_or_default();
        let block = blocks.iter().find(|b| b["type"] != "thinking").cloned().unwrap_or_default();
        let preview = [&block["text"], &block["content"], &block["input"]["command"], &v["content"]];
        let preview = preview.iter().find_map(|p| p.as_str()).unwrap_or_default();
        let preview: String = preview.split_whitespace().take(30).collect::<Vec<_>>().join(" ");
        let kind = if block["type"] == "tool_result" { "output".into() } else { role(&items[i]) };
        lines.push(
            Line::of(format!("  {share:>3}%  "), Ink::Full)
                .with(format!("{:<11}", kind.to_uppercase()), Ink::Mute)
                .with(preview, Ink::Dim),
        );
    }
    let m = start.agent.meter();
    for (label, usage) in [("LAST ROUND", m.last), ("SESSION", m.usage)] {
        if let Some(rate) = usage.hit_rate() {
            let parts = [(usage.cache_read, "read"), (usage.cache_write, "written"), (usage.input, "not cached")];
            let parts = parts.map(|(n, what)| format!("{} {what}", short(n))).join(", ");
            let line = Line::of(format!("  CACHE {rate:>3}%  "), Ink::Full).with(format!("{label:<11}"), Ink::Mute);
            lines.push(line.with(parts, Ink::Dim));
        }
    }
    if m.refreshes > 0 {
        let text = format!("{} times during long commands, {}", m.refreshes, dollars(m.refresh_cost));
        lines.push(Line::of("  CACHE KEPT  ", Ink::Full).with(text, Ink::Dim));
    }
    let width = terminal::size().map_or(80, |s| s.0 as usize);
    app.print(lines.into_iter().map(|l| l.cut(width)));
}

/// Leaves the terminal to something else for a while. The keys must not be read meanwhile, so they come along.
fn aside<T>(app: &mut Ui, keys: EventStream, work: impl FnOnce() -> T) -> io::Result<T> {
    app.screen.clear()?;
    drop(keys);
    Raw::leave();
    let done = work();
    std::mem::forget(Raw::enter()?);
    // It may have another size now.
    let (width, height) = terminal::size()?;
    app.terminal(event::Event::Resize(width, height))?;
    Ok(done)
}

fn editor(path: &Path) -> io::Result<()> {
    let editor = ["VISUAL", "EDITOR"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()));
    let editor = editor.unwrap_or("vi".into());
    // The variable may hold options, so the shell reads it; the path is passed beside it.
    std::process::Command::new("sh").args(["-c", &format!("{editor} \"$1\""), "sh"]).arg(path).status().map(drop)
}

/// A message written in the editor. It goes back into the input, to be read once more before it is sent.
fn compose(agent: &Agent, draft: &str) -> io::Result<String> {
    let path = agent.transcript().path().with_file_name(".state").join("message.md");
    std::fs::write(&path, draft)?;
    let text = editor(&path).and_then(|()| std::fs::read_to_string(&path));
    let _ = std::fs::remove_file(&path);
    text.map(|t| t.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_as_everyone_writes_it() {
        assert_eq!(["", "f", "fo", "foo", "空"].map(|t| base64(t.as_bytes())), ["", "Zg==", "Zm8=", "Zm9v", "56m6"]);
    }
}
