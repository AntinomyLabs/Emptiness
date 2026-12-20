//! The mouse, while it belongs to the program.

use std::io::{self, Write};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use super::App;
use crate::window::{Released, Window};

/// How many lines one step of the wheel moves.
const STEP: isize = 3;

impl<W: Write> App<W> {
    pub fn take_mouse(&mut self) {
        self.screen.window = Some(Window::new(self.height));
        self.begin_message(); // what the terminal has is out of reach
    }

    pub fn give_mouse_back(&mut self) -> io::Result<()> {
        self.begin_message();
        self.screen.leave_window()
    }

    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent) {
        let Some(window) = &mut self.screen.window else { return };
        let (row, column) = (mouse.row as usize, mouse.column as usize);
        match mouse.kind {
            MouseEventKind::ScrollUp => window.scroll(-STEP),
            MouseEventKind::ScrollDown => window.scroll(STEP),
            MouseEventKind::Down(MouseButton::Left) => {
                self.hint = None;
                window.press(row, column);
            }
            MouseEventKind::Drag(MouseButton::Left) => window.drag(row, column),
            MouseEventKind::Up(MouseButton::Left) => match window.release() {
                Released::Marked(text) => self.marked = Some(text),
                Released::Click(line) => self.click(&line),
                Released::Nothing => {}
            },
            _ => {}
        }
    }

    /// A line that names a key to show more does the same when it is clicked.
    fn click(&mut self, line: &str) {
        for (name, key) in [("(CTRL+O)", 'o'), ("(CTRL+T)", 't')] {
            if line.contains(name) && self.question.is_none() && self.picker.is_none() {
                self.handle_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL));
            }
        }
    }

    /// The keys that scroll in a terminal do it here too. Any other goes back to the input.
    pub(super) fn scroll_by_key(&mut self, key: KeyCode) -> bool {
        let Some(window) = &mut self.screen.window else { return false };
        match key {
            KeyCode::PageUp | KeyCode::PageDown => window.page(key == KeyCode::PageUp),
            _ => window.follow(),
        }
        matches!(key, KeyCode::PageUp | KeyCode::PageDown)
    }

    pub fn say_copied(&mut self, text: &str, outcome: io::Result<()>) {
        self.hint = Some(match (outcome, text.lines().count()) {
            (Err(e), _) => e.to_string(),
            (Ok(()), 1) => format!("Copied {} characters", text.chars().count()),
            (Ok(()), lines) => format!("Copied {lines} lines"),
        });
    }
}
