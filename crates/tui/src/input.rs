//! The input: several lines, wide characters, history.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use emptiness_core::picture;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::line::{Click, Ink, Line, TAB};

const PROMPT: &str = "› ";
/// The columns the prompt takes. The other rows of the text begin there too.
pub const INDENT: usize = 2;
/// The most rows it takes on the screen. A longer text scrolls inside it.
pub const ROWS: usize = 10;
/// How many messages are remembered from one start to the next, and how long one may be.
const MEMORY: usize = 1000;
const LONG: usize = 10_000;
/// The first of the characters that stand for what is folded. Nothing else uses them.
const FOLD: u32 = 0x10_0000;

#[derive(Default)]
pub struct Input {
    text: String,
    /// A byte offset, always between two graphemes.
    cursor: usize,
    /// What is only named in the text, by one character each: the name that is shown, and what it stands for.
    folds: Vec<(String, String)>,
    /// What was put aside to write something else first.
    aside: Option<(String, Vec<(String, String)>)>,
    history: Vec<String>,
    /// Where the history outlives the program, a message to a line.
    file: Option<PathBuf>,
    /// Which entry of the history is shown, and what was being written before.
    browsing: Option<(usize, String)>,
    width: usize,
}

impl Input {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text with everything that is folded in it.
    pub fn whole(&self) -> String {
        let mut whole = String::with_capacity(self.text.len());
        for c in self.text.chars() {
            match self.fold_of(c) {
                Some((_, content)) => {
                    // Whatever stood before it is gone, and it still is no command.
                    if whole.is_empty() && content.starts_with('!') {
                        whole.push(' ');
                    }
                    whole.push_str(content);
                }
                None => whole.push(c),
            }
        }
        whole
    }

    fn fold_of(&self, c: char) -> Option<&(String, String)> {
        self.folds.get((c as u32).checked_sub(FOLD)? as usize)
    }

    /// Inserts something that is only shown by a name, and moved over and deleted as if it were one character.
    fn insert_folded(&mut self, name: String, content: String) {
        let Some(mark) = char::from_u32(FOLD + self.folds.len() as u32) else { return self.insert(&content) };
        self.folds.push((name, content));
        self.text.insert(self.cursor, mark);
        self.cursor += mark.len_utf8();
    }

    /// Inserts what was pasted. A long text would hide everything else, so it is folded.
    pub fn paste(&mut self, text: &str) {
        // Only who types it means to run a command. With a space before it, it is a text that begins so.
        if self.cursor == 0 && text.chars().find(|c| stays(*c)) == Some('!') {
            self.insert(" ");
        }
        let (lines, characters) = (text.trim_end().lines().count(), text.chars().count());
        if lines > ROWS {
            self.insert_folded(format!("[Pasted {lines} lines]"), text.replace("\r\n", "\n").replace('\r', "\n"));
        } else if characters > LONG / 10 {
            self.insert_folded(format!("[Pasted {characters} characters]"), text.into());
        } else {
            self.insert(text);
        }
    }

    /// Puts the text aside, or brings back what was. Returns whether something is aside now.
    pub fn swap_aside(&mut self) -> bool {
        let here = (std::mem::take(&mut self.text), std::mem::take(&mut self.folds));
        (self.text, self.folds) = self.aside.take().unwrap_or_default();
        self.aside = Some(here).filter(|h| !h.0.is_empty());
        (self.cursor, self.browsing) = (self.text.len(), None);
        self.aside.is_some()
    }

    /// Brings back what was put aside, once there is room for it again.
    pub fn bring_back(&mut self) {
        if self.text.is_empty() && self.aside.is_some() {
            self.swap_aside();
        }
    }

    /// The columns of a piece of the text.
    fn columns(&self, text: &str) -> usize {
        let folded = text.chars().filter_map(|c| self.fold_of(c)).map(|f| f.0.width());
        let marks: usize = text.chars().filter(|c| self.fold_of(*c).is_some()).map(|c| c.to_string().width()).sum();
        let tabs = text.matches('\t').count() * (TAB.len() - 1);
        folded.sum::<usize>() + text.width() + tabs - marks
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Another text in place of this one. The pictures in it are folded again.
    pub fn set(&mut self, text: &str) {
        (self.text, self.cursor) = (String::new(), 0);
        self.folds.clear();
        for (text, picture) in picture::split(text) {
            self.insert(text);
            picture.iter().for_each(|path| self.insert_picture(path));
        }
    }

    pub fn insert_picture(&mut self, path: &Path) {
        self.insert_folded(picture::label(path), picture::name(path));
    }

    pub fn clear(&mut self) {
        (self.cursor, self.browsing) = (0, None);
        self.text.clear();
        self.folds.clear();
    }

    /// What the cursor is in or behind when that begins with `mark`: where it starts, and the rest of it up to the
    /// cursor.
    pub fn word(&self, mark: char) -> Option<(usize, &str)> {
        let before = &self.text[..self.cursor];
        let start =
            before.rfind(char::is_whitespace).map_or(0, |i| i + before[i..].chars().next().map_or(0, char::len_utf8));
        before[start..].strip_prefix(mark).map(|rest| (start, rest))
    }

    /// Puts `text` in the place of everything from `from` to the cursor.
    pub fn replace(&mut self, from: usize, text: &str) {
        self.remove(from, self.cursor);
        self.insert(text);
    }

    pub fn history(&self) -> &[String] {
        &self.history
    }

    /// Takes the history up from a file, and continues it there.
    pub fn recall(&mut self, file: PathBuf) {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let kept = &lines[lines.len().saturating_sub(MEMORY)..];
        self.history = kept.iter().filter_map(|l| serde_json::from_str(l).ok()).collect();
        if lines.len() > 2 * MEMORY {
            let _ = std::fs::write(&file, kept.join("\n") + "\n");
        }
        self.file = Some(file);
    }

    /// Remembers a message for the next start too.
    pub fn keep(&mut self, text: &str) {
        self.remember(text);
        let Some(file) = self.file.as_ref().filter(|_| !text.trim().is_empty() && text.len() <= LONG) else { return };
        let line = serde_json::Value::from(text).to_string() + "\n";
        // Going without is better than a message that is not sent.
        let opened = std::fs::File::options().append(true).create(true).mode(0o600).open(file);
        let _ = opened.and_then(|mut f| f.write_all(line.as_bytes()));
    }

    /// Takes the text out and remembers it, and what was being written before it.
    pub fn take(&mut self) -> String {
        let text = self.whole();
        if let Some((_, draft)) = self.browsing.take() {
            self.remember(&draft);
        }
        self.clear();
        self.remember(&text);
        text
    }

    pub fn remember(&mut self, text: &str) {
        if !text.trim().is_empty() && self.history.last().is_none_or(|last| last != text) {
            self.history.push(text.to_string());
        }
    }

    pub fn insert(&mut self, text: &str) {
        let clean: String = text.replace("\r\n", "\n").replace('\r', "\n").chars().filter(|c| stays(*c)).collect();
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
    }

    fn before(&self) -> usize {
        self.text[..self.cursor].graphemes(true).next_back().map_or(0, str::len)
    }

    fn after(&self) -> usize {
        self.text[self.cursor..].graphemes(true).next().map_or(0, str::len)
    }

    pub fn left(&mut self) {
        self.cursor -= self.before();
    }

    pub fn right(&mut self) {
        self.cursor += self.after();
    }

    pub fn backspace(&mut self) {
        let from = self.cursor - self.before();
        self.remove(from, self.cursor);
    }

    pub fn delete(&mut self) {
        self.remove(self.cursor, self.cursor + self.after());
    }

    fn remove(&mut self, from: usize, to: usize) {
        self.text.replace_range(from..to, "");
        self.cursor = from;
    }

    fn word_start(&self) -> usize {
        let mut words = self.text[..self.cursor].split_word_bound_indices();
        words.rfind(|(_, w)| !w.trim().is_empty()).map_or(0, |(i, _)| i)
    }

    pub fn word_left(&mut self) {
        self.cursor = self.word_start();
    }

    pub fn word_right(&mut self) {
        let mut words = self.text[self.cursor..].split_word_bound_indices();
        let end = words.find(|(_, w)| !w.trim().is_empty()).map_or(self.text.len() - self.cursor, |(i, w)| i + w.len());
        self.cursor += end;
    }

    pub fn delete_word(&mut self) {
        self.remove(self.word_start(), self.cursor);
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..].find('\n').map_or(self.text.len(), |i| self.cursor + i)
    }

    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }

    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }

    pub fn delete_to_start(&mut self) {
        self.remove(self.line_start(), self.cursor);
    }

    pub fn delete_to_end(&mut self) {
        self.remove(self.cursor, self.line_end());
    }

    /// An entry of the history that was changed is another one, and gets its place after that.
    fn keep_change(&mut self) {
        let whole = self.whole();
        if let Some((at, _)) = &mut self.browsing
            && !whole.trim().is_empty()
            && self.history.get(*at) != Some(&whole)
        {
            *at += 1;
            self.history.insert(*at, whole);
        }
    }

    /// One row up, or from the first row to the entry before in the history.
    pub fn up(&mut self) {
        let (row, column) = self.position();
        if row > 0 {
            return self.go(row - 1, column);
        }
        self.keep_change();
        let at = self.browsing.as_ref().map_or(self.history.len(), |b| b.0);
        if at > 0 {
            let draft = self.browsing.take().map_or_else(|| self.whole(), |b| b.1);
            self.set(&self.history[at - 1].clone());
            self.browsing = Some((at - 1, draft));
        }
    }

    pub fn down(&mut self) {
        let (row, column) = self.position();
        if row + 1 < self.rows().len() {
            return self.go(row + 1, column);
        }
        self.keep_change();
        if let Some((at, draft)) = self.browsing.take() {
            match self.history.get(at + 1).cloned() {
                Some(next) => {
                    self.set(&next);
                    self.browsing = Some((at + 1, draft));
                }
                None => self.set(&draft),
            }
        }
    }

    /// The byte ranges of the rows the text takes at the current width.
    fn rows(&self) -> Vec<(usize, usize)> {
        // One column stays free for the cursor after the last character.
        let room = self.width.saturating_sub(INDENT + 1).max(2);
        let (mut rows, mut start, mut used) = (Vec::new(), 0, 0);
        for (i, g) in self.text.grapheme_indices(true) {
            if g == "\n" {
                rows.push((start, i));
                (start, used) = (i + 1, 0);
                continue;
            }
            let width = self.columns(g);
            if used + width > room {
                rows.push((start, i));
                (start, used) = (i, 0);
            }
            used += width;
        }
        rows.push((start, self.text.len()));
        rows
    }

    fn position(&self) -> (usize, usize) {
        let rows = self.rows();
        let row = rows.iter().rposition(|r| r.0 <= self.cursor).unwrap_or(0);
        (row, self.columns(&self.text[rows[row].0..self.cursor]))
    }

    fn go(&mut self, row: usize, column: usize) {
        let (start, end) = self.rows()[row];
        let mut used = 0;
        self.cursor = end;
        for (i, g) in self.text[start..end].grapheme_indices(true) {
            let width = self.columns(g);
            if used + width > column {
                self.cursor = start + i;
                break;
            }
            used += width;
        }
    }

    /// Puts the cursor where someone clicked: in this row of the text, and this column of the screen.
    pub fn point(&mut self, row: usize, column: usize) {
        if row < self.rows().len() {
            self.go(row, column.saturating_sub(INDENT));
        }
    }

    /// The rows to show, at most `most` of them, and where the cursor is in them.
    pub fn view(&mut self, width: usize, most: usize, empty: &str) -> (Vec<Line>, (usize, usize)) {
        self.width = width;
        let (row, column) = self.position();
        let rows = self.rows();
        let first = (row + 1).saturating_sub(most);
        let shown = rows.iter().enumerate().skip(first).take(most).map(|(i, r)| {
            let mut line = Line::of(if i == 0 { PROMPT } else { "  " }, Ink::Azure).on_click(Click::Input(i));
            if self.text.is_empty() {
                return line.with(empty, Ink::Dim).cut(width);
            }
            for c in self.text[r.0..r.1].chars() {
                match self.fold_of(c) {
                    Some((name, _)) => line.push(name, Ink::Mute.into()),
                    None => line.push(c.encode_utf8(&mut [0; 4]), Ink::Full.into()),
                }
            }
            line
        });
        (shown.collect(), (row - first, INDENT + column))
    }
}

/// Whether a character may be in the text. The others do not show.
fn stays(c: char) -> bool {
    matches!(c, '\n' | '\t') || !(c.is_control() || c as u32 >= FOLD)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(text: &str, width: usize) -> Input {
        let mut i = Input::default();
        i.insert(text);
        i.view(width, ROWS, "");
        i
    }

    fn shown(i: &mut Input, width: usize) -> (Vec<String>, (usize, usize)) {
        let (lines, at) = i.view(width, ROWS, "");
        (lines.iter().map(Line::text).collect(), at)
    }

    #[test]
    fn wide_characters_wrap_and_place_the_cursor() {
        let mut i = input("色即是空", 10);
        assert_eq!(PROMPT.width(), INDENT);
        assert_eq!(shown(&mut i, 10), (vec!["› 色即是".into(), "  空".into()], (1, 4)));
        i.left();
        i.backspace();
        assert_eq!(i.text(), "色即空");
        i.home();
        assert_eq!(shown(&mut i, 10).1, (0, 2));
    }

    #[test]
    fn tabs_are_kept_and_take_their_columns() {
        let code = "all:\n\tcc a.c";
        let mut i = input(code, 40);
        assert_eq!((i.whole().as_str(), shown(&mut i, 40).1), (code, (1, 12)));
        i.point(1, 5);
        assert_eq!(shown(&mut i, 40).1, (1, 2), "a click on a tab goes before it");
        i.set("\t\tone two three");
        let (lines, at) = shown(&mut i, 20);
        assert_eq!((lines[0].as_str(), lines.len(), at), ("›         one two t", 2, (1, 6)));
    }

    #[test]
    fn words_and_lines() {
        let mut i = input("one two\nthree", 40);
        i.delete_word();
        assert_eq!(i.text(), "one two\n");
        i.up();
        i.end();
        i.word_left();
        i.delete_to_end();
        assert_eq!(i.text(), "one \n");
    }

    #[test]
    fn history_gives_the_draft_back() {
        let mut i = input("first", 40);
        i.take();
        i.insert("second");
        i.take();
        i.insert("draft");
        i.up();
        i.up();
        assert_eq!(i.text(), "first");
        i.down();
        i.down();
        assert_eq!(i.text(), "draft");

        // An entry that was changed is not lost either, and what was sent stays beside it.
        i.up();
        i.insert(", changed");
        i.up();
        assert_eq!(i.text(), "second");
        i.down();
        assert_eq!(i.text(), "second, changed");
        i.down();
        assert_eq!(i.text(), "draft");
        i.up();
        assert_eq!(i.take(), "second, changed");
        assert_eq!(i.history(), ["first", "second", "second, changed", "draft", "second, changed"]);
    }

    #[test]
    fn history_is_there_at_the_next_start() {
        let file = std::env::temp_dir().join(format!("emptiness-history-{}", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let mut i = Input::default();
        i.recall(file.clone());
        i.keep("two\nlines");
        i.keep("色");
        i.keep(&"x".repeat(LONG + 1));
        let mut next = Input::default();
        next.recall(file.clone());
        assert_eq!(next.history(), ["two\nlines", "色"]);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn the_word_at_the_cursor() {
        let mut i = input("see @src/ma and a@b", 40);
        assert_eq!(i.word('@'), None, "an address is no file");
        (0..8).for_each(|_| i.left());
        assert_eq!(i.word('@'), Some((4, "src/ma")));
        i.replace(4, "src/main.rs ");
        assert_eq!(i.text(), "see src/main.rs  and a@b");
        assert_eq!(input("看\u{3000}@", 40).word('@'), Some((6, "")));
    }

    #[test]
    fn a_long_paste_scrolls_inside() {
        let mut i = input(&"line\r\n".repeat(50), 40);
        let (lines, at) = shown(&mut i, 40);
        assert_eq!((lines.len(), at), (ROWS, (ROWS - 1, 2)));
    }
}
