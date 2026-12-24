//! The interface: what is on the screen, and what the keys do. It knows the agent only through its events
//! and what [`Standing`] reads of it.

mod draw;
mod entry;
mod keys;
mod mouse;
mod picker;
mod print;
mod question;
mod side;
mod speed;
mod standing;
mod suggest;
#[cfg(test)]
mod tests;
mod work;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Write};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant, SystemTime};

use emptiness_core::agent::from_harness;
use emptiness_core::{Agent, End, Event};

use crate::files::Files;
use crate::format::indented;
use crate::input::Input;
use crate::line::{Ink, Line, Style};
use crate::markdown::Stream;
use crate::menu::Menu;
use crate::screen::Screen;
use crate::thumbnail::Thumbnail;
use entry::Entry;
use picker::Picker;
use question::OpenQuestion;
use side::Side;
use standing::{Standing, reach};
use suggest::{Offer, Suggest};
use work::{Running, Work};

pub use entry::Unfolded;
pub use keys::KEYS;
pub use picker::OnPick;

/// How long nobody has to have touched anything before a recap. A cache of five minutes is still there then.
const AWAY: Duration = Duration::from_secs(240);
/// The request for it has to be there before the cache is gone.
const ON_ITS_WAY: Duration = Duration::from_secs(5);
/// The most rows a list takes.
const MAX_LIST_ROWS: usize = 22;

#[derive(Debug, PartialEq)]
pub enum Action {
    Send(String),
    /// A command and what follows it.
    Command(&'static str, String),
    /// Run this in the shell, as the person.
    Run(String),
    /// Write the message in an editor.
    Compose,
    Suspend,
    Quit,
}

/// A key that has to come twice.
#[derive(Clone, Copy, PartialEq)]
enum PressAgain {
    Quit,
    Clear,
}

/// What was printed last. A command stands close to the thought before it, and to a command that printed nothing, and so
/// do notes to each other. Everything else has an empty line before it.
#[derive(PartialEq, Clone, Copy)]
enum Block {
    Nothing,
    Command,
    Note,
    Other,
}

/// A recap that was asked for: by the person or not, in which session, which has its pictures there, and after which of its
/// turns.
pub struct LookBack {
    wanted: bool,
    images: PathBuf,
    turn: usize,
}

/// What the person may want to say next, see [`crate::guess`].
enum Guess {
    Nothing,
    /// Since then.
    Asked(Instant),
    There(String),
}

/// Where and when one was asked for.
pub struct Guessing {
    images: PathBuf,
    pub at: Instant,
}

/// Something that was printed and can be opened or closed by itself.
struct Fold {
    entry: Rc<Entry>,
    /// `None` while it is like the others.
    open: Option<bool>,
    /// Its images, in their order, for as long as the window has them.
    images: RefCell<Vec<Weak<Thumbnail>>>,
}

/// A text of the model that is being written.
struct Writing {
    stream: Stream,
    /// Only an update between commands.
    update: bool,
    /// What has arrived and is not shown yet. It comes in pieces of any size and is shown at an even pace.
    coming: String,
}

/// The first screen. The circle moves for as long as someone may be looking at it.
struct Opening {
    since: Instant,
    text: Vec<Line>,
}

pub struct App<W: Write> {
    pub screen: Screen<W>,
    /// The terminal, and what the conversation has of it.
    size: (usize, usize),
    width: usize,
    height: usize,
    /// What is finished and not printed yet.
    pending: Vec<Entry>,
    /// What was printed since the person's last message, and how many rows of the window above the live lines it has.
    printed: Vec<Entry>,
    printed_rows: usize,
    pub unfolded: Unfolded,
    /// What was marked with the mouse and is to be copied.
    pub marked: Option<String>,
    /// What can be opened by a click, by the number it was given.
    folds: BTreeMap<u32, Fold>,
    last_fold: u32,
    last_block: Block,
    opening: Option<Opening>,
    /// Since when the images of a session are being made, and how far that is. Then those that are to be printed next.
    fetching: Option<(Instant, String)>,
    fetched: HashMap<PathBuf, Option<Rc<Thumbnail>>>,
    animated: bool,
    focused: bool,
    last_input: Instant,
    question: Option<OpenQuestion>,
    picker: Option<Picker>,
    suggesting: Suggest,
    suggestions: Menu,
    offer: Offer,
    /// The text whose list was closed, or which came from the history and is not being written.
    dismissed: Option<String>,
    files: Files,
    /// Whether the keys are explained under the input.
    show_keys: bool,
    input: Input,
    side: Side,
    stream: Option<Writing>,
    work: Option<Work>,
    agent: Standing,
    /// Whether the person has more than one provider, and so has to see which one it is.
    pub names_provider: bool,
    /// Where the meter is drawn while it moves to its new place.
    drawn_context: f64,
    turns: usize,
    /// Since when the last turn is over, until someone was told where things stand.
    rests: Option<Instant>,
    guess: Guess,
    /// Something to know, below the input, and when it goes away by itself, if it does.
    hint: Option<(String, Option<Instant>)>,
    press_again: Option<PressAgain>,
    dirty: bool,
    last_draw: Instant,
}

impl<W: Write> App<W> {
    pub fn new(screen: Screen<W>, size: (usize, usize), agent: &Agent) -> Self {
        let agent = Standing::of(agent);
        Self {
            screen,
            size,
            width: size.0,
            height: size.1,
            pending: Vec::new(),
            printed: Vec::new(),
            printed_rows: 0,
            unfolded: Unfolded::default(),
            marked: None,
            folds: BTreeMap::new(),
            last_fold: 0,
            last_block: Block::Nothing,
            opening: None,
            fetching: None,
            fetched: HashMap::new(),
            animated: std::env::var("EMPTINESS_MOTION").as_deref() != Ok("off"),
            focused: true,
            last_input: Instant::now(),
            question: None,
            picker: None,
            suggesting: Suggest::Nothing,
            suggestions: Menu::default(),
            offer: Offer::default(),
            dismissed: None,
            files: Files::default(),
            show_keys: false,
            input: Input::default(),
            side: Side::default(),
            stream: None,
            work: None,
            drawn_context: agent.meter.context as f64,
            agent,
            names_provider: false,
            turns: 0,
            rests: None,
            guess: Guess::Nothing,
            hint: None,
            press_again: None,
            dirty: true,
            last_draw: Instant::now() - Duration::from_secs(1),
        }
    }

    /// The agent was replaced or changed.
    pub fn sync(&mut self, agent: &Agent) {
        let before = std::mem::replace(&mut self.agent, Standing::of(agent));
        if before.images != self.agent.images {
            self.side.forget(); // another session
        }
        (self.guess, self.dirty) = (Guess::Nothing, true);
    }

    /// Messages from earlier starts, to go through with the arrow keys.
    pub fn load_history(&mut self, file: PathBuf) {
        self.input.recall(file);
    }

    pub fn draft(&self) -> String {
        self.input.whole()
    }

    /// Puts something in the input to be continued. What was there comes back with the up key.
    pub fn set_draft(&mut self, text: &str) {
        self.input.take();
        self.input.set(text);
        self.dirty = true;
    }

    /// Back to where something is about to happen, if the person has scrolled away.
    pub fn show_end(&mut self) {
        if let Some(window) = &mut self.screen.window {
            window.follow();
        }
    }

    /// Calls someone who is looking at another window.
    fn notify(&mut self, text: &str) {
        if !self.focused {
            let _ = self.screen.call(text);
        }
    }

    /// Begins a session: where it runs, what that means, and above it the circle until something is said.
    pub fn show_opening(&mut self, directory: &str, notes: &[String]) {
        let bold = Style { bold: true, ..Style::default() };
        let version = format!(" v{}", env!("CARGO_PKG_VERSION"));
        let mut text = vec![Line::of("○ Emptiness", bold).with(version, Ink::Dim).cut(self.width)];
        text.extend(indented(directory, Ink::Mute, self.width));
        for note in notes {
            text.push(Line::new());
            text.extend(indented(note, Ink::Mute, self.width));
        }
        (self.turns, self.dirty, self.rests) = (0, true, None);
        self.begin_message();
        (self.opening, self.last_input) = (Some(Opening { since: Instant::now(), text }), Instant::now());
    }

    pub fn begin_turn(&mut self, text: &str) {
        if from_harness(text).is_none() {
            self.input.keep(text);
        }
        // News comes by itself, and must not take away what someone is reading.
        if from_harness(text).is_none() {
            self.keep_unseen();
            self.begin_message();
        }
        self.print_user_message(text);
        (self.work, self.rests) = (Some(Work::new(self.agent.meter.cost)), None);
        self.guess = Guess::Nothing;
    }

    /// What was said just before a message that did not wait for it stays: nobody has seen it.
    fn keep_unseen(&mut self) {
        for entry in &mut self.pending {
            if let Entry::Passing(lines, _) = entry {
                *entry = Entry::Lines(std::mem::take(lines));
            }
        }
    }

    /// Something else is about to have the terminal, and what it leaves there moves the rows above.
    pub fn step_aside(&mut self) -> io::Result<()> {
        self.clear();
        self.draw()?;
        if self.screen.window.is_none() {
            self.printed_rows = 0;
        }
        self.screen.clear()
    }

    /// The person runs a command themself.
    pub fn begin_command(&mut self, command: &str) {
        self.input.keep(&format!("!{command}"));
        self.begin_message();
        self.start_block(Block::Nothing); // the first screen would hide it
        let mut work = Work::new(self.agent.meter.cost);
        work.quiet = true;
        self.work = Some(work); // the model rests still
    }

    /// The context is made shorter, because the person wants it.
    pub fn begin_summary(&mut self) {
        self.begin_message();
        let mut work = Work::new(self.agent.meter.cost);
        work.quiet = true;
        (self.work, self.rests) = (Some(work), None);
    }

    /// Something is under way that is no turn. What is typed meanwhile waits as it does then.
    pub fn begin_wait(&mut self, what: &'static str) {
        let mut work = Work::new(self.agent.meter.cost);
        work.quiet = true;
        work.set_label(what);
        self.end_opening(); // it would hide this
        (self.work, self.dirty) = (Some(work), true);
    }

    /// What the tab or the window of the terminal is called: where this runs, and whether it needs the person.
    pub fn title(&self) -> String {
        let state = match (&self.question, &self.work) {
            _ if self.side.has_question() => '?',
            (Some(_), _) => '?',
            (_, Some(_)) => '●',
            _ => '○',
        };
        let folder = self.agent.cwd.file_name().unwrap_or(self.agent.cwd.as_os_str()).to_string_lossy();
        let name: String = folder.chars().filter(|c| !c.is_control()).collect();
        format!("{state} {name}")
    }

    pub fn end_turn(&mut self, end: End) {
        self.end_stream();
        self.end_thought(Block::Other);
        let work = self.work.take();
        // The hint may say what cannot be done during the work, or that the key which stopped it quits next.
        (self.hint, self.press_again) = (None, None);
        self.notify(if end == End::Done { "Emptiness is done" } else { "Emptiness has stopped" });
        match end {
            End::Done => work.iter().for_each(|work| self.print_effort(work)),
            End::Interrupted => self.print([Line::of("□ STOPPED", Ink::Mute)]),
            End::Stopped { why, remedy } => self.print_stopped(&why, remedy),
        }
        self.dirty = true;
    }

    /// The model has said what it had to, and waits for the person.
    pub fn rest(&mut self) {
        self.rests = Some(Instant::now());
    }

    /// When to say where things stand: once after each turn, when nobody has touched anything for a while. Only as long as
    /// the provider still has the context in its cache, so that it costs next to nothing.
    pub fn recap_due(&self) -> Option<Instant> {
        let due = self.rests?.max(self.last_input) + AWAY;
        // By the clock on the wall: the other one stands still while the computer sleeps, and the cache does not.
        let then = SystemTime::now() + due.saturating_duration_since(Instant::now()) + ON_ITS_WAY;
        let free = self.input.is_empty() && self.picker.is_none() && !self.side.is_waiting();
        (free && self.agent.cached_until.is_none_or(|end| then < end)).then_some(due)
    }

    /// It is being asked for, so not again for this turn.
    pub fn recap_begins(&mut self, wanted: bool) -> LookBack {
        self.rests = None;
        if wanted {
            self.say("Looking back…");
        }
        LookBack { wanted, images: self.agent.images.clone(), turn: self.turns }
    }

    /// Whether to ask now what the person may want to say next: not while they say it, and only as long as the context is in
    /// the cache.
    pub fn guess_begins(&mut self) -> Option<Guessing> {
        let is_cached = self.agent.cached_until.is_none_or(|end| SystemTime::now() + ON_ITS_WAY < end);
        let at = (is_cached && self.input.is_empty()).then(Instant::now)?;
        self.guess = Guess::Asked(at);
        Some(Guessing { images: self.agent.images.clone(), at })
    }

    /// The model has answered, if only that it has no good guess. It costs the same when nobody waits for it any more, as
    /// after the next message.
    pub fn guess_ends(&mut self, guess: Option<String>, cost: f64, asked: &Guessing) {
        if asked.images != self.agent.images {
            return; // of another session
        }
        self.pay(cost);
        if matches!(self.guess, Guess::Asked(at) if at == asked.at) {
            self.guess = guess.map_or(Guess::Nothing, Guess::There);
        }
    }

    /// Something beside the work has cost so much.
    fn pay(&mut self, cost: f64) {
        (self.agent.meter.cost, self.dirty) = (self.agent.meter.cost + cost, true);
    }

    fn say(&mut self, hint: impl Into<String>) {
        (self.hint, self.dirty) = (Some((hint.into(), None)), true);
    }

    /// Nobody wants the one that is there, or on its way.
    pub fn forget_guess(&mut self) {
        self.guess = Guess::Nothing;
    }

    /// The guess, as long as it is in the place of the message.
    fn guessed(&self) -> Option<&str> {
        match &self.guess {
            Guess::There(text) if self.input.is_empty() && self.work.is_none() => Some(text),
            _ => None,
        }
    }

    /// Messages that were waiting when the person stopped the turn go back where they were written.
    pub fn restore_queued(&mut self) {
        let waiting = self.agent.inbox.take_all();
        if !waiting.is_empty() {
            let mut text = waiting.join("\n");
            if !self.input.is_empty() {
                text = format!("{text}\n{}", self.input.whole());
            }
            self.input.set(&text);
        }
    }

    pub fn handle_event(&mut self, event: Event) {
        self.dirty = true;
        let label = |app: &mut Self, label| {
            if let Some(work) = &mut app.work {
                work.set_label(label);
            }
        };
        if let Event::Text(_) | Event::Update(_) | Event::Thought(_) | Event::Writing(_) = &event {
            self.work.iter_mut().for_each(Work::hear);
        }
        match event {
            Event::Thinking => {
                if let Some(work) = &mut self.work {
                    work.start_over(None);
                }
            }
            Event::Summarizing => {
                if let Some(work) = &mut self.work {
                    work.start_over(Some("SUMMARIZING"));
                }
            }
            Event::Writing(piece) => {
                if piece.is_empty() {
                    self.end_thought(Block::Command);
                    label(self, "WRITING A COMMAND");
                }
                if let Some(work) = &mut self.work {
                    if piece.is_empty() { work.writing.clear() } else { work.writing.push_str(&piece) }
                }
            }
            Event::Text(text) => {
                label(self, "ANSWERING");
                self.write_stream(&text, false);
            }
            Event::Update(text) => self.write_stream(&text, true),
            Event::Thought(text) => {
                if let Some(work) = &mut self.work {
                    work.add_thought(&text);
                }
            }
            Event::Started { command, description, output } => {
                self.end_stream();
                if let Some(w) = &mut self.work {
                    w.writing.clear();
                    w.running = Some(Running::new(command, description, output));
                }
            }
            Event::Finished(done) => {
                if let Some(work) = &mut self.work {
                    work.running = None;
                }
                self.print_command(done);
            }
            Event::Allowed(sandbox) => self.agent.reach = reach(&sandbox),
            Event::Edited { edit, by_person } => self.print_edit(&edit, by_person),
            Event::EditRefused(why) => self.print_refused_edit(&why),
            Event::Missed(miss) => self.print_miss(&miss),
            Event::Alive => self.work.iter_mut().for_each(Work::hear_nothing_new),
            Event::Retrying { why, wait } => {
                // Half a text that stands there needs a word that lasts.
                let twice = self.stream.is_some();
                if twice {
                    self.begin_again("↳ Broken off", &why);
                }
                if let Some(work) = &mut self.work {
                    work.wait_to_retry(wait, if twice { String::new() } else { why });
                }
            }
            Event::Declined(why) => self.begin_again("↳ Asking another model", &why),
            Event::Delivered(text) => {
                self.input.keep(&text);
                self.print_user_message(&text);
            }
            Event::Meter(meter) => {
                // It is also said when only the context has changed.
                if let Some(work) = self.work.as_mut().filter(|_| meter.round > self.agent.meter.round) {
                    work.end_reply(meter.last.output, self.agent.thinks_aloud);
                }
                self.agent.meter = meter;
            }
            Event::Jobs(jobs) => self.agent.jobs = jobs,
        }
    }

    /// The reply so far counts for nothing, and another one is to come.
    fn begin_again(&mut self, text: &str, why: &str) {
        let note = if self.stream.is_some() { "  the reply starts over" } else { "" };
        let mut lines = vec![Line::of(text, Ink::Ochre).with(note, Ink::Dim)];
        lines.extend(indented(why, Ink::Dim, self.width));
        self.print(lines);
        if let Some(work) = &mut self.work {
            work.start_over(Some("WAITING"));
        }
    }
}
