//! Markdown while it is being written. What can no longer change is handed out to be printed for good; only the rest
//! is kept and laid out again.

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use unicode_width::UnicodeWidthChar;

use crate::format::indent;
use crate::highlight::{self, Language};
use crate::input::INDENT;
use crate::line::{Ink, Line, Picture, Style};

const CODE: Ink = Ink::Shade(225);

pub struct Stream {
    /// The source from the first block on that is not finished.
    rest: String,
    ink: Ink,
    /// Whether an empty line separates `rest` from what was handed out.
    gap: bool,
}

impl Stream {
    pub fn new(ink: Ink) -> Self {
        Self { rest: String::new(), ink, gap: false }
    }

    pub fn push(&mut self, text: &str) {
        self.rest.push_str(text);
    }

    /// Hands out every block but the last, and of the last one the list items and code lines that are complete.
    pub fn settle(&mut self, width: usize) -> Vec<Line> {
        let mut out = Vec::new();
        // A line that is still being written can look like something else: the first `|` of a table row, for one.
        let lines = self.rest.rfind('\n').map_or(0, |i| i + 1);
        let Some(last) = last_block(&self.rest[..lines]) else { return out };
        if self.rest[..last.start].trim().is_empty() {
            self.rest.drain(..last.start); // the empty lines an answer may begin with
        } else {
            out = self.cut(last.start, width);
            self.gap = true;
        }
        match last.kind {
            Kind::List { item } if item > last.start => {
                out.extend(self.cut(item - last.start, width));
                self.gap = false;
            }
            Kind::Fence => {
                let Some((opener, body)) = self.rest.split_once('\n') else { return out };
                let Some(end) = body.rfind('\n').filter(|_| !closed(opener, body)) else { return out };
                let opener = format!("{opener}\n");
                let rest = format!("{opener}{}", &body[end + 1..]);
                out.extend(self.cut(opener.len() + end + 1, width));
                (self.rest, self.gap) = (rest, false);
            }
            _ => {}
        }
        out
    }

    /// The unfinished rest as it looks now.
    pub fn tail(&self, width: usize) -> Vec<Line> {
        render(&self.rest, width, self.ink, self.gap)
    }

    pub fn finish(&mut self, width: usize) -> Vec<Line> {
        self.cut(self.rest.len(), width)
    }

    fn cut(&mut self, at: usize, width: usize) -> Vec<Line> {
        let head: String = self.rest.drain(..at).collect();
        render(&head, width, self.ink, self.gap)
    }
}

enum Kind {
    /// `item` is where the last item starts.
    List {
        item: usize,
    },
    Fence,
    Other,
}

struct Last {
    start: usize,
    kind: Kind,
}

fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS
}

fn last_block(source: &str) -> Option<Last> {
    let line = |at: usize| source[..at].rfind('\n').map_or(0, |i| i + 1);
    let (mut last, mut depth) = (None, 0);
    for (event, range) in Parser::new_ext(source, options()).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                let start = line(range.start);
                if depth == 0 {
                    let kind = match tag {
                        Tag::List(_) => Kind::List { item: start },
                        Tag::CodeBlock(CodeBlockKind::Fenced(_)) => Kind::Fence,
                        _ => Kind::Other,
                    };
                    last = Some(Last { start, kind });
                } else if let (1, Tag::Item, Some(Last { kind: Kind::List { item }, .. })) = (depth, &tag, &mut last) {
                    *item = start;
                }
                depth += 1;
            }
            Event::End(_) => depth -= 1,
            _ if depth == 0 => last = Some(Last { start: line(range.start), kind: Kind::Other }),
            _ => {}
        }
    }
    last
}

/// Whether the body of a code block has its closing fence.
fn closed(opener: &str, body: &str) -> bool {
    let mark = opener.trim_start().chars().next().unwrap_or('`');
    let length = opener.trim_start().chars().take_while(|c| *c == mark).count();
    body.lines().any(|l| l.trim().chars().count() >= length && l.trim().chars().all(|c| c == mark))
}

/// A quote or a list item around what is being laid out.
struct Level {
    /// What stands before its first line, until that is out.
    marker: Option<Line>,
    rest: Line,
}

#[derive(Default)]
struct Table {
    align: Vec<Alignment>,
    rows: Vec<Vec<Line>>,
}

struct Render {
    width: usize,
    styles: Vec<Style>,
    /// The first one is the margin.
    levels: Vec<Level>,
    lists: Vec<Option<u64>>,
    text: Line,
    /// A block of code, and the language it is in.
    code: Option<(Language, String)>,
    table: Option<Table>,
    /// The target of the link being read, and where its text starts.
    link: Option<(String, usize)>,
    /// Images in the text under way. They go below it.
    images: Vec<String>,
    gap: bool,
    out: Vec<Line>,
}

/// The text begins where all other text does, and ends as far from the other edge.
pub fn render(source: &str, width: usize, ink: Ink, gap: bool) -> Vec<Line> {
    let mut r = Render {
        width: width.saturating_sub(INDENT),
        styles: vec![ink.into()],
        levels: vec![Level { marker: None, rest: indent() }],
        lists: Vec::new(),
        text: Line::new(),
        code: None,
        table: None,
        link: None,
        images: Vec::new(),
        gap,
        out: Vec::new(),
    };
    let parser = Parser::new_ext(source, options());
    // The parser passes over addresses that stand apart from their links, and the links may be printed already.
    let mut addresses: Vec<_> = parser.reference_definitions().iter().map(|(_, link)| link.span.clone()).collect();
    addresses.sort_by_key(|span| span.start);
    parser.for_each(|event| r.event(event));
    if !addresses.is_empty() {
        r.open();
    }
    for span in addresses {
        r.text.push(&source[span], Ink::Dim.into());
        r.flush();
    }
    r.flush();
    r.out
}

impl Render {
    fn style(&self) -> Style {
        *self.styles.last().unwrap()
    }

    /// The style of here in another colour. What is quiet as a whole stays without.
    fn in_ink(&self, ink: Ink) -> Style {
        let style = self.style();
        if self.styles[0].ink == Ink::Full && style.ink != Ink::Mute { Style { ink, ..style } } else { style }
    }

    fn restyle(&mut self, change: impl FnOnce(&mut Style)) {
        let mut style = self.style();
        change(&mut style);
        self.styles.push(style);
    }

    fn prefixes(&mut self) -> (Line, Line) {
        let (mut first, mut rest) = (Line::new(), Line::new());
        for level in &mut self.levels {
            first.append(level.marker.take().unwrap_or_else(|| level.rest.clone()));
            rest.append(level.rest.clone());
        }
        (first, rest)
    }

    /// Starts a block, after an empty line if one came before it.
    fn open(&mut self) {
        self.flush();
        if std::mem::take(&mut self.gap) {
            let mut line = Line::new();
            self.levels.iter().for_each(|l| line.append(l.rest.clone()));
            let blank = line.text().trim().is_empty();
            self.out.push(if blank { Line::new() } else { line });
        }
    }

    fn close(&mut self) {
        self.flush();
        self.gap = true;
    }

    fn flush(&mut self) {
        if !self.text.spans.is_empty() {
            let text = std::mem::take(&mut self.text);
            let (first, rest) = self.prefixes();
            self.out.extend(text.wrap(self.width, &first, &rest));
        }
        self.out.extend(self.images.drain(..).map(|file| Line::new().with_picture(Picture::In(file.into()))));
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => match &mut self.code {
                Some((_, code)) => code.push_str(&t),
                None => self.text.push(&t, self.style()),
            },
            Event::Code(t) => {
                self.text.push(&t, self.in_ink(Ink::Jade));
            }
            Event::SoftBreak => {
                // Chinese and Japanese do not put a space where a line of the source ends.
                let wide = self.text.text().chars().next_back().and_then(|c| c.width()) == Some(2);
                if !wide {
                    self.text.push(" ", self.style());
                }
            }
            Event::HardBreak => self.flush(),
            Event::Rule => {
                self.open();
                let (first, _) = self.prefixes();
                let rule = "─".repeat(self.width.saturating_sub(first.width()));
                self.out.push(first.with(rule, Ink::Rule));
                self.gap = true;
            }
            Event::Html(t) | Event::InlineHtml(t) => {
                self.text.push(&t, Ink::Mute.into());
                if t.ends_with('\n') {
                    self.flush();
                }
            }
            Event::TaskListMarker(done) => self.text.push(if done { "■ " } else { "□ " }, Ink::Mute.into()),
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.open(),
            Tag::Heading { level, .. } => {
                self.open();
                let ink = self.in_ink(Ink::Ochre).ink;
                self.restyle(|s| (s.bold, s.ink) = (true, ink));
                if level <= HeadingLevel::H2 && self.levels.len() == 1 {
                    self.levels[0].marker = Some(Line::of("■ ", self.style()));
                }
            }
            Tag::BlockQuote(_) => {
                self.open();
                self.levels.push(Level { marker: None, rest: Line::of("│ ", Ink::Ochre) });
                self.restyle(|s| s.ink = Ink::Mute);
            }
            Tag::CodeBlock(kind) => {
                self.open();
                let name = if let CodeBlockKind::Fenced(name) = &kind { name } else { "" };
                self.code = Some((Language::named(name), String::new()));
            }
            Tag::List(start) => {
                if self.lists.is_empty() {
                    self.open();
                }
                self.flush();
                self.gap = false;
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                self.gap = false;
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}. ", *n - 1)
                    }
                    _ => "– ".to_string(),
                };
                let rest = Line::of(" ".repeat(marker.chars().count()), Ink::Full);
                self.levels.push(Level { marker: Some(Line::of(marker, self.in_ink(Ink::Azure).ink)), rest });
            }
            Tag::Table(align) => {
                self.open();
                self.table = Some(Table { align, rows: Vec::new() });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.rows.push(Vec::new());
                }
                let head = matches!(tag, Tag::TableHead);
                let ink = if head { self.in_ink(Ink::Ochre).ink } else { self.style().ink };
                self.restyle(|s| (s.bold, s.ink) = (s.bold || head, ink));
            }
            Tag::Emphasis => self.restyle(|s| s.italic = true),
            Tag::Strong => {
                // In a heading the weight is there already.
                let ink = if self.style().bold { self.style().ink } else { self.in_ink(Ink::Lotus).ink };
                self.restyle(|s| (s.bold, s.ink) = (true, ink));
            }
            Tag::Strikethrough => self.restyle(|s| s.strike = true),
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.link = Some((dest_url.to_string(), self.text.text().len()));
                let ink = self.in_ink(Ink::Azure).ink;
                self.restyle(|s| (s.underline, s.ink) = (true, ink));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock => self.close(),
            TagEnd::Heading(_) => {
                self.styles.pop();
                self.close();
                self.levels[0].marker = None; // of one without a word
            }
            TagEnd::BlockQuote(_) => {
                self.styles.pop();
                self.flush();
                self.levels.pop();
                self.gap = true;
            }
            TagEnd::CodeBlock => {
                let Some((language, code)) = self.code.take() else { return };
                let (mut first, mut rest) = self.prefixes();
                first.push("  ", Style::default());
                rest.push("  ", Style::default());
                for (i, line) in code.lines().enumerate() {
                    let line = highlight::code(line, language, CODE.into());
                    self.out.extend(line.wrap(self.width, if i == 0 { &first } else { &rest }, &rest));
                }
                self.gap = true;
            }
            TagEnd::List(_) => {
                self.lists.pop();
                self.gap = true;
            }
            TagEnd::Item => {
                self.flush();
                if self.levels.last().is_some_and(|l| l.marker.is_some()) {
                    let (first, _) = self.prefixes();
                    self.out.push(first);
                }
                self.levels.pop();
                self.gap = false;
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.text);
                if let Some(row) = self.table.as_mut().and_then(|t| t.rows.last_mut()) {
                    row.push(cell);
                }
            }
            TagEnd::TableHead | TagEnd::TableRow => drop(self.styles.pop()),
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.table(table);
                }
                self.gap = true;
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => drop(self.styles.pop()),
            TagEnd::Link | TagEnd::Image => {
                self.styles.pop();
                if let Some((url, from)) = self.link.take() {
                    if matches!(tag, TagEnd::Image) {
                        self.images.push(url.clone());
                    }
                    let shown = self.text.text();
                    if shown.get(from..) != Some(url.as_str()) && !url.starts_with('#') {
                        self.text.push(&format!(" ({url})"), Ink::Dim.into());
                    }
                }
            }
            _ => {}
        }
    }

    fn table(&mut self, table: Table) {
        const GAP: usize = 2;
        let (first, rest) = self.prefixes();
        let columns = table.rows.iter().map(Vec::len).max().unwrap_or(0);
        let mut widths: Vec<usize> = (0..columns)
            .map(|c| table.rows.iter().filter_map(|r| r.get(c)).map(Line::width).max().unwrap_or(0).max(2))
            .collect();
        let room = self.width.saturating_sub(first.width() + GAP * columns.saturating_sub(1));
        while widths.iter().sum::<usize>() > room {
            let Some(widest) = widths.iter_mut().max().filter(|w| **w > 4) else { break };
            *widest -= 1;
        }
        let mut lines = Vec::new();
        for (r, row) in table.rows.iter().enumerate() {
            let cells: Vec<Vec<Line>> = widths
                .iter()
                .enumerate()
                .map(|(c, w)| row.get(c).cloned().unwrap_or_default().wrap(*w, &Line::new(), &Line::new()))
                .collect();
            for i in 0..cells.iter().map(Vec::len).max().unwrap_or(0) {
                let mut line = Line::new();
                for (c, cell) in cells.iter().enumerate() {
                    let part = cell.get(i).cloned().unwrap_or_default();
                    let free = widths[c].saturating_sub(part.width());
                    let left = match table.align.get(c) {
                        Some(Alignment::Right) => free,
                        Some(Alignment::Center) => free / 2,
                        _ => 0,
                    };
                    line.push(&" ".repeat(left), Style::default());
                    line.append(part);
                    if c + 1 < columns {
                        line.push(&" ".repeat(free - left + GAP), Style::default());
                    }
                }
                lines.push(line);
            }
            if r == 0 {
                let total = widths.iter().sum::<usize>() + GAP * columns.saturating_sub(1);
                lines.push(Line::of("─".repeat(total), Ink::Rule));
            }
        }
        for (i, line) in lines.into_iter().enumerate() {
            let mut whole = if i == 0 { first.clone() } else { rest.clone() };
            whole.append(line);
            self.out.push(whole.cut(self.width));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.text().trim_end().to_string()).collect()
    }

    fn whole(source: &str, width: usize) -> Vec<String> {
        text(&render(source, width, Ink::Full, false))
    }

    const SAMPLE: &str = "# Title\n\nA paragraph with `code`, **weight** and a [link](https://x.y).\nSecond line.\n\n\
        - one\n- two\n  - nested\n\n  more of two\n- three\n\n1. first\n2. second\n\n```rust\nfn main() {\n\n    x();\n}\n```\n\n\
        > quoted\n> text\n\n| a | b |\n|---|--:|\n| 1 | 22 |\n\n---\n\n中文段落\n第二行。\n\n````\n```\nnot the end\n````\nend";

    #[test]
    fn blocks() {
        assert_eq!(
            whole(SAMPLE, 60),
            [
                "■ Title",
                "",
                "  A paragraph with code, weight and a link (https://x.y).",
                "  Second line.",
                "",
                "  – one",
                "  – two",
                "    – nested",
                "",
                "    more of two",
                "  – three",
                "",
                "  1. first",
                "  2. second",
                "",
                "    fn main() {",
                "",
                "        x();",
                "    }",
                "",
                "  │ quoted text",
                "",
                "  a    b",
                "  ──────",
                "  1   22",
                "",
                "  ────────────────────────────────────────────────────────",
                "",
                "  中文段落第二行。",
                "",
                "    ```",
                "    not the end",
                "",
                "  end"
            ]
        );
    }

    /// However the text is cut into pieces, what is printed is what the whole text gives.
    #[test]
    fn streaming_prints_the_same_lines() {
        // An answer may begin with empty lines.
        for source in [SAMPLE, "\n\n- 中文一\n- 二\n- 三\n", "\n```py\n# a\nb = c * d * e\n```\nend"] {
            let expected = whole(source, 60);
            for size in [1, 2, 3, 7, 40] {
                let (mut stream, mut printed) = (Stream::new(Ink::Full), Vec::new());
                let chars: Vec<char> = source.chars().collect();
                for piece in chars.chunks(size) {
                    stream.push(&piece.iter().collect::<String>());
                    printed.extend(stream.settle(60));
                    let mut now = printed.clone();
                    now.extend(stream.tail(60));
                    assert!(now.len() <= expected.len() + 3, "size {size}");
                }
                printed.extend(stream.finish(60));
                assert_eq!(text(&printed), expected, "size {size}");
            }
        }
    }

    #[test]
    fn an_address_that_comes_after_its_link_is_shown() {
        let mut stream = Stream::new(Ink::Full);
        stream.push("See [the docs][1].\n\n## Sources\n\n[1]: https://x.y/docs\n[2]: https://x.y/more\n");
        let mut printed = stream.settle(60);
        printed.extend(stream.finish(60));
        let sources = ["■ Sources", "", "  [1]: https://x.y/docs", "  [2]: https://x.y/more"];
        assert_eq!(text(&printed)[2..], sources);
    }

    #[test]
    fn long_code_and_lists_do_not_pile_up() {
        let mut stream = Stream::new(Ink::Full);
        stream.push(&format!("```\n{}", "line\n".repeat(500)));
        assert_eq!(stream.settle(60).len(), 500);
        assert!(stream.rest.len() < 10);
        let mut stream = Stream::new(Ink::Full);
        stream.push(&"- item\n".repeat(500));
        assert_eq!(stream.settle(60).len(), 499);
    }

    #[test]
    fn a_wide_table_is_wrapped_into_the_width() {
        let lines = render(
            &format!("| a | b |\n|---|---|\n| {} | {} |", "word ".repeat(20), "字".repeat(30)),
            40,
            Ink::Full,
            false,
        );
        assert!(lines.len() > 4 && lines.iter().all(|l| l.width() <= 40));
    }
}
