//! A question to the person, in the place of everything else the keys do.

use std::io::Write;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use emptiness_core::Question;

use super::App;
use crate::format::{help, indent, indented, visible};
use crate::line::{INDENT, Ink, Line, Style};
use crate::menu::{Item, Menu};

/// How long the keys must have been quiet before one of them answers a question. Someone who is typing when the
/// question comes up must not agree to it by accident.
pub(super) const TYPING_GUARD: Duration = Duration::from_millis(600);
/// What can be done about a page that somebody is sent to, with the keys for it.
const ABOUT_A_PAGE: [(char, &str); 2] = [('c', "copy the address"), ('o', "open the page again")];
/// How much of the title and the reason is shown again above the choices.
const SHOWN_AGAIN: usize = 5;

pub(super) struct OpenQuestion {
    question: Question,
    /// How many rows it took to print it.
    rows: usize,
    menu: Menu,
    pub(super) last_key: Instant,
    /// The arrow keys were used, so whoever presses enter next means it.
    navigated: bool,
    /// What was typed so far, when the answer is a secret.
    typed: String,
    /// Whether there was room for all of it when it was drawn. Nobody agrees to what they cannot see.
    pub(super) in_sight: bool,
}

impl OpenQuestion {
    pub(super) fn new(question: Question, rows: usize) -> Self {
        let mut items: Vec<_> = question.choices.iter().map(|c| Item::new(choice(c.0, &c.1), "", "")).collect();
        if question.link.is_some() {
            items.extend(ABOUT_A_PAGE.map(|(key, label)| Item::new(choice(key, label), "", "")));
        }
        let menu = Menu::new(items);
        let last_key = Instant::now();
        Self { question, rows, menu, last_key, navigated: false, typed: String::new(), in_sight: false }
    }

    /// What it is about, whole.
    pub(super) fn body(&self, width: usize) -> Vec<Line> {
        body(&self.question, width)
    }

    /// The choices, and the row of the one that enter makes.
    pub(super) fn choices(&self, width: usize) -> (Vec<Line>, usize) {
        (self.menu.lines(width), self.menu.row())
    }

    /// The choice that a key makes, if it does and there was room for the question.
    pub(super) fn choose(&mut self, key: KeyEvent) -> Option<usize> {
        let quiet = self.quiet();
        self.chosen(key, quiet).filter(|_| self.in_sight)
    }

    /// Whether nobody was typing something else just before this key.
    fn quiet(&mut self) -> bool {
        std::mem::replace(&mut self.last_key, Instant::now()).elapsed() >= TYPING_GUARD
    }

    fn chosen(&mut self, key: KeyEvent, quiet: bool) -> Option<usize> {
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                self.menu.go(if key.code == KeyCode::Up { -1 } else { 1 });
                self.navigated |= quiet;
                None
            }
            KeyCode::Enter if quiet || self.navigated => Some(self.menu.row()),
            KeyCode::Char(c) if quiet && !key.modifiers.contains(KeyModifiers::CONTROL) => {
                let typed = c.to_ascii_lowercase();
                self.question.choices.iter().position(|choice| choice.0 == typed)
            }
            _ => None,
        }
    }

    /// Answers with one of the choices. Returns what was asked, and what is to be said about the answer: that it holds
    /// for longer than one command, or which command was refused, as nothing else tells of that.
    pub(super) fn answer(self, chosen: usize) -> Option<(String, String)> {
        let Question { title, choices, answer, command, .. } = self.question;
        let (key, label) = choices.into_iter().nth(chosen)?;
        let _ = answer.send(key.to_string());
        let said = match command {
            Some(command) if key == 'n' => format!("You said {label}: {}", start(&visible(&command))),
            _ => format!("You said: {}", Some(label).filter(|label| label.contains("this session"))?),
        };
        Some((title, said))
    }

    /// The page that it sends the person to.
    fn link(&self) -> Option<String> {
        self.question.link.clone()
    }

    /// Whoever asked does not wait for the answer any more.
    fn is_over(&self) -> bool {
        self.question.answer.is_closed()
    }

    /// The answer is a line that must not be shown, not one of several choices.
    pub(super) fn is_secret(&self) -> bool {
        self.question.choices.is_empty()
    }

    /// Whether its title and every choice fit into `room` rows.
    pub(super) fn fits(&self, room: usize) -> bool {
        self.is_secret() || self.question.choices.len() + 3 <= room
    }

    /// Goes to a choice, if there is one.
    pub(super) fn point(&mut self, choice: usize) -> bool {
        self.menu.jump(choice)
    }

    /// Something happened that was not meant for it.
    pub(super) fn disturb(&mut self) {
        self.last_key = Instant::now();
    }

    pub(super) fn paste(&mut self, text: &str) {
        self.disturb();
        if self.is_secret() {
            self.typed.extend(text.trim().chars().filter(|c| !c.is_control()));
        }
    }

    /// What stands in the place of the input while a secret is typed, and the column of the cursor.
    pub(super) fn secret_line(&self, width: usize) -> (Line, usize) {
        let typed = self.typed.chars().count().min(width.saturating_sub(INDENT + 1));
        let line = Line::of("› ", Ink::Full);
        let line = match typed {
            0 if self.question.link.is_some() => {
                line.with("Waiting for your browser, or for the address of its last page", Ink::Dim)
            }
            0 => line.with("Paste it here, then press enter", Ink::Dim),
            _ => line.with("•".repeat(typed), Ink::Full),
        };
        (line.cut(width), INDENT + typed)
    }

    /// The choices and how to make one, in `room` rows at most. `esc` says what that key does, if the keys go here. After
    /// a command so long that the title has left the screen, the title comes again: nobody should agree without seeing to
    /// what.
    pub(super) fn lines(&self, width: usize, room: usize, esc: Option<&str>) -> Vec<Line> {
        let mut lines = vec![Line::new()];
        if self.is_secret() && self.question.link.is_none() {
            lines.push(esc.map_or_else(to_answer, |esc| indent().with(esc, Ink::Dim)));
            return lines;
        }
        let mut choices = self.menu.lines(width);
        choices.push(esc.map_or_else(to_answer, |esc| help("enter choose", esc)).cut(width));
        if self.question.command.is_some() && self.rows + choices.len() > room {
            let mut again = heading(&self.question, width);
            again.truncate(SHOWN_AGAIN);
            again.extend(indented("Scroll up to read the whole command.", Ink::Dim, width));
            again.truncate(room.saturating_sub(choices.len() + 1));
            lines.append(&mut again);
        }
        lines.append(&mut choices);
        lines
    }

    /// How far above the end of [`lines`](Self::lines) the chosen one is.
    pub(super) fn rows_below_choice(&self) -> usize {
        self.question.choices.len() + 1 - self.menu.row()
    }
}

impl<W: Write> App<W> {
    /// Puts a question. What it is about is printed whole, above the keys that answer it, and goes with the answer: a
    /// command says itself what it was allowed.
    pub fn ask(&mut self, question: Question) {
        (self.picker, self.show_keys) = (None, false);
        let lines = body(&question, self.width);
        let rows = lines.len();
        self.page = question.link.clone();
        self.show(lines);
        self.notify("Emptiness has a question");
        self.show_end();
        self.question = Some(OpenQuestion::new(question, rows));
    }

    /// Takes a question back whose answer came another way.
    pub fn withdraw_question(&mut self) {
        if self.question.take_if(|asked| asked.is_over()).is_some() {
            self.clear();
        }
    }

    /// A key while a question is open.
    pub(super) fn handle_question_key(&mut self, mut asked: OpenQuestion, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let quiet = asked.quiet();
        let secret = asked.is_secret();
        match key.code {
            // Going away without an answer. A turn ends with it.
            KeyCode::Esc | KeyCode::Char('c') if ctrl || key.code == KeyCode::Esc => {
                self.agent.cancel.cancel();
                return self.clear();
            }
            KeyCode::Char('u') if ctrl => asked.typed.clear(),
            KeyCode::Up if asked.link().is_some() => asked.menu.go(-1),
            KeyCode::Down if asked.link().is_some() => asked.menu.go(1),
            // An address is pasted, never typed.
            KeyCode::Char(c) if asked.link().is_some() && !ctrl => self.do_with_page(&asked, c),
            KeyCode::Enter if asked.link().is_some() && asked.typed.is_empty() => {
                self.do_with_page(&asked, ABOUT_A_PAGE[asked.menu.row()].0);
            }
            KeyCode::Char(c) if secret && !ctrl => asked.typed.push(c),
            KeyCode::Backspace if secret => drop(asked.typed.pop()),
            KeyCode::Enter if secret => {
                let _ = asked.question.answer.send(asked.typed);
                return self.clear();
            }
            // Whoever has scrolled away comes back to it first.
            _ if !asked.in_sight || self.screen.window.as_ref().is_some_and(|w| w.is_away()) => self.show_end(),
            _ => {
                if let Some(chosen) = asked.chosen(key, quiet) {
                    let lasts = asked.answer(chosen);
                    self.clear();
                    return lasts.iter().for_each(|(title, label)| self.note(title, label));
                }
            }
        }
        self.question = Some(asked);
    }
}

impl<W: Write> App<W> {
    /// One of [`ABOUT_A_PAGE`], by its key.
    fn do_with_page(&mut self, asked: &OpenQuestion, key: char) {
        match key.to_ascii_lowercase() {
            'c' => self.marked = asked.link(),
            'o' => self.page = asked.link(),
            _ => {}
        }
    }
}

/// Below a question that does not have the keys.
pub(super) fn to_answer() -> Line {
    indent().with("tab   to answer this", Ink::Caution)
}

/// All of a question but its choices.
fn body(question: &Question, width: usize) -> Vec<Line> {
    let mut lines = heading(question, width);
    if let Some(command) = &question.command {
        let (first, rest) = (Line::of("  $ ", Ink::Dim), Line::of("    ", Ink::Dim));
        for (i, line) in visible(command).lines().enumerate() {
            lines.extend(Line::of(line, Ink::Full).wrap(width, if i == 0 { &first } else { &rest }, &rest));
        }
    }
    lines
}

/// What is asked, and why.
fn heading(question: &Question, width: usize) -> Vec<Line> {
    // A command is only asked about when it wants more than the sandbox gives.
    let ink = if question.command.is_some() { Ink::Caution } else { Ink::Azure };
    let bold = Style { ink, bold: true, ..Style::default() };
    let mut lines = vec![Line::of(format!("■ {}", question.title.to_uppercase()), bold)];
    for line in visible(&question.text).lines() {
        lines.extend(indented(line, Ink::Mute, width));
    }
    lines
}

/// Enough of a command to know it again.
fn start(command: &str) -> String {
    const MOST: usize = 60;
    let line = command.trim().lines().next().unwrap_or_default();
    let short: String = line.chars().take(MOST).collect();
    if short.len() < command.trim().len() { short + "…" } else { short }
}

fn choice(key: char, label: &str) -> String {
    format!("({}) {label}", key.to_ascii_uppercase())
}
