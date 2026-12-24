//! What the keys do when no question and no list is open.

use std::collections::HashSet;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{Event as Terminal, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use emptiness_core::picture;

use super::picker::OnPick;
use super::suggest::Suggest;
use super::{Action, App, PressAgain, Unfolded, side};
use crate::commands::{ALIASES, COMMANDS};
use crate::images;
use crate::input::Input;
use crate::menu::Item;

pub const KEYS: [(&str, &str); 18] = [
    ("enter", "send; while it works, send when the command is done"),
    ("shift+enter", "new line (alt+enter and ctrl+j too)"),
    ("/", "commands"),
    ("@", "find a file"),
    ("!", "run a command yourself; the model reads what it prints"),
    ("ctrl+v", "add the image in the clipboard; or drop a file here"),
    ("ctrl+s", "put the text aside, or bring it back"),
    ("up, down", "earlier messages"),
    ("ctrl+r", "search earlier messages"),
    ("ctrl+g", "write in your editor"),
    ("ctrl+t", "show or hide what the model thinks"),
    ("ctrl+o", "show or shorten long commands, outputs and changes"),
    ("tab, right", "take the guess in the empty input; esc takes it away"),
    ("tab", "go to the talk on the side if there is one, and back"),
    ("esc", "stop; twice to clear the input"),
    ("ctrl+l", "clear the window"),
    ("ctrl+z", "suspend; fg comes back"),
    ("ctrl+c", "stop; twice to quit"),
];

impl<W: Write> App<W> {
    pub fn handle_terminal(&mut self, event: Terminal) -> io::Result<Option<Action>> {
        self.dirty = true;
        // Whoever only looks in between two other windows is still away.
        if !matches!(event, Terminal::FocusGained | Terminal::FocusLost | Terminal::Resize(..)) {
            self.last_input = Instant::now();
        }
        match event {
            Terminal::FocusGained => self.focused = true,
            Terminal::FocusLost => self.focused = false,
            Terminal::Key(key) if key.kind != KeyEventKind::Release => return Ok(self.handle_key(key)),
            Terminal::Paste(text) => {
                let asked = if self.side.focused { self.side.question() } else { self.question.as_mut() };
                if let Some(asked) = asked {
                    asked.paste(&text);
                } else if self.side.focused {
                    self.paste(&text);
                } else if self.picker.is_some() {
                    self.filter_picker(|typed| typed.extend(text.chars().filter(|c| !c.is_control())));
                } else {
                    self.show_keys = false;
                    self.paste(&text);
                }
            }
            Terminal::Resize(width, height) => {
                let before = std::mem::replace(&mut self.size, (width as usize, height as usize));
                if self.screen.window.is_none() && before.0 != self.size.0 {
                    // The terminal may have wrapped its rows again, so where they begin is not known.
                    self.printed_rows = 0;
                }
                self.lay_out();
            }
            Terminal::Mouse(mouse) => return Ok(self.handle_mouse(mouse)),
            _ => {}
        }
        Ok(None)
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        if self.side.focused {
            if let Some(action) = self.handle_side_key(key) {
                return action;
            }
        } else if self.side.open && (self.question.is_some() || self.picker.is_some()) && key.code == KeyCode::Tab {
            self.focus_side(true);
            return None;
        }
        if self.scroll_by_key(key.code) {
            return None;
        }
        if let Some(asked) = self.question.take() {
            self.handle_question_key(asked, key);
            return None;
        }
        if self.picker.is_some() {
            return self.handle_picker_key(key);
        }
        (self.hint, self.hint_ends) = (None, None);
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
        // Tab goes to the talk on the side while there is one.
        let takes = key.code == KeyCode::Right || key.code == KeyCode::Tab && !self.side.open;
        if takes && let Some(guess) = self.guessed().map(str::to_string) {
            self.input.set(&guess);
            return None;
        }
        let input = &mut self.input;
        match key.code {
            KeyCode::Char('c') if ctrl => {
                if before == Some(PressAgain::Quit) {
                    return Some(Action::Quit);
                }
                if self.work.is_some() {
                    self.agent.cancel.cancel();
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
                    self.agent.cancel.cancel();
                } else if before == Some(PressAgain::Clear) {
                    input.take();
                } else if !input.is_empty() {
                    self.press_again = Some(PressAgain::Clear);
                    self.hint = Some("Press esc again to clear the input".into());
                } else if self.side.open {
                    self.close_side();
                } else {
                    self.forget_guess();
                    self.clear();
                }
            }
            KeyCode::Tab if self.side.open => self.focus_side(true),
            KeyCode::Char('r') if ctrl => {
                let mut seen = HashSet::new();
                let earlier = input.history().iter().rev().filter(|t| seen.insert(t.as_str()));
                let line = |t: &String| picture::shown(t).split_whitespace().take(60).collect::<Vec<_>>().join(" ");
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
            KeyCode::Char('v') if ctrl => {
                self.add_picture(images::from_clipboard(&self.agent.images, &self.agent.path))
            }
            KeyCode::Char('s') if ctrl => {
                if input.swap_aside() {
                    self.hint = Some("Put aside; it comes back when you have sent something, or with ctrl+s".into());
                }
            }
            KeyCode::Char('l') if ctrl => {
                let _ = self.screen.wipe();
                self.printed_rows = 0;
            }
            KeyCode::Char('?') if input.is_empty() && !ctrl && !alt => self.show_keys = true,
            KeyCode::Enter if !alt && !key.modifiers.contains(KeyModifiers::SHIFT) => return self.submit(),
            KeyCode::Char('p') if ctrl => self.browse_history(true),
            KeyCode::Char('n') if ctrl => self.browse_history(false),
            KeyCode::Up => self.browse_history(true),
            KeyCode::Down => self.browse_history(false),
            _ => edit(input, key),
        }
        None
    }

    /// Where the keys go.
    fn input_in_use(&mut self) -> &mut Input {
        if self.side.focused { &mut self.side.input } else { &mut self.input }
    }

    /// What was pasted: a text, the path of a picture that was dropped here, or nothing, which is what some terminals
    /// make of a picture in the clipboard.
    fn paste(&mut self, text: &str) {
        if text.is_empty() {
            self.add_picture(images::from_clipboard(&self.agent.images, &self.agent.path));
        } else if let Some(file) = images::dropped(text).filter(|_| !self.input_in_use().text().starts_with('!')) {
            let picture = images::from_file(&file, &self.agent.images);
            if picture.is_err() {
                self.input_in_use().paste(text);
            }
            self.add_picture(picture);
        } else {
            self.input_in_use().paste(text);
        }
    }

    fn add_picture(&mut self, picture: Result<PathBuf, String>) {
        match picture {
            Ok(path) => self.input_in_use().insert_picture(&path),
            Err(why) => return self.hint = Some(why),
        }
        if !self.agent.sees {
            self.hint = Some(format!("{} cannot see images; /model has others", self.agent.model));
        }
    }

    /// Up or down: through the rows of the input, then through earlier messages. A message that waits comes back first.
    pub(super) fn browse_history(&mut self, up: bool) {
        let waiting = if up && self.input.is_empty() { self.agent.inbox.take_last() } else { None };
        let before = self.input.whole();
        match waiting {
            Some(text) => self.input.set(&text),
            None if up => self.input.up(),
            None => self.input.down(),
        }
        if self.input.whole() != before {
            // The next press goes on through the messages, not through a list for this one.
            self.dismissed = Some(self.input.text().to_string());
        }
    }

    /// Whether a command cannot run because there is work under way. Says so.
    pub(super) fn has_to_wait(&mut self, name: &str) -> bool {
        let waits = self.work.is_some() && !matches!(name, "/quit" | "/btw");
        if waits {
            self.hint = Some(format!("{name} is not available while it works; press esc to stop"));
        }
        waits
    }

    /// Runs a command, unless there is work under way.
    pub(super) fn start_command(&mut self, name: &'static str, rest: &str) -> Option<Action> {
        if self.has_to_wait(name) {
            return None;
        }
        if name == "/btw" && side::NAMES.contains(&rest.trim()) {
            self.input.clear();
            self.start_over();
            return None;
        }
        if name == "/btw" && self.side.open && self.side.is_waiting() && !rest.trim().is_empty() {
            self.hint = Some("The answer on the side is not there yet".into());
            return None;
        }
        self.input.clear();
        if name == "/btw" && rest.trim().is_empty() {
            self.open_side();
            return None;
        }
        Some(if name == "/quit" { Action::Quit } else { Action::Command(name, rest.trim().to_string()) })
    }

    pub(super) fn submit(&mut self) -> Option<Action> {
        let whole = self.input.whole();
        let text = whole.trim().to_string();
        if text.is_empty() {
            return None;
        }
        // `![` is an image in Markdown.
        let command = whole.strip_prefix('!').map(str::trim).filter(|c| !c.is_empty() && !whole.starts_with("!["));
        if let Some(command) = command {
            if self.work.is_some() {
                self.hint = Some("You can run a command when it is done; press esc to stop".into());
                return None;
            }
            self.input.take();
            self.input.bring_back();
            return Some(Action::Run(command.into()));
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
        self.input.bring_back();
        self.show_end();
        if self.work.is_some() {
            self.agent.inbox.add(text);
            return None;
        }
        Some(Action::Send(text))
    }
}

/// The keys that change a text or move in it.
pub(super) fn edit(input: &mut Input, key: KeyEvent) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Char('j') if ctrl => input.insert("\n"),
        KeyCode::Enter => input.insert("\n"),
        KeyCode::Char('a') if ctrl => input.home(),
        KeyCode::Char('e') if ctrl => input.end(),
        KeyCode::Char('b') if ctrl => input.left(),
        KeyCode::Char('f') if ctrl => input.right(),
        KeyCode::Char('d') if ctrl => input.delete(),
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
        KeyCode::Home => input.home(),
        KeyCode::End => input.end(),
        KeyCode::Backspace => input.backspace(),
        KeyCode::Delete => input.delete(),
        KeyCode::Char(c) if !ctrl && !alt => input.insert(c.encode_utf8(&mut [0; 4])),
        _ => {}
    }
}
