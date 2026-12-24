//! The talk on the side: a small window with an input of its own, beside the conversation, or below it where there is no
//! room. It stays open while the work goes on. The model knows the conversation there, and keeps nothing of the talk.

use std::io::Write;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use emptiness_core::{Answer, Look, Progress, Question, picture};

use super::entry::{Entry, command_head};
use super::keys::edit;
use super::mouse::STEP;
use super::question::{OpenQuestion, to_answer};
use super::{Action, App};
use crate::format::{advice, help, indent, indented};
use crate::input::{self, Input};
use crate::line::{Click, Ink, Line, Style};
use crate::menu::{Item, Menu};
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

/// The command that this window has, and what people type out of habit.
pub(super) const NAMES: [&str; 2] = ["/new", "/clear"];
/// Said in place of an answer when the window was closed while something was looked up.
const STOPPED: &str = "It stopped looking this up when you closed the window. Ask again to go on.";

/// A question and the answer, or why there was none.
struct Said {
    question: String,
    looks: Vec<Look>,
    answer: Result<String, String>,
}

/// A question that is not answered yet, and the answer as far as it is written.
struct Asked {
    question: String,
    /// What was looked up for it, and whether nothing was said since.
    looks: Vec<Look>,
    is_looking: bool,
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
    talk: Vec<Said>,
    asked: Option<Asked>,
    /// What the person has to decide before it goes on.
    question: Option<OpenQuestion>,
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
            question: None,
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

    pub(super) fn question(&mut self) -> Option<&mut OpenQuestion> {
        self.question.as_mut()
    }

    pub(super) fn has_question(&self) -> bool {
        self.question.is_some()
    }

    /// Whether it does something for an answer just now.
    pub(super) fn is_at_it(&self) -> bool {
        self.is_waiting() && !self.has_question()
    }

    /// Whether what is typed may become the command that this window has.
    fn suggests(&self) -> bool {
        let text = self.input.text();
        let fits = |name: &str| text.starts_with('/') && name.starts_with(text);
        self.focused && !self.has_question() && NAMES.into_iter().any(fits)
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
        (self.talk, self.asked, self.question) = (Vec::new(), None, None);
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
        for said in &self.talk[self.put..] {
            done.extend(question_lines(&said.question, width));
            done.extend(look_lines(&said.looks, width));
            match &said.answer {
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
            live.extend(asked.lines(moves, width, self.question.as_ref()));
            live.extend(self.question.is_none().then(Line::new));
        }
        let (bottom, (row, column)) = self.bottom(waits, live.len());
        let pinned = bottom.len();
        // The input is at the bottom however short the talk is.
        let empty = (self.area.height.saturating_sub(1)).saturating_sub(self.rows + live.len() + pinned);
        live.extend(std::iter::repeat_n(Line::new(), empty));
        let cursor = live.len() + row;
        live.extend(bottom);

        self.window.set(&done, &live, pinned);
        self.window.glide();
        let (rows, row) = self.window.view(width, cursor);
        let cursor = row.filter(|_| self.focused).map(|row| (row + 1, column));
        let rows = std::iter::once(self.head()).chain(rows).collect();
        Pane { rows, width, beside: self.area.column > 0, cursor }
    }

    /// The input, or the choices in its place, and the row and column of the cursor. There are `above` rows for what is
    /// under way.
    fn bottom(&mut self, waits: bool, above: usize) -> (Vec<Line>, (usize, usize)) {
        let (width, height) = (self.area.width, self.area.height);
        let mut lines = vec![Line::of("─".repeat(width), Ink::Rule)];
        if let Some(asked) = &mut self.question {
            let (choices, chosen) = asked.choices(width);
            // For what it is about, beside these, the head and the hint. Without all of it, there has to be a word on that.
            let room = height.saturating_sub(lines.len() + choices.len() + 2);
            asked.in_sight = above <= room || room > 1;
            if !asked.in_sight {
                let why = match self.focused {
                    true => "No room for the question: enlarge the window, or press esc",
                    false => "No room for the question: tab, then esc closes this",
                };
                lines.push(indent().with(why, Ink::Caution).cut(width));
                return (lines, (1, 0));
            }
            if above > room {
                lines.push(indent().with("Scroll up to read all of it.", Ink::Dim).cut(width));
            }
            let row = lines.len() + chosen;
            lines.extend(choices);
            lines.extend(self.is_roomy.then(Line::new));
            lines.push(match self.focused {
                true => help("enter choose", "esc close").cut(width),
                false => to_answer().cut(width),
            });
            return (lines, (row, 0));
        }
        let begun = !self.talk.is_empty() || self.asked.is_some();
        let placeholder = if begun { "Ask further, or /new to start over" } else { "Ask something on the side" };
        // Beside the head, the line and the hint. A third of the rest stays for the talk.
        let most = (height.saturating_sub(3) * 2 / 3).clamp(1, input::ROWS);
        let (mut input, (row, column)) = self.input.view(width, most, placeholder);
        color_prompt(&mut input, if self.focused { Ink::Lotus } else { Ink::Dim });
        lines.extend(input);
        lines.extend(self.is_roomy.then(Line::new));
        if self.suggests() {
            lines.extend(Menu::new(vec![Item::new(NAMES[0], "start over, with an empty talk", "")]).lines(width));
        } else {
            lines.push(self.hint(waits).cut(width));
        }
        (lines, (row + 1, column))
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
        Self {
            question: question.into(),
            looks: Vec::new(),
            is_looking: false,
            text: String::new(),
            shown: 0,
            since: Instant::now(),
            seed: motion::seed(),
        }
    }

    fn write_on(&mut self, moves: bool) {
        let coming = &self.text[self.shown..];
        let count = if moves { motion::pace(coming) } else { coming.len() };
        self.shown += count;
    }

    fn lines(&self, moves: bool, width: usize, question: Option<&OpenQuestion>) -> Vec<Line> {
        let mut lines = look_lines(&self.looks, width);
        let text = &self.text[..self.shown];
        if !text.trim().is_empty() {
            lines.extend(answer_lines(text, width));
            if !self.is_looking && question.is_none() {
                return lines;
            }
            lines.push(Line::new());
        }
        if let Some(question) = question {
            lines.extend(question.body(width));
            return lines;
        }
        let time = self.since.elapsed();
        let word = motion::word(self.seed, time);
        lines.push(if moves {
            let mut line = motion::circle(time).with(" ", Ink::Full);
            line.append(motion::lit(word, time));
            line
        } else {
            Line::of("■ ", Ink::Ochre).with(word, Ink::Full)
        });
        lines
    }
}

/// What was looked up, as the conversation shows its commands.
fn look_lines(looks: &[Look], width: usize) -> Vec<Line> {
    let head =
        |look: &Look| command_head(&look.command, &look.description, Line::of("↳ ", Ink::Lotus), Line::new(), width);
    let mut lines: Vec<Line> = looks.iter().flat_map(head).collect();
    lines.extend((!looks.is_empty()).then(Line::new));
    lines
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
    /// Gives the keys to the talk, or takes them from it. What comes right after was not meant for a question there.
    pub(super) fn focus_side(&mut self, on: bool) {
        if std::mem::replace(&mut self.side.focused, on) != on {
            self.question.iter_mut().chain(&mut self.side.question).for_each(OpenQuestion::disturb);
        }
        self.dirty = true;
    }

    /// Opens the talk as it was left, and gives it the keys.
    pub(super) fn open_side(&mut self) {
        self.focus_side(true);
        if !std::mem::replace(&mut self.side.open, true) {
            self.lay_out();
        }
    }

    pub(super) fn close_side(&mut self) {
        self.focus_side(false);
        self.side.open = false;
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
            // What is only to be read once is not made anew.
            let folds = |number| self.folds.get(&number).is_some_and(|f| !matches!(*f.entry, Entry::Passing(..)));
            let entry = |number| folds(number).then(|| self.rows_of(&Entry::Kept(number)));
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
        self.side.talk.iter().filter_map(|said| Some((said.question.clone(), said.answer.clone().ok()?))).collect()
    }

    /// A piece of the answer, or what is looked up for it.
    pub fn hear_beside(&mut self, progress: Progress) {
        let Some(asked) = &mut self.side.asked else { return };
        match progress {
            Progress::Text(piece) => {
                asked.is_looking &= piece.trim().is_empty();
                asked.text += &piece;
            }
            Progress::Look(look) => {
                asked.looks.push(look);
                asked.is_looking = true;
            }
        }
        self.dirty = true;
    }

    /// Whether somebody still waits for an answer. Nothing more is looked up once the window is closed: nobody would see
    /// what. An answer that is being written is there when it is opened again.
    pub fn awaits_beside(&mut self) -> bool {
        let asks = self.side.has_question();
        if !self.side.open
            && let Some(asked) = self.side.asked.take_if(|asked| asked.is_looking || asks)
        {
            let Asked { question, looks, .. } = asked;
            self.side.talk.push(Said { question, looks, answer: Err(STOPPED.into()) });
        }
        if !self.side.is_waiting() {
            self.side.question = None;
        }
        self.side.is_waiting()
    }

    /// Puts a question of the talk, in its window.
    pub fn ask_in_side(&mut self, question: Question) {
        self.side.question = Some(OpenQuestion::new(question, 0));
        self.side.window.follow();
        // If the window was closed, nobody is asked any more.
        if self.side.open {
            self.notify("Emptiness has a question");
        }
        self.dirty = true;
    }

    fn answer_in_side(&mut self, chosen: usize) {
        if let Some(asked) = self.side.question.take() {
            asked.answer(chosen);
        }
    }

    /// The whole answer. It is there when the talk is opened again, if it was closed.
    pub fn end_beside(&mut self, answer: Answer) {
        let Some(asked) = self.side.asked.take() else { return }; // of another session
        let advice =
            answer.remedy.map(|remedy| format!("Go back to the work with tab. {}", advice(remedy))).unwrap_or_default();
        let text = answer.text.map_err(|why| format!("{why}\n{advice}"));
        self.side.talk.push(Said { question: answer.question, looks: asked.looks, answer: text });
        (self.agent.meter.cost, self.dirty) = (self.agent.meter.cost + answer.cost, true);
    }

    /// A key while the talk has them. `None` when it does the same as always.
    pub(super) fn handle_side_key(&mut self, key: KeyEvent) -> Option<Option<Action>> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let side = &mut self.side;
        match key.code {
            KeyCode::Esc => self.close_side(),
            KeyCode::Tab if side.suggests() && side.input.text() != NAMES[0] => side.input.set(NAMES[0]),
            KeyCode::Tab => self.focus_side(false),
            KeyCode::PageUp | KeyCode::PageDown => side.window.page(key.code == KeyCode::PageUp),
            KeyCode::Char('c') if ctrl && side.has_question() => self.close_side(),
            KeyCode::Char('c') if ctrl && !side.input.is_empty() => drop(side.input.take()),
            KeyCode::Char('c' | 'v' | 't' | 'o' | 'l' | 'z') if ctrl => return None,
            _ if side.has_question() => {
                if let Some(chosen) = side.question.as_mut().and_then(|asked| asked.choose(key)) {
                    self.answer_in_side(chosen);
                }
            }
            KeyCode::Up => side.input.up(),
            KeyCode::Down => side.input.down(),
            KeyCode::Enter if key.modifiers.is_empty() => return Some(self.ask_further()),
            _ => edit(&mut side.input, key),
        }
        Some(None)
    }

    fn ask_further(&mut self) -> Option<Action> {
        let whole = self.side.input.whole();
        // Out of habit.
        let question = whole.trim().trim_start_matches("/btw ").trim();
        if self.side.suggests() || NAMES.contains(&question) {
            self.start_over();
            return None;
        }
        if question.is_empty() || self.side.is_waiting() {
            return None;
        }
        self.side.input.take();
        Some(Action::Command("/btw", question.into()))
    }

    /// Leaves an empty window, whatever is under way in it.
    pub(super) fn start_over(&mut self) {
        self.side.input.clear();
        self.side.forget();
        self.open_side();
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
                    // The same as going there with the arrow keys and pressing enter.
                    Released::Click(Some(Click::Item(item)), _) if side.has_question() => {
                        let asked = side.question.as_mut().and_then(|asked| asked.point(item).then_some(asked));
                        if let Some(chosen) = asked.and_then(|asked| asked.choose(KeyCode::Enter.into())) {
                            self.answer_in_side(chosen);
                        }
                    }
                    Released::Click(Some(Click::Item(_)), _) => self.start_over(),
                    _ => {}
                }
            }
            _ => return false,
        }
        here || kind != MouseEventKind::Down(MouseButton::Left)
    }
}
