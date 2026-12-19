//! What the keys do when no question and no list is open.

use std::collections::HashSet;
use std::io::{self, Write};
use std::time::Instant;

use crossterm::event::{Event as Terminal, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::picker::OnPick;
use super::suggest::Suggest;
use super::{Action, App, PressAgain, Unfolded};
use crate::commands::{ALIASES, COMMANDS};
use crate::menu::Item;

pub const KEYS: [(&str, &str); 13] = [
    ("enter", "send; while it works, send when the command is done"),
    ("shift+enter", "new line (alt+enter and ctrl+j too)"),
    ("/", "commands"),
    ("@", "find a file"),
    ("up, down", "earlier messages"),
    ("ctrl+r", "search earlier messages"),
    ("ctrl+g", "write in your editor"),
    ("ctrl+t", "show or hide what the model thinks"),
    ("ctrl+o", "show or shorten long commands and changes"),
    ("esc", "stop; twice to clear the input"),
    ("ctrl+l", "clear the window"),
    ("ctrl+z", "suspend; fg comes back"),
    ("ctrl+c", "stop; twice to quit"),
];

impl<W: Write> App<W> {
    pub fn handle_terminal(&mut self, event: Terminal) -> io::Result<Option<Action>> {
        (self.dirty, self.last_input) = (true, Instant::now());
        match event {
            Terminal::FocusGained => self.focused = true,
            Terminal::FocusLost => self.focused = false,
            Terminal::Key(key) if key.kind != KeyEventKind::Release => return Ok(self.handle_key(key)),
            Terminal::Paste(text) => {
                if let Some(asked) = &mut self.question {
                    asked.paste(&text);
                } else if self.picker.is_some() {
                    self.filter_picker(|typed| typed.extend(text.chars().filter(|c| !c.is_control())));
                } else {
                    self.show_keys = false;
                    self.input.insert(&text);
                }
            }
            Terminal::Resize(width, height) => {
                (self.width, self.height) = (width as usize, height as usize);
                self.screen.resize(self.width)?;
                self.printed_rows = 0; // it may have wrapped them, so where they begin is not known
            }
            _ => {}
        }
        Ok(None)
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        if let Some(asked) = self.question.take() {
            self.handle_question_key(asked, key);
            return None;
        }
        if self.picker.is_some() {
            return self.handle_picker_key(key);
        }
        self.hint = None;
        let before = self.press_again.take();
        if std::mem::take(&mut self.show_keys) && matches!(key.code, KeyCode::Esc | KeyCode::Char('?')) {
            return None;
        }
        self.update_suggestions();
        if self.suggesting != Suggest::Nothing
            && let Some(action) = self.handle_suggestion_key(key)
        {
            return action;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let input = &mut self.input;
        match key.code {
            KeyCode::Char('c') if ctrl => {
                if before == Some(PressAgain::Quit) {
                    return Some(Action::Quit);
                }
                if self.work.is_some() {
                    self.cancel.cancel();
                } else if !input.is_empty() {
                    // Still there with the up key.
                    input.take();
                    return None;
                }
                self.press_again = Some(PressAgain::Quit);
                self.hint = Some("Press ctrl+c again to quit".into());
            }
            KeyCode::Char('d') if ctrl && input.is_empty() && self.work.is_none() => return Some(Action::Quit),
            KeyCode::Esc => {
                if self.work.is_some() {
                    self.cancel.cancel();
                } else if before == Some(PressAgain::Clear) {
                    input.take();
                } else if !input.is_empty() {
                    self.press_again = Some(PressAgain::Clear);
                    self.hint = Some("Press esc again to clear the input".into());
                }
            }
            KeyCode::Char('r') if ctrl => {
                let mut seen = HashSet::new();
                let earlier = input.history().iter().rev().filter(|t| seen.insert(t.as_str()));
                let line = |t: &String| t.split_whitespace().take(60).collect::<Vec<_>>().join(" ");
                let items: Vec<Item> = earlier.map(|t| Item::new(line(t), "", t)).collect();
                if items.is_empty() {
                    self.hint = Some("There are no earlier messages".into());
                } else {
                    self.show_picker("earlier messages", items, true, OnPick::Insert);
                }
            }
            KeyCode::Char('g' | 'z') if ctrl && self.work.is_some() => {
                self.hint = Some("Not available while it works; press esc to stop".into());
            }
            KeyCode::Char('g') if ctrl => return Some(Action::Compose),
            KeyCode::Char('z') if ctrl => return Some(Action::Suspend),
            KeyCode::Char('t') if ctrl => {
                let thoughts = !self.unfolded.thoughts;
                self.unfold(Unfolded { thoughts, ..self.unfolded });
                self.hint = Some(if thoughts { "Thinking is shown" } else { "Thinking is hidden" }.into());
            }
            KeyCode::Char('o') if ctrl => {
                let commands = !self.unfolded.commands;
                self.unfold(Unfolded { commands, ..self.unfolded });
                let now = if commands { "Commands and changes are shown whole" } else { "Long ones are shortened" };
                self.hint = Some(now.into());
            }
            KeyCode::Char('l') if ctrl => {
                let _ = self.screen.wipe();
                self.printed_rows = 0;
            }
            KeyCode::Char('?') if input.is_empty() && !ctrl && !alt => self.show_keys = true,
            KeyCode::Char('j') if ctrl => input.insert("\n"),
            KeyCode::Enter if alt || key.modifiers.contains(KeyModifiers::SHIFT) => input.insert("\n"),
            KeyCode::Enter => return self.submit(),
            KeyCode::Char('a') if ctrl => input.home(),
            KeyCode::Char('e') if ctrl => input.end(),
            KeyCode::Char('b') if ctrl => input.left(),
            KeyCode::Char('f') if ctrl => input.right(),
            KeyCode::Char('d') if ctrl => input.delete(),
            KeyCode::Char('p') if ctrl => self.browse_history(true),
            KeyCode::Char('n') if ctrl => self.browse_history(false),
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
            KeyCode::Up => self.browse_history(true),
            KeyCode::Down => self.browse_history(false),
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
    pub(super) fn browse_history(&mut self, up: bool) {
        let waiting = if up && self.input.is_empty() { self.inbox.lock().unwrap().pop_back() } else { None };
        let before = self.input.text().to_string();
        match waiting {
            Some(text) => self.input.set(&text),
            None if up => self.input.up(),
            None => self.input.down(),
        }
        if self.input.text() != before {
            // The next press goes on through the messages, not through a list for this one.
            self.dismissed = Some(self.input.text().to_string());
        }
    }

    /// Runs a command, unless there is work under way.
    pub(super) fn start_command(&mut self, name: &'static str, rest: &str) -> Option<Action> {
        if self.work.is_some() && name != "/quit" {
            self.hint = Some(format!("{name} is not available while it works; press esc to stop"));
            return None;
        }
        self.input.clear();
        Some(if name == "/quit" { Action::Quit } else { Action::Command(name, rest.trim().to_string()) })
    }

    pub(super) fn submit(&mut self) -> Option<Action> {
        let text = self.input.text().trim().to_string();
        if text.is_empty() {
            return None;
        }
        let (first, rest) = text.split_once(char::is_whitespace).unwrap_or((&text, ""));
        let first = ALIASES.iter().find(|a| a.0 == first).map_or(first, |a| a.1);
        // A path starts with a slash too, but is none of the commands.
        if let Some((name, _)) = COMMANDS.iter().find(|c| first == c.0) {
            return self.start_command(name, rest);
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
