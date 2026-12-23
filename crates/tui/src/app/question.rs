//! A question to the person, in the place of everything else the keys do.

use std::io::Write;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use emptiness_core::Question;

use super::App;
use crate::format::{help, indent, indented, visible};
use crate::input::INDENT;
use crate::line::{Ink, Line, Style};
use crate::menu::{Item, Menu};

/// How long the keys must have been quiet before one of them answers a question. Someone who is typing when the
/// question comes up must not agree to it by accident.
pub(super) const TYPING_GUARD: Duration = Duration::from_millis(600);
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

    pub(super) fn paste(&mut self, text: &str) {
        self.last_key = Instant::now();
        if self.is_secret() {
            self.typed.extend(text.trim().chars().filter(|c| !c.is_control()));
        }
    }

    /// What stands in the place of the input while a secret is typed, and the column of the cursor.
    pub(super) fn secret_line(&self, width: usize) -> (Line, usize) {
        let typed = self.typed.chars().count().min(width.saturating_sub(INDENT + 1));
        let line = Line::of("› ", Ink::Full);
        let line = match typed {
            0 => line.with("Paste it here, then press enter", Ink::Dim),
            _ => line.with("•".repeat(typed), Ink::Full),
        };
        (line.cut(width), INDENT + typed)
    }

    /// The choices and how to make one, in `room` rows at most. `esc` says what that key does. After a command so long
    /// that the title has left the screen, the title comes again: nobody should agree without seeing to what.
    pub(super) fn lines(&self, width: usize, room: usize, esc: &str) -> Vec<Line> {
        let mut lines = vec![Line::new()];
        if self.is_secret() {
            lines.push(indent().with(esc, Ink::Dim));
            return lines;
        }
        let mut choices = self.menu.lines(width);
        choices.push(help("enter choose", esc).cut(width));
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
    /// Puts a question. What it is about is printed whole, above the keys that answer it. A list would hide it.
    pub fn ask(&mut self, question: Question) {
        (self.picker, self.show_keys) = (None, false);
        let mut lines = heading(&question, self.width);
        if let Some(command) = &question.command {
            let (first, rest) = (Line::of("  $ ", Ink::Dim), Line::of("    ", Ink::Dim));
            for (i, line) in visible(command).lines().enumerate() {
                lines.extend(Line::of(line, Ink::Full).wrap(self.width, if i == 0 { &first } else { &rest }, &rest));
            }
        }
        let rows = lines.len();
        self.print(lines);
        self.notify("Emptiness has a question");
        self.show_end();
        let items = question.choices.iter().map(|c| Item::new(choice(c), "", ""));
        let menu = Menu::new(items.collect());
        self.question = Some(OpenQuestion {
            question,
            rows,
            menu,
            last_key: Instant::now(),
            navigated: false,
            typed: String::new(),
            in_sight: false,
        });
    }

    /// A key while a question is open.
    pub(super) fn handle_question_key(&mut self, mut asked: OpenQuestion, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let quiet = std::mem::replace(&mut asked.last_key, Instant::now()).elapsed() >= TYPING_GUARD;
        let secret = asked.is_secret();
        match key.code {
            // Going away without an answer. A turn ends with it.
            KeyCode::Esc | KeyCode::Char('c') if ctrl || key.code == KeyCode::Esc => {
                self.agent.cancel.cancel();
                return;
            }
            KeyCode::Char('u') if ctrl => asked.typed.clear(),
            KeyCode::Char(c) if secret && !ctrl => asked.typed.push(c),
            KeyCode::Backspace if secret => drop(asked.typed.pop()),
            KeyCode::Enter if secret => return drop(asked.question.answer.send(asked.typed)),
            // Whoever has scrolled away comes back to it first.
            _ if !asked.in_sight || self.screen.window.as_ref().is_some_and(|w| w.is_away()) => self.show_end(),
            KeyCode::Up | KeyCode::Down => {
                asked.menu.go(if key.code == KeyCode::Up { -1 } else { 1 });
                asked.navigated |= quiet;
            }
            KeyCode::Enter if quiet || asked.navigated => {
                let chosen = asked.menu.row();
                return self.answer(asked, chosen);
            }
            KeyCode::Char(c) if !ctrl && quiet => {
                let typed = c.to_ascii_lowercase();
                if let Some(chosen) = asked.question.choices.iter().position(|choice| choice.0 == typed) {
                    return self.answer(asked, chosen);
                }
            }
            _ => {}
        }
        self.question = Some(asked);
    }

    fn answer(&mut self, asked: OpenQuestion, chosen: usize) {
        let Some(chosen) = asked.question.choices.get(chosen) else { return };
        self.put([indent().with(choice(chosen), Ink::Mute).cut(self.width)]);
        let _ = asked.question.answer.send(chosen.0.to_string());
    }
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

fn choice((key, label): &(char, String)) -> String {
    format!("({}) {label}", key.to_ascii_uppercase())
}
