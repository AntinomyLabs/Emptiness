//! Drawing. What is finished is printed once and belongs to the terminal from then on: its scrolling, its selection,
//! its memory. Only the few lines at the bottom are live, and of those only the ones that changed are written again.

use std::io::{self, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::graphics::Graphics;
use crate::line::{Ink, Line, Picture, Style};
use crate::theme::Theme;
use crate::thumbnail::{MARGIN, Thumbnail};
use crate::window::Window;

/// The bar at the left edge of a framed line, and how strong the ground behind it is, as a shade.
const BAR: &str = "▎";
const RAISED: Ink = Ink::Shade(30);
/// How many images a terminal gets when the window is given back to it, the last ones. The others are left in points:
/// each is half a megabyte, and it shows things in one piece only if that takes less than a second.
const SHARP: usize = 12;
/// What stands between the conversation and a pane beside it.
pub const GAP: &str = " │ ";

/// Rows beside everything else, or below it.
pub struct Pane {
    pub rows: Vec<Line>,
    pub width: usize,
    pub beside: bool,
    /// Where the cursor is in it, if it is there.
    pub cursor: Option<(usize, usize)>,
}

pub struct Screen<W: Write> {
    pub out: W,
    pub theme: Theme,
    width: usize,
    /// How many columns stay empty at both edges of the window.
    pub edge: usize,
    live: Vec<Line>,
    /// The row of `live` the terminal's cursor is in.
    row: usize,
    /// How many rows above the live lines the next drawing replaces.
    replace: usize,
    /// Set when the mouse belongs to the program.
    pub window: Option<Window>,
    /// For the next drawing.
    pub pane: Option<Pane>,
    /// How the terminal shows images, if it does.
    pub graphics: Option<Graphics>,
    /// How many rows were printed.
    rows: usize,
    /// The number of the last image, of those that may have to be printed again with the row where they end, and of those
    /// that will be.
    number: u32,
    recent: Vec<(u32, usize)>,
    gone: Vec<u32>,
    buf: Vec<u8>,
}

impl<W: Write> Screen<W> {
    pub fn new(out: W, theme: Theme, width: usize) -> Self {
        Self {
            out,
            theme,
            width,
            edge: 0,
            live: Vec::new(),
            row: 0,
            replace: 0,
            window: None,
            pane: None,
            graphics: None,
            rows: 0,
            number: first_number(),
            recent: Vec::new(),
            gone: Vec::new(),
            buf: Vec::new(),
        }
    }

    /// Prints `done` above the live lines, for good, and shows `live` with the cursor at (row, column). The last `pinned`
    /// of the live lines stay in sight when the person scrolls.
    pub fn draw(
        &mut self,
        done: &[Line],
        mut live: Vec<Line>,
        pinned: usize,
        mut cursor: (usize, usize),
    ) -> io::Result<()> {
        if let Some(window) = self.window.take() {
            return self.draw_window(window, done, &live, pinned, cursor);
        }
        if let Some(pane) = self.pane.take() {
            cursor = pane.cursor.map_or(cursor, |at| (live.len() + at.0, at.1));
            live.extend(pane.rows);
        }
        // The terminal would break a line that is too long, and every row below it would be somewhere else.
        live = live.into_iter().map(|line| line.cut(self.width)).collect();
        self.buf.clear();
        self.buf.extend(b"\x1b[?2026h\x1b[?25l\r");
        let replace = std::mem::take(&mut self.replace);
        up(&mut self.buf, self.row + replace);
        let mut old = std::mem::take(&mut self.live);
        if !done.is_empty() || replace > 0 {
            erase(&mut self.buf);
            old.clear();
            for number in std::mem::take(&mut self.gone) {
                self.graphics.iter().for_each(|g| g.remove(&mut self.buf, number));
            }
            done.iter().for_each(|line| self.paint_for_good(line));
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

    /// The same in a window of its own, in which every row has its place.
    fn draw_window(
        &mut self,
        mut window: Window,
        done: &[Line],
        live: &[Line],
        pinned: usize,
        at: (usize, usize),
    ) -> io::Result<()> {
        self.buf.clear();
        window.open(&mut self.buf)?;
        window.set(done, live, pinned);
        window.glide();
        self.buf.extend(b"\x1b[?2026h\x1b[?25l");
        let (mut rows, row) = window.view(self.width, at.0);
        let mut cursor = row.map(|row| (row, at.1));
        // What stands beside the rows, from which column on, and how wide that is.
        let (mut others, column, mut width) = (Vec::new(), self.width + GAP.chars().count(), 0);
        if let Some(pane) = self.pane.take() {
            let first = if pane.beside { (0, column) } else { (rows.len(), 0) };
            cursor = pane.cursor.map(|at| (first.0 + at.0, first.1 + at.1)).or(cursor);
            if pane.beside {
                (others, width) = (pane.rows, pane.width);
            } else {
                rows.extend(pane.rows);
            }
        }
        for (i, line) in rows.iter().enumerate() {
            let other = others.get(i);
            if window.shown.get(i) == Some(line) && window.beside.get(i) == other {
                continue;
            }
            // Written over what was there, and only then erased behind it: nothing flickers.
            let _ = write!(self.buf, "\x1b[{};1H{:edge$}", i + 1, "", edge = self.edge);
            self.paint_row(line, self.width, other.is_some());
            if let Some(other) = other {
                let _ = write!(self.buf, "\x1b[{};{}H", i + 1, self.edge + self.width + 1);
                self.paint_text(&Line::of(GAP, Ink::Rule), None);
                self.paint_row(other, width, false);
            }
        }
        self.show_images(&mut window, &rows);
        if let Some((row, column)) = cursor {
            let _ = write!(self.buf, "\x1b[{};{}H\x1b[?25h", row + 1, self.edge + column + 1);
        }
        self.buf.extend(b"\x1b[?2026l");
        (window.shown, window.beside) = (rows, others);
        self.window = Some(window);
        self.out.write_all(&self.buf)?;
        self.out.flush()
    }

    /// Gives the window back to the terminal, with everything that was printed in it. The terminal shows that in one
    /// piece: a long conversation would be seen to run past.
    pub fn leave_window(&mut self) -> io::Result<()> {
        let Some(mut window) = self.window.take() else { return self.clear() };
        self.buf.clear();
        self.buf.extend(b"\x1b[?2026h");
        window.close(&mut self.buf)?;
        let lines = window.into_printed();
        let ends = |line: &Line| matches!(line.picture(), Some(Picture::Row(image, i)) if i + 1 == image.rows);
        let sharp = lines.iter().enumerate().rev().filter(|(_, line)| ends(line)).nth(SHARP - 1).map_or(0, |(i, _)| i);
        let graphics = self.graphics;
        for (i, line) in lines.iter().enumerate() {
            self.graphics = graphics.filter(|_| i >= sharp);
            self.paint_for_good(line);
        }
        self.graphics = graphics;
        self.buf.extend(b"\x1b[?2026l");
        self.out.write_all(&self.buf)?;
        self.out.flush()
    }

    /// What was printed last, in this many rows, is about to be printed again and takes its place. Rows that have left
    /// the window of the terminal are out of reach and stay.
    pub fn replace(&mut self, rows: usize) {
        match &mut self.window {
            Some(window) => window.take_back(rows),
            None => {
                self.replace += rows;
                self.rows = self.rows.saturating_sub(rows);
                let stay = self.recent.partition_point(|image| image.1 <= self.rows);
                self.gone.extend(self.recent.drain(stay..).map(|image| image.0));
            }
        }
    }

    /// How many rows below what was printed are in use.
    pub fn live_rows(&self) -> usize {
        self.live.len()
    }

    /// The terminal has a new width. It has wrapped the live lines again by itself, so where they begin has to be
    /// worked out before they can be replaced.
    pub fn resize(&mut self, width: usize) -> io::Result<()> {
        if self.window.is_some() {
            self.width = width; // every row is written again
            return Ok(());
        }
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

    /// Lines as they would be printed, for a pager, which knows of no ground behind a whole row.
    pub fn text(&mut self, lines: &[Line]) -> Vec<u8> {
        self.buf.clear();
        for line in lines {
            self.paint_text(line, None);
            self.buf.push(b'\n');
        }
        std::mem::take(&mut self.buf)
    }

    /// Empties the window. What has been printed stays above it, where the terminal keeps such things.
    pub fn wipe(&mut self) -> io::Result<()> {
        if let Some(window) = &mut self.window {
            window.wipe();
            return Ok(());
        }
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
        if let Some(window) = &mut self.window {
            window.close(&mut self.out)?;
            return self.out.flush();
        }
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

    /// What was printed stays as it is from now on.
    pub fn settle(&mut self) {
        self.recent.clear();
    }

    /// Prints a line that the terminal keeps. When it is the last row of an image all its rows are there, and the image
    /// itself goes over them.
    fn paint_for_good(&mut self, line: &Line) {
        self.paint(line);
        self.rows += 1;
        if let (Some(graphics), Some(Picture::Row(image, i))) = (self.graphics, line.picture())
            && i + 1 == image.rows
            && self.has_room(image)
        {
            up(&mut self.buf, *i);
            let _ = write!(self.buf, "\r\x1b[{MARGIN}C");
            self.number += 1;
            graphics.show(&mut self.buf, image, self.number);
            self.recent.push((self.number, self.rows));
            self.buf.extend("\n".repeat(*i).bytes());
        }
        self.buf.extend(b"\r\n");
    }

    fn has_room(&self, image: &Thumbnail) -> bool {
        image.columns + MARGIN <= self.width && !image.png.is_empty()
    }

    /// Shows the images that are in sight from their first row to the last, over their points. Those that were moved by
    /// the scrolling are shown anew.
    fn show_images(&mut self, window: &mut Window, rows: &[Line]) {
        let Some(graphics) = self.graphics else { return };
        let whole = |(top, line): (usize, &Line)| {
            let Some(Picture::Row(image, 0)) = line.picture() else { return None };
            let mut below = rows.get(top..top + image.rows)?.iter().enumerate();
            let all = below.all(|(i, line)| line.picture() == Some(&Picture::Row(image.clone(), i)));
            (all && self.has_room(image)).then(|| (top, image.clone()))
        };
        let now: Vec<_> = rows.iter().enumerate().filter_map(whole).collect();
        // In an empty window there are none.
        let before = std::mem::take(&mut window.images);
        let (stay, go): (Vec<_>, Vec<_>) =
            before.into_iter().partition(|old| !window.shown.is_empty() && now.contains(&(old.0, old.1.clone())));
        go.iter().for_each(|old| graphics.remove(&mut self.buf, old.2));
        window.images = stay;
        for (top, image) in now {
            if !window.images.iter().any(|old| (old.0, &old.1) == (top, &image)) {
                self.number += 1;
                let _ = write!(self.buf, "\x1b[{};{}H", top + 1, self.edge + MARGIN + 1);
                graphics.show(&mut self.buf, &image, self.number);
                window.images.push((top, image, self.number));
            }
        }
    }

    fn paint(&mut self, line: &Line) {
        let ground = line.frame.map(|_| RAISED);
        self.paint_text(line, ground);
        if ground.is_some() && line.width() < self.width {
            self.sgr(Style { ground, ..Style::default() });
            self.buf.extend(b"\x1b[K\x1b[0m");
        }
    }

    /// Writes a line and what is behind it: to the end of the row, or if something stands `beside` it, of its `width`.
    fn paint_row(&mut self, line: &Line, width: usize, beside: bool) {
        let ground = line.frame.map(|_| RAISED);
        self.paint_text(line, ground);
        // The bar is there even in an empty line.
        let left = width.saturating_sub(line.width().max(usize::from(ground.is_some())));
        if ground.is_some() && left > 0 {
            self.sgr(Style { ground, ..Style::default() });
        }
        if ground.is_some() || beside {
            self.buf.extend(" ".repeat(left).bytes());
        }
        if ground.is_some() {
            self.buf.extend(b"\x1b[0m");
        }
        // After the last column of the terminal this would erase what is in it.
        if !beside && (self.edge > 0 || (left > 0 && ground.is_none())) {
            self.buf.extend(b"\x1b[K");
        }
    }

    fn paint_text(&mut self, line: &Line, ground: Option<Ink>) {
        // The bar takes the place of the first column, which is empty in a framed line.
        let mut taken = false;
        if let Some(bar) = line.frame {
            self.sgr(Style { ink: bar, ground, ..Style::default() });
            self.buf.extend(BAR.as_bytes());
            taken = true;
        }
        for span in &line.spans {
            let text = if std::mem::take(&mut taken) { span.text.strip_prefix(' ') } else { None };
            let text = text.unwrap_or(&span.text);
            let style = Style { ground: span.style.ground.or(ground.filter(|_| !span.style.block)), ..span.style };
            if style == Style::default() && text.trim().is_empty() {
                self.buf.extend(b"\x1b[0m");
            } else {
                self.sgr(style);
            }
            self.buf.extend(text.as_bytes());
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

/// Where the images of this run begin to count. Those of the last run are still in the window, and a terminal forgets an
/// image when another gets its number.
fn first_number() -> u32 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    (now.as_millis() % (1 << 31)) as u32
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
    use std::rc::Rc;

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
            self.screen.draw(&lines(done), lines(live), 0, cursor).unwrap();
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
    fn a_live_line_that_is_too_long_leaves_nothing_behind() {
        let mut r = Rig::new(6, 10);
        for second in ["1", "2", "3"] {
            r.draw(&[], &[second, "0123456789abc", "in"], (2, 0));
        }
        assert_eq!(r.shown(), ["3", "012345678…", "in"]);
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

    /// Otherwise a long conversation is seen to run past when the program ends.
    #[test]
    fn the_window_is_given_back_in_one_piece() {
        let mut r = Rig::new(8, 20);
        r.screen.graphics = Some(Graphics::Kitty);
        r.screen.window = Some(Window::new(8, false));
        let image = |i: usize| {
            let points = lines(&["▀▀▀▀", "▀▀▀▀"]);
            Rc::new(Thumbnail { columns: 4, rows: 2, png: vec![i as u8; 3], points }).lines()
        };
        let done: Vec<Line> = (0..SHARP + 3).flat_map(image).chain(lines(&["the end"])).collect();
        r.screen.draw(&done, lines(&["in"]), 1, (0, 0)).unwrap();
        r.screen.out.clear();

        r.screen.leave_window().unwrap();
        let out = String::from_utf8(std::mem::take(&mut r.screen.out)).unwrap();
        let whole = out.strip_prefix("\x1b[?2026h").and_then(|out| out.strip_suffix("\x1b[?2026l")).unwrap();
        assert!(!whole.contains("\x1b[?2026") && whole.contains("\x1b[?1049l"));
        assert_eq!(whole.matches("▀▀▀▀").count(), 2 * (SHARP + 3), "every image is there in points");
        let sent = |i: usize| whole.contains(&format!(";{}", emptiness_core::picture::base64(&[i as u8; 3])));
        assert_eq!((0..SHARP + 3).filter(|i| sent(*i)).collect::<Vec<_>>(), (3..SHARP + 3).collect::<Vec<_>>());
        assert!(r.screen.graphics.is_some(), "the next ones are shown again");
    }
}
