//! A list to choose from with the arrow keys.

use unicode_width::UnicodeWidthStr;

use crate::line::{Click, Ink, Line, Style};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub label: String,
    pub note: String,
    /// What choosing it means, for whoever put up the list.
    pub value: String,
    /// What is in use now.
    pub current: bool,
    /// A colour of its own, for what has to stand out.
    pub ink: Option<Ink>,
}

impl Item {
    pub fn new(label: impl Into<String>, note: impl Into<String>, value: impl Into<String>) -> Self {
        Self { label: label.into(), note: note.into(), value: value.into(), current: false, ink: None }
    }

    pub fn current(mut self, current: bool) -> Self {
        self.current = current;
        self
    }

    pub fn ink(mut self, ink: Ink) -> Self {
        self.ink = Some(ink);
        self
    }
}

#[derive(Default)]
pub struct Menu {
    items: Vec<Item>,
    at: usize,
    /// The first row that is shown.
    first: usize,
}

impl Menu {
    /// Begins at the item in use.
    pub fn new(items: Vec<Item>) -> Self {
        let at = items.iter().position(|i| i.current).unwrap_or(0);
        Self { items, at, first: 0 }
    }

    /// Other items, from the top again. The same ones leave the choice where it is.
    pub fn set(&mut self, items: Vec<Item>) {
        if items != self.items {
            *self = Self { items, at: 0, first: 0 };
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn chosen(&self) -> Option<&Item> {
        self.items.get(self.at)
    }

    pub fn row(&self) -> usize {
        self.at
    }

    /// Goes to an item, if there is one.
    pub fn jump(&mut self, to: usize) -> bool {
        let there = to < self.items.len();
        if there {
            self.at = to;
        }
        there
    }

    /// Goes to the item with this value, if there is one.
    pub fn jump_to(&mut self, value: &str) {
        self.at = self.items.iter().position(|i| i.value == value).unwrap_or(self.at);
    }

    /// Up or down. From one end a single step leads to the other; a page stops there.
    pub fn go(&mut self, by: isize) {
        let last = self.items.len().saturating_sub(1);
        self.at = match self.at.checked_add_signed(by) {
            None if by == -1 => last,
            None => 0,
            Some(at) if at > last => {
                if by == 1 {
                    0
                } else {
                    last
                }
            }
            Some(at) => at,
        };
    }

    /// At most `rows` lines, and which of them is chosen.
    pub fn view(&mut self, width: usize, rows: usize) -> (Vec<Line>, usize) {
        let rows = rows.max(1);
        self.first = self.first.clamp((self.at + 1).saturating_sub(rows), self.at);
        self.first = self.first.min(self.items.len().saturating_sub(rows));
        let shown = self.lines(width).into_iter().skip(self.first).take(rows);
        (shown.collect(), self.at - self.first)
    }

    /// All of it.
    pub fn lines(&self, width: usize) -> Vec<Line> {
        let longest = self.items.iter().map(|i| i.label.width() + 2 * usize::from(i.current)).max().unwrap_or(0);
        // The notes stand in a column, unless long labels leave no room for one.
        let column = longest.min(width / 2) + 2;
        let shown = self.items.iter().enumerate().map(|(i, item)| {
            let chosen = i == self.at;
            let style = |ink| Style { ink: if chosen { Ink::Full } else { ink }, block: chosen, ..Style::default() };
            let mut bold = Style { bold: chosen, ..style(Ink::Mute) };
            bold.ink = item.ink.unwrap_or(bold.ink);
            let mut line = Line::of("  ", style(Ink::Full)).with(&item.label, bold);
            if item.current {
                line.push(" •", style(Ink::Full));
            }
            if !item.note.is_empty() {
                let gap = (column + 2).saturating_sub(line.width()).max(2);
                line = line.with(" ".repeat(gap), style(Ink::Full)).with(&item.note, style(Ink::Dim));
            }
            let line = line.cut(width);
            let rest = if chosen { width - line.width() } else { 0 };
            line.with(" ".repeat(rest), style(Ink::Full)).on_click(Click::Item(i))
        });
        shown.collect()
    }
}

/// How well `text` fits what was typed: lower is better, `None` is not at all. Letters may be left out, as in `mrs` for
/// `main.rs`, but their order counts.
pub fn fit(typed: &str, text: &str) -> Option<usize> {
    let (typed, text) = (typed.to_lowercase(), text.to_lowercase());
    let name = text.trim_end_matches('/').rfind('/').map_or(0, |i| i + 1);
    if let Some(at) = text[name..].find(&typed) {
        return Some(if at == 0 { 0 } else { 100 + at });
    }
    if let Some(at) = text.find(&typed) {
        return Some(200 + at);
    }
    let (mut gaps, mut last, mut from) = (0, None, 0);
    for c in typed.chars() {
        let at = from + text[from..].find(c)?;
        gaps += last.map_or(0, |l| at - l);
        (last, from) = (Some(at), at + c.len_utf8());
    }
    Some(1000 + gaps)
}

/// The best `most` of them, the best first.
pub fn best<'a>(typed: &str, names: impl Iterator<Item = &'a str>, most: usize) -> Vec<&'a str> {
    if typed.is_empty() {
        return names.take(most).collect();
    }
    let mut found: Vec<(usize, usize, &str)> = names.filter_map(|n| fit(typed, n).map(|f| (f, n.len(), n))).collect();
    found.sort();
    found.into_iter().take(most).map(|f| f.2).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(n: usize) -> Menu {
        Menu::new((0..n).map(|i| Item::new(format!("item {i}"), "note", "")).collect())
    }

    #[test]
    fn the_choice_stays_in_sight_and_goes_around() {
        let mut m = menu(10);
        for _ in 0..4 {
            m.go(1);
        }
        let (lines, at) = m.view(30, 3);
        assert_eq!((lines.len(), at, lines[2].text().trim_end()), (3, 2, "  item 4  note"));
        m.go(-1);
        assert_eq!(m.view(30, 3).1, 1, "the list moves only when it has to");
        m.go(-100);
        m.go(-1);
        assert_eq!(m.chosen().unwrap().label, "item 9");
        m.go(1);
        assert_eq!((m.row(), m.view(30, 3).1), (0, 0));
        m.go(8);
        m.go(8);
        assert_eq!(m.chosen().unwrap().label, "item 9", "a page stops at the end");
        let mut none = menu(0);
        none.go(1);
        none.go(-1);
        assert!(none.chosen().is_none() && none.view(30, 3).0.is_empty());
        assert!(menu(3).view(5, 0).0.iter().all(|l| l.width() <= 5));
    }

    #[test]
    fn names_fit_better_than_folders() {
        let files = ["crates/main/lib.rs", "src/domain.rs", "src/main.rs", "docs/", "多/文件.md"];
        let find = |typed: &str| best(typed, files.iter().copied(), 9);
        assert_eq!(find("main"), ["src/main.rs", "src/domain.rs", "crates/main/lib.rs"]);
        assert_eq!(find("mrs"), ["src/main.rs", "src/domain.rs", "crates/main/lib.rs"]);
        assert_eq!(find("doc"), ["docs/"]);
        assert_eq!(find("文"), ["多/文件.md"]);
        assert_eq!(find("").len(), 5);
    }
}
