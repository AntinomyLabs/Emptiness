//! Styled text, and wrapping it to a width.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The palette is one colour at different strengths: weight and shade carry the meaning. Only code has hues, and what
/// commands may do beyond the sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Ink {
    #[default]
    Full,
    Mute,
    Dim,
    Rule,
    /// Anywhere between the background (0) and the full colour (255).
    Shade(u8),
    Keyword,
    /// Strings and numbers.
    Literal,
    Added,
    Removed,
    /// Behind lines that were added and removed.
    AddedGround,
    RemovedGround,
    /// Something may leave the sandbox.
    Caution,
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
pub struct Line(pub Vec<Span>);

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
        let same = matches!(self.0.last(), Some(s) if s.style == style);
        if !same {
            self.0.push(Span { text: String::new(), style });
        }
        let to = &mut self.0.last_mut().unwrap().text;
        for c in text.chars() {
            match c {
                '\t' => to.push_str("    "),
                c if c.is_control() => {}
                c => to.push(c),
            }
        }
        if to.is_empty() {
            self.0.pop();
        }
    }

    pub fn append(&mut self, other: Line) {
        other.0.into_iter().for_each(|s| self.push(&s.text, s.style));
    }

    pub fn width(&self) -> usize {
        self.0.iter().map(|s| s.text.width()).sum()
    }

    pub fn text(&self) -> String {
        self.0.iter().map(|s| s.text.as_str()).collect()
    }

    /// This line at the left edge and `right` at the right one. The left side gives way.
    pub fn and_right(self, right: Line, width: usize) -> Self {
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
        let mut out = Line::new();
        let mut left = width.saturating_sub(1);
        for span in self.0 {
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
        let cells: Vec<(&str, usize, Style)> =
            self.0.iter().flat_map(|s| s.text.graphemes(true).map(|g| (g, g.width(), s.style))).collect();
        let room = width.saturating_sub(first.width().max(rest.width())).max(2);
        let mut out = Vec::new();
        let mut start = 0;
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
            let text = &cells[start..end];
            let kept = text.len() - text.iter().rev().take_while(|c| c.0 == " ").count();
            let shown = if end == cells.len() { text } else { &text[..kept] };
            shown.iter().for_each(|c| line.push(c.0, c.2));
            out.push(line);
            start = end;
            while start < cells.len() && cells[start].0 == " " {
                start += 1;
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
