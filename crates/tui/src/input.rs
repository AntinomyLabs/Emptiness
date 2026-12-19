//! The input: several lines, wide characters, history.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::line::{Ink, Line};

const PROMPT: &str = "› ";
/// The columns the prompt takes. The other rows of the text begin there too.
pub const INDENT: usize = 2;
/// The most rows it takes on the screen. A longer text scrolls inside it.
const ROWS: usize = 10;

#[derive(Default)]
pub struct Input {
    text: String,
    /// A byte offset, always between two graphemes.
    cursor: usize,
    history: Vec<String>,
    /// Which entry of the history is shown, and what was being written before.
    browsing: Option<(usize, String)>,
    width: usize,
}

impl Input {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn set(&mut self, text: &str) {
        self.text = text.to_string();
        self.cursor = self.text.len();
    }

    /// Takes the text out and remembers it.
    pub fn take(&mut self) -> String {
        let text = std::mem::take(&mut self.text);
        (self.cursor, self.browsing) = (0, None);
        self.remember(&text);
        text
    }

    pub fn remember(&mut self, text: &str) {
        if !text.trim().is_empty() && self.history.last().is_none_or(|last| last != text) {
            self.history.push(text.to_string());
        }
    }

    pub fn insert(&mut self, text: &str) {
        let clean: String = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\t', "    ")
            .chars()
            .filter(|c| *c == '\n' || !c.is_control())
            .collect();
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

    /// One row up, or from the first row to the entry before in the history.
    pub fn up(&mut self) {
        let (row, column) = self.position();
        if row > 0 {
            return self.go(row - 1, column);
        }
        let at = self.browsing.as_ref().map_or(self.history.len(), |b| b.0);
        if at > 0 {
            let draft = self.browsing.take().map_or_else(|| self.text.clone(), |b| b.1);
            self.set(&self.history[at - 1].clone());
            self.browsing = Some((at - 1, draft));
        }
    }

    pub fn down(&mut self) {
        let (row, column) = self.position();
        if row + 1 < self.rows().len() {
            return self.go(row + 1, column);
        }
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
            if used + g.width() > room {
                rows.push((start, i));
                (start, used) = (i, 0);
            }
            used += g.width();
        }
        rows.push((start, self.text.len()));
        rows
    }

    fn position(&self) -> (usize, usize) {
        let rows = self.rows();
        let row = rows.iter().rposition(|r| r.0 <= self.cursor).unwrap_or(0);
        (row, self.text[rows[row].0..self.cursor].width())
    }

    fn go(&mut self, row: usize, column: usize) {
        let (start, end) = self.rows()[row];
        let mut used = 0;
        self.cursor = end;
        for (i, g) in self.text[start..end].grapheme_indices(true) {
            if used + g.width() > column {
                self.cursor = start + i;
                break;
            }
            used += g.width();
        }
    }

    /// The rows to show, and where the cursor is in them.
    pub fn view(&mut self, width: usize, empty: &str) -> (Vec<Line>, (usize, usize)) {
        self.width = width;
        let (row, column) = self.position();
        let rows = self.rows();
        let first = (row + 1).saturating_sub(ROWS);
        let shown = rows.iter().enumerate().skip(first).take(ROWS).map(|(i, r)| {
            let line = Line::of(if i == 0 { PROMPT } else { "  " }, Ink::Full);
            if self.text.is_empty() {
                line.with(empty, Ink::Dim).cut(width)
            } else {
                line.with(&self.text[r.0..r.1], Ink::Full)
            }
        });
        (shown.collect(), (row - first, INDENT + column))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(text: &str, width: usize) -> Input {
        let mut i = Input::default();
        i.insert(text);
        i.view(width, "");
        i
    }

    fn shown(i: &mut Input, width: usize) -> (Vec<String>, (usize, usize)) {
        let (lines, at) = i.view(width, "");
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
    }

    #[test]
    fn a_long_paste_scrolls_inside() {
        let mut i = input(&"line\r\n".repeat(50), 40);
        let (lines, at) = shown(&mut i, 40);
        assert_eq!((lines.len(), at), (ROWS, (ROWS - 1, 2)));
    }
}
