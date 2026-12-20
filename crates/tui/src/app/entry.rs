//! What has been printed since the person's last message, kept so that it can be printed again folded or unfolded.

use std::path::Path;
use std::time::Duration;

use emptiness_core::{Access, Finished, picture};

use crate::diff::Diff;
use crate::format::{indented, seconds, tenths, tilde};
use crate::highlight;
use crate::line::{Ink, Line, Picture, Style};
use crate::settings;

/// How many rows of changes are shown under a command that is folded.
const CHANGED_ROWS: usize = 12;
/// The same for a message of the person, who knows what they pasted.
const SAID_ROWS: usize = 20;

/// What is shown whole.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Unfolded {
    pub thoughts: bool,
    pub commands: bool,
}

impl Unfolded {
    /// As the person left it.
    pub fn saved() -> Self {
        let shown = |name| settings::get(name).as_deref() == Some("shown");
        Self { thoughts: shown("thoughts"), commands: shown("commands") }
    }

    pub fn save(self) {
        for (name, shown) in [("thoughts", self.thoughts), ("commands", self.commands)] {
            settings::set(name, if shown { "shown" } else { "folded" });
        }
    }
}

pub(super) enum Entry {
    /// The person said something new. What was printed before stays as it is from here on.
    Turn,
    Lines(Vec<Line>),
    /// What the person said.
    Said(String),
    /// Lines that are only seen when commands are shown whole.
    Details(Vec<Line>),
    /// Seen only unfolded.
    Thought {
        text: String,
        took: Duration,
        between_commands: bool,
    },
    /// Stands for the thoughts before an answer while they are folded.
    FoldedThoughts(Duration),
    Command(Finished, Vec<Diff>),
}

impl Entry {
    pub(super) fn lines(&self, unfolded: Unfolded, width: usize) -> Vec<Line> {
        match self {
            Self::Lines(lines) => lines.clone(),
            Self::Said(text) => {
                let lines = picture::shown(text).lines().flat_map(|l| indented(l, Ink::Full, width)).collect();
                let mut lines = if unfolded.commands { lines } else { shorten(lines, SAID_ROWS, width) };
                lines.extend(picture::named_in(text).iter().flat_map(|path| image_lines(path, width)));
                lines
            }
            Self::Thought { text, took, between_commands } if unfolded.thoughts => {
                let mut lines = vec![Line::new(), thought_head(*took)];
                let text = text.trim().lines();
                lines.extend(text.flat_map(|l| indented(l, Ink::Dim, width)));
                lines.extend(between_commands.then(Line::new));
                lines
            }
            Self::FoldedThoughts(took) if !unfolded.thoughts => {
                vec![Line::new(), thought_head(*took).and_right(Line::of("(CTRL+T) SHOW", Ink::Dim), width)]
            }
            Self::Details(lines) if unfolded.commands => lines.clone(),
            Self::Turn | Self::Details(_) | Self::Thought { .. } | Self::FoldedThoughts(_) => Vec::new(),
            Self::Command(done, diffs) => command_lines(done, diffs, unfolded.commands, width),
        }
    }
}

/// The time is not known in a session that was taken up again.
fn thought_head(took: Duration) -> Line {
    let time = if took.as_secs() == 0 { String::new() } else { format!("  {}", seconds(took)) };
    Line::of("○ THOUGHT", Ink::Mute).with(time, Ink::Dim)
}

fn command_lines(done: &Finished, diffs: &[Diff], whole: bool, width: usize) -> Vec<Line> {
    let mut right = Line::new();
    if !done.result.is_empty() {
        let style = if done.ok { Ink::Dim.into() } else { Style { bold: true, ..Style::default() } };
        let took = tenths(Duration::try_from_secs_f64(done.seconds).unwrap_or_default());
        right = Line::of(done.result.to_uppercase(), style).with(format!("  {took}"), Ink::Dim);
    }
    if let Some(access) = done.access {
        let mut allowed = Line::of(if access == Access::Full { "FULL ACCESS  " } else { "NETWORK  " }, Ink::Caution);
        allowed.append(right);
        right = allowed;
    }
    let head = if whole { whole_command } else { command_head };
    let mut lines = head(&done.command, &done.description, right, width);
    lines.extend(done.stopped.iter().map(|l| Line::of(format!("  {l}"), Ink::Dim).cut(width)));
    lines.extend(done.last.iter().map(|l| Line::of(format!("  {l}"), Ink::Mute).cut(width)));
    lines.extend(done.pictures.iter().flat_map(|path| image_lines(path, width)));
    let changes = diffs.iter().flat_map(|d| d.lines(width)).collect();
    lines.extend(if whole { changes } else { shorten(changes, CHANGED_ROWS, width) });
    lines
}

/// Where an image is, and below that the image itself.
fn image_lines(path: &Path, width: usize) -> [Line; 2] {
    let name = Line::of(format!("  {}", picture::label(path)), Ink::Mute);
    [name.with(format!("  {}", tilde(path)), Ink::Dim).cut(width), Line::new().with_picture(Picture::In(path.into()))]
}

/// The first `rows` of the lines, and how many there are after them.
fn shorten(mut lines: Vec<Line>, rows: usize, width: usize) -> Vec<Line> {
    if lines.len() > rows + 1 {
        let more = format!("  +{} LINES", lines.len() - rows);
        lines.truncate(rows);
        lines.push(Line::of(more, Ink::Dim).and_right(Line::of("(CTRL+O) SHOW", Ink::Dim), width));
    }
    lines
}

/// What a command is for, then the beginning of the command itself: it runs without asking, so it is always there to
/// see.
pub(super) fn command_head(command: &str, description: &str, right: Line, width: usize) -> Vec<Line> {
    let first = command.trim().lines().next().unwrap_or_default();
    let more = command.trim().lines().count().saturating_sub(1);
    let count = if more > 0 { format!("  +{more} LINES") } else { String::new() };
    let code = |mark: Line, ink, room: usize| {
        let mut line = mark;
        line.append(highlight::command(first, ink).pop().unwrap_or_default());
        line.cut(room.saturating_sub(count.len())).with(&count, Ink::Dim)
    };
    let mark = Line::of("↳ ", Ink::Dim);
    if description.trim().is_empty() {
        let room = width.saturating_sub(right.width() + 2);
        return vec![code(mark, Ink::Mute, room).and_right(right, width)];
    }
    let purpose = mark.with(description.trim(), Ink::Mute).and_right(right, width);
    vec![purpose, code(Line::of("  ", Ink::Full), Ink::Dim, width)]
}

fn whole_command(command: &str, description: &str, right: Line, width: usize) -> Vec<Line> {
    let mut code = highlight::command(command, Ink::Mute).into_iter();
    let mut head = Line::of("↳ ", Ink::Dim);
    if description.trim().is_empty() {
        head.append(code.next().unwrap_or_default());
    } else {
        head = head.with(description.trim(), Ink::Mute);
    }
    let indent = Line::of("  ", Ink::Full);
    std::iter::once(head.and_right(right, width)).chain(code.flat_map(|l| l.wrap(width, &indent, &indent))).collect()
}
