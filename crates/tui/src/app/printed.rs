//! What was printed and can still change: a click opens or closes it, and what is only of use for a moment goes away.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Write;
use std::rc::{Rc, Weak};

use super::App;
use super::entry::{Entry, Unfolded};
use crate::line::{Line, Thumbnail};

/// How many entries can be opened by a click, the latest of all.
const MOST_FOLDS: usize = 5000;

/// What was printed last. A command stands close to the thought before it, and to a command that printed nothing, and so
/// do notes to each other. Everything else has an empty line before it.
#[derive(PartialEq, Clone, Copy)]
pub(super) enum Block {
    Nothing,
    Command,
    Note,
    Other,
}

/// Something that was printed and can be opened or closed by itself.
pub(super) struct Fold {
    pub(super) entry: Rc<Entry>,
    /// `None` while it is like the others.
    open: Option<bool>,
    /// Its images, in their order, for as long as the window has them.
    images: RefCell<Vec<Weak<Thumbnail>>>,
}

impl<W: Write> App<W> {
    pub(super) fn start_block(&mut self, next: Block) {
        self.end_opening();
        let close = self.last_block == next && next != Block::Other;
        if self.last_block != Block::Nothing && !close {
            self.put([Line::new()]);
        }
        self.last_block = next;
    }

    /// Hands over lines that are finished.
    pub(super) fn put(&mut self, lines: impl IntoIterator<Item = Line>) {
        match self.pending.last_mut() {
            Some(Entry::Lines(last)) => last.extend(lines),
            _ => self.pending.push(Entry::Lines(lines.into_iter().collect())),
        }
    }

    /// The rows of everything that is finished and not printed yet. From now on it counts as printed.
    pub(super) fn take_pending(&mut self) -> Vec<Line> {
        let mut done = Vec::new();
        for entry in std::mem::take(&mut self.pending) {
            if matches!(entry, Entry::Turn) {
                self.printed.clear();
                self.printed_rows = 0;
                self.screen.settle();
            }
            let entry = self.keep_entry(entry);
            let lines = self.rows_of(&entry);
            self.printed_rows += lines.len();
            done.extend(lines);
            self.printed.push(entry);
        }
        done
    }

    /// Gives an entry that can change a number, under which it is found again.
    fn keep_entry(&mut self, entry: Entry) -> Entry {
        if !entry.changes() {
            return entry;
        }
        self.last_fold += 1;
        self.folds.insert(self.last_fold, Fold { entry: Rc::new(entry), open: None, images: RefCell::default() });
        Entry::Kept(self.last_fold)
    }

    /// The rows of an entry as it is to be seen now.
    pub(super) fn rows_of(&self, entry: &Entry) -> Vec<Line> {
        let Entry::Kept(number) = entry else {
            return self.with_images(entry.lines(entry.is_open(self.unfolded), 0, self.width), &RefCell::default());
        };
        let Some(fold) = self.folds.get(number) else { return Vec::new() };
        let open = fold.open.unwrap_or_else(|| fold.entry.is_open(self.unfolded));
        let mut rows = self.with_images(fold.entry.lines(open, *number, self.width), &fold.images);
        rows.iter_mut().for_each(|row| row.entry = Some(*number));
        rows
    }

    /// Opens or closes one entry where it stands.
    pub(super) fn turn_over(&mut self, number: u32) {
        let unfolded = self.unfolded;
        let Some(fold) = self.folds.get_mut(&number) else { return };
        fold.open = Some(!fold.open.unwrap_or_else(|| fold.entry.is_open(unfolded)));
        let rows = self.rows_of(&Entry::Kept(number));
        let Some(window) = &mut self.screen.window else { return };
        let more = window.rewrite(number, rows);
        if self.printed.iter().any(|entry| matches!(entry, Entry::Kept(n) if *n == number)) {
            self.printed_rows = self.printed_rows.saturating_add_signed(more);
        }
    }

    /// Folds or unfolds, in what was printed since the person's last message and in everything to come.
    pub(super) fn unfold(&mut self, unfolded: Unfolded) {
        self.unfolded = unfolded;
        self.screen.replace(std::mem::take(&mut self.printed_rows));
        self.printed.append(&mut self.pending);
        self.pending = std::mem::take(&mut self.printed);
        // What was opened or closed by itself goes with the rest.
        for entry in &self.pending {
            if let Entry::Kept(number) = entry
                && let Some(fold) = self.folds.get_mut(number)
            {
                fold.open = None;
            }
        }
    }

    /// The person said something new: what is in the window stays as it is from now on.
    pub(super) fn begin_message(&mut self) {
        self.clear();
        self.pending.push(Entry::Turn);
        while self.folds.len() > MOST_FOLDS {
            self.folds.pop_first();
        }
    }

    /// What was said just before a message that did not wait for it stays: nobody has seen it.
    pub(super) fn keep_unseen(&mut self) {
        for entry in &mut self.pending {
            if let Entry::Passing(lines, _) = entry {
                *entry = Entry::Lines(std::mem::take(lines));
            }
        }
    }

    /// Takes away everything of that kind. What stays is the conversation, and a note on what was changed.
    pub fn clear(&mut self) {
        let before = self.printed.iter().chain(&self.pending).rev().map_while(|entry| self.passing(entry)).last();
        if self.screen.window.is_some() {
            for entry in std::mem::take(&mut self.printed) {
                match (&entry, self.passing(&entry), &mut self.screen.window) {
                    (Entry::Kept(number), Some(_), Some(window)) => {
                        self.printed_rows = self.printed_rows.saturating_sub(window.remove(*number));
                        self.folds.remove(number);
                    }
                    _ => self.printed.push(entry),
                }
            }
        } else if let Some((from, rows)) = self.first_in_reach() {
            self.screen.replace(rows);
            self.printed_rows -= rows;
            let mut again = self.printed.split_off(from);
            again.append(&mut self.pending);
            self.pending = again;
        }
        let rest = self.printed.last().is_some_and(|entry| self.passing(entry).is_some());
        for entries in [&mut self.pending, &mut self.printed] {
            entries.retain(|entry| passing(&self.folds, entry).is_none());
        }
        if let Some(before) = before.filter(|_| !rest && self.stream.is_none()) {
            self.last_block = before;
        }
        self.dirty = true;
    }

    fn passing(&self, entry: &Entry) -> Option<Block> {
        passing(&self.folds, entry)
    }

    /// The first entry to be taken away of which the terminal still has something in its window, and how many rows there
    /// are from there on.
    fn first_in_reach(&self) -> Option<(usize, usize)> {
        let from = self.printed.iter().position(|entry| self.passing(entry).is_some())?;
        let reach = self.printed_rows.min(self.size.1.saturating_sub(self.screen.live_rows()));
        let (mut rows, mut first) = (0, None);
        for (i, entry) in self.printed.iter().enumerate().skip(from).rev() {
            if rows >= reach {
                break;
            }
            rows += self.rows_of(entry).len();
            if self.passing(entry).is_some() {
                first = Some((i, rows.min(reach)));
            }
        }
        first
    }
}

/// If this is only to be read once: what was printed before it.
fn passing(folds: &BTreeMap<u32, Fold>, entry: &Entry) -> Option<Block> {
    match entry {
        Entry::Passing(_, before) => Some(*before),
        Entry::Kept(number) => folds.get(number).and_then(|fold| passing(folds, &fold.entry)),
        _ => None,
    }
}
