//! The interface: what is on the screen, and what the keys do. It knows the agent only through its events.

mod draw;
mod entry;
mod keys;
mod picker;
mod print;
mod question;
mod suggest;
#[cfg(test)]
mod tests;
mod work;

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use emptiness_core::{Agent, Cancel, End, Event, Inbox, Meter, Mode};

use crate::diff::Diff;
use crate::files::Files;
use crate::format::{indented, seconds, short, tenths};
use crate::input::Input;
use crate::line::{Ink, Line, Style};
use crate::markdown::Stream;
use crate::menu::Menu;
use crate::screen::Screen;
use entry::{Command, Entry};
use picker::Picker;
use question::OpenQuestion;
use suggest::Suggest;
use work::{Running, Work};

pub use entry::Unfolded;
pub use keys::KEYS;
pub use picker::OnPick;

/// The most rows a list takes.
const MAX_LIST_ROWS: usize = 13;

#[derive(Debug, PartialEq)]
pub enum Action {
    Send(String),
    /// A command and what follows it.
    Command(&'static str, String),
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

/// What was printed last. Commands stand close together; everything else has an empty line before it.
#[derive(PartialEq, Clone, Copy)]
enum Block {
    Nothing,
    Command,
    Other,
}

/// The first screen. The circle moves for as long as someone may be looking at it.
struct Opening {
    since: Instant,
    text: Vec<Line>,
}

pub struct App<W: Write> {
    pub screen: Screen<W>,
    width: usize,
    height: usize,
    /// What is finished and not printed yet.
    pending: Vec<Entry>,
    /// What was printed since the person's last message, and how many rows of the window above the live lines it has.
    printed: Vec<Entry>,
    printed_rows: usize,
    pub unfolded: Unfolded,
    /// How long the model thought since the last answer.
    thought_for: Option<Duration>,
    last_block: Block,
    opening: Option<Opening>,
    animated: bool,
    focused: bool,
    last_input: Instant,
    question: Option<OpenQuestion>,
    picker: Option<Picker>,
    suggesting: Suggest,
    suggestions: Menu,
    /// The text whose list was closed, or which came from the history and is not being written.
    dismissed: Option<String>,
    files: Files,
    cwd: PathBuf,
    /// Whether the keys are explained under the input.
    show_keys: bool,
    input: Input,
    /// The text being written, and whether it is only an update between commands.
    stream: Option<(Stream, bool)>,
    work: Option<Work>,
    meter: Meter,
    /// Where the meter is drawn while it moves to its new place.
    drawn_context: f64,
    pub model: String,
    pub effort: String,
    /// What is unusual about the sandbox.
    sandbox_label: &'static str,
    turns: usize,
    hint: Option<String>,
    inbox: Inbox,
    cancel: Cancel,
    press_again: Option<PressAgain>,
    dirty: bool,
    last_draw: Instant,
}

impl<W: Write> App<W> {
    pub fn new(screen: Screen<W>, size: (usize, usize), agent: &Agent) -> Self {
        let meter = agent.meter();
        Self {
            screen,
            width: size.0,
            height: size.1,
            pending: Vec::new(),
            printed: Vec::new(),
            printed_rows: 0,
            unfolded: Unfolded::default(),
            thought_for: None,
            last_block: Block::Nothing,
            opening: None,
            animated: std::env::var("EMPTINESS_MOTION").as_deref() != Ok("off"),
            focused: true,
            last_input: Instant::now(),
            question: None,
            picker: None,
            suggesting: Suggest::Nothing,
            suggestions: Menu::default(),
            dismissed: None,
            files: Files::default(),
            cwd: agent.cwd().to_path_buf(),
            show_keys: false,
            input: Input::default(),
            stream: None,
            work: None,
            drawn_context: meter.context as f64,
            meter,
            model: agent.model.id.to_string(),
            effort: agent.model.effort(&agent.effort).to_string(),
            sandbox_label: sandbox_label(agent),
            turns: 0,
            hint: None,
            inbox: agent.inbox.clone(),
            cancel: agent.cancel.clone(),
            press_again: None,
            dirty: true,
            last_draw: Instant::now() - Duration::from_secs(1),
        }
    }

    /// The agent was replaced or changed.
    pub fn sync(&mut self, agent: &Agent) {
        (self.inbox, self.cancel, self.meter) = (agent.inbox.clone(), agent.cancel.clone(), agent.meter());
        (self.model, self.effort) = (agent.model.id.to_string(), agent.model.effort(&agent.effort).to_string());
        (self.sandbox_label, self.dirty) = (sandbox_label(agent), true);
    }

    /// Messages from earlier starts, to go through with the arrow keys.
    pub fn load_history(&mut self, file: PathBuf) {
        self.input.recall(file);
    }

    pub fn draft(&self) -> &str {
        self.input.text()
    }

    /// Puts something in the input to be continued.
    pub fn set_draft(&mut self, text: &str) {
        self.input.set(text);
        self.dirty = true;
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
        (self.turns, self.dirty) = (0, true);
        self.forget_printed();
        (self.opening, self.last_input) = (Some(Opening { since: Instant::now(), text }), Instant::now());
    }

    /// What is in the window stays as it is from now on.
    fn forget_printed(&mut self) {
        self.printed.clear();
        (self.printed_rows, self.thought_for) = (0, None);
    }

    pub fn begin_turn(&mut self, text: &str) {
        self.input.keep(text);
        self.forget_printed();
        self.print_user_message(text);
        self.work = Some(Work::new());
    }

    pub fn end_turn(&mut self, end: End) {
        self.end_stream();
        self.end_thought(Block::Other);
        self.work = None;
        self.notify(if end == End::Done { "Emptiness is done" } else { "Emptiness has stopped" });
        match end {
            End::Done => {}
            End::Interrupted => self.print([Line::of("□ STOPPED", Ink::Mute)]),
            End::Stopped(why) => {
                let label = Style { invert: true, ..Style::default() };
                let mut lines = vec![Line::of(" STOPPED ", label)];
                lines.extend(why.lines().flat_map(|l| indented(l, Ink::Full, self.width)));
                self.print(lines);
            }
        }
        self.dirty = true;
    }

    /// Messages that were waiting when the person stopped the turn go back where they were written.
    pub fn restore_queued(&mut self) {
        let waiting: Vec<String> = self.inbox.lock().unwrap().drain(..).collect();
        if !waiting.is_empty() {
            let mut text = waiting.join("\n");
            if !self.input.is_empty() {
                text = format!("{text}\n{}", self.input.text());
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
        match event {
            Event::Thinking => {
                if let Some(work) = &mut self.work {
                    work.start_over("THINKING");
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
                    w.running = Some(Running { command, description, output, since: Instant::now() });
                }
            }
            Event::Finished { label, ok, took, last, changes } => {
                let Some(run) = self.work.as_mut().and_then(|w| w.running.take()) else { return };
                let style = if ok { Ink::Dim.into() } else { Style { bold: true, ..Style::default() } };
                let right = Line::of(label.to_uppercase(), style).with(format!("  {}", tenths(took)), Ink::Dim);
                let diffs = changes.iter().map(|c| Diff::of(c, &self.cwd)).collect();
                self.print_command(Command { text: run.command, description: run.description, right, last, diffs });
            }
            Event::Edited { edit, by_person } => {
                let (before, after) = (edit.tokens_before as f64, edit.tokens_after as f64);
                let verb = match (by_person, after <= before) {
                    (true, _) => "EDITED BY YOU",
                    (_, true) => "EMPTIED",
                    _ => "REWRITTEN",
                };
                let change = format!("{:+.0}%", (after - before) / before.max(1.0) * 100.0).replace('-', "−");
                let line = Line::of(format!("○ {verb}  "), Style { bold: true, ..Style::default() })
                    .with(format!("{} → {}", short(before as u64), short(after as u64)), Ink::Full)
                    .with(format!("  {} → {} MESSAGES", edit.messages_before, edit.messages_after), Ink::Dim)
                    .and_right(Line::of(change, Ink::Full), self.width);
                self.print([line]);
            }
            Event::EditRefused(why) => {
                let mut lines =
                    vec![Line::of("○ CONTEXT KEPT", Ink::Full).with("  the edit could not be used", Ink::Mute)];
                lines.extend(indented(&why, Ink::Dim, self.width));
                self.print(lines);
            }
            Event::Retrying { why, wait } => {
                let again = self.stream.is_some();
                let text = format!("↳ Retrying in {}", seconds(wait).to_lowercase());
                let note = if again { "  the reply starts over" } else { "" };
                let mut lines = vec![Line::of(text, Ink::Mute).with(note, Ink::Dim)];
                lines.extend(indented(&why, Ink::Dim, self.width));
                self.print(lines);
                if let Some(work) = &mut self.work {
                    work.start_over("WAITING");
                }
            }
            Event::Delivered(text) => {
                self.input.keep(&text);
                self.print_user_message(&text);
            }
            Event::Meter(meter) => self.meter = meter,
        }
    }
}

/// What someone should know about the sandbox at any time, because it is not as usual.
fn sandbox_label(agent: &Agent) -> &'static str {
    match (agent.sandbox.mode, agent.sandbox.network) {
        (Mode::Off, _) => "NO SANDBOX",
        (Mode::ReadOnly, false) => "READ-ONLY",
        (Mode::ReadOnly, true) => "READ-ONLY, NETWORK ON",
        (Mode::Workspace, true) => "NETWORK ON",
        (Mode::Workspace, false) => "",
    }
}
