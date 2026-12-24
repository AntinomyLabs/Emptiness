//! The list under the input that follows what is typed: commands, files, folders.

use std::io::Write;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{Action, App, MAX_LIST_ROWS};
use crate::commands::{ALIASES, COMMANDS};
use crate::files::folders;
use crate::menu::{Item, best};

/// What the list under the input is about.
#[derive(Clone, Copy, PartialEq, Default)]
pub(super) enum Suggest {
    #[default]
    Nothing,
    Commands,
    /// Files, for the word that begins here.
    Files(usize),
    Folders,
}

/// What a list was made for: it stays as it is until something of this changes. There can be very many files.
pub(super) type Offer = (Suggest, String, Option<Instant>);

impl<W: Write> App<W> {
    /// Works out what the list under the input has to offer for what is in it.
    pub(super) fn update_suggestions(&mut self) {
        self.files.receive();
        let text = self.input.text();
        self.suggesting = Suggest::Nothing;
        if self.dismissed.as_deref() == Some(text) || self.question.is_some() || self.picker.is_some() {
            return;
        }
        let (about, typed) = if text.starts_with('/') && !text.contains(char::is_whitespace) {
            (Suggest::Commands, text)
        } else if let Some(typed) = text.strip_prefix("/workspace add ").filter(|t| !t.contains('\n')) {
            (Suggest::Folders, typed)
        } else if let Some((from, typed)) = self.input.word('@') {
            self.files.look(&self.agent.git, &self.agent.cwd);
            (Suggest::Files(from), typed)
        } else {
            (Suggest::Nothing, "")
        };
        let offer = (about, typed.to_string(), self.files.made());
        if self.offer != offer {
            let files = || best(typed, self.files.get().iter().map(String::as_str), 100);
            self.suggestions.set(match about {
                Suggest::Nothing => Vec::new(),
                Suggest::Commands => commands(typed),
                Suggest::Files(_) => files().into_iter().map(|f| Item::new(f, "", f)).collect(),
                Suggest::Folders => folders(typed, &self.agent.cwd),
            });
            self.offer = offer;
        }
        if !self.suggestions.is_empty() {
            self.suggesting = about;
        }
    }

    /// A key while a list is under the input. `None` when it is none of the list's.
    pub(super) fn handle_suggestion_key(&mut self, key: KeyEvent) -> Option<Option<Action>> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Up => self.suggestions.go(-1),
            KeyCode::Down => self.suggestions.go(1),
            KeyCode::Char('p') if ctrl => self.suggestions.go(-1),
            KeyCode::Char('n') if ctrl => self.suggestions.go(1),
            KeyCode::PageUp => self.suggestions.go(1 - MAX_LIST_ROWS as isize),
            KeyCode::PageDown => self.suggestions.go(MAX_LIST_ROWS as isize - 1),
            KeyCode::Esc => self.dismissed = Some(self.input.text().to_string()),
            KeyCode::Enter | KeyCode::Tab if key.modifiers.is_empty() => {
                let chosen = self.suggestions.chosen()?.value.clone();
                match self.suggesting {
                    Suggest::Commands if key.code == KeyCode::Tab => self.input.set(&format!("{chosen} ")),
                    Suggest::Commands => {
                        let name = COMMANDS.iter().find(|c| c.0 == chosen)?.0;
                        return Some(self.start_command(name, ""));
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
}

/// The commands that fit what was typed: those that begin with it, then those that have it in them.
pub(super) fn commands(typed: &str) -> Vec<Item> {
    let begins = |c: &str| c.starts_with(typed) || ALIASES.iter().any(|a| a.1 == c && a.0.starts_with(typed));
    let holds = |c: &str| typed.len() > 2 && c.contains(&typed[1..]);
    let (first, rest): (Vec<&(&str, &str)>, Vec<_>) =
        COMMANDS.iter().filter(|c| begins(c.0) || holds(c.0)).partition(|c| begins(c.0));
    first.into_iter().chain(rest).map(|c| Item::new(c.0, c.1, c.0)).collect()
}
