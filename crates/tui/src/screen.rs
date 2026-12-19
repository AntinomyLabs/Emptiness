//! Drawing. What is finished is printed once and belongs to the terminal from then on: its scrolling, its selection,
//! its memory. Only the few lines at the bottom are live, and of those only the ones that changed are written again.

use std::io::{self, Write};

use crate::line::{Ink, Line, Style};
use crate::theme::Theme;

pub struct Screen<W: Write> {
    pub out: W,
    pub theme: Theme,
    width: usize,
    live: Vec<Line>,
    /// The row of `live` the terminal's cursor is in.
    row: usize,
    /// How many rows above the live lines the next drawing replaces.
    replace: usize,
    buf: Vec<u8>,
}

impl<W: Write> Screen<W> {
    pub fn new(out: W, theme: Theme, width: usize) -> Self {
        Self { out, theme, width, live: Vec::new(), row: 0, replace: 0, buf: Vec::new() }
    }

    /// Prints `done` above the live lines, for good, and shows `live` with the cursor at (row, column).
    pub fn draw(&mut self, done: &[Line], live: Vec<Line>, cursor: (usize, usize)) -> io::Result<()> {
        self.buf.clear();
        self.buf.extend(b"\x1b[?2026h\x1b[?25l\r");
        let replace = std::mem::take(&mut self.replace);
        up(&mut self.buf, self.row + replace);
        let mut old = std::mem::take(&mut self.live);
        if !done.is_empty() || replace > 0 {
            erase(&mut self.buf);
            old.clear();
            for line in done {
                self.paint(line);
                self.buf.extend(b"\r\n");
            }
        }
        for (i, line) in live.iter().enumerate() {
            if i > 0 {
                self.buf.extend(b"\r\n");
            }
            if old.get(i) != Some(line) {
                if i < old.len() {
                    self.buf.extend(b"\x1b[2K");
                }
                self.paint(line);
            }
        }
        let last = live.len().saturating_sub(1);
        if old.len() > live.len() {
            self.buf.extend(b"\r\n");
            erase(&mut self.buf);
            self.buf.extend(b"\x1b[A");
        }
        self.row = cursor.0.min(last);
        up(&mut self.buf, last - self.row);
        self.buf.push(b'\r');
        if cursor.1 > 0 {
            let _ = write!(self.buf, "\x1b[{}C", cursor.1);
        }
        self.buf.extend(b"\x1b[?25h\x1b[?2026l");
        self.live = live;
        self.out.write_all(&self.buf)?;
        self.out.flush()
    }

    /// What was printed last, in this many rows, is about to be printed again and takes its place. Rows that have left
    /// the window are out of reach and stay.
    pub fn replace(&mut self, rows: usize) {
        self.replace = rows;
    }

    /// The terminal has a new width. It has wrapped the live lines again by itself, so where they begin has to be
    /// worked out before they can be replaced.
    pub fn resize(&mut self, width: usize) -> io::Result<()> {
        if width != self.width {
            let rows = |l: &Line| l.width().div_ceil(width.max(1)).max(1);
            let above: usize = self.live.iter().take(self.row).map(rows).sum();
            self.buf.clear();
            self.buf.push(b'\r');
            up(&mut self.buf, above);
            erase(&mut self.buf);
            self.out.write_all(&self.buf)?;
            (self.live, self.row, self.width) = (Vec::new(), 0, width);
        }
        Ok(())
    }

    /// Lines as they would be printed.
    pub fn text(&mut self, lines: &[Line]) -> Vec<u8> {
        self.buf.clear();
        for line in lines {
            self.paint(line);
            self.buf.push(b'\n');
        }
        std::mem::take(&mut self.buf)
    }

    /// Empties the window. What has been printed stays above it, where the terminal keeps such things.
    pub fn wipe(&mut self) -> io::Result<()> {
        self.clear()?;
        self.out.write_all(b"\x1b[H\x1b[2J")?;
        self.out.flush()
    }

    /// Asks the terminal to call the person, who is looking at something else.
    pub fn call(&mut self, text: &str) -> io::Result<()> {
        // These show a message of the system; the others ring, which marks the window in most of them.
        let shows = matches!(std::env::var("TERM_PROGRAM").as_deref(), Ok("ghostty" | "iTerm.app" | "WezTerm"));
        if shows {
            write!(self.out, "\x1b]9;{text}\x07")?
        } else {
            self.out.write_all(b"\x07")?
        }
        self.out.flush()
    }

    /// Takes the live lines away, so that something else can use the terminal.
    pub fn clear(&mut self) -> io::Result<()> {
        self.buf.clear();
        self.buf.push(b'\r');
        up(&mut self.buf, self.row);
        self.buf.extend(b"\x1b[0m");
        erase(&mut self.buf);
        self.buf.extend(b"\x1b[?25h");
        self.out.write_all(&self.buf)?;
        (self.live, self.row) = (Vec::new(), 0);
        self.out.flush()
    }

    fn paint(&mut self, line: &Line) {
        for span in &line.0 {
            if span.style == Style::default() && span.text.trim().is_empty() {
                self.buf.extend(b"\x1b[0m");
            } else {
                self.sgr(span.style);
            }
            self.buf.extend(span.text.as_bytes());
        }
        self.buf.extend(b"\x1b[0m");
    }

    fn sgr(&mut self, s: Style) {
        self.buf.extend(b"\x1b[0");
        for (on, code) in [(s.bold, 1), (s.italic, 3), (s.underline, 4), (s.strike, 9), (s.invert, 7)] {
            if on {
                let _ = write!(self.buf, ";{code}");
            }
        }
        let _ = write!(self.buf, ";38;{}", self.theme.code(s.ink));
        if let Some(ground) = s.ground.or(s.block.then_some(Ink::Shade(self.theme.block))) {
            let _ = write!(self.buf, ";48;{}", self.theme.code(ground));
        }
        self.buf.push(b'm');
    }
}

/// Erases this row and everything below, from the first column. Some terminals keep what is erased from the top left
/// corner on in their history, where every frame would pile up, so the erasing starts one column further.
fn erase(buf: &mut Vec<u8>) {
    buf.extend(b"\x1b[2K\x1b[C\x1b[J\r");
}

fn up(buf: &mut Vec<u8>, rows: usize) {
    if rows > 0 {
        let _ = write!(buf, "\x1b[{rows}A");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &[&str]) -> Vec<Line> {
        text.iter().map(|t| Line::of(t, Ink::Full)).collect()
    }

    struct Rig {
        screen: Screen<Vec<u8>>,
        term: vt100::Parser,
    }

    impl Rig {
        fn new(rows: u16, cols: u16) -> Self {
            Self {
                screen: Screen::new(Vec::new(), Theme::dark(), cols as usize),
                term: vt100::Parser::new(rows.try_into().unwrap(), cols.try_into().unwrap(), 100),
            }
        }
        fn draw(&mut self, done: &[&str], live: &[&str], cursor: (usize, usize)) -> usize {
            self.screen.draw(&lines(done), lines(live), cursor).unwrap();
            let bytes = std::mem::take(&mut self.screen.out);
            self.term.process(&bytes);
            bytes.len()
        }
        fn shown(&self) -> Vec<String> {
            let text = self.term.screen().contents();
            text.lines().map(|l| l.trim_end().to_string()).collect()
        }
    }

    #[test]
    fn finished_lines_scroll_away_and_live_ones_stay() {
        let mut r = Rig::new(5, 20);
        r.draw(&[], &["work", "input", "foot"], (1, 2));
        assert_eq!(r.shown(), ["work", "input", "foot"]);
        assert_eq!(r.term.screen().cursor_position(), (1, 2));
        r.draw(&["a", "b", "c", "d"], &["work", "input", "foot"], (1, 2));
        assert_eq!(r.shown(), ["c", "d", "work", "input", "foot"]);
        assert_eq!(r.term.screen().cursor_position(), (3, 2));
    }

    #[test]
    fn what_was_printed_can_be_replaced_while_it_is_in_the_window() {
        let mut r = Rig::new(6, 20);
        r.draw(&["kept", "a", "b"], &["live"], (0, 0));
        r.screen.replace(2);
        r.draw(&["one"], &["live"], (0, 0));
        assert_eq!(r.shown(), ["kept", "one", "live"]);
        let many: Vec<String> = (0..9).map(|i| i.to_string()).collect();
        r.draw(&many.iter().map(String::as_str).collect::<Vec<_>>(), &["live"], (0, 0));
        r.screen.replace(9);
        r.draw(&["short"], &["live"], (0, 0));
        assert_eq!(r.shown(), ["short", "live"]);
    }

    #[test]
    fn growing_and_shrinking_leave_nothing_behind() {
        let mut r = Rig::new(6, 20);
        r.draw(&["kept"], &["one", "two"], (0, 0));
        r.draw(&[], &["one", "two", "three", "four"], (3, 1));
        assert_eq!(r.shown(), ["kept", "one", "two", "three", "four"]);
        r.draw(&[], &["uno"], (0, 3));
        assert_eq!(r.shown(), ["kept", "uno"]);
        assert_eq!(r.term.screen().cursor_position(), (1, 3));
    }

    #[test]
    fn only_changed_lines_are_written() {
        let mut r = Rig::new(6, 60);
        let long = "x".repeat(50);
        r.draw(&[], &[&long, &long, "1s"], (2, 0));
        let bytes = r.draw(&[], &[&long, &long, "2s"], (2, 0));
        assert!(bytes < 90, "{bytes}");
        assert_eq!(r.shown()[2], "2s");
    }

    #[test]
    fn a_line_as_wide_as_the_terminal() {
        let mut r = Rig::new(5, 10);
        r.draw(&["0123456789"], &["abcdefghij", "in"], (1, 0));
        r.draw(&[], &["abcdefghiX", "in"], (1, 0));
        assert_eq!(r.shown(), ["0123456789", "abcdefghiX", "in"]);
    }
}
