//! A list in the place of the input.

use std::io::Write;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthStr;

use super::{Action, App, MAX_LIST_ROWS};
use crate::format::{help, indent};
use crate::input::INDENT;
use crate::line::{Ink, Line, Style};
use crate::menu::{Item, Menu};

/// What happens with the choice from a list that was put up.
#[derive(Clone, Copy, PartialEq)]
pub enum OnPick {
    /// It follows this command.
    RunCommand(&'static str),
    /// It goes into the input.
    Insert,
}

/// A list in the place of the input.
pub(super) struct Picker {
    title: String,
    /// Something to know about all of them.
    note: &'static str,
    menu: Menu,
    then: OnPick,
    /// What was typed to narrow the list down, and everything that can be found.
    search: Option<(String, Vec<Item>)>,
}

impl Picker {
    /// Goes to an item, if there is one.
    pub(super) fn point(&mut self, item: usize) -> bool {
        self.menu.jump(item)
    }

    /// Its lines, and where the cursor belongs: at what is typed, or else at the choice.
    pub(super) fn view(&mut self, width: usize, rows: usize) -> (Vec<Line>, (usize, usize)) {
        let bold = Style { bold: true, ..Style::default() };
        let mut lines = vec![Line::of("■ ", Ink::Azure).with(&self.title, bold)];
        lines[0] = lines[0].clone().with(format!("   {}", self.note), Ink::Dim).cut(width);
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

impl<W: Write> App<W> {
    /// Puts up a list to choose from. With `search` it can be narrowed down by typing.
    pub fn show_picker(&mut self, title: &str, items: Vec<Item>, search: bool, then: OnPick) {
        let search = search.then(|| (String::new(), items.clone()));
        self.picker = Some(Picker { title: title.to_uppercase(), note: "", menu: Menu::new(items), then, search });
        (self.dirty, self.side.focused) = (true, false);
    }

    /// Says something about all that is in the list.
    pub fn note_on_picker(&mut self, note: &'static str) {
        self.picker.iter_mut().for_each(|picker| picker.note = note);
    }

    /// Puts other items in the list with this title and leaves the choice where it is. `false` if it is closed.
    pub fn renew_picker(&mut self, title: &str, items: Vec<Item>) -> bool {
        let Some(picker) = self.picker.as_mut().filter(|p| p.title == title.to_uppercase()) else { return false };
        let chosen = picker.menu.chosen().map(|i| i.value.clone());
        match &mut picker.search {
            Some((_, all)) => {
                *all = items;
                self.filter_picker(|_| {});
            }
            None => picker.menu.set(items),
        }
        if let (Some(picker), Some(chosen)) = (&mut self.picker, chosen) {
            picker.menu.jump_to(&chosen);
        }
        self.dirty = true;
        true
    }

    /// A key while a list is in the place of the input.
    pub(super) fn handle_picker_key(&mut self, key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let picker = self.picker.as_mut()?;
        match key.code {
            KeyCode::Up => picker.menu.go(-1),
            KeyCode::Down => picker.menu.go(1),
            KeyCode::Char('p') if ctrl => picker.menu.go(-1),
            KeyCode::Char('n' | 'r') if ctrl => picker.menu.go(1),
            KeyCode::PageUp => picker.menu.go(1 - MAX_LIST_ROWS as isize),
            KeyCode::PageDown => picker.menu.go(MAX_LIST_ROWS as isize - 1),
            KeyCode::Esc | KeyCode::Char('c') if ctrl || key.code == KeyCode::Esc => {
                self.picker = None;
                self.clear(); // what was said about the list
            }
            KeyCode::Enter => {
                let picker = self.picker.take()?;
                let value = picker.menu.chosen().map(|i| i.value.clone()).filter(|v| !v.is_empty())?;
                match picker.then {
                    // A turn can have begun by itself since the list came up.
                    OnPick::RunCommand(command) if self.has_to_wait(command) => {}
                    OnPick::RunCommand(command) => return Some(Action::Command(command, value)),
                    OnPick::Insert => {
                        self.input.take(); // still there with the up key
                        self.input.set(&value);
                        self.dismissed = Some(value);
                    }
                }
            }
            KeyCode::Char('u') if ctrl => self.filter_picker(String::clear),
            KeyCode::Backspace => self.filter_picker(|s| s.truncate(s.char_indices().next_back().map_or(0, |c| c.0))),
            // A number chooses from a list that has no search.
            KeyCode::Char(c @ '1'..='9') if picker.search.is_none() => {
                if picker.menu.jump(c as usize - '1' as usize) {
                    return self.handle_picker_key(KeyCode::Enter.into());
                }
            }
            KeyCode::Char(c) if !ctrl => self.filter_picker(|s| s.push(c)),
            _ => {}
        }
        None
    }

    /// Changes what is searched for in the list.
    pub(super) fn filter_picker(&mut self, change: impl FnOnce(&mut String)) {
        let Some(picker) = &mut self.picker else { return };
        let Some((typed, all)) = &mut picker.search else { return };
        change(typed);
        let typed = typed.to_lowercase();
        let fits = |item: &&Item| {
            let text = format!("{} {} {}", item.group.0, item.label, item.note).to_lowercase();
            typed.split_whitespace().all(|word| text.contains(word))
        };
        picker.menu.set(all.iter().filter(fits).cloned().collect());
    }
}
