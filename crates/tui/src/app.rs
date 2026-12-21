//! The interface: what is on the screen, and what the keys do. It knows the agent only through its events.

mod draw;
mod entry;
mod keys;
mod mouse;
mod picker;
mod print;
mod question;
mod suggest;
#[cfg(test)]
mod tests;
mod work;

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use emptiness_core::agent::HARNESS;
use emptiness_core::{Agent, Answer, Cancel, End, Event, Inbox, Job, Meter, Mode, Sandbox};

use crate::files::Files;
use crate::format::{indented, program_name, seconds};
use crate::input::Input;
use crate::line::{Ink, Line, Style};
use crate::markdown::Stream;
use crate::menu::Menu;
use crate::screen::Screen;
use entry::Entry;
use picker::Picker;
use question::OpenQuestion;
use suggest::Suggest;
use work::{Running, Work};

pub use entry::Unfolded;
pub use keys::KEYS;
pub use picker::OnPick;

/// The most rows a list takes.
const MAX_LIST_ROWS: usize = 19;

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
    /// What was marked with the mouse and is to be copied.
    pub marked: Option<String>,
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
    /// Where the pictures of this session are kept.
    images: PathBuf,
    /// Where its programs are looked for.
    path: OsString,
    /// Questions on the side: those still open, and the answers that wait for a text to be complete.
    pub asked: Vec<String>,
    answers: Vec<Answer>,
    /// The text being written, and whether it is only an update between commands.
    stream: Option<(Stream, bool)>,
    work: Option<Work>,
    meter: Meter,
    /// Where the meter is drawn while it moves to its new place.
    drawn_context: f64,
    pub model: String,
    pub effort: String,
    reach: Line,
    /// What commands have left running.
    pub jobs: Vec<Job>,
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
            marked: None,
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
            files: Files::new(agent.sandbox.program("git")),
            cwd: agent.cwd().to_path_buf(),
            show_keys: false,
            input: Input::default(),
            images: images(agent),
            path: agent.sandbox.path(),
            asked: Vec::new(),
            answers: Vec::new(),
            stream: None,
            work: None,
            drawn_context: meter.context as f64,
            meter,
            model: agent.model.id.to_string(),
            effort: agent.model.effort(&agent.effort).to_string(),
            reach: reach(&agent.sandbox),
            jobs: agent.jobs_seen().to_vec(),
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
        (self.reach, self.dirty) = (reach(&agent.sandbox), true);
        self.files.git = agent.sandbox.program("git");
        self.images = images(agent);
        self.jobs = agent.jobs_seen().to_vec();
    }

    /// Messages from earlier starts, to go through with the arrow keys.
    pub fn load_history(&mut self, file: PathBuf) {
        self.input.recall(file);
    }

    pub fn draft(&self) -> String {
        self.input.whole()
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
        self.begin_message();
        (self.opening, self.last_input) = (Some(Opening { since: Instant::now(), text }), Instant::now());
    }

    pub fn begin_turn(&mut self, text: &str) {
        if !text.starts_with(HARNESS) {
            self.input.keep(text);
        }
        self.begin_message();
        self.print_user_message(text);
        self.work = Some(Work::new());
    }

    /// The person runs a command themself.
    pub fn begin_command(&mut self, command: &str) {
        self.input.keep(&format!("!{command}"));
        self.begin_message();
        self.work = Some(Work::new());
    }

    /// The answer to a question on the side. It does not break into a text that is being written.
    pub fn answer_aside(&mut self, answer: Answer) {
        if let Some(i) = self.asked.iter().position(|q| *q == answer.question) {
            self.asked.remove(i);
        }
        (self.meter.cost, self.dirty) = (self.meter.cost + answer.cost, true);
        match self.stream {
            Some(_) => self.answers.push(answer),
            None => self.print_aside(&answer),
        }
    }

    /// What the tab or the window of the terminal is called: where this runs, and whether it needs the person.
    pub fn title(&self) -> String {
        let state = match (&self.question, &self.work) {
            (Some(_), _) => '?',
            (_, Some(_)) => '●',
            _ => '○',
        };
        let folder = self.cwd.file_name().unwrap_or(self.cwd.as_os_str()).to_string_lossy();
        let name: String = folder.chars().filter(|c| !c.is_control()).collect();
        format!("{state} {name}")
    }

    pub fn end_turn(&mut self, end: End) {
        self.end_stream();
        self.end_thought(Block::Other);
        self.work = None;
        self.hint = None; // it may say what cannot be done during the work
        self.notify(if end == End::Done { "Emptiness is done" } else { "Emptiness has stopped" });
        match end {
            End::Done => {}
            End::Interrupted => self.print([Line::of("□ STOPPED", Ink::Mute)]),
            End::Stopped(why) => self.print_stopped(&why),
        }
        self.dirty = true;
    }

    /// Messages that were waiting when the person stopped the turn go back where they were written.
    pub fn restore_queued(&mut self) {
        let waiting: Vec<String> = self.inbox.lock().unwrap().drain(..).collect();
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
            Event::Finished(done) => {
                if let Some(work) = &mut self.work {
                    work.running = None;
                }
                self.print_command(done);
            }
            Event::Allowed(sandbox) => self.reach = reach(&sandbox),
            Event::Edited { edit, by_person } => self.print_edit(&edit, by_person),
            Event::EditRefused(why) => self.print_refused_edit(&why),
            Event::Missed(miss) => self.print_miss(&miss),
            Event::Retrying { why, wait } => {
                self.begin_again(format!("↳ Retrying in {}", seconds(wait).to_lowercase()), &why)
            }
            Event::Declined(why) => self.begin_again("↳ Asking another model".into(), &why),
            Event::Delivered(text) => {
                self.input.keep(&text);
                self.print_user_message(&text);
            }
            Event::Meter(meter) => self.meter = meter,
            Event::Jobs(jobs) => self.jobs = jobs,
        }
    }

    /// The reply so far counts for nothing, and another one is to come.
    fn begin_again(&mut self, text: String, why: &str) {
        let note = if self.stream.is_some() { "  the reply starts over" } else { "" };
        let mut lines = vec![Line::of(text, Ink::Mute).with(note, Ink::Dim)];
        lines.extend(indented(why, Ink::Dim, self.width));
        self.print(lines);
        if let Some(work) = &mut self.work {
            work.start_over("WAITING");
        }
    }
}

fn images(agent: &Agent) -> PathBuf {
    agent.transcript().path().with_file_name("images")
}

/// What commands may do, for the person to see at any time: the further they reach, the louder.
fn reach(sandbox: &Sandbox) -> Line {
    let name = sandbox.mode.name().to_uppercase();
    if sandbox.mode == Mode::Yolo {
        let loud = Style { ink: Ink::Danger, bold: true, invert: true, ..Style::default() };
        return Line::of(format!(" {name} "), loud);
    }
    let mut reach = Line::of(name, if sandbox.mode == Mode::ReadOnly { Ink::Dim } else { Ink::Mute });
    if sandbox.network {
        reach = reach.with(" + NETWORK", Ink::Caution);
    }
    for program in &sandbox.outside {
        reach = reach.with(format!(" + {}", program_name(program).to_uppercase()), Ink::Caution);
    }
    reach
}
