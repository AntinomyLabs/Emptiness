//! The whole window, for those who want the mouse in it: the wheel scrolls, and what is marked is copied. The terminal
//! gives up its own scrolling and marking for that, so what was printed is kept here. The input stays at the bottom while
//! the rest scrolls above it.

use std::io::{self, Write};
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event::{KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags};
use crossterm::queue;

use crate::format::margin;
use crate::input::INDENT;
use crate::line::{Click, Ink, Line};
use crate::thumbnail::Thumbnail;

/// How many lines are kept. `/history` has everything.
const MOST_LINES: usize = 20_000;
/// Two clicks within this time belong together.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
const GROUND: Ink = Ink::Shade(70);
/// The other screen of the terminal, and the mouse while a button is held. Not its every move: those would keep an
/// idle program busy.
const OPEN: &[u8] = b"\x1b[?1049h\x1b[2J\x1b[?1002h\x1b[?1006h";
const CLOSE: &[u8] = b"\x1b[?1006l\x1b[?1002l\x1b[?1049l";

/// Whether the terminal shows it, for the end of the program.
static IS_OPEN: AtomicBool = AtomicBool::new(false);

/// Gives the terminal back as it was, also when something went wrong.
pub fn close() {
    if IS_OPEN.swap(false, Ordering::Relaxed) {
        let mut out = io::stdout();
        let _ = tell_keys_apart(&mut out, false).and_then(|()| out.write_all(CLOSE)).and_then(|()| out.flush());
    }
}

/// Lets a terminal tell Shift+Enter from Enter, or ends that. The two screens of a terminal keep this apart. Apple's has
/// no such thing.
pub fn tell_keys_apart(out: &mut impl Write, on: bool) -> io::Result<()> {
    match std::env::var("TERM_PROGRAM").as_deref() {
        Ok("Apple_Terminal") => Ok(()),
        _ if on => queue!(out, PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)),
        _ => queue!(out, PopKeyboardEnhancementFlags),
    }
}

/// A line, and a column in it.
type Place = (usize, usize);

/// What came of a press and its release.
#[derive(Debug, PartialEq)]
pub enum Released {
    Nothing,
    /// What was clicked does this, if anything. The other is the column.
    Click(Option<Click>, usize),
    Marked(String),
}

pub struct Window {
    height: usize,
    open: bool,
    /// What was printed, and below it the live lines.
    lines: Vec<Line>,
    printed: usize,
    /// How many of the live lines stay at the bottom, whatever is above them.
    pinned: usize,
    /// The first line in sight. `None` stays at the end.
    top: Option<usize>,
    /// Where a page was turned to, and the first line in sight is on its way.
    goal: Option<usize>,
    /// Whether that takes a few frames, for the eye to follow.
    smooth: bool,
    /// Where marking began, and the cell it has come to.
    marked: Option<(Place, Place)>,
    clicked: Option<(Instant, Place)>,
    /// Whether the button went down here and is not up yet.
    pressed: bool,
    /// What a click does there. Until the button is up, other lines may be in that place.
    click: Option<Click>,
    clicks: usize,
    /// What the terminal shows, and what it shows beside that.
    pub shown: Vec<Line>,
    pub beside: Vec<Line>,
    /// The images it shows, each with the row it begins in and its number.
    pub images: Vec<(usize, Rc<Thumbnail>, u32)>,
}

impl Window {
    /// With `smooth`, turning a page takes a few frames.
    pub fn new(height: usize, smooth: bool) -> Self {
        Self {
            height,
            open: false,
            lines: Vec::new(),
            printed: 0,
            pinned: 0,
            top: None,
            goal: None,
            smooth,
            marked: None,
            clicked: None,
            pressed: false,
            click: None,
            clicks: 0,
            shown: Vec::new(),
            beside: Vec::new(),
            images: Vec::new(),
        }
    }

    /// Opens it if it is closed: at the beginning, and after something else had the terminal.
    pub fn open(&mut self, out: &mut impl Write) -> io::Result<()> {
        if !self.open {
            (self.open, self.shown) = (true, Vec::new());
            IS_OPEN.store(true, Ordering::Relaxed);
            out.write_all(OPEN)?;
            tell_keys_apart(out, true)?;
        }
        Ok(())
    }

    pub fn close(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.open {
            self.open = false;
            IS_OPEN.store(false, Ordering::Relaxed);
            tell_keys_apart(out, false)?;
            out.write_all(CLOSE)?;
        }
        Ok(())
    }

    /// Lays out what was printed for another width. `entry` still has some of it to be printed anew; the other lines are
    /// joined and broken again. Says how many rows the last `recent` ones are now.
    pub fn resize(
        &mut self,
        width: usize,
        height: usize,
        recent: usize,
        entry: impl Fn(u32) -> Option<Vec<Line>>,
    ) -> usize {
        self.lines.truncate(self.printed);
        let (from, top) = (self.printed.saturating_sub(recent), self.top.unwrap_or(usize::MAX));
        let (mut new_from, mut new_top) = (0, 0);
        let mut old = std::mem::take(&mut self.lines).into_iter().enumerate().peekable();
        while let Some((i, mut line)) = old.next() {
            if i <= from {
                new_from = self.lines.len();
            }
            if i <= top {
                new_top = self.lines.len();
            }
            if let Some(rows) = line.entry.and_then(&entry) {
                while old.next_if(|(_, next)| next.entry == line.entry).is_some() {}
                self.lines.extend(rows);
                continue;
            }
            let number = line.entry;
            let first = line.part(0, margin(&line.text()));
            let mut rest = Line::of(" ".repeat(hang(&line.text())), Ink::Full);
            while let Some(broken) = old.peek().and_then(|(_, next)| next.broken()) {
                let next = old.next().unwrap_or_default().1;
                rest = next.part(0, broken.indent);
                line.join(&next, broken);
            }
            // What is set in columns stays as it is, and is cut where it does not fit.
            if line.width() <= width || line.picture().is_some() || line.text().trim_start().contains("   ") {
                self.lines.push(line);
            } else {
                let text = line.part(first.width(), usize::MAX);
                let mut rows = text.wrap(width.saturating_sub(INDENT), &first, &rest);
                rows.iter_mut().for_each(|row| row.entry = number);
                self.lines.append(&mut rows);
            }
        }
        let away = self.top.is_some();
        (self.height, self.printed, self.pinned, self.shown) = (height, self.lines.len(), 0, Vec::new());
        self.follow();
        if away {
            self.look_at(new_top);
        }
        if recent == 0 { 0 } else { self.printed - new_from }
    }

    /// Adds finished lines and replaces the live ones.
    pub fn set(&mut self, done: &[Line], live: &[Line], pinned: usize) {
        self.lines.truncate(self.printed);
        self.lines.extend_from_slice(done);
        if self.lines.len() > MOST_LINES {
            let old = self.lines.len() - MOST_LINES * 3 / 4;
            self.lines.drain(..old);
            (self.top, self.goal, self.marked) = (self.top.map(|t| t.saturating_sub(old)), None, None);
        }
        self.printed = self.lines.len();
        self.lines.extend_from_slice(live);
        self.pinned = pinned.min(live.len());
    }

    /// Puts other lines in the place of an entry, wherever it is. What is in sight above it stays where it is. Says by how
    /// many rows there are more now, or fewer.
    pub fn rewrite(&mut self, entry: u32, lines: Vec<Line>) -> isize {
        let Some(place) = self.rows_of(entry) else { return 0 };
        let (top, before, now) = (self.top().min(place.start), place.len(), lines.len());
        self.lines.splice(place, lines);
        self.printed = self.printed - before + now;
        self.follow();
        self.look_at(top);
        now as isize - before as isize
    }

    /// Where the lines of an entry are.
    fn rows_of(&self, entry: u32) -> Option<Range<usize>> {
        let belongs = |line: &Line| line.entry == Some(entry);
        let last = self.lines[..self.printed].iter().rposition(belongs)?;
        let first = self.lines[..last].iter().rposition(|line| !belongs(line)).map_or(0, |i| i + 1);
        Some(first..last + 1)
    }

    /// Takes an entry out, wherever it is. What is in sight stays there. Says how many rows it had.
    pub fn remove(&mut self, entry: u32) -> usize {
        let Some(place) = self.rows_of(entry) else { return 0 };
        let above = |top: usize| top - place.len().min(top.saturating_sub(place.start));
        (self.top, self.goal, self.marked) = (self.top.map(above), None, None);
        self.printed -= place.len();
        self.lines.drain(place.clone());
        place.len()
    }

    /// Forgets the last lines that were printed, which are about to be printed again.
    pub fn take_back(&mut self, rows: usize) {
        self.lines.truncate(self.printed.saturating_sub(rows));
        (self.printed, self.pinned, self.marked) = (self.lines.len(), 0, None);
    }

    /// Scrolls until what was printed is out of sight.
    pub fn wipe(&mut self) {
        self.set(&vec![Line::new(); self.height], &[], 0);
        self.follow();
    }

    /// What was printed. Nothing is left here.
    pub fn into_printed(mut self) -> Vec<Line> {
        self.lines.truncate(self.printed);
        self.lines
    }

    /// The line after the last one that scrolls.
    fn end(&self) -> usize {
        self.lines.len() - self.pinned
    }

    fn last_top(&self) -> usize {
        self.end().saturating_sub(self.height.saturating_sub(self.pinned))
    }

    fn top(&self) -> usize {
        self.top.unwrap_or(usize::MAX).min(self.last_top())
    }

    /// How many of the rows scroll.
    fn above(&self) -> usize {
        (self.end() - self.top()).min(self.height.saturating_sub(self.pinned))
    }

    fn look_at(&mut self, top: usize) {
        self.top = (top < self.last_top()).then_some(top);
    }

    /// Back to the end, with nothing marked.
    pub fn follow(&mut self) {
        (self.top, self.goal, self.marked) = (None, None, None);
    }

    /// Whether the end is out of sight.
    pub fn is_away(&self) -> bool {
        self.top.is_some()
    }

    /// Where so many rows lead to, from where it is or is about to be.
    fn target(&self, rows: isize) -> usize {
        self.goal.unwrap_or_else(|| self.top()).saturating_add_signed(rows).min(self.last_top())
    }

    /// Goes there at once: the wheel is under a finger, and what comes after it even a little late feels loose.
    pub fn scroll(&mut self, rows: isize) {
        let to = self.target(rows);
        self.goal = None;
        self.look_at(to);
    }

    pub fn is_gliding(&self) -> bool {
        self.goal.is_some()
    }

    /// Goes a third of the way that is left, once for each frame.
    pub fn glide(&mut self) {
        let Some(goal) = self.goal.map(|goal| goal.min(self.last_top())) else { return };
        let top = self.top();
        let step = goal.abs_diff(top).div_ceil(3);
        self.look_at(if goal > top { top + step } else { top - step });
        if self.top() == goal {
            self.goal = None;
        }
    }

    /// Goes on by almost a whole window.
    pub fn page(&mut self, up: bool) {
        let rows = self.height.saturating_sub(self.pinned + 2).max(1) as isize;
        let to = self.target(if up { -rows } else { rows });
        if self.smooth {
            self.goal = Some(to);
        } else {
            self.look_at(to);
        }
    }

    /// The rows as they are to be seen, and the row of `line`, counted from the first live one.
    pub fn view(&self, width: usize, line: usize) -> (Vec<Line>, Option<usize>) {
        let (top, above, end) = (self.top(), self.above(), self.end());
        let row = |i: usize| match self.marked_in(i) {
            Some((from, to)) => self.lines[i].on_ground(from, to, GROUND).cut(width),
            None => self.lines[i].clone().cut(width),
        };
        let mut rows: Vec<Line> = (top..top + above).chain(end..self.lines.len()).map(row).collect();
        rows.resize(self.height, Line::new());
        let line = self.printed + line;
        let seen = if line >= end { Some(above + line - end) } else { line.checked_sub(top).filter(|&r| r < above) };
        (rows, seen.filter(|&r| r < self.height))
    }

    /// The marked columns of a line.
    fn marked_in(&self, line: usize) -> Option<(usize, usize)> {
        let (a, b) = self.marked?;
        let (from, to) = (a.min(b), a.max(b));
        let columns = (if line == from.0 { from.1 } else { 0 }, if line == to.0 { to.1 + 1 } else { usize::MAX });
        (from.0..=to.0).contains(&line).then_some(columns)
    }

    fn place(&self, row: usize, column: usize) -> Place {
        let above = self.above();
        let line = if row < above { self.top() + row } else { self.end() + row - above };
        (line.min(self.lines.len().saturating_sub(1)), column)
    }

    /// The button goes down: once to begin marking, twice for a word, three times for a line.
    pub fn press(&mut self, row: usize, column: usize) {
        let place = self.place(row, column);
        let again = self.clicked.is_some_and(|(at, before)| at.elapsed() < DOUBLE_CLICK && before == place);
        self.clicks = if again { self.clicks % 3 + 1 } else { 1 };
        (self.clicked, self.pressed) = (Some((Instant::now(), place)), true);
        self.click = self.lines.get(place.0).and_then(|line| line.click);
        self.marked = match (self.clicks, self.lines.get(place.0)) {
            (2, Some(line)) => line.word_at(column).map(|(from, to)| ((place.0, from), (place.0, to - 1))),
            (3, Some(line)) => Some(((place.0, 0), (place.0, line.width()))),
            _ => None,
        };
    }

    /// The mouse moves with the button down. At the edges the text comes to meet it. What scrolls and what stays at the
    /// bottom are marked apart: there may be much between them that is out of sight.
    pub fn drag(&mut self, row: usize, column: usize) {
        let Some((_, from)) = self.clicked.filter(|_| self.pressed) else { return };
        let (above, last) = (self.above(), self.height.saturating_sub(1));
        let row = if from.0 < self.end() {
            let top = self.top();
            match row {
                0 => self.look_at(top.saturating_sub(1)),
                _ if row + 1 >= above => self.look_at(top + 1),
                _ => {}
            }
            row.min(above.saturating_sub(1))
        } else {
            row.clamp(above.min(last), last)
        };
        let to = self.place(row, column);
        let from = self.marked.map_or(from, |marked| marked.0);
        self.marked = (from != to || self.marked.is_some()).then_some((from, to));
    }

    /// The button is up again. Where it went down somewhere else, that is no click here.
    pub fn release(&mut self) -> Released {
        if !std::mem::take(&mut self.pressed) {
            return Released::Nothing;
        }
        match (self.marked, self.clicked) {
            (Some(_), _) => Released::Marked(self.text()).not_empty(),
            (None, Some((_, (_, column)))) => Released::Click(self.click, column),
            (None, None) => Released::Nothing,
        }
    }

    /// What is marked, as it was before it was broken into rows and moved to the right.
    fn text(&self) -> String {
        // Each with whether it is marked from its beginning: only there the margin is in it.
        let mut texts: Vec<(bool, String)> = Vec::new();
        let mut least = usize::MAX;
        for (i, line) in self.lines.iter().enumerate() {
            let Some((from, to)) = self.marked_in(i).filter(|_| line.picture().is_none()) else { continue };
            match (line.broken(), texts.last_mut()) {
                (Some(broken), Some((_, above))) => {
                    above.push_str(&" ".repeat(broken.spaces));
                    above.push_str(line.part(broken.indent, to).text().trim_end());
                }
                _ => {
                    let text = without_mark(line.text());
                    let whole = from <= margin(&text);
                    if !text.trim().is_empty() {
                        least = least.min(margin(&text));
                    }
                    let part = line.part(if whole { 0 } else { from }, to).text();
                    texts.push((whole, if whole { without_mark(part) } else { part }.trim_end().to_string()));
                }
            }
        }
        let cut = |(whole, text): &(bool, String)| text.get(if *whole { least } else { 0 }..).unwrap_or("").to_string();
        texts.iter().map(cut).collect::<Vec<_>>().join("\n").trim_matches('\n').to_string()
    }
}

/// The mark before a heading or a command stands in the margin.
fn without_mark(text: String) -> String {
    match text.strip_prefix(['■', '▸', '▾', '↳', '○', '□']) {
        Some(rest) if rest.starts_with(' ') => format!(" {rest}"),
        _ => text,
    }
}

/// How far in the words of a line begin, behind its mark, or that of an item in a list.
fn hang(text: &str) -> usize {
    let text = without_mark(text.into());
    let item = text.trim_start_matches(' ');
    let number = item.trim_start_matches(|c: char| c.is_ascii_digit());
    let mark = match item.len() - number.len() {
        0 if item.starts_with("– ") => 2,
        digits @ 1.. if number.starts_with(". ") => digits + 2,
        _ => 0,
    };
    margin(&text) + mark
}

impl Released {
    fn not_empty(self) -> Self {
        if self == Self::Marked(String::new()) { Self::Nothing } else { self }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: &str = "The parser drops the last item, and 它会把最后一项丢掉 because of that.";

    /// A window with an answer in it: a paragraph, some code, and the input below.
    fn window(width: usize) -> Window {
        let mut done = Line::of(LONG, Ink::Full).wrap(width, &Line::new(), &Line::new());
        done.push(Line::new());
        done.extend(["  fn main() {", "      run();", "  }"].map(|l| Line::of(l, Ink::Ochre)));
        let mut window = Window::new(8, false);
        window.set(&done, &[Line::of("› input", Ink::Full)], 0);
        window
    }

    fn shown(window: &Window) -> Vec<String> {
        window.view(30, 0).0.iter().map(Line::text).collect()
    }

    fn mark(window: &mut Window, from: Place, to: Place) -> Released {
        window.clicked = None;
        window.press(from.0, from.1);
        window.drag(to.0, to.1);
        window.release()
    }

    fn marked(text: &str) -> Released {
        Released::Marked(text.into())
    }

    #[test]
    fn what_was_broken_into_rows_is_copied_whole() {
        let mut w = window(30);
        assert_eq!(shown(&w)[..3], ["The parser drops the last", "item, and 它会把最后一项丢掉", "because of that."]);
        assert_eq!(mark(&mut w, (0, 0), (2, 29)), marked(LONG));
        assert_eq!(mark(&mut w, (2, 6), (0, 4)), marked("parser drops the last item, and 它会把最后一项丢掉 because"));
        assert_eq!(mark(&mut w, (1, 11), (1, 13)), marked("它会"), "half of a wide character is enough");
    }

    #[test]
    fn code_is_copied_without_the_margin() {
        let mut w = window(30);
        let code = "fn main() {\n    run();\n}";
        for from in [0, 1, 2] {
            assert_eq!(mark(&mut w, (4, from), (6, 9)), marked(code));
        }
        assert_eq!(mark(&mut w, (4, 5), (5, 20)), marked("main() {\n    run();"));
        assert_eq!(mark(&mut w, (3, 0), (3, 9)), Released::Nothing);
    }

    #[test]
    fn a_mark_in_the_margin_is_not_copied_and_words_stay_behind_theirs() {
        let mut w = Window::new(8, false);
        let lines = ["■ Why", "", "  Because of the loop.", "  – one two three four", "  12. five six seven eight"];
        w.set(&lines.map(|l| Line::of(l, Ink::Full)), &[], 0);
        assert_eq!(mark(&mut w, (0, 0), (2, 29)), marked("Why\n\nBecause of the loop."));
        assert_eq!(mark(&mut w, (0, 0), (0, 29)), marked("Why"));
        w.resize(18, 12, 0, |_| None);
        let shown = shown(&w);
        assert_eq!(shown[2..4], ["  Because of the", "  loop."]);
        assert_eq!(shown[4..6], ["  – one two", "    three four"]);
        assert_eq!(shown[6..9], ["  12. five", "      six seven", "      eight"]);
    }

    #[test]
    fn clicks_mark_words_and_lines() {
        let mut w = window(30);
        let mut click = |row, column| {
            w.press(row, column);
            w.release()
        };
        assert_eq!(click(0, 5), Released::Click(None, 5));
        assert_eq!(click(0, 5), marked("parser"));
        assert_eq!(click(0, 5), marked("The parser drops the last"));
        assert_eq!(click(0, 5), Released::Click(None, 5));
        let line = Line::of("see src/app/mouse.rs.", Ink::Full);
        assert_eq!((line.word_at(9), line.word_at(3)), (Some((4, 20)), None));
    }

    #[test]
    fn the_wheel_scrolls_and_the_end_is_followed_again() {
        let mut w = window(30);
        w.height = 4;
        assert_eq!((shown(&w)[3].as_str(), w.view(30, 0).1), ("› input", Some(3)));
        w.scroll(-3);
        assert_eq!((shown(&w)[0].as_str(), w.view(30, 0).1), ("item, and 它会把最后一项丢掉", None));
        w.set(&[Line::of("more", Ink::Full)], &[], 0);
        assert_eq!(shown(&w)[0], "item, and 它会把最后一项丢掉", "it stays where someone reads");
        w.scroll(99);
        assert_eq!(shown(&w)[3], "more");
        w.set(&[Line::of("and more", Ink::Full)], &[], 0);
        assert_eq!(shown(&w)[3], "and more");
        w.page(true);
        assert_eq!(shown(&w)[3], "  }");
    }

    #[test]
    fn the_input_stays_in_sight_and_is_marked_by_itself() {
        let mut w = window(30);
        w.height = 5;
        let input = Line::of("› input", Ink::Full).on_click(Click::Input(0));
        w.set(&[], &[Line::of("work", Ink::Full), input, Line::of("foot", Ink::Dim)], 2);
        assert_eq!(
            (shown(&w)[2..].to_vec(), w.view(30, 1).1),
            (["work", "› input", "foot"].map(String::from).to_vec(), Some(3))
        );
        w.scroll(-99);
        assert!(w.is_away());
        assert_eq!(shown(&w)[0], "The parser drops the last");
        assert_eq!(
            (shown(&w)[3..].to_vec(), w.view(30, 1).1),
            (["› input", "foot"].map(String::from).to_vec(), Some(3))
        );
        w.press(3, 4);
        // Until the button is up, something was printed above.
        w.set(&[Line::of("more", Ink::Full)], &[Line::of("› input", Ink::Full), Line::of("foot", Ink::Dim)], 2);
        assert_eq!(w.release(), Released::Click(Some(Click::Input(0)), 4));
        w.take_back(1);
        w.set(&[], &[Line::of("work", Ink::Full), Line::of("› input", Ink::Full), Line::of("foot", Ink::Dim)], 2);
        assert_eq!(
            mark(&mut w, (0, 4), (4, 29)),
            marked("parser drops the last item, and 它会把最后一项丢掉 because of that.")
        );
        w.follow();
        assert_eq!(mark(&mut w, (3, 2), (0, 29)), marked("input"));
    }

    #[test]
    fn a_page_takes_a_few_frames_and_the_wheel_none() {
        let mut w = Window::new(6, true);
        w.set(&vec![Line::new(); 16], &[], 0);
        let end = w.top();
        w.page(true);
        let mut seen = Vec::new();
        while w.is_gliding() {
            w.glide();
            seen.push(end - w.top());
        }
        assert_eq!(seen, [2, 3, 4]);
        w.scroll(-3);
        assert_eq!((end - w.top(), w.is_gliding()), (7, false));
        w.page(false);
        w.scroll(1);
        assert_eq!((end - w.top(), w.is_gliding()), (2, false), "it goes on from where the page was to end");
    }

    #[test]
    fn an_entry_is_written_anew_where_it_is() {
        let entry = |text: &str| {
            let mut line = Line::of(text, Ink::Full);
            line.entry = Some(7);
            line
        };
        let plain = |text: &str| Line::of(text, Ink::Full);
        let mut w = Window::new(4, false);
        w.set(&[plain("a"), entry("folded"), plain("b"), plain("c")], &[plain("› input")], 1);
        w.scroll(-1);
        assert_eq!(shown(&w), ["a", "folded", "b", "› input"]);
        assert_eq!(w.rewrite(7, vec![entry("open"), entry("1"), entry("2")]), 2);
        assert_eq!(shown(&w), ["a", "open", "1", "› input"], "the head stays under the mouse");
        assert_eq!(w.rewrite(7, vec![entry("folded")]), -2);
        assert_eq!((w.lines.len(), w.rewrite(8, Vec::new())), (5, 0));
    }

    #[test]
    fn another_width_prints_the_entries_anew_and_stays_where_one_reads() {
        let entry = |text: &str| {
            let mut line = Line::of(text, Ink::Full);
            line.entry = Some(7);
            line
        };
        let plain = |text: &str| Line::of(text, Ink::Full);
        let mut w = Window::new(3, false);
        w.set(&[plain("one two"), entry("a wide row"), entry("another"), plain("b"), plain("c")], &[plain("›")], 1);
        w.scroll(-2);
        assert_eq!(shown(&w), ["a wide row", "another", "›"]);
        let anew = |_| Some(["n", "e", "w"].map(entry).to_vec());
        assert_eq!(w.resize(5, 3, 4, anew), 5, "the entry and what follows it");
        w.set(&[], &[plain("›")], 1);
        assert_eq!(shown(&w), ["n", "e", "›"]);
        assert_eq!(w.lines.iter().map(Line::text).collect::<Vec<_>>(), ["one", "two", "n", "e", "w", "b", "c", "›"]);
    }

    #[test]
    fn another_width_breaks_the_lines_again() {
        let mut w = window(30);
        w.set(&[Line::of("left", Ink::Full).and_right(Line::of("right", Ink::Dim), 30)], &[], 0);
        w.resize(16, 20, 0, |_| None);
        assert!(w.lines.iter().all(|l| l.width() <= 16 || l.text().contains("left")));
        assert_eq!(mark(&mut w, (0, 0), (5, 15)), marked(LONG));
        w.resize(30, 8, 0, |_| None);
        assert_eq!(w.lines[..8], {
            let mut l = window(30).lines;
            l.truncate(7);
            l.push(w.lines[7].clone());
            l
        });
    }

    #[test]
    fn a_very_long_session_forgets_its_beginning() {
        let mut w = window(30);
        for i in 0..MOST_LINES {
            w.set(&[Line::of(i.to_string(), Ink::Full)], &[], 0);
        }
        assert!(w.lines.len() <= MOST_LINES && shown(&w)[7] == (MOST_LINES - 1).to_string());
    }
}
