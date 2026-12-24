//! What has been printed, kept so that it can be printed again folded or unfolded.

use std::path::{Path, PathBuf};
use std::time::Duration;

use emptiness_core::{Access, Finished, picture};

use super::Block;
use crate::diff::Diff;
use crate::format::{indented, tenths, tilde};
use crate::highlight;
use crate::line::{Click, Ink, Line, Picture, Style};
use crate::settings;
use crate::tail::Tail;

/// How many rows are shown under a command that is folded: of what it printed, and of what it changed.
pub(super) const OUTPUT_ROWS: usize = 5;
const CHANGED_ROWS: usize = 12;
/// The same for one that is open. The file of the output has everything.
const OPEN_ROWS: usize = 500;
/// The same for a message of the person, who knows what they pasted.
const SAID_ROWS: usize = 20;

/// What is shown whole.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Unfolded {
    pub thoughts: bool,
    pub commands: bool,
}

impl Unfolded {
    /// Commands as the person left them. Thoughts are folded at first: they are long, and each can be opened by itself.
    pub fn saved() -> Self {
        Self { thoughts: false, commands: settings::get("commands").as_deref() == Some("shown") }
    }

    pub fn save(self) {
        settings::set("commands", if self.commands { "shown" } else { "folded" });
    }
}

pub(super) enum Entry {
    /// The person said something new. What was printed before stays as it is from here on.
    Turn,
    Lines(Vec<Line>),
    /// One of those below, which the app keeps under this number: it can be opened and closed by itself.
    Kept(u32),
    /// What the person said, and which of their messages it is.
    Said(String, usize),
    /// Lines that are only seen when commands are shown whole.
    Details(Vec<Line>),
    Thought {
        text: String,
        took: Duration,
        /// Whether an empty line comes before it.
        apart: bool,
    },
    Command(Box<Finished>, Vec<Diff>, Tail),
    /// Lines, and more of them for when it is open.
    More(Vec<Line>, Vec<Line>),
    /// Lines that are of no use any more once the person goes on, and what was printed before them.
    Passing(Vec<Line>, Block),
}

impl Entry {
    /// Whether it can change after it was printed: be opened, closed or taken away.
    pub(super) fn changes(&self) -> bool {
        match self {
            Self::More(_, more) => !more.is_empty(),
            _ => matches!(self, Self::Said(..) | Self::Thought { .. } | Self::Command(..) | Self::Passing(..)),
        }
    }

    /// Whether it is open where nothing was clicked.
    pub(super) fn is_open(&self, unfolded: Unfolded) -> bool {
        if matches!(self, Self::Thought { .. }) { unfolded.thoughts } else { unfolded.commands }
    }

    /// The images it shows, as they are named in it.
    pub(super) fn images(&self) -> Vec<PathBuf> {
        let named = |line: &Line| if let Some(Picture::In(file)) = line.picture() { Some(file.clone()) } else { None };
        match self {
            Self::Said(text, _) => picture::named_in(text),
            Self::Command(done, ..) => done.pictures.clone(),
            Self::Lines(lines) => lines.iter().filter_map(named).collect(),
            _ => Vec::new(),
        }
    }

    /// Its rows. A click on some of them opens or closes the entry with this number.
    pub(super) fn lines(&self, open: bool, number: u32, width: usize) -> Vec<Line> {
        let click = Click::Entry(number);
        match self {
            Self::Lines(lines) | Self::Passing(lines, _) => lines.clone(),
            Self::Details(lines) if open => lines.clone(),
            Self::Turn | Self::Kept(_) | Self::Details(_) => Vec::new(),
            Self::Said(text, number) => said_lines(text, *number, open, click, width),
            Self::Thought { text, took, apart } => {
                let mut lines: Vec<Line> = apart.then(Line::new).into_iter().collect();
                lines.extend(thought_lines(text, *took, open, click, width));
                lines
            }
            Self::Command(done, diffs, tail) => command_lines(done, diffs, tail, open, click, width),
            Self::More(lines, more) => {
                let lines = lines.iter().map(|line| line.clone().on_click(click));
                lines.chain(more.iter().filter(|_| open).cloned()).collect()
            }
        }
    }
}

/// A message of the person, on a ground of its own: this is where someone looks for when scrolling back.
fn said_lines(text: &str, number: usize, open: bool, click: Click, width: usize) -> Vec<Line> {
    let mut lines = vec![Line::new().and_right(Line::of(format!("({number:02})"), Ink::Dim), width.saturating_sub(1))];
    let text_lines = picture::shown(text).lines().flat_map(|l| indented(l, Ink::Full, width)).collect();
    lines.extend(if open { text_lines } else { shorten(text_lines, SAID_ROWS, click, width) });
    lines.push(Line::new());
    let mut lines: Vec<Line> = lines.into_iter().map(|line| line.framed(Ink::Azure)).collect();
    lines.extend(picture::named_in(text).iter().flat_map(|path| image_lines(path, width)));
    lines
}

/// The beginning of a thought in one row, or all of it.
fn thought_lines(text: &str, took: Duration, open: bool, click: Click, width: usize) -> Vec<Line> {
    let head = if open {
        Line::of("▾ THOUGHT", Ink::Lotus)
    } else {
        let mut line = Line::of("▸ ", Ink::Lotus);
        line.append(gist(text.trim().lines().next().unwrap_or_default()));
        line
    };
    let mut lines = vec![head.and_right(worth_saying(took).unwrap_or_default(), width).on_click(click)];
    if open {
        lines.extend(text.trim().lines().flat_map(|l| indented(l, Ink::Mute, width)));
    }
    lines
}

/// How long something took, unless that was no time at all or is not known.
fn worth_saying(took: Duration) -> Option<Line> {
    (took >= Duration::from_millis(50)).then(|| Line::of(tenths(took), Ink::Dim))
}

/// A line of a thought as it stands for the whole of it.
pub(super) fn gist(line: &str) -> Line {
    let line = line.trim().trim_matches(['*', '#', ' ']);
    Line::of(line, Ink::Mute)
}

fn command_lines(done: &Finished, diffs: &[Diff], tail: &Tail, open: bool, click: Click, width: usize) -> Vec<Line> {
    // What was allowed, how it ended if not well, and how long it took.
    let mut right = Vec::new();
    if let Some(access) = done.access {
        right.push(Line::of(if access == Access::Full { "FULL ACCESS" } else { "NETWORK" }, Ink::Caution));
    }
    if !done.result.is_empty() && done.result != "exit 0" {
        let failed = Style { ink: Ink::Removed, bold: true, ..Style::default() };
        right.push(Line::of(done.result.to_uppercase(), if done.ok { Ink::Dim.into() } else { failed }));
    }
    right.extend(worth_saying(Duration::try_from_secs_f64(done.seconds).unwrap_or_default()));
    let right = right.into_iter().reduce(|mut all, next| {
        all.push("  ", Ink::Dim.into());
        all.append(next);
        all
    });
    let right = right.unwrap_or_default();
    let mark = Line::of("↳ ", if done.ok { Ink::Jade } else { Ink::Removed });
    let head = if open { whole_command } else { command_head };
    let mut lines = head(&done.command, &done.description, mark, right, width);
    lines.iter_mut().for_each(|line| line.click = Some(click));
    lines.extend(done.stopped.iter().map(|l| Line::of(format!("  {l}"), Ink::Dim).cut(width)));
    let whole = open.then(|| done.output.as_deref().map(|file| Tail::of(file, OPEN_ROWS))).flatten();
    lines.extend(output_lines(whole.as_ref().filter(|t| !t.lines.is_empty()).unwrap_or(tail), click, width));
    lines.extend(done.pictures.iter().flat_map(|path| image_lines(path, width)));
    let changes = diffs.iter().flat_map(|d| d.lines(width)).collect();
    lines.extend(if open { changes } else { shorten(changes, CHANGED_ROWS, click, width) });
    lines
}

fn output_lines(tail: &Tail, click: Click, width: usize) -> Vec<Line> {
    let earlier = (tail.earlier > 0).then(|| {
        let lines = if tail.earlier == 1 { "LINE" } else { "LINES" };
        let count = format!("{}{}", tail.earlier, if tail.cut { "+" } else { "" });
        Line::of(format!("  ⋯ {count} EARLIER {lines}   (CTRL+O)"), Ink::Dim).cut(width).on_click(click)
    });
    earlier.into_iter().chain(tail.lines.iter().map(|l| Line::of(format!("  {l}"), Ink::Mute).cut(width))).collect()
}

/// Where an image is, and below that the image itself.
fn image_lines(path: &Path, width: usize) -> [Line; 2] {
    let name = Line::of(format!("  {}", picture::label(path)), Ink::Mute);
    [name.with(format!("  {}", tilde(path)), Ink::Dim).cut(width), Line::new().with_picture(Picture::In(path.into()))]
}

/// The first `rows` of the lines, and how many there are after them.
fn shorten(mut lines: Vec<Line>, rows: usize, click: Click, width: usize) -> Vec<Line> {
    if lines.len() > rows + 1 {
        let more = format!("  ⋯ {} MORE LINES   (CTRL+O)", lines.len() - rows);
        lines.truncate(rows);
        lines.push(Line::of(more, Ink::Dim).cut(width).on_click(click));
    }
    lines
}

/// What a command is for, behind `mark`, then the beginning of the command itself: it runs without asking, so it is
/// always there to see.
pub(super) fn command_head(command: &str, description: &str, mark: Line, right: Line, width: usize) -> Vec<Line> {
    let first = command.trim().lines().next().unwrap_or_default();
    let more = command.trim().lines().count().saturating_sub(1);
    let count = if more > 0 { format!("  +{more} LINES") } else { String::new() };
    let code = |mark: Line, ink, room: usize| {
        let mut line = mark;
        line.append(highlight::command(first, ink).pop().unwrap_or_default());
        line.cut(room.saturating_sub(count.len())).with(&count, Ink::Dim)
    };
    if description.trim().is_empty() {
        let room = width.saturating_sub(right.width() + 2);
        return vec![code(mark, Ink::Mute, room).and_right(right, width)];
    }
    let mut lines = vec![mark.with(description.trim(), PURPOSE).and_right(right, width)];
    // A call can be there only to end what an earlier one left running.
    if !first.is_empty() {
        lines.push(code(Line::of("  ", Ink::Full), Ink::Dim, width));
    }
    lines
}

/// Between what is said, which is brighter, and the rest.
const PURPOSE: Ink = Ink::Shade(228);

fn whole_command(command: &str, description: &str, mark: Line, right: Line, width: usize) -> Vec<Line> {
    let mut code = highlight::command(command, Ink::Mute).into_iter();
    let mut head = mark;
    if description.trim().is_empty() {
        head.append(code.next().unwrap_or_default());
    } else {
        head = head.with(description.trim(), PURPOSE);
    }
    let indent = Line::of("  ", Ink::Full);
    std::iter::once(head.and_right(right, width)).chain(code.flat_map(|l| l.wrap(width, &indent, &indent))).collect()
}
