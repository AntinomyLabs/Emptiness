//! What is on the screen, and what the keys do.

use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{Event as Terminal, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use emptiness_core::transcript::{Raw, role, text_of};
use emptiness_core::{Agent, Cancel, End, Event, Inbox, Meter, Mode, Question, bash};
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use crate::files::{Files, folders};
use crate::input::{INDENT, Input};
use crate::line::{Ink, Line, Style};
use crate::markdown::Stream;
use crate::menu::{Item, Menu, best};
use crate::opening::{STILL, circle};
use crate::screen::Screen;

pub const COMMANDS: [(&str, &str); 12] = [
    ("/new", "start a new session"),
    ("/resume", "go back to an earlier session"),
    ("/model", "choose the model"),
    ("/effort", "choose how much the model thinks"),
    ("/context", "see what fills the context; edit opens it"),
    ("/copy", "copy the last answer"),
    ("/workspace", "choose which folders can be changed"),
    ("/sandbox", "choose what commands may do"),
    ("/login", "sign in"),
    ("/logout", "remove the stored sign-in"),
    ("/help", "show commands and keys"),
    ("/quit", "leave; emptiness -c comes back"),
];

/// What people type out of habit.
const ALIASES: [(&str, &str); 3] = [("/exit", "/quit"), ("/clear", "/new"), ("/permissions", "/sandbox")];

pub const KEYS: [(&str, &str); 11] = [
    ("enter", "send; while it works, send when the command is done"),
    ("shift+enter", "new line (alt+enter and ctrl+j too)"),
    ("/", "commands"),
    ("@", "find a file"),
    ("up, down", "earlier messages"),
    ("ctrl+r", "search earlier messages"),
    ("ctrl+g", "write in your editor"),
    ("esc", "stop; twice to clear the input"),
    ("ctrl+l", "clear the window"),
    ("ctrl+z", "suspend; fg comes back"),
    ("ctrl+c", "stop; twice to quit"),
];

/// The most rows a list takes.
const LIST: usize = 12;
/// How much of a thought is kept to show the end of it, in bytes.
const THOUGHT: usize = 2000;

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

/// What happens with the choice from a list that was put up.
#[derive(Clone, Copy, PartialEq)]
pub enum Then {
    /// It follows this command.
    Run(&'static str),
    /// It goes into the input.
    Write,
}

/// A list in the place of the input.
struct Picker {
    title: String,
    menu: Menu,
    then: Then,
    /// What was typed to narrow the list down, and everything that can be found.
    search: Option<(String, Vec<Item>)>,
}

/// What the list under the input is about.
#[derive(Clone, Copy, PartialEq, Default)]
enum Suggest {
    #[default]
    Nothing,
    Commands,
    /// Files, for the word that begins here.
    Files(usize),
    Folders,
}

/// A key that has to come twice.
#[derive(Clone, Copy, PartialEq)]
enum Twice {
    Quit,
    Clear,
}

/// What was printed last. Commands stand close together; everything else has an empty line before it.
#[derive(PartialEq, Clone, Copy)]
enum Last {
    Nothing,
    Command,
    Other,
}

struct Work {
    label: &'static str,
    /// The end of what the model is thinking right now. It is shown while it lasts and not printed.
    thought: String,
    since: Instant,
    running: Option<Running>,
}

struct Running {
    command: String,
    description: String,
    output: PathBuf,
    since: Instant,
}

/// The first screen. The circle moves for as long as someone may be looking at it.
struct Opening {
    since: Instant,
    text: Vec<Line>,
}

/// How long the circle moves after the last key.
const ATTENTION: Duration = Duration::from_secs(120);
/// How long the keys must have been quiet before one of them answers a question. Someone who is typing when the
/// question comes up must not agree to it by accident.
const QUIET: Duration = Duration::from_millis(600);

struct Asked {
    question: Question,
    menu: Menu,
    quiet_since: Instant,
    /// The arrow keys were used, so whoever presses enter next means it.
    meant: bool,
    /// What was typed so far, when the answer is a secret.
    typed: String,
}

pub struct App<W: Write> {
    pub screen: Screen<W>,
    width: usize,
    height: usize,
    /// Finished lines that are not printed yet.
    done: Vec<Line>,
    last: Last,
    opening: Option<Opening>,
    motion: bool,
    focused: bool,
    touched: Instant,
    asked: Option<Asked>,
    picker: Option<Picker>,
    suggest: Suggest,
    suggested: Menu,
    /// The text whose list was closed, or which came from the history and is not being written.
    quiet: Option<String>,
    files: Files,
    cwd: PathBuf,
    /// Whether the keys are explained under the input.
    keys: bool,
    input: Input,
    /// The text being written, and whether it is only an update between commands.
    stream: Option<(Stream, bool)>,
    work: Option<Work>,
    meter: Meter,
    /// Where the meter is drawn while it moves to its new place.
    shown: f64,
    pub model: String,
    pub effort: String,
    /// What is unusual about the sandbox.
    limits: &'static str,
    turns: usize,
    hint: Option<String>,
    inbox: Inbox,
    cancel: Cancel,
    twice: Option<Twice>,
    dirty: bool,
    drawn: Instant,
}

impl<W: Write> App<W> {
    pub fn new(screen: Screen<W>, size: (usize, usize), agent: &Agent) -> Self {
        let meter = agent.meter();
        Self {
            screen,
            width: size.0,
            height: size.1,
            done: Vec::new(),
            last: Last::Nothing,
            opening: None,
            motion: std::env::var("EMPTINESS_MOTION").as_deref() != Ok("off"),
            focused: true,
            touched: Instant::now(),
            asked: None,
            picker: None,
            suggest: Suggest::Nothing,
            suggested: Menu::default(),
            quiet: None,
            files: Files::default(),
            cwd: agent.cwd().to_path_buf(),
            keys: false,
            input: Input::default(),
            stream: None,
            work: None,
            shown: meter.context as f64,
            meter,
            model: agent.model.id.to_string(),
            effort: agent.model.effort(&agent.effort).to_string(),
            limits: limits(agent),
            turns: 0,
            hint: None,
            inbox: agent.inbox.clone(),
            cancel: agent.cancel.clone(),
            twice: None,
            dirty: true,
            drawn: Instant::now() - Duration::from_secs(1),
        }
    }

    /// The agent was replaced or changed.
    pub fn follow(&mut self, agent: &Agent) {
        (self.inbox, self.cancel, self.meter) = (agent.inbox.clone(), agent.cancel.clone(), agent.meter());
        (self.model, self.effort) = (agent.model.id.to_string(), agent.model.effort(&agent.effort).to_string());
        (self.limits, self.dirty) = (limits(agent), true);
    }

    /// Messages from earlier starts, to go through with the arrow keys.
    pub fn recall(&mut self, file: PathBuf) {
        self.input.recall(file);
    }

    pub fn draft(&self) -> &str {
        self.input.text()
    }

    /// Puts something in the input to be continued.
    pub fn write_for(&mut self, text: &str) {
        self.input.set(text);
        self.dirty = true;
    }

    /// Puts up a list to choose from. With `search` it can be narrowed down by typing.
    pub fn pick(&mut self, title: &str, items: Vec<Item>, search: bool, then: Then) {
        let search = search.then(|| (String::new(), items.clone()));
        self.picker = Some(Picker { title: title.to_uppercase(), menu: Menu::new(items), then, search });
        self.dirty = true;
    }

    /// Calls someone who is looking at another window.
    fn call(&mut self, text: &str) {
        if !self.focused {
            let _ = self.screen.call(text);
        }
    }

    /// Begins a session: where it runs, what that means, and above it the circle until something is said.
    pub fn open(&mut self, directory: &str, notes: &[String]) {
        let bold = Style { bold: true, ..Style::default() };
        let version = format!(" v{}", env!("CARGO_PKG_VERSION"));
        let mut text = vec![Line::of("○ Emptiness", bold).with(version, Ink::Dim).cut(self.width)];
        text.extend(indented(directory, Ink::Mute, self.width));
        for note in notes {
            text.push(Line::new());
            text.extend(indented(note, Ink::Mute, self.width));
        }
        (self.turns, self.dirty) = (0, true);
        (self.opening, self.touched) = (Some(Opening { since: Instant::now(), text }), Instant::now());
    }

    fn moving(&self) -> bool {
        self.opening.is_some() && self.motion && self.focused && self.touched.elapsed() < ATTENTION
    }

    /// The first screen, in the same height whatever stands below it, so that a menu does not change the picture.
    fn first_screen(&self, opening: &Opening) -> Vec<Line> {
        let t = if self.motion { opening.since.elapsed().as_secs_f32() } else { STILL };
        let mut lines = vec![Line::new()];
        lines.extend(circle(self.width, self.height.saturating_sub(opening.text.len() + 8), t));
        if lines.len() > 1 {
            lines.push(Line::new());
        }
        lines.extend(opening.text.iter().cloned());
        lines
    }

    // ---- What gets printed

    pub fn print(&mut self, lines: impl IntoIterator<Item = Line>) {
        self.end_stream();
        self.separate(Last::Other);
        self.done.extend(lines);
        self.dirty = true;
    }

    fn separate(&mut self, next: Last) {
        if let Some(opening) = self.opening.take() {
            self.done.push(Line::new());
            self.done.extend(opening.text);
            self.last = Last::Other;
        }
        if self.last != Last::Nothing && !(self.last == Last::Command && next == Last::Command) {
            self.done.push(Line::new());
        }
        self.last = next;
    }

    /// Prints text under a label, as everything the program itself has to say.
    pub fn notice(&mut self, label: &str, text: &str) {
        let mut lines = vec![Line::of(format!("■ {}", label.to_uppercase()), Ink::Full)];
        for line in text.lines() {
            lines.extend(indented(line, Ink::Mute, self.width));
        }
        self.print(lines);
    }

    fn person(&mut self, text: &str) {
        self.turns += 1;
        let number = Line::of(format!("({:02})", self.turns), Ink::Dim);
        let bold = Style { bold: true, ..Style::default() };
        let mut lines =
            vec![Line::of("─".repeat(self.width), Ink::Rule), Line::of("■ YOU", bold).and_right(number, self.width)];
        for line in text.trim_end().lines() {
            lines.extend(indented(line, Ink::Full, self.width));
        }
        self.print(lines);
    }

    fn write(&mut self, text: &str, update: bool) {
        if self.stream.as_ref().is_none_or(|s| s.1 != update) {
            // Nothing is printed for a piece that is only white space.
            if text.trim().is_empty() {
                return;
            }
            self.end_stream();
            self.separate(Last::Other);
            self.stream = Some((Stream::new(if update { Ink::Mute } else { Ink::Full }), update));
        }
        if let Some((stream, _)) = &mut self.stream {
            stream.push(text);
        }
    }

    fn end_stream(&mut self) {
        if let Some((mut stream, _)) = self.stream.take() {
            self.done.extend(stream.finish(self.width));
        }
    }

    /// The last turns of a session that is taken up again.
    pub fn replay(&mut self, items: &[Raw]) {
        let said = |m: &Raw| {
            let text = text_of(m);
            let text = text.rsplit_once("</environment>").map_or(text.as_str(), |t| t.1).trim().to_string();
            (role(m) == "user" && !text.is_empty() && !text.starts_with("[harness]")).then_some(text)
        };
        let turns: Vec<usize> = (0..items.len()).filter(|&i| said(&items[i]).is_some()).collect();
        let from = turns[turns.len().saturating_sub(3)..].first().copied().unwrap_or(0);
        self.turns = turns.iter().filter(|&&i| i < from).count();
        for item in &items[from..] {
            if let Some(text) = said(item) {
                self.person(&text);
            } else if role(item) == "assistant" {
                self.write(&text_of(item), false);
                self.end_stream();
                let v: Value = serde_json::from_str(item.get()).unwrap_or_default();
                for call in v["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "tool_use") {
                    let (command, description) = (&call["input"]["command"], &call["input"]["description"]);
                    self.separate(Last::Command);
                    let lines = command_lines(
                        command.as_str().unwrap_or_default(),
                        description.as_str().unwrap_or_default(),
                        Line::new(),
                        self.width,
                    );
                    self.done.extend(lines);
                }
            }
        }
    }

    // ---- What the agent does

    pub fn begin(&mut self, text: &str) {
        self.input.keep(text);
        self.person(text);
        self.work = Some(Work { label: "THINKING", thought: String::new(), since: Instant::now(), running: None });
    }

    pub fn end(&mut self, end: End) {
        self.end_stream();
        self.work = None;
        self.call(if end == End::Done { "Emptiness is done" } else { "Emptiness has stopped" });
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
    pub fn take_back(&mut self) {
        let waiting: Vec<String> = self.inbox.lock().unwrap().drain(..).collect();
        if !waiting.is_empty() {
            let mut text = waiting.join("\n");
            if !self.input.is_empty() {
                text = format!("{text}\n{}", self.input.text());
            }
            self.input.set(&text);
        }
    }

    pub fn event(&mut self, event: Event) {
        self.dirty = true;
        let label = |app: &mut Self, label| {
            if let Some(w) = &mut app.work {
                w.label = label;
                w.thought.clear();
            }
        };
        match event {
            Event::Thinking => label(self, "THINKING"),
            Event::Writing => label(self, "WRITING A COMMAND"),
            Event::Text(text) => {
                label(self, "ANSWERING");
                self.write(&text, false);
            }
            Event::Update(text) => self.write(&text, true),
            Event::Thought(text) => {
                if let Some(w) = &mut self.work {
                    w.thought.push_str(&text);
                    let start = w.thought.floor_char_boundary(w.thought.len().saturating_sub(THOUGHT));
                    w.thought.drain(..start);
                }
            }
            Event::Started { command, description, output } => {
                self.end_stream();
                if let Some(w) = &mut self.work {
                    w.running = Some(Running { command, description, output, since: Instant::now() });
                }
            }
            Event::Finished { label, ok, took, last } => {
                let Some(run) = self.work.as_mut().and_then(|w| w.running.take()) else { return };
                let style = if ok { Ink::Dim.into() } else { Style { bold: true, ..Style::default() } };
                let right = Line::of(label.to_uppercase(), style).with(format!("  {}", tenths(took)), Ink::Dim);
                self.separate(Last::Command);
                self.done.extend(command_lines(&run.command, &run.description, right, self.width));
                self.done.extend(last.iter().map(|l| Line::of(format!("  {l}"), Ink::Mute).cut(self.width)));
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
                label(self, "WAITING");
            }
            Event::Delivered(text) => {
                self.input.keep(&text);
                self.person(&text);
            }
            Event::Meter(meter) => self.meter = meter,
        }
    }

    // ---- Questions

    /// Puts a question. What it is about is printed whole, above the keys that answer it.
    pub fn ask(&mut self, question: Question) {
        let bold = Style { bold: true, ..Style::default() };
        let mut lines = vec![Line::of(format!("■ {}", question.title.to_uppercase()), bold)];
        for line in visible(&question.text).lines() {
            lines.extend(indented(line, Ink::Mute, self.width));
        }
        if let Some(command) = &question.command {
            let (first, rest) = (Line::of("  $ ", Ink::Dim), Line::of("    ", Ink::Dim));
            for (i, line) in visible(command).lines().enumerate() {
                lines.extend(Line::of(line, Ink::Full).wrap(self.width, if i == 0 { &first } else { &rest }, &rest));
            }
        }
        self.print(lines);
        self.call("Emptiness has a question");
        let items = question.choices.iter().map(|c| Item::new(choice(c), "", ""));
        let menu = Menu::new(items.collect());
        self.asked = Some(Asked { question, menu, quiet_since: Instant::now(), meant: false, typed: String::new() });
    }

    /// A key while a question is open.
    fn answer(&mut self, mut asked: Asked, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let quiet = std::mem::replace(&mut asked.quiet_since, Instant::now()).elapsed() >= QUIET;
        let secret = asked.question.choices.is_empty();
        match key.code {
            // Going away without an answer. A turn ends with it.
            KeyCode::Esc | KeyCode::Char('c') if ctrl || key.code == KeyCode::Esc => {
                self.cancel.cancel();
                return;
            }
            KeyCode::Char('u') if ctrl => asked.typed.clear(),
            KeyCode::Char(c) if secret && !ctrl => asked.typed.push(c),
            KeyCode::Backspace if secret => drop(asked.typed.pop()),
            KeyCode::Enter if secret => return drop(asked.question.answer.send(asked.typed)),
            KeyCode::Up | KeyCode::Down => {
                asked.menu.go(if key.code == KeyCode::Up { -1 } else { 1 });
                asked.meant |= quiet;
            }
            KeyCode::Enter if quiet || asked.meant => {
                let chosen = asked.menu.row();
                return self.decide(asked, chosen);
            }
            KeyCode::Char(c) if !ctrl && quiet => {
                let typed = c.to_ascii_lowercase();
                if let Some(chosen) = asked.question.choices.iter().position(|choice| choice.0 == typed) {
                    return self.decide(asked, chosen);
                }
            }
            _ => {}
        }
        self.asked = Some(asked);
    }

    fn decide(&mut self, asked: Asked, chosen: usize) {
        let Some(chosen) = asked.question.choices.get(chosen) else { return };
        self.done.push(indent().with(choice(chosen), Ink::Mute).cut(self.width));
        let _ = asked.question.answer.send(chosen.0.to_string());
    }

    // ---- Drawing

    /// When the screen should be drawn next. `None` while nothing moves: an idle program does no work at all.
    pub fn due(&self) -> Option<Instant> {
        let wait = match &self.work {
            _ if self.dirty => 16,
            _ if self.shown != self.meter.context as f64 => 33,
            _ if self.files.busy() => 30,
            _ if self.moving() => 50,
            _ if self.asked.is_some() => return None,
            Some(w) if w.running.is_some() => 250,
            Some(_) => 500,
            None => return None,
        };
        Some(self.drawn + Duration::from_millis(wait))
    }

    pub fn draw(&mut self) -> io::Result<()> {
        let target = self.meter.context as f64;
        self.shown += (target - self.shown) * 0.3;
        if (target - self.shown).abs() < self.meter.window as f64 / self.width.max(1) as f64 / 4.0 {
            self.shown = target;
        }
        if let Some((stream, _)) = &mut self.stream {
            self.done.extend(stream.settle(self.width));
        }

        let placeholder = match self.work {
            Some(_) => "Add a message while it works",
            None => "Describe a task   / commands   @ files   ? keys",
        };
        self.suggest();
        let (input, (row, mut column)) = match &self.asked {
            Some(a) if a.question.choices.is_empty() => {
                let hidden = "•".repeat(a.typed.chars().count().min(self.width.saturating_sub(INDENT + 1)));
                let shown = if hidden.is_empty() { "Paste it here, then press enter" } else { &hidden };
                let ink = if hidden.is_empty() { Ink::Dim } else { Ink::Full };
                let line = Line::of("› ", Ink::Full).with(shown, ink).cut(self.width);
                (vec![line], (0, INDENT + hidden.chars().count()))
            }
            _ => self.input.view(self.width, placeholder),
        };
        let mut bottom = vec![Line::new(), self.rule()];
        let mut cursor = bottom.len() + row;
        // Two rows stay for what is above.
        let rows = self.height.saturating_sub(input.len() + 6).clamp(1, LIST);
        if let Some(picker) = &mut self.picker {
            let (lines, at) = picker.view(self.width, rows);
            (cursor, column) = (bottom.len() + at.0, at.1);
            bottom.extend(lines);
        } else {
            bottom.extend(input);
            bottom.extend(self.footer(rows));
        }

        let mut top = self.activity();
        let room = self.height.saturating_sub(bottom.len() + 1);
        if let Some((stream, _)) = &self.stream {
            let mut tail = stream.tail(self.width);
            let keep = room.saturating_sub(top.len());
            tail.drain(..tail.len().saturating_sub(keep));
            tail.append(&mut top);
            top = tail;
        }
        if let Some(opening) = &self.opening {
            top = self.first_screen(opening);
            top.drain(..top.len().saturating_sub(room));
        }
        top.truncate(room);
        let mut at = (top.len() + cursor, column);
        if let Some(asked) = self.asked.as_ref().filter(|a| !a.question.choices.is_empty()) {
            // Below the choices is one more row.
            let rows = asked.question.choices.len() + 1;
            at = ((top.len() + asked.menu.row()).saturating_sub(rows), 0);
        }
        top.append(&mut bottom);
        self.screen.draw(&std::mem::take(&mut self.done), top, at)?;
        (self.dirty, self.drawn) = (false, Instant::now());
        Ok(())
    }

    /// The line above the input is the context: the bright part is in use.
    fn rule(&self) -> Line {
        let used = (self.shown / self.meter.window as f64 * self.width as f64).ceil() as usize;
        let used = used.min(self.width);
        Line::of("─".repeat(used), Ink::Full).with("─".repeat(self.width - used), Ink::Rule)
    }

    fn footer(&mut self, rows: usize) -> Vec<Line> {
        if let Some(hint) = &self.hint {
            return vec![indent().with(hint, Ink::Full).cut(self.width)];
        }
        if self.keys {
            let keys = KEYS.iter().take(rows);
            let line = |k: &(&str, &str)| indent().with(format!("{:<14}", k.0), Ink::Full).with(k.1, Ink::Mute);
            return keys.map(|k| line(k).cut(self.width)).collect();
        }
        let enter = match self.suggest {
            Suggest::Nothing => "",
            Suggest::Commands => "enter run   tab complete",
            Suggest::Files(_) => "enter insert",
            Suggest::Folders => "enter open",
        };
        if !enter.is_empty() {
            let (mut lines, _) = self.suggested.view(self.width, rows);
            lines.push(help(enter, "esc close").cut(self.width));
            return lines;
        }
        let m = &self.meter;
        let left = indent()
            .with(self.model.to_uppercase(), Ink::Mute)
            .with(format!(" / {}", self.effort.to_uppercase()), Ink::Dim)
            .with(if self.limits.is_empty() { "" } else { "   " }, Ink::Full)
            .with(self.limits, Ink::Full);
        let mut right = Line::of(short(m.context), Ink::Mute).with(format!(" / {}", short(m.window)), Ink::Dim);
        if let Some(rate) = m.usage.hit_rate() {
            right = right.with("   CACHE ", Ink::Dim).with(format!("{rate}%"), Ink::Mute);
        }
        right = right.with(format!("   {}", dollars(m.cost)), Ink::Mute);
        vec![left.and_right(right, self.width)]
    }

    fn activity(&self) -> Vec<Line> {
        if let Some(asked) = &self.asked {
            let esc = if self.work.is_some() { "esc stop" } else { "esc cancel" };
            let mut lines = vec![Line::new()];
            if asked.question.choices.is_empty() {
                lines.push(indent().with(esc, Ink::Dim));
            } else {
                lines.extend(asked.menu.lines(self.width));
                lines.push(help("enter choose", esc).cut(self.width));
            }
            return lines;
        }
        let Some(work) = &self.work else { return Vec::new() };
        let stop = |since: Instant| Line::of(seconds(since.elapsed()), Ink::Mute).with("   (ESC) STOP", Ink::Dim);
        let mut lines = Vec::new();
        if self.stream.is_some() || self.last != Last::Nothing {
            lines.push(Line::new());
        }
        match &work.running {
            Some(run) => {
                if self.last == Last::Command {
                    lines.clear();
                }
                lines.extend(command_lines(&run.command, &run.description, stop(run.since), self.width));
                let output = bash::last_lines(&run.output, 3);
                lines.extend(output.iter().map(|l| Line::of(format!("  {l}"), Ink::Mute).cut(self.width)));
            }
            None => {
                // Full and empty in turn.
                let square = if work.since.elapsed().as_secs() % 2 == 0 { "■" } else { "□" };
                lines.push(
                    Line::of(format!("{square} {}", work.label), Ink::Full).and_right(stop(work.since), self.width),
                );
                let thought = work.thought.lines().filter(|l| !l.trim().is_empty());
                let thought: Vec<Line> = thought.flat_map(|l| indented(l, Ink::Dim, self.width)).collect();
                lines.extend_from_slice(&thought[thought.len().saturating_sub(3)..]);
            }
        }
        for text in self.inbox.lock().unwrap().iter() {
            let first = text.lines().next().unwrap_or_default();
            let next = Line::of("↳ NEXT  ", Ink::Dim).with(first, Ink::Mute);
            lines.push(next.and_right(Line::of("(↑) EDIT", Ink::Dim), self.width));
        }
        lines
    }

    // ---- Keys

    pub fn terminal(&mut self, event: Terminal) -> io::Result<Option<Action>> {
        (self.dirty, self.touched) = (true, Instant::now());
        match event {
            Terminal::FocusGained => self.focused = true,
            Terminal::FocusLost => self.focused = false,
            Terminal::Paste(text) if self.asked.is_some() => {
                let asked = self.asked.as_mut().filter(|a| a.question.choices.is_empty());
                if let Some(asked) = asked {
                    asked.typed.extend(text.trim().chars().filter(|c| !c.is_control()));
                }
            }
            Terminal::Paste(text) if self.picker.is_some() => {
                text.chars().filter(|c| !c.is_control()).for_each(|c| self.narrow(|s| s.push(c)));
            }
            Terminal::Key(key) if key.kind != KeyEventKind::Release => return Ok(self.key(key)),
            Terminal::Paste(text) => {
                self.keys = false;
                self.input.insert(&text);
            }
            Terminal::Resize(width, height) => {
                (self.width, self.height) = (width as usize, height as usize);
                self.screen.resize(self.width)?;
            }
            _ => {}
        }
        Ok(None)
    }

    /// Works out what the list under the input has to offer for what is in it.
    fn suggest(&mut self) {
        let text = self.input.text();
        self.suggest = Suggest::Nothing;
        if self.quiet.as_deref() == Some(text) || self.asked.is_some() || self.picker.is_some() {
            return;
        }
        let items: Vec<Item> = if text.starts_with('/') && !text.contains(char::is_whitespace) {
            self.suggest = Suggest::Commands;
            commands(text)
        } else if let Some(typed) = text.strip_prefix("/workspace add ").filter(|t| !t.contains('\n')) {
            self.suggest = Suggest::Folders;
            folders(typed, &self.cwd)
        } else if let Some((from, typed)) = self.input.word('@') {
            self.suggest = Suggest::Files(from);
            self.files.look(&self.cwd);
            let found = best(typed, self.files.get().iter().map(String::as_str), 100);
            found.into_iter().map(|f| Item::new(f, "", f)).collect()
        } else {
            Vec::new()
        };
        self.suggested.set(items);
        if self.suggested.is_empty() {
            self.suggest = Suggest::Nothing;
        }
    }

    /// A key while a list is under the input. `None` when it is none of the list's.
    fn suggestion(&mut self, key: KeyEvent) -> Option<Option<Action>> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Up => self.suggested.go(-1),
            KeyCode::Down => self.suggested.go(1),
            KeyCode::Char('p') if ctrl => self.suggested.go(-1),
            KeyCode::Char('n') if ctrl => self.suggested.go(1),
            KeyCode::PageUp => self.suggested.go(1 - LIST as isize),
            KeyCode::PageDown => self.suggested.go(LIST as isize - 1),
            KeyCode::Esc => self.quiet = Some(self.input.text().to_string()),
            KeyCode::Enter | KeyCode::Tab if key.modifiers.is_empty() => {
                let chosen = self.suggested.chosen()?.value.clone();
                match self.suggest {
                    Suggest::Commands if key.code == KeyCode::Tab => self.input.set(&format!("{chosen} ")),
                    Suggest::Commands => {
                        let name = COMMANDS.iter().find(|c| c.0 == chosen)?.0;
                        return Some(self.run(name, ""));
                    }
                    Suggest::Files(from) => {
                        let quote = if chosen.contains(char::is_whitespace) { "\"" } else { "" };
                        self.input.replace(from, &format!("{quote}{chosen}{quote} "));
                    }
                    // The folder that is typed already.
                    Suggest::Folders if chosen.is_empty() => return (key.code == KeyCode::Tab).then_some(None),
                    Suggest::Folders => self.input.set(&format!("/workspace add {chosen}")),
                    Suggest::Nothing => return None,
                }
            }
            _ => return None,
        }
        Some(None)
    }

    /// A key while a list is in the place of the input.
    fn choose(&mut self, key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let picker = self.picker.as_mut()?;
        match key.code {
            KeyCode::Up => picker.menu.go(-1),
            KeyCode::Down => picker.menu.go(1),
            KeyCode::Char('p') if ctrl => picker.menu.go(-1),
            KeyCode::Char('n' | 'r') if ctrl => picker.menu.go(1),
            KeyCode::PageUp => picker.menu.go(1 - LIST as isize),
            KeyCode::PageDown => picker.menu.go(LIST as isize - 1),
            KeyCode::Esc => self.picker = None,
            KeyCode::Char('c') if ctrl => self.picker = None,
            KeyCode::Enter => {
                let picker = self.picker.take()?;
                let value = picker.menu.chosen().map(|i| i.value.clone()).filter(|v| !v.is_empty())?;
                match picker.then {
                    Then::Run(command) => return Some(Action::Command(command, value)),
                    Then::Write => {
                        self.input.set(&value);
                        self.quiet = Some(value);
                    }
                }
            }
            KeyCode::Char('u') if ctrl => self.narrow(String::clear),
            KeyCode::Backspace => self.narrow(|s| s.truncate(s.char_indices().next_back().map_or(0, |c| c.0))),
            // A number chooses from a list that has no search.
            KeyCode::Char(c @ '1'..='9') if picker.search.is_none() => {
                if picker.menu.jump(c as usize - '1' as usize) {
                    return self.choose(KeyCode::Enter.into());
                }
            }
            KeyCode::Char(c) if !ctrl => self.narrow(|s| s.push(c)),
            _ => {}
        }
        None
    }

    /// Changes what is searched for in the list.
    fn narrow(&mut self, change: impl FnOnce(&mut String)) {
        let Some(picker) = &mut self.picker else { return };
        let Some((typed, all)) = &mut picker.search else { return };
        change(typed);
        let typed = typed.to_lowercase();
        let found = all.iter().filter(|i| format!("{} {}", i.label, i.note).to_lowercase().contains(&typed));
        picker.menu.set(found.cloned().collect());
    }

    fn key(&mut self, key: KeyEvent) -> Option<Action> {
        if let Some(asked) = self.asked.take() {
            self.answer(asked, key);
            return None;
        }
        if self.picker.is_some() {
            return self.choose(key);
        }
        self.hint = None;
        let before = self.twice.take();
        if std::mem::take(&mut self.keys) && matches!(key.code, KeyCode::Esc | KeyCode::Char('?')) {
            return None;
        }
        self.suggest();
        if self.suggest != Suggest::Nothing
            && let Some(action) = self.suggestion(key)
        {
            return action;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let input = &mut self.input;
        match key.code {
            KeyCode::Char('c') if ctrl => {
                if before == Some(Twice::Quit) {
                    return Some(Action::Quit);
                }
                if self.work.is_some() {
                    self.cancel.cancel();
                } else if !input.is_empty() {
                    // Still there with the up key.
                    input.take();
                    return None;
                }
                self.twice = Some(Twice::Quit);
                self.hint = Some("Press ctrl+c again to quit".into());
            }
            KeyCode::Char('d') if ctrl && input.is_empty() && self.work.is_none() => return Some(Action::Quit),
            KeyCode::Esc => {
                if self.work.is_some() {
                    self.cancel.cancel();
                } else if before == Some(Twice::Clear) {
                    input.take();
                } else if !input.is_empty() {
                    self.twice = Some(Twice::Clear);
                    self.hint = Some("Press esc again to clear the input".into());
                }
            }
            KeyCode::Char('r') if ctrl => {
                let mut seen = std::collections::HashSet::new();
                let earlier = input.history().iter().rev().filter(|t| seen.insert(t.as_str()));
                let line = |t: &String| t.split_whitespace().take(60).collect::<Vec<_>>().join(" ");
                let items: Vec<Item> = earlier.map(|t| Item::new(line(t), "", t)).collect();
                if items.is_empty() {
                    self.hint = Some("There are no earlier messages".into());
                } else {
                    self.pick("earlier messages", items, true, Then::Write);
                }
            }
            KeyCode::Char('g' | 'z') if ctrl && self.work.is_some() => {
                self.hint = Some("Not available while it works; press esc to stop".into());
            }
            KeyCode::Char('g') if ctrl => return Some(Action::Compose),
            KeyCode::Char('z') if ctrl => return Some(Action::Suspend),
            KeyCode::Char('l') if ctrl => drop(self.screen.wipe()),
            KeyCode::Char('?') if input.is_empty() && !ctrl && !alt => self.keys = true,
            KeyCode::Char('j') if ctrl => input.insert("\n"),
            KeyCode::Enter if alt || key.modifiers.contains(KeyModifiers::SHIFT) => input.insert("\n"),
            KeyCode::Enter => return self.enter(),
            KeyCode::Char('a') if ctrl => input.home(),
            KeyCode::Char('e') if ctrl => input.end(),
            KeyCode::Char('b') if ctrl => input.left(),
            KeyCode::Char('f') if ctrl => input.right(),
            KeyCode::Char('d') if ctrl => input.delete(),
            KeyCode::Char('p') if ctrl => self.earlier(true),
            KeyCode::Char('n') if ctrl => self.earlier(false),
            KeyCode::Char('w') if ctrl => input.delete_word(),
            KeyCode::Char('u') if ctrl => input.delete_to_start(),
            KeyCode::Char('k') if ctrl => input.delete_to_end(),
            KeyCode::Char('b') if alt => input.word_left(),
            KeyCode::Char('f') if alt => input.word_right(),
            KeyCode::Left if alt || ctrl => input.word_left(),
            KeyCode::Right if alt || ctrl => input.word_right(),
            KeyCode::Backspace if alt || ctrl => input.delete_word(),
            KeyCode::Left => input.left(),
            KeyCode::Right => input.right(),
            KeyCode::Up => self.earlier(true),
            KeyCode::Down => self.earlier(false),
            KeyCode::Home => input.home(),
            KeyCode::End => input.end(),
            KeyCode::Backspace => input.backspace(),
            KeyCode::Delete => input.delete(),
            KeyCode::Char(c) if !ctrl && !alt => input.insert(c.encode_utf8(&mut [0; 4])),
            _ => {}
        }
        None
    }

    /// Up or down: through the rows of the input, then through earlier messages. A message that waits comes back first.
    fn earlier(&mut self, up: bool) {
        let waiting = if up && self.input.is_empty() { self.inbox.lock().unwrap().pop_back() } else { None };
        let before = self.input.text().to_string();
        match waiting {
            Some(text) => self.input.set(&text),
            None if up => self.input.up(),
            None => self.input.down(),
        }
        if self.input.text() != before {
            // The next press goes on through the messages, not through a list for this one.
            self.quiet = Some(self.input.text().to_string());
        }
    }

    /// Runs a command, unless there is work under way.
    fn run(&mut self, name: &'static str, rest: &str) -> Option<Action> {
        if self.work.is_some() && name != "/quit" {
            self.hint = Some(format!("{name} is not available while it works; press esc to stop"));
            return None;
        }
        self.input.clear();
        Some(if name == "/quit" { Action::Quit } else { Action::Command(name, rest.trim().to_string()) })
    }

    fn enter(&mut self) -> Option<Action> {
        let text = self.input.text().trim().to_string();
        if text.is_empty() {
            return None;
        }
        let (first, rest) = text.split_once(char::is_whitespace).unwrap_or((&text, ""));
        let first = ALIASES.iter().find(|a| a.0 == first).map_or(first, |a| a.1);
        // A path starts with a slash too, but is none of the commands.
        if let Some((name, _)) = COMMANDS.iter().find(|c| first == c.0) {
            return self.run(name, rest);
        }
        if matches!(text.as_str(), "exit" | "quit") && self.work.is_none() {
            return Some(Action::Quit);
        }
        if text.starts_with('/') && rest.is_empty() && !text[1..].contains('/') {
            self.hint = Some(format!("Unknown command {text}; /help lists them all"));
            return None;
        }
        let text = self.input.take();
        if self.work.is_some() {
            self.inbox.lock().unwrap().push_back(text);
            return None;
        }
        Some(Action::Send(text))
    }
}

/// Everything that is not a mark begins where the typed text does.
fn indent() -> Line {
    Line::of(" ".repeat(INDENT), Ink::Full)
}

fn choice((key, label): &(char, String)) -> String {
    format!("({}) {label}", key.to_ascii_uppercase())
}

/// The row that explains a list.
fn help(enter: &str, esc: &str) -> Line {
    indent().with(format!("↑↓ move   {enter}   {esc}"), Ink::Dim)
}

/// The commands that fit what was typed: those that begin with it, then those that have it in them.
fn commands(typed: &str) -> Vec<Item> {
    let begins = |c: &str| c.starts_with(typed) || ALIASES.iter().any(|a| a.1 == c && a.0.starts_with(typed));
    let holds = |c: &str| typed.len() > 2 && c.contains(&typed[1..]);
    let (first, rest): (Vec<&(&str, &str)>, Vec<_>) =
        COMMANDS.iter().filter(|c| begins(c.0) || holds(c.0)).partition(|c| begins(c.0));
    first.into_iter().chain(rest).map(|c| Item::new(c.0, c.1, c.0)).collect()
}

/// What someone should know about the sandbox at any time, because it is not as usual.
fn limits(agent: &Agent) -> &'static str {
    match (agent.sandbox.mode, agent.sandbox.network) {
        (Mode::Off, _) => "NO SANDBOX",
        (Mode::ReadOnly, false) => "READ-ONLY",
        (Mode::ReadOnly, true) => "READ-ONLY, NETWORK ON",
        (Mode::Workspace, true) => "NETWORK ON",
        (Mode::Workspace, false) => "",
    }
}

impl Picker {
    /// Its lines, and where the cursor belongs: at what is typed, or else at the choice.
    fn view(&mut self, width: usize, rows: usize) -> (Vec<Line>, (usize, usize)) {
        let bold = Style { bold: true, ..Style::default() };
        let mut lines = vec![Line::of(format!("■ {}", self.title), bold).cut(width)];
        let mut typing = None;
        if let Some((typed, _)) = &self.search {
            let text = if typed.is_empty() { "Type to search" } else { typed };
            let ink = if typed.is_empty() { Ink::Dim } else { Ink::Full };
            typing = Some((1, (INDENT + typed.width()).min(width.saturating_sub(1))));
            lines.push(Line::of("› ", Ink::Full).with(text, ink).cut(width));
        }
        let above = lines.len();
        let (items, at) = self.menu.view(width, rows);
        if items.is_empty() {
            lines.push(indent().with("Nothing found", Ink::Mute));
        }
        lines.extend(items);
        lines.push(help("enter choose", "esc close").cut(width));
        (lines, typing.unwrap_or((above + at, 0)))
    }
}

/// Text someone decides about, with the characters that would not show, or would change the order of others, spelled
/// out.
fn visible(text: &str) -> String {
    let hidden = |c: char| {
        (c.is_control() && c != '\n' && c != '\t')
            || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}')
            || matches!(c, '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
    };
    text.chars().flat_map(|c| if hidden(c) { c.escape_unicode().collect() } else { vec![c] }).collect()
}

fn indented(text: &str, ink: Ink, width: usize) -> Vec<Line> {
    Line::of(text, ink).wrap(width, &indent(), &indent())
}

/// What a command is for, then the command itself: it runs without asking, so it is always there to see.
fn command_lines(command: &str, description: &str, right: Line, width: usize) -> Vec<Line> {
    let mut lines = command.trim().lines();
    let first = lines.next().unwrap_or_default();
    let more = lines.count();
    let mut code = Line::of(first, Ink::Dim);
    if more > 0 {
        let count = format!("  +{more} LINES");
        code = code.cut(width.saturating_sub(count.len() + 2)).with(count, Ink::Dim);
    }
    if description.trim().is_empty() {
        return vec![Line::of("↳ ", Ink::Dim).with(first, Ink::Mute).and_right(right, width)];
    }
    let mut second = Line::of("  ", Ink::Full);
    second.append(code);
    vec![Line::of("↳ ", Ink::Dim).with(description.trim(), Ink::Mute).and_right(right, width), second.cut(width)]
}

pub fn short(n: u64) -> String {
    let scaled = |v: f64, unit: &str| format!("{v:.1}").trim_end_matches(".0").to_string() + unit;
    match n {
        0..1_000 => n.to_string(),
        1_000..999_950 => scaled(n as f64 / 1e3, "K"),
        _ => scaled(n as f64 / 1e6, "M"),
    }
}

/// Small amounts with one more digit: a round can cost less than a cent.
pub fn dollars(amount: f64) -> String {
    if amount > 0.0 && amount < 0.1 { format!("${amount:.3}") } else { format!("${amount:.2}") }
}

fn seconds(d: Duration) -> String {
    match d.as_secs() {
        s @ 0..60 => format!("{s}S"),
        s => format!("{}M {:02}S", s / 60, s % 60),
    }
}

fn tenths(d: Duration) -> String {
    if d.as_secs() < 10 { format!("{:.1}S", d.as_secs_f64()) } else { seconds(d) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;
    use emptiness_core::provider::Usage;
    use emptiness_core::transcript::Edit;
    use emptiness_core::{Accounts, Mode, Model, Sandbox, Session};

    struct Rig {
        app: App<Vec<u8>>,
        term: vt100::Parser,
    }

    fn rig(name: &str, rows: u16, cols: u16) -> Rig {
        let dir = std::env::temp_dir().join(format!("emptiness-app-{name}-{}", std::process::id()));
        let session = Session::create(&dir, &dir).unwrap();
        let events = tokio::sync::mpsc::unbounded_channel().0;
        let sandbox = Sandbox::new(Mode::Workspace, &dir, &dir);
        let accounts = Accounts::new(&dir);
        let agent = Agent::new(accounts, session, Model::find("opus").unwrap(), "high", sandbox, events).unwrap();
        let screen = Screen::new(Vec::new(), Theme::dark(), cols as usize);
        let app = App::new(screen, (cols as usize, rows as usize), &agent);
        Rig { app, term: vt100::Parser::new(rows.try_into().unwrap(), cols.try_into().unwrap(), 1000) }
    }

    impl Rig {
        fn draw(&mut self) -> usize {
            self.app.draw().unwrap();
            let bytes = std::mem::take(&mut self.app.screen.out);
            self.term.process(&bytes);
            bytes.len()
        }
        fn shown(&mut self) -> Vec<String> {
            self.draw();
            self.term.screen().contents().lines().map(|l| l.trim_end().to_string()).collect()
        }
        fn press(&mut self, code: KeyCode) -> Option<Action> {
            self.app.terminal(Terminal::Key(code.into())).unwrap()
        }
        fn write(&mut self, text: &str) {
            self.app.terminal(Terminal::Paste(text.into())).unwrap();
        }
        fn command(&mut self, ok: bool, last: &[&str]) {
            let (command, description) = ("cargo test\necho done".to_string(), "Run the tests".to_string());
            self.app.event(Event::Started { command, description, output: "/nonexistent".into() });
            let label = if ok { "exit 0" } else { "exit 101" }.to_string();
            let last = last.iter().map(|l| l.to_string()).collect();
            self.app.event(Event::Finished { label, ok, took: Duration::from_millis(1234), last });
        }
    }

    #[test]
    fn a_turn_from_start_to_end() {
        let mut r = rig("turn", 24, 60);
        r.app.begin("修一下测试");
        r.app.event(Event::Thinking);
        assert_eq!(
            r.shown(),
            [
                &"─".repeat(60),
                "■ YOU                                                   (01)",
                "  修一下测试",
                "",
                "■ THINKING                                    0S   (ESC) STOP",
                "",
                &"─".repeat(60),
                "› Add a message while it works",
                "  CLAUDE-OPUS-5-5 / HIGH                      0 / 1M   $0.00"
            ]
            .map(|s| s.replace("                                    0S", "                                   0S"))
        );
        r.app.event(Event::Thought("First the tests, ".repeat(200) + "then the code."));
        assert!(r.shown().iter().any(|l| l.ends_with("then the code.")), "a thought is shown while it lasts");
        r.app.event(Event::Update("Looking at the tests.".into()));
        r.command(false, &["test x ... FAILED"]);
        r.command(true, &[]);
        let edit = Edit {
            messages_before: 30,
            messages_after: 8,
            tokens_before: 48_200,
            tokens_after: 12_100,
            thinking_dropped: 2,
        };
        r.app.event(Event::Edited { edit, by_person: false });
        r.app.event(Event::Text("All **green**.\n\nSecond".into()));
        r.app.event(Event::Text(" part.".into()));
        r.app.end(End::Done);
        let shown = r.shown();
        assert_eq!(
            shown[3..18],
            [
                "",
                "Looking at the tests.",
                "",
                "↳ Run the tests                               EXIT 101  1.2S",
                "  cargo test  +1 LINES",
                "  test x ... FAILED",
                "↳ Run the tests                                 EXIT 0  1.2S",
                "  cargo test  +1 LINES",
                "",
                "○ EMPTIED  48.2K → 12.1K  30 → 8 MESSAGES               −75%",
                "",
                "All green.",
                "",
                "Second part.",
                "",
            ]
        );
        assert_eq!(shown.len(), 21, "{shown:#?}");
    }

    #[test]
    fn a_long_answer_never_outgrows_the_screen() {
        let mut r = rig("long", 10, 40);
        r.app.begin("go");
        for i in 0..200 {
            r.app.event(Event::Text(format!("word{i} ")));
            r.draw();
            let last = r.term.screen().contents().lines().last().unwrap_or_default().to_string();
            assert!(last.contains("CLAUDE-OPUS"), "{last}");
        }
        r.app.end(End::Done);
        r.draw();
        r.term.screen_mut().set_scrollback(1000);
        let top = r.term.screen().contents();
        assert!(
            top.contains("■ YOU") && top.contains("word0 word1"),
            "the beginning is in the terminal's own history: {top}"
        );
        assert_eq!(top.matches("■ YOU").count(), 1);
    }

    #[test]
    fn typing_while_it_works_waits_and_stopping_gives_it_back() {
        let mut r = rig("queue", 20, 60);
        r.app.begin("go");
        r.write("also this");
        assert_eq!(r.press(KeyCode::Enter), None);
        assert!(r.shown().iter().any(|l| l.starts_with("↳ NEXT  also this")));
        r.write("/new");
        assert_eq!(r.press(KeyCode::Enter), None);
        assert!(r.shown().last().unwrap().contains("/new is not available"));
        r.press(KeyCode::Backspace);
        (0..3).for_each(|_| drop(r.press(KeyCode::Backspace)));
        r.press(KeyCode::Esc);
        assert!(r.app.cancel.is_cancelled());
        r.app.take_back();
        r.app.end(End::Interrupted);
        assert!(r.shown().contains(&"› also this".to_string()));
        assert_eq!(r.press(KeyCode::Enter), Some(Action::Send("also this".into())));
    }

    #[test]
    fn commands_and_paths() {
        let mut r = rig("commands", 20, 60);
        let mut enter = |text: &str| {
            r.app.input.set(text);
            r.press(KeyCode::Enter)
        };
        assert_eq!(enter("/model sonnet"), Some(Action::Command("/model", "sonnet".into())));
        assert_eq!(enter("/q"), Some(Action::Quit));
        assert_eq!(enter("/nope"), None);
        assert_eq!(enter("/etc/hosts"), Some(Action::Send("/etc/hosts".into())));
        assert_eq!(enter("/tmp is full"), Some(Action::Send("/tmp is full".into())));
    }

    #[test]
    fn commands_are_chosen_with_the_arrow_keys() {
        let mut r = rig("menu", 30, 70);
        r.write("/");
        let shown = r.shown();
        assert_eq!(shown.last().unwrap(), "  ↑↓ move   enter run   tab complete   esc close");
        assert!(r.press(KeyCode::Down).is_none() && r.press(KeyCode::Down).is_none());
        assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/model", "".into())));
        assert!(r.app.input.is_empty());

        // Narrowed down, the first one is chosen again; a part in the middle will do.
        r.write("/");
        r.press(KeyCode::Up);
        r.write("out");
        assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/logout", "".into())));
        r.write("/cont");
        r.press(KeyCode::Tab);
        assert_eq!(r.app.input.text(), "/context ");
        r.write("edit");
        assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/context", "edit".into())));
        r.write("/ex");
        assert_eq!(r.press(KeyCode::Enter), Some(Action::Quit), "/exit is what others call it");

        // Closed, it stays closed until the text changes.
        r.write("/m");
        r.press(KeyCode::Esc);
        assert!(!r.shown().join("").contains("enter run") && r.app.input.text() == "/m");
        r.write("o");
        assert!(r.shown().join("").contains("enter run"));
    }

    #[test]
    fn a_long_menu_scrolls_on_a_small_screen() {
        let mut r = rig("small", 12, 40);
        r.write("/");
        for _ in 0..11 {
            r.press(KeyCode::Down);
            assert!(r.shown().len() <= 12);
        }
        assert!(r.shown().iter().any(|l| l.contains("/quit")) && !r.shown().iter().any(|l| l.contains("/new ")));
    }

    #[test]
    fn going_through_the_history_does_not_stop_at_a_command() {
        let mut r = rig("past", 20, 60);
        for text in ["first", "/new is not enough", "/tmp"] {
            r.app.input.keep(text);
        }
        r.app.input.keep("/model");
        r.write("draft");
        r.draw();
        (0..4).for_each(|_| drop(r.press(KeyCode::Up)));
        assert_eq!(r.app.input.text(), "first");
        (0..4).for_each(|_| drop(r.press(KeyCode::Down)));
        assert_eq!(r.app.input.text(), "draft");

        // The same messages as a list to search in.
        let search = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
        r.app.terminal(Terminal::Key(search)).unwrap();
        r.write("ENOUGH");
        let shown = r.shown();
        assert!(shown.contains(&"■ EARLIER MESSAGES".to_string()) && shown.contains(&"› ENOUGH".to_string()));
        r.press(KeyCode::Enter);
        assert_eq!(r.app.input.text(), "/new is not enough");
    }

    #[test]
    fn a_list_is_put_up_and_chosen_from() {
        let mut r = rig("pick", 20, 60);
        let items = || vec![Item::new("low", "quick", "low"), Item::new("high", "", "high").current(true)];
        r.app.pick("effort", items(), false, Then::Run("/effort"));
        let shown = r.shown();
        assert!(shown.contains(&"■ EFFORT".to_string()) && shown.contains(&"  high •".to_string()), "{shown:#?}");
        r.press(KeyCode::Down);
        assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/effort", "low".into())), "it goes around");
        r.app.pick("effort", items(), false, Then::Run("/effort"));
        assert_eq!(r.press(KeyCode::Char('2')), Some(Action::Command("/effort", "high".into())));
        r.app.pick("effort", items(), false, Then::Run("/effort"));
        assert!(r.press(KeyCode::Esc).is_none() && r.app.picker.is_none());
        assert!(r.shown().join("").contains("Describe a task"));

        r.app.pick("resume", items(), true, Then::Run("/resume"));
        r.write("nothing like it");
        assert!(r.shown().contains(&"  Nothing found".to_string()));
        assert!(r.press(KeyCode::Enter).is_none() && r.app.picker.is_none());
    }

    #[test]
    fn files_are_found_by_a_part_of_their_name() {
        let mut r = rig("files", 20, 60);
        let dir = r.app.cwd.join("look");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        for f in ["src/main.rs", "src/my notes.md"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        r.app.cwd = dir;
        r.write("look at @main");
        r.draw();
        while r.app.files.busy() {
            assert!(r.app.due().is_some());
            std::thread::sleep(Duration::from_millis(5));
            r.draw();
        }
        assert!(r.shown().contains(&"  src/main.rs".to_string()), "{:#?}", r.shown());
        r.press(KeyCode::Enter);
        r.write("and @notes");
        r.press(KeyCode::Tab);
        assert_eq!(r.app.input.text(), "look at src/main.rs and \"src/my notes.md\" ");
        assert!(r.press(KeyCode::Enter).is_some(), "no list is in the way of sending");
    }

    #[test]
    fn a_folder_is_found_on_the_way_to_it() {
        let mut r = rig("folder", 20, 60);
        let dir = r.app.cwd.join("look");
        std::fs::create_dir_all(dir.join("one/two")).unwrap();
        r.app.cwd = dir;
        r.write("/workspace add o");
        r.press(KeyCode::Enter);
        assert_eq!(r.app.input.text(), "/workspace add one/");
        assert!(r.shown().iter().any(|l| l.contains("add this folder")));
        assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/workspace", "add one/".into())));
    }

    #[test]
    fn keys_people_are_used_to() {
        let mut r = rig("habits", 24, 70);
        let ctrl = |c| Terminal::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        // The first press only clears the input, and nothing is lost.
        r.write("a long message");
        assert!(r.app.terminal(ctrl('c')).unwrap().is_none() && r.app.input.is_empty());
        assert!(r.app.terminal(ctrl('c')).unwrap().is_none());
        assert_eq!(r.app.terminal(ctrl('c')).unwrap(), Some(Action::Quit));
        r.press(KeyCode::Up);
        assert_eq!(r.app.input.text(), "a long message");
        r.press(KeyCode::Esc);
        assert!(r.shown().last().unwrap().contains("esc again") && !r.app.input.is_empty());
        r.press(KeyCode::Esc);
        assert!(r.app.input.is_empty());

        r.press(KeyCode::Char('?'));
        assert!(r.shown().iter().any(|l| l.contains("search earlier messages")) && r.app.input.is_empty());
        r.press(KeyCode::Char('w'));
        assert!(!r.shown().join("").contains("search earlier") && r.app.input.text() == "w");
        r.write("hat?");
        assert_eq!(r.app.input.text(), "what?");
        r.app.input.clear();

        // What waits can be taken back and changed.
        r.app.begin("go");
        r.write("also thsi");
        r.press(KeyCode::Enter);
        assert!(r.shown().iter().any(|l| l.starts_with("↳ NEXT  also thsi") && l.ends_with("(↑) EDIT")));
        r.press(KeyCode::Up);
        assert!(r.app.input.text() == "also thsi" && r.app.inbox.lock().unwrap().is_empty());

        // Nobody is called who is here.
        r.draw();
        r.app.end(End::Done);
        assert!(!r.app.screen.out.contains(&7));
        r.app.terminal(Terminal::FocusLost).unwrap();
        r.app.begin("go");
        r.app.end(End::Done);
        assert!(r.app.screen.out.contains(&7));
    }

    #[test]
    fn an_idle_screen_is_not_drawn() {
        let mut r = rig("idle", 20, 60);
        r.draw();
        assert!(r.app.due().is_none());
        r.app.event(Event::Meter(Meter {
            round: 1,
            context: 500_000,
            window: 1_000_000,
            cost: 1.0,
            usage: Usage { input: 1_000, cache_read: 460_000, cache_write: 39_000, output: 100 },
            last: Usage::default(),
            refreshes: 0,
            refresh_cost: 0.0,
        }));
        let mut frames = 0;
        while r.app.due().is_some() {
            r.draw();
            frames += 1;
        }
        assert!((3..40).contains(&frames), "{frames}");
        assert!(r.shown().last().unwrap().ends_with("500K / 1M   CACHE 92%   $1.00"));
    }

    #[test]
    fn the_first_screen_moves_until_something_is_said() {
        let mut r = rig("opening", 30, 58);
        let note = "Edits files in this folder.".to_string();
        r.app.open("~/project", std::slice::from_ref(&note));
        let shown = r.shown();
        let braille = |l: &String| l.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c));
        assert!(shown.iter().filter(|l| braille(l)).count() > 8, "{shown:#?}");
        assert!(r.app.due().is_some());
        r.app.terminal(Terminal::FocusLost).unwrap();
        r.draw();
        assert!(r.app.due().is_none(), "nobody is looking");
        r.app.terminal(Terminal::FocusGained).unwrap();

        r.write("/");
        let shown = r.shown();
        assert!(shown.len() <= 30 && COMMANDS.iter().all(|c| shown.iter().any(|l| l.ends_with(c.1))), "{shown:#?}");
        assert!(shown.iter().any(|l| l.contains(&note)));

        r.app.begin("hello");
        let shown = r.shown();
        let version = format!("○ Emptiness v{}", env!("CARGO_PKG_VERSION"));
        assert_eq!(shown[..7], ["", &version, "  ~/project", "", "  Edits files in this folder.", "", &"─".repeat(58)]);
        r.term.screen_mut().set_scrollback(1000);
        let kept = r.term.screen().contents();
        assert!(!kept.lines().any(|l| braille(&l.to_string())), "the circle leaves nothing behind: {kept}");
    }

    fn question(command: Option<&str>, choices: &[(char, &str)]) -> (Question, tokio::sync::oneshot::Receiver<String>) {
        let (answer, answered) = tokio::sync::oneshot::channel();
        let choices = choices.iter().map(|c| (c.0, c.1.to_string())).collect();
        let (title, text) = ("needs the network".into(), "To fetch a package.".into());
        (Question { title, text, command: command.map(str::to_string), choices, answer }, answered)
    }

    #[test]
    fn a_question_shows_the_whole_command_and_is_not_answered_by_accident() {
        let mut r = rig("ask", 24, 40);
        r.app.begin("go");
        r.write("half a thou");
        let long = format!("echo {}; \u{202e}rm -rf x\nsecond line", "word ".repeat(12));
        let (q, mut answer) = question(Some(&long), &[('y', "allow once"), ('n', "no")]);
        r.app.ask(q);
        let shown = r.shown().join("\n");
        for part in [
            "■ NEEDS THE NETWORK",
            "To fetch a package.",
            "$ echo word",
            "\\u{202e}rm -rf x",
            "second line",
            "(Y) allow once",
        ] {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        // Still typing when it came up.
        r.press(KeyCode::Char('y'));
        r.press(KeyCode::Char('y'));
        r.write("y");
        assert!(answer.try_recv().is_err() && r.app.asked.is_some());
        r.app.asked.as_mut().unwrap().quiet_since -= QUIET;
        r.press(KeyCode::Char('x'));
        assert!(answer.try_recv().is_err());
        r.app.asked.as_mut().unwrap().quiet_since -= QUIET;
        r.press(KeyCode::Char('Y'));
        assert_eq!(answer.try_recv().unwrap(), "y");
        let shown = r.shown();
        assert!(shown.iter().any(|l| l.contains("half a thou")), "what was being written is still there");
        assert!(shown.contains(&"  (Y) allow once".to_string()), "the answer stays in the record");

        // With the arrow keys: the pause counts before the first of them.
        let (q, mut answer) = question(Some("ls"), &[('y', "allow once"), ('a', "always"), ('n', "no")]);
        r.app.ask(q);
        r.press(KeyCode::Down);
        r.press(KeyCode::Enter);
        assert!(answer.try_recv().is_err(), "someone was still writing");
        r.app.asked.as_mut().unwrap().quiet_since -= QUIET;
        r.press(KeyCode::Down);
        r.press(KeyCode::Enter);
        assert_eq!(answer.try_recv().unwrap(), "n");
        assert!(r.shown().contains(&"  (N) no".to_string()));

        let (q, mut answer) = question(Some("ls"), &[('y', "allow once")]);
        r.app.ask(q);
        r.press(KeyCode::Esc);
        assert!(answer.try_recv().is_err() && r.app.cancel.is_cancelled() && r.app.asked.is_none());
    }

    #[test]
    fn a_secret_is_never_on_the_screen_or_in_the_history() {
        let mut r = rig("secret", 20, 50);
        let (q, mut answer) = question(None, &[]);
        r.app.ask(q);
        assert!(r.shown().iter().any(|l| l.contains("Paste it here")));
        r.write("sk-tes\n");
        r.press(KeyCode::Char('t'));
        let shown = r.shown();
        assert!(shown.contains(&"› •••••••".to_string()) && !shown.join("").contains("sk-"), "{shown:#?}");
        r.press(KeyCode::Enter);
        assert_eq!(answer.try_recv().unwrap(), "sk-test");
        r.press(KeyCode::Up);
        assert!(r.app.input.is_empty());
    }

    #[test]
    fn numbers() {
        assert_eq!([999, 1000, 48_249, 999_949, 1_000_000].map(short), ["999", "1K", "48.2K", "999.9K", "1M"]);
        assert_eq!(seconds(Duration::from_secs(65)), "1M 05S");
        assert_eq!([0.0, 0.0042, 0.15, 4.0].map(dollars), ["$0.00", "$0.004", "$0.15", "$4.00"]);
    }
}
