//! Styled text, and wrapping it to a width.

use std::path::PathBuf;
use std::rc::Rc;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The columns before most lines: the prompt takes them, and the other rows of a text begin there too.
pub const INDENT: usize = 2;

/// What stands in the place of a tab.
pub const TAB: &str = "    ";

/// One colour at different strengths, and beside it four hues of the same strength: each says one thing wherever it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Ink {
    #[default]
    Full,
    Mute,
    Dim,
    Rule,
    /// Anywhere between the background (0) and the full colour (255).
    Shade(u8),
    /// The person, and where to look first: the marks of a list, links, and in code the keywords.
    Azure,
    /// Headings, what is under way, and in code strings and numbers.
    Ochre,
    /// What went well, and names of code in a text.
    Jade,
    /// Thoughts, and what carries weight in a text.
    Lotus,
    Added,
    Removed,
    /// Behind lines that were added and removed.
    AddedGround,
    RemovedGround,
    /// Something may leave the sandbox.
    Caution,
    /// A point of an image.
    Point(u8, u8, u8),
    /// There is none.
    Danger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Style {
    pub ink: Ink,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// On a block of the background's neighbour shade.
    pub block: bool,
    /// What is behind the text, if not the background.
    pub ground: Option<Ink>,
    /// Background and foreground swapped.
    pub invert: bool,
}

impl From<Ink> for Style {
    fn from(ink: Ink) -> Self {
        Self { ink, ..Self::default() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Span {
    pub text: String,
    pub style: Style,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Line {
    pub spans: Vec<Span>,
    broken: Option<Broken>,
    picture: Option<Picture>,
    /// The whole row stands on a ground of its own, with a bar in this colour at its left edge.
    pub frame: Option<Ink>,
    /// What was printed that it is a row of, by number.
    pub entry: Option<u32>,
    pub click: Option<Click>,
}

/// What a click on a line does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    /// Opens or closes what was printed under this number.
    Entry(u32),
    /// The same for the thought under way.
    Thinking,
    /// Puts the cursor in this row of the input.
    Input(usize),
    /// Chooses this one from a list.
    Item(usize),
    /// Goes back to the end.
    Latest,
}

/// What a line has to do with an image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picture {
    /// The line only says that the one in this file belongs here.
    In(PathBuf),
    /// It is one of its rows.
    Row(Rc<Thumbnail>, usize),
}

/// A small version of an image, see [`crate::thumbnail`].
#[derive(Debug)]
pub struct Thumbnail {
    pub columns: usize,
    pub rows: usize,
    /// Empty where nothing could show it.
    pub png: Vec<u8>,
    pub points: Vec<Line>,
}

/// Two are the same when they are one: they are only compared to find out what is on the screen already.
impl PartialEq for Thumbnail {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for Thumbnail {}

/// How a line goes on from the one above it, when they are one that was too long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Broken {
    /// The columns before its text.
    pub indent: usize,
    /// The spaces that were left out between the two.
    pub spaces: usize,
}

impl Line {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn of(text: impl AsRef<str>, style: impl Into<Style>) -> Self {
        Self::new().with(text, style)
    }

    pub fn with(mut self, text: impl AsRef<str>, style: impl Into<Style>) -> Self {
        self.push(text.as_ref(), style.into());
        self
    }

    /// Text from outside goes through here: control characters never reach the terminal.
    pub fn push(&mut self, text: &str, style: Style) {
        let same = matches!(self.spans.last(), Some(s) if s.style == style);
        if !same {
            self.spans.push(Span { text: String::new(), style });
        }
        let to = &mut self.spans.last_mut().unwrap().text;
        for c in text.chars() {
            match c {
                '\t' => to.push_str(TAB),
                c if c.is_control() => {}
                c => to.push(c),
            }
        }
        if to.is_empty() {
            self.spans.pop();
        }
    }

    pub fn append(&mut self, other: Line) {
        other.spans.into_iter().for_each(|s| self.push(&s.text, s.style));
    }

    pub fn width(&self) -> usize {
        self.spans.iter().map(|s| s.text.width()).sum()
    }

    pub fn text(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }

    pub fn on_click(mut self, click: Click) -> Self {
        self.click = Some(click);
        self
    }

    pub fn framed(mut self, bar: Ink) -> Self {
        self.frame = Some(bar);
        self
    }

    /// An empty line in the same place.
    fn emptied(&self) -> Self {
        Self { frame: self.frame, entry: self.entry, click: self.click, ..Self::default() }
    }

    pub fn with_picture(mut self, picture: Picture) -> Self {
        self.picture = Some(picture);
        self
    }

    pub fn picture(&self) -> Option<&Picture> {
        self.picture.as_ref()
    }

    pub fn broken(&self) -> Option<Broken> {
        self.broken
    }

    /// Every character with the column it begins in.
    fn cells(&self) -> impl Iterator<Item = (usize, &str, Style)> {
        let all = self.spans.iter().flat_map(|s| s.text.graphemes(true).map(|g| (g, s.style)));
        all.scan(0, |next, (g, style)| {
            let at = *next;
            *next += g.width();
            Some((at, g, style))
        })
    }

    /// What is in the columns from `from` up to `to`. A wide character belongs to it with either half.
    pub fn part(&self, from: usize, to: usize) -> Self {
        let mut part = self.emptied();
        let inside = self.cells().filter(|c| c.0 < to && c.0 + c.1.width() > from);
        inside.for_each(|(_, text, style)| part.push(text, style));
        part
    }

    /// Takes back a break: `next` is the line below, which goes on from this one.
    pub fn join(&mut self, next: &Line, broken: Broken) {
        self.push(&" ".repeat(broken.spaces), Style::default());
        self.append(next.part(broken.indent, usize::MAX));
    }

    /// The same line with another ground behind these columns.
    pub fn on_ground(&self, from: usize, to: usize, ground: Ink) -> Self {
        if self.picture().is_some() {
            return self.clone();
        }
        let mut line = self.emptied();
        for (at, text, style) in self.cells() {
            let on = at < to && at + text.width() > from;
            line.push(text, if on { Style { ground: Some(ground), ..style } } else { style });
        }
        line
    }

    /// The columns of the word, number or path in this column.
    pub fn word_at(&self, column: usize) -> Option<(usize, usize)> {
        let belongs = |text: &str| text.chars().all(|c| c.is_alphanumeric() || "_-./~@+".contains(c));
        let cells: Vec<_> = self.cells().map(|(at, text, _)| (at, at + text.width(), text)).collect();
        let here = cells.iter().position(|c| (c.0..c.1).contains(&column)).filter(|&i| belongs(cells[i].2))?;
        let first = cells[..here].iter().rposition(|c| !belongs(c.2)).map_or(0, |i| i + 1);
        let mut last = cells[here..].iter().position(|c| !belongs(c.2)).map_or(cells.len(), |i| here + i) - 1;
        while last > here && cells[last].2 == "." {
            last -= 1;
        }
        Some((cells[first].0, cells[last].1))
    }

    /// This line at the left edge and `right` at the right one. The left side gives way.
    pub fn and_right(self, right: Line, width: usize) -> Self {
        if right.spans.is_empty() {
            return self.cut(width);
        }
        let room = width.saturating_sub(right.width() + 2);
        let mut line = self.cut(room);
        let gap = width.saturating_sub(line.width() + right.width());
        line.push(&" ".repeat(gap), Style::default());
        line.append(right);
        line
    }

    /// At most `width` columns, with an ellipsis when something was left out.
    pub fn cut(self, width: usize) -> Self {
        if self.width() <= width {
            return self;
        }
        let mut out = self.emptied();
        let mut left = width.saturating_sub(1);
        for span in self.spans {
            for g in span.text.graphemes(true) {
                if g.width() > left {
                    out.push("…", span.style);
                    return out;
                }
                left -= g.width();
                out.push(g, span.style);
            }
        }
        out
    }

    /// Breaks the line at spaces and between wide characters. `first` and `rest` are put before the lines.
    pub fn wrap(&self, width: usize, first: &Line, rest: &Line) -> Vec<Line> {
        let room = width.saturating_sub(first.width().max(rest.width())).max(2);
        let mut cells: Vec<(&str, usize, Style)> = Vec::new();
        for (text, style) in self.spans.iter().flat_map(|s| s.text.graphemes(true).map(|g| (g, s.style))) {
            let width = text.width();
            if width <= room {
                cells.push((text, width, style));
                continue;
            }
            // In some scripts what counts as one character can be as long as a row. Its parts stand alone then.
            for part in text.split_inclusive(|_| true) {
                let part = if part.width() <= room { part } else { "…" };
                cells.push((part, part.width(), style));
            }
        }
        let mut out: Vec<Line> = Vec::new();
        let (mut start, mut spaces) = (0, 0);
        while start < cells.len() || out.is_empty() {
            let (mut end, mut used) = (start, 0);
            while end < cells.len() && used + cells[end].1 <= room {
                used += cells[end].1;
                end += 1;
            }
            if end < cells.len()
                && cells[end].0 != " "
                && let Some(cut) = (start + 1..=end).rev().find(|&i| breaks(cells[i - 1].0, cells[i].0))
            {
                end = cut;
            }
            let mut line = if out.is_empty() { first.clone() } else { rest.clone() };
            line.broken = (!out.is_empty()).then_some(Broken { indent: rest.width(), spaces });
            (line.frame, line.entry, line.click) = (self.frame, self.entry, self.click);
            let text = &cells[start..end];
            let kept = text.len() - text.iter().rev().take_while(|c| c.0 == " ").count();
            let shown = if end == cells.len() { text } else { &text[..kept] };
            shown.iter().for_each(|c| line.push(c.0, c.2));
            out.push(line);
            spaces = text.len() - kept;
            start = end;
            while start < cells.len() && cells[start].0 == " " {
                (start, spaces) = (start + 1, spaces + 1);
            }
        }
        out
    }
}

/// Whether a line may end between these two. Wide characters break anywhere, except where Chinese and Japanese
/// typography keeps punctuation with its neighbour.
fn breaks(before: &str, after: &str) -> bool {
    const NOT_FIRST: &str = "，。、；：？！）」』】》〉”’…—·,.;:?!)]}%";
    const NOT_LAST: &str = "（「『【《〈“‘([{";
    if before == " " {
        return true;
    }
    (before.width() == 2 || after.width() == 2) && !NOT_FIRST.contains(after) && !NOT_LAST.contains(before)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(text: &str, width: usize) -> Vec<String> {
        Line::of(text, Ink::Full).wrap(width, &Line::new(), &Line::new()).iter().map(Line::text).collect()
    }

    #[test]
    fn words_and_wide_characters() {
        assert_eq!(wrap("one two three", 8), ["one two", "three"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap("色即是空，空即是色。", 8), ["色即是", "空，空即", "是色。"]);
        assert_eq!(wrap("修复 parse_item 函数", 12), ["修复", "parse_item", "函数"]);
        assert_eq!(wrap("", 8), [""]);
    }

    #[test]
    fn what_is_wider_than_a_row_is_taken_apart() {
        for text in ["ᄀ".repeat(40), "ा".repeat(80), "र्त्स्न्य".to_string()] {
            let rows = wrap(&text, 4);
            assert_eq!(rows.concat(), text, "nothing is lost");
            assert!(rows.iter().all(|row| row.width() <= 4), "{rows:?}");
        }
        assert_eq!(wrap("a \u{17d8} b", 2), ["a", "…", "b"], "a single one of three columns");
    }

    #[test]
    fn prefixes_count_towards_the_width() {
        let lines =
            Line::of("one two three", Ink::Full).wrap(8, &Line::of("· ", Ink::Mute), &Line::of("  ", Ink::Mute));
        assert_eq!(lines.iter().map(Line::text).collect::<Vec<_>>(), ["· one", "  two", "  three"]);
    }

    #[test]
    fn control_characters_are_dropped() {
        assert_eq!(Line::of("a\x1b[31mb\tc\r\n", Ink::Full).text(), "a[31mb    c");
    }

    #[test]
    fn two_sides() {
        let line = Line::of("left side", Ink::Full).and_right(Line::of("(01)", Ink::Dim), 12);
        assert_eq!(line.text(), "left …  (01)");
        assert_eq!(line.width(), 12);
    }
}
