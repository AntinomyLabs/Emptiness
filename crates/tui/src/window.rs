//! The whole window, for those who want the mouse in it: the wheel scrolls, and what is marked is copied. The terminal
//! gives up its own scrolling and marking for that, so what was printed is kept here.

use std::io::{self, Write};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event::{KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags};
use crossterm::queue;

use crate::line::{Ink, Line};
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
    /// The line that was clicked.
    Click(String),
    Marked(String),
}

pub struct Window {
    height: usize,
    open: bool,
    /// What was printed, and below it the live lines.
    lines: Vec<Line>,
    printed: usize,
    /// The first line in sight. `None` stays at the end.
    top: Option<usize>,
    /// Where marking began, and the cell it has come to.
    marked: Option<(Place, Place)>,
    clicked: Option<(Instant, Place)>,
    clicks: usize,
    /// What the terminal shows.
    pub shown: Vec<Line>,
    /// The images it shows, each with the row it begins in and its number.
    pub images: Vec<(usize, Rc<Thumbnail>, u32)>,
}

impl Window {
    pub fn new(height: usize) -> Self {
        Self {
            height,
            open: false,
            lines: Vec::new(),
            printed: 0,
            top: None,
            marked: None,
            clicked: None,
            clicks: 0,
            shown: Vec::new(),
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

    /// Breaks what was printed for another width.
    pub fn resize(&mut self, width: usize, height: usize) {
        self.lines.truncate(self.printed);
        let mut old = std::mem::take(&mut self.lines).into_iter().peekable();
        while let Some(mut line) = old.next() {
            let first = line.part(0, margin(&line.text()));
            let mut rest = first.clone();
            while let Some(broken) = old.peek().and_then(Line::broken) {
                let next = old.next().unwrap_or_default();
                rest = next.part(0, broken.indent);
                line.join(&next, broken);
            }
            // What is set in columns stays as it is, and is cut where it does not fit.
            if line.width() <= width || line.picture().is_some() || line.text().trim_start().contains("   ") {
                self.lines.push(line);
            } else {
                self.lines.extend(line.part(first.width(), usize::MAX).wrap(width, &first, &rest));
            }
        }
        (self.height, self.printed, self.shown) = (height, self.lines.len(), Vec::new());
        self.follow();
    }

    /// Adds finished lines and replaces the live ones.
    pub fn set(&mut self, done: &[Line], live: &[Line]) {
        self.lines.truncate(self.printed);
        self.lines.extend_from_slice(done);
        if self.lines.len() > MOST_LINES {
            let old = self.lines.len() - MOST_LINES * 3 / 4;
            self.lines.drain(..old);
            (self.top, self.marked) = (self.top.map(|t| t.saturating_sub(old)), None);
        }
        self.printed = self.lines.len();
        self.lines.extend_from_slice(live);
    }

    /// Forgets the last lines that were printed, which are about to be printed again.
    pub fn take_back(&mut self, rows: usize) {
        self.lines.truncate(self.printed.saturating_sub(rows));
        (self.printed, self.marked) = (self.lines.len(), None);
    }

    /// Scrolls until what was printed is out of sight.
    pub fn wipe(&mut self) {
        self.set(&vec![Line::new(); self.height], &[]);
        self.follow();
    }

    /// What was printed. Nothing is left here.
    pub fn into_printed(mut self) -> Vec<Line> {
        self.lines.truncate(self.printed);
        self.lines
    }

    fn last_top(&self) -> usize {
        self.lines.len().saturating_sub(self.height)
    }

    fn top(&self) -> usize {
        self.top.unwrap_or(usize::MAX).min(self.last_top())
    }

    /// Back to the end, with nothing marked.
    pub fn follow(&mut self) {
        (self.top, self.marked) = (None, None);
    }

    pub fn scroll(&mut self, rows: isize) {
        let top = self.top().saturating_add_signed(rows);
        self.top = (top < self.last_top()).then_some(top);
    }

    /// The same, by almost a whole window.
    pub fn page(&mut self, up: bool) {
        let rows = self.height.saturating_sub(2) as isize;
        self.scroll(if up { -rows } else { rows });
    }

    /// The rows as they are to be seen, and the row of `line`, counted from the first live one.
    pub fn view(&self, width: usize, line: usize) -> (Vec<Line>, Option<usize>) {
        let top = self.top();
        let row = |(i, line): (usize, &Line)| match self.marked_in(i) {
            Some((from, to)) => line.on_ground(from, to, GROUND).cut(width),
            None => line.clone().cut(width),
        };
        let mut rows: Vec<Line> = self.lines.iter().enumerate().skip(top).take(self.height).map(row).collect();
        rows.resize(self.height, Line::new());
        (rows, (self.printed + line).checked_sub(top).filter(|&r| r < self.height))
    }

    /// The marked columns of a line.
    fn marked_in(&self, line: usize) -> Option<(usize, usize)> {
        let (a, b) = self.marked?;
        let (from, to) = (a.min(b), a.max(b));
        let columns = (if line == from.0 { from.1 } else { 0 }, if line == to.0 { to.1 + 1 } else { usize::MAX });
        (from.0..=to.0).contains(&line).then_some(columns)
    }

    fn place(&self, row: usize, column: usize) -> Place {
        ((self.top() + row).min(self.lines.len().saturating_sub(1)), column)
    }

    /// The button goes down: once to begin marking, twice for a word, three times for a line.
    pub fn press(&mut self, row: usize, column: usize) {
        let place = self.place(row, column);
        let again = self.clicked.is_some_and(|(at, before)| at.elapsed() < DOUBLE_CLICK && before == place);
        self.clicks = if again { self.clicks % 3 + 1 } else { 1 };
        self.clicked = Some((Instant::now(), place));
        self.marked = match (self.clicks, self.lines.get(place.0)) {
            (2, Some(line)) => line.word_at(column).map(|(from, to)| ((place.0, from), (place.0, to - 1))),
            (3, Some(line)) => Some(((place.0, 0), (place.0, line.width()))),
            _ => None,
        };
    }

    /// The mouse moves with the button down. At the edges the text comes to meet it.
    pub fn drag(&mut self, row: usize, column: usize) {
        match row {
            0 => self.scroll(-1),
            _ if row + 1 >= self.height => self.scroll(1),
            _ => {}
        }
        let Some((_, from)) = self.clicked else { return };
        let to = self.place(row, column);
        let from = self.marked.map_or(from, |marked| marked.0);
        self.marked = (from != to || self.marked.is_some()).then_some((from, to));
    }

    pub fn release(&mut self) -> Released {
        match (self.marked, self.clicked) {
            (Some(_), _) => Released::Marked(self.text()).not_empty(),
            (None, Some((_, (line, _)))) => Released::Click(self.lines.get(line).map(Line::text).unwrap_or_default()),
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
                    let text = line.text();
                    let whole = from <= margin(&text);
                    if !text.trim().is_empty() {
                        least = least.min(margin(&text));
                    }
                    texts.push((whole, line.part(if whole { 0 } else { from }, to).text().trim_end().to_string()));
                }
            }
        }
        let cut = |(whole, text): &(bool, String)| text.get(if *whole { least } else { 0 }..).unwrap_or("").to_string();
        texts.iter().map(cut).collect::<Vec<_>>().join("\n").trim_matches('\n').to_string()
    }
}

/// How many spaces a text begins with.
fn margin(text: &str) -> usize {
    text.len() - text.trim_start_matches(' ').len()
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
        done.extend(["  fn main() {", "      run();", "  }"].map(|l| Line::of(l, Ink::Literal)));
        let mut window = Window::new(8);
        window.set(&done, &[Line::of("› input", Ink::Full)]);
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
    fn clicks_mark_words_and_lines() {
        let mut w = window(30);
        let mut click = |row, column| {
            w.press(row, column);
            w.release()
        };
        assert_eq!(click(0, 5), Released::Click("The parser drops the last".into()));
        assert_eq!(click(0, 5), marked("parser"));
        assert_eq!(click(0, 5), marked("The parser drops the last"));
        assert_eq!(click(0, 5), Released::Click("The parser drops the last".into()));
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
        w.set(&[Line::of("more", Ink::Full)], &[]);
        assert_eq!(shown(&w)[0], "item, and 它会把最后一项丢掉", "it stays where someone reads");
        w.scroll(99);
        assert_eq!(shown(&w)[3], "more");
        w.set(&[Line::of("and more", Ink::Full)], &[]);
        assert_eq!(shown(&w)[3], "and more");
        w.page(true);
        assert_eq!(shown(&w)[3], "  }");
    }

    #[test]
    fn another_width_breaks_the_lines_again() {
        let mut w = window(30);
        w.set(&[Line::of("left", Ink::Full).and_right(Line::of("right", Ink::Dim), 30)], &[]);
        w.resize(16, 20);
        assert!(w.lines.iter().all(|l| l.width() <= 16 || l.text().contains("left")));
        assert_eq!(mark(&mut w, (0, 0), (5, 15)), marked(LONG));
        w.resize(30, 8);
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
            w.set(&[Line::of(i.to_string(), Ink::Full)], &[]);
        }
        assert!(w.lines.len() <= MOST_LINES && shown(&w)[7] == (MOST_LINES - 1).to_string());
    }
}
