//! The talk on the side: a small window with an input of its own, beside the conversation, or below it where there is no
//! room. It stays open while the work goes on. The model knows the conversation there, and keeps nothing of the talk.

use std::io::Write;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use emptiness_core::{Answer, picture};

use super::entry::Entry;
use super::keys::edit;
use super::mouse::STEP;
use super::{Action, App};
use crate::format::{advice, indent, indented};
use crate::input::{self, Input};
use crate::line::{Click, Ink, Line, Style};
use crate::screen::{GAP, Pane};
use crate::window::{Released, Window};
use crate::{markdown, motion};

/// With so many columns there is room for both side by side. The talk gets two fifths, within these limits.
const WIDE: usize = 100 - 2 * EDGE;
const COLUMNS: (usize, usize) = (40, 72);
/// Below the conversation it gets two fifths of the rows, and at least these unless that is more than half.
const ROWS: usize = 9;
/// In a terminal of so many columns the program keeps some at both edges empty.
const ROOMY: usize = 72;
const EDGE: usize = 2;
/// And in one of so many rows, one below what is typed.
const HIGH: usize = 28;
const CLOSE: &str = " (ESC) CLOSE ";

/// A question that is not answered yet, and the answer as far as it is written.
struct Asked {
    question: String,
    text: String,
    /// How much of the text is shown. It comes in pieces of any size and is shown at an even pace.
    shown: usize,
    since: Instant,
    seed: usize,
}

/// Where it is on the screen.
#[derive(Default)]
struct Area {
    row: usize,
    column: usize,
    width: usize,
    height: usize,
}

pub(super) struct Side {
    pub(super) open: bool,
    /// Whether there is room for an empty row below an input, here and in the conversation.
    pub(super) is_roomy: bool,
    /// Whether the keys go here, and whether the button of the mouse went down here.
    pub(super) focused: bool,
    pressed: bool,
    pub(super) input: Input,
    /// What was asked, and the answers or why there was none.
    talk: Vec<(String, Result<String, String>)>,
    asked: Option<Asked>,
    area: Area,
    window: Window,
    /// Whether it takes a few frames to scroll.
    smooth: bool,
    /// How much of the talk the window has, and in how many rows.
    put: usize,
    rows: usize,
}

impl Default for Side {
    fn default() -> Self {
        Self {
            open: false,
            is_roomy: false,
            focused: false,
            pressed: false,
            input: Input::default(),
            talk: Vec::new(),
            asked: None,
            area: Area::default(),
            window: Window::new(0, false),
            smooth: false,
            put: 0,
            rows: 0,
        }
    }
}

impl Side {
    pub(super) fn is_waiting(&self) -> bool {
        self.asked.is_some()
    }

    /// Whether some of an answer has arrived that is not shown yet.
    pub(super) fn is_writing(&self) -> bool {
        self.asked.as_ref().is_some_and(|asked| asked.shown < asked.text.len())
    }

    pub(super) fn is_gliding(&self) -> bool {
        self.open && self.window.is_gliding()
    }

    /// Another session, or another talk. What is being written stays.
    pub(super) fn forget(&mut self) {
        (self.talk, self.asked) = (Vec::new(), None);
        self.begin_window();
    }

    fn begin_window(&mut self) {
        self.window = Window::new(self.area.height.saturating_sub(1), self.smooth);
        (self.put, self.rows) = (0, 0);
    }

    /// Takes its place in a terminal of this size, and says what is left for the conversation. The two can only stand side
    /// by side when the program scrolls: what the terminal scrolls has all of its columns.
    pub(super) fn place(&mut self, size: (usize, usize), scrolls: bool, smooth: bool) -> (usize, usize) {
        let (width, height) = size;
        if !self.open {
            return size;
        }
        let (left, area) = if scrolls && width >= WIDE {
            let own = (width * 2 / 5).clamp(COLUMNS.0, COLUMNS.1);
            let left = width - own - GAP.chars().count();
            ((left, height), Area { row: 0, column: width - own, width: own, height })
        } else {
            let own = (height * 2 / 5).max(ROWS).min(height / 2);
            ((width, height - own), Area { row: height - own, column: 0, width, height: own })
        };
        let same = (area.width, area.height) == (self.area.width, self.area.height);
        (self.area, self.smooth) = (area, smooth);
        if !same {
            self.begin_window();
        }
        left
    }

    /// Its rows as they are to be seen. `moves` lets the circle turn, and `waits` says that the conversation has something
    /// to be answered.
    pub(super) fn pane(&mut self, moves: bool, waits: bool) -> Pane {
        let width = self.area.width;
        let mut done = Vec::new();
        for (question, answer) in &self.talk[self.put..] {
            done.extend(question_lines(question, width));
            match answer {
                Ok(text) => done.extend(answer_lines(text, width)),
                Err(why) => done.extend(why.lines().flat_map(|line| indented(line, Ink::Mute, width))),
            }
            done.push(Line::new());
        }
        self.put = self.talk.len();
        self.rows += done.len();

        let mut live = Vec::new();
        if let Some(asked) = &mut self.asked {
            live.extend(question_lines(&asked.question, width));
            asked.write_on(moves);
            live.extend(asked.lines(moves, width));
            live.push(Line::new());
        }
        let begun = !self.talk.is_empty() || self.asked.is_some();
        let placeholder = if begun { "Ask further" } else { "Ask something on the side" };
        // Beside the head, the line and the hint. A third of the rest stays for the talk.
        let most = (self.area.height.saturating_sub(3) * 2 / 3).clamp(1, input::ROWS);
        let (mut input, (row, column)) = self.input.view(width, most, placeholder);
        color_prompt(&mut input, if self.focused { Ink::Lotus } else { Ink::Dim });
        // The input is at the bottom however short the talk is.
        let pinned = input.len() + 2 + usize::from(self.is_roomy);
        let empty = (self.area.height.saturating_sub(1)).saturating_sub(self.rows + live.len() + pinned);
        live.extend(std::iter::repeat_n(Line::new(), empty));
        let cursor = live.len() + 1 + row;
        live.push(Line::of("─".repeat(width), Ink::Rule));
        live.extend(input);
        live.extend(self.is_roomy.then(Line::new));
        live.push(self.hint(waits).cut(width));

        self.window.set(&done, &live, pinned);
        self.window.glide();
        let (rows, row) = self.window.view(width, cursor);
        let cursor = row.filter(|_| self.focused).map(|row| (row + 1, column));
        let rows = std::iter::once(self.head()).chain(rows).collect();
        Pane { rows, width, beside: self.area.column > 0, cursor }
    }

    fn head(&self) -> Line {
        let bold = Style { ink: Ink::Lotus, bold: true, ..Style::default() };
        let line = Line::of("── ", Ink::Rule).with("BY THE WAY", bold).with(" ", Ink::Rule);
        let room = self.area.width.saturating_sub(line.width() + CLOSE.len() + 2);
        line.with("─".repeat(room), Ink::Rule).with(CLOSE, Ink::Dim).with("──", Ink::Rule).cut(self.area.width)
    }

    fn hint(&self, waits: bool) -> Line {
        let text = match (self.focused, &self.asked) {
            (true, _) if waits => return indent().with("tab   the work has a question for you", Ink::Caution),
            (true, Some(_)) => "tab back to the work",
            (true, None) => "enter ask   tab back to the work",
            (false, _) => "tab go on here",
        };
        indent().with(text, Ink::Dim)
    }

    /// Whether this place on the screen belongs to it.
    pub(super) fn holds(&self, row: usize, column: usize) -> bool {
        self.open && row >= self.area.row && column >= self.area.column
    }
}

impl Asked {
    fn new(question: &str) -> Self {
        Self { question: question.into(), text: String::new(), shown: 0, since: Instant::now(), seed: motion::seed() }
    }

    fn write_on(&mut self, moves: bool) {
        let coming = &self.text[self.shown..];
        let count = if moves { motion::pace(coming) } else { coming.len() };
        self.shown += count;
    }

    fn lines(&self, moves: bool, width: usize) -> Vec<Line> {
        let text = &self.text[..self.shown];
        if !text.trim().is_empty() {
            return answer_lines(text, width);
        }
        let time = self.since.elapsed();
        let word = motion::word(self.seed, time);
        if !moves {
            return vec![Line::of("■ ", Ink::Ochre).with(word, Ink::Full)];
        }
        let mut line = motion::circle(time).with(" ", Ink::Full);
        line.append(motion::lit(word, time));
        vec![line]
    }
}

fn question_lines(text: &str, width: usize) -> impl Iterator<Item = Line> {
    let text = picture::shown(text);
    let lines: Vec<Line> = text.lines().flat_map(|line| indented(line, Ink::Full, width)).collect();
    lines.into_iter().map(|line| line.framed(Ink::Lotus)).chain([Line::new()])
}

fn answer_lines(text: &str, width: usize) -> Vec<Line> {
    let mut lines = markdown::render(text, width, Ink::Full, false);
    lines.retain(|line| line.picture().is_none());
    lines
}

/// The mark before an input says whether the keys go there.
pub(super) fn color_prompt(input: &mut [Line], ink: Ink) {
    if let Some(prompt) = input.first_mut().and_then(|line| line.spans.first_mut()) {
        prompt.style.ink = ink;
    }
}

impl<W: Write> App<W> {
    /// Opens the talk as it was left, and gives it the keys.
    pub(super) fn open_side(&mut self) {
        (self.side.focused, self.dirty) = (true, true);
        if !std::mem::replace(&mut self.side.open, true) {
            self.lay_out();
        }
    }

    pub(super) fn close_side(&mut self) {
        (self.side.open, self.side.focused, self.dirty) = (false, false, true);
        self.lay_out();
    }

    /// Gives the conversation and the talk their places.
    pub(super) fn lay_out(&mut self) {
        let scrolls = self.screen.window.is_some();
        // What the terminal scrolls and marks itself has no room to give away.
        self.screen.edge = if scrolls && self.size.0 >= ROOMY { EDGE } else { 0 };
        let size = (self.size.0 - 2 * self.screen.edge, self.size.1);
        self.side.is_roomy = self.screen.edge > 0 && size.1 >= HIGH;
        (self.width, self.height) = self.side.place(size, scrolls, self.animated);
        // A terminal that is gone is noticed at the next drawing.
        let _ = self.screen.resize(self.width);
        if let Some(mut window) = self.screen.window.take() {
            let rows = std::mem::take(&mut self.printed_rows);
            let entry = |number| self.folds.contains_key(&number).then(|| self.rows_of(&Entry::Kept(number)));
            self.printed_rows = window.resize(self.width, self.height, rows, entry);
            self.screen.window = Some(window);
        }
    }

    /// A question on the side. While the talk is open it goes on, and otherwise another one begins. Returns the questions
    /// before it, with their answers.
    pub fn ask_beside(&mut self, question: &str) -> Vec<(String, String)> {
        if !self.side.open {
            self.side.forget();
        }
        self.open_side();
        self.side.asked = Some(Asked::new(question));
        self.side.window.follow();
        self.side.talk.iter().filter_map(|(question, answer)| Some((question.clone(), answer.clone().ok()?))).collect()
    }

    /// A piece of the answer.
    pub fn hear_beside(&mut self, piece: &str) {
        self.side.asked.iter_mut().for_each(|asked| asked.text.push_str(piece));
        self.dirty = true;
    }

    /// The whole answer. It is there when the talk is opened again, if it was closed.
    pub fn end_beside(&mut self, answer: Answer) {
        if self.side.asked.take().is_none() {
            return; // of another session
        }
        let advice = answer.remedy.map(advice).unwrap_or_default();
        let text = answer.text.map_err(|why| format!("{why}\n{advice}"));
        self.side.talk.push((answer.question, text));
        (self.agent.meter.cost, self.dirty) = (self.agent.meter.cost + answer.cost, true);
    }

    /// A key while the talk has them. `None` when it does the same as always.
    pub(super) fn handle_side_key(&mut self, key: KeyEvent) -> Option<Option<Action>> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let side = &mut self.side;
        match key.code {
            KeyCode::Esc => self.close_side(),
            KeyCode::Tab => side.focused = false,
            KeyCode::PageUp | KeyCode::PageDown => side.window.page(key.code == KeyCode::PageUp),
            KeyCode::Up => side.input.up(),
            KeyCode::Down => side.input.down(),
            KeyCode::Char('c') if ctrl && !side.input.is_empty() => drop(side.input.take()),
            KeyCode::Char('c' | 'v' | 't' | 'o' | 'l' | 'z') if ctrl => return None,
            KeyCode::Enter if key.modifiers.is_empty() => return Some(self.ask_further()),
            _ => edit(&mut side.input, key),
        }
        Some(None)
    }

    fn ask_further(&mut self) -> Option<Action> {
        let whole = self.side.input.whole();
        // Out of habit.
        let question = whole.trim().trim_start_matches("/btw ").trim();
        if question.is_empty() || self.side.is_waiting() {
            return None;
        }
        self.side.input.take();
        Some(Action::Command("/btw", question.into()))
    }

    /// The mouse in the talk, or on its way from there with the button down. Says whether that was so.
    pub(super) fn handle_side_mouse(&mut self, kind: MouseEventKind, row: usize, column: usize) -> bool {
        let side = &mut self.side;
        let here = side.holds(row, column);
        let (row, column) = (row.saturating_sub(side.area.row), column.saturating_sub(side.area.column));
        match kind {
            MouseEventKind::ScrollUp if here => side.window.scroll(-STEP),
            MouseEventKind::ScrollDown if here => side.window.scroll(STEP),
            MouseEventKind::Down(MouseButton::Left) => {
                // Its first row does not scroll.
                (side.focused, side.pressed) = (here, here && row > 0);
                if side.pressed {
                    side.window.press(row - 1, column);
                } else if here && column + CLOSE.len() + 2 >= side.area.width {
                    self.close_side();
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if side.pressed => {
                side.window.drag(row.saturating_sub(1), column);
            }
            MouseEventKind::Up(MouseButton::Left) if side.pressed => {
                side.pressed = false;
                match side.window.release() {
                    Released::Marked(text) => self.marked = Some(text),
                    Released::Click(Some(Click::Input(row)), column) => side.input.point(row, column),
                    _ => {}
                }
            }
            _ => return false,
        }
        here || kind != MouseEventKind::Down(MouseButton::Left)
    }
}
