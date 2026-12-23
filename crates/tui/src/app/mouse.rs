//! The mouse, while it belongs to the program.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};

use super::suggest::Suggest;
use super::{Action, App};
use crate::line::Click;
use crate::window::{Released, Window};

/// How many lines one step of the wheel moves.
pub(super) const STEP: isize = 3;
/// How long the program says that something was copied.
const COPIED: Duration = Duration::from_secs(3);

impl<W: Write> App<W> {
    pub fn take_mouse(&mut self) {
        self.screen.window = Some(Window::new(self.size.1, self.animated));
        self.begin_message(); // what the terminal has is out of reach
        self.lay_out();
    }

    pub fn give_mouse_back(&mut self) -> io::Result<()> {
        self.begin_message();
        self.screen.leave_window()?;
        self.lay_out();
        Ok(())
    }

    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent) -> Option<Action> {
        let (row, column) = (mouse.row as usize, (mouse.column as usize).saturating_sub(self.screen.edge));
        if self.side.open && self.handle_side_mouse(mouse.kind, row, column) {
            return None;
        }
        let window = self.screen.window.as_mut()?;
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = mouse.kind == MouseEventKind::ScrollUp;
                if self.picker.is_some() {
                    return self.handle_picker_key(if up { KeyCode::Up } else { KeyCode::Down }.into());
                }
                window.scroll(if up { -STEP } else { STEP });
            }
            MouseEventKind::Down(MouseButton::Left) => {
                window.press(row, column);
                self.say(None);
            }
            MouseEventKind::Drag(MouseButton::Left) => window.drag(row, column),
            MouseEventKind::Up(MouseButton::Left) => match window.release() {
                Released::Marked(text) => self.marked = Some(text),
                Released::Click(Some(click), column) => return self.click(click, column),
                Released::Click(None, _) | Released::Nothing => {}
            },
            _ => {}
        }
        None
    }

    pub(super) fn click(&mut self, click: Click, column: usize) -> Option<Action> {
        match click {
            Click::Entry(number) => self.turn_over(number),
            Click::Thinking => {
                let shown = self.unfolded.thoughts;
                self.work.iter_mut().for_each(|work| work.open = Some(!work.open.unwrap_or(shown)));
            }
            Click::Latest => self.show_end(),
            Click::Input(row) => self.input.point(row, column),
            // The same as going there with the arrow keys and pressing enter.
            Click::Item(item) => {
                let enter = KeyCode::Enter.into();
                if let Some(mut asked) = self.question.take() {
                    if asked.point(item) {
                        self.handle_question_key(asked, enter);
                    } else {
                        self.question = Some(asked);
                    }
                } else if let Some(picker) = &mut self.picker {
                    return if picker.point(item) { self.handle_picker_key(enter) } else { None };
                } else if self.suggesting != Suggest::Nothing && self.suggestions.jump(item) {
                    return self.handle_suggestion_key(enter).flatten();
                }
            }
        }
        None
    }

    /// The keys that scroll in a terminal do it here too.
    pub(super) fn scroll_by_key(&mut self, key: KeyCode) -> bool {
        // With nothing to edit, these two go to the beginning and the end of everything.
        let free = self.input.is_empty() && self.question.is_none() && self.picker.is_none();
        let Some(window) = &mut self.screen.window else { return false };
        match key {
            KeyCode::PageUp | KeyCode::PageDown => window.page(key == KeyCode::PageUp),
            KeyCode::Home if free => window.scroll(isize::MIN / 2),
            KeyCode::End if free => window.follow(),
            KeyCode::Esc if free && self.work.is_none() && window.is_away() => window.follow(),
            _ => return false,
        }
        true
    }

    pub fn say_copied(&mut self, text: &str, outcome: io::Result<()>) {
        let done = outcome.is_ok();
        self.say(Some(match (outcome, text.lines().count()) {
            (Err(e), _) => e.to_string(),
            (Ok(()), 1) => format!("Copied {} characters", text.chars().count()),
            (Ok(()), lines) => format!("Copied {lines} lines"),
        }));
        self.hint_ends = done.then(|| Instant::now() + COPIED);
    }

    /// Something to know, below the input.
    fn say(&mut self, hint: Option<String>) {
        (self.hint, self.hint_ends) = (hint, None);
    }
}
