//! What has been printed since the person's last message, kept so that it can be printed again folded or unfolded.

use std::time::Duration;

use crate::diff::Diff;
use crate::format::{indented, seconds};
use crate::highlight;
use crate::line::{Ink, Line};
use crate::settings;

/// How many rows of changes are shown under a command that is folded.
const CHANGED_ROWS: usize = 12;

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
    Lines(Vec<Line>),
    /// Seen only unfolded.
    Thought {
        text: String,
        took: Duration,
        between_commands: bool,
    },
    /// Stands for the thoughts before an answer while they are folded.
    FoldedThoughts(Duration),
    Command(Command),
}

pub(super) struct Command {
    pub(super) text: String,
    pub(super) description: String,
    /// How it ended.
    pub(super) right: Line,
    /// The end of its output, when it failed.
    pub(super) last: Vec<String>,
    pub(super) diffs: Vec<Diff>,
}

impl Entry {
    pub(super) fn lines(&self, unfolded: Unfolded, width: usize) -> Vec<Line> {
        match self {
            Self::Lines(lines) => lines.clone(),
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
            Self::Thought { .. } | Self::FoldedThoughts(_) => Vec::new(),
            Self::Command(command) => command.lines(unfolded.commands, width),
        }
    }
}

/// The time is not known in a session that was taken up again.
fn thought_head(took: Duration) -> Line {
    let time = if took.as_secs() == 0 { String::new() } else { format!("  {}", seconds(took)) };
    Line::of("○ THOUGHT", Ink::Mute).with(time, Ink::Dim)
}

impl Command {
    fn lines(&self, whole: bool, width: usize) -> Vec<Line> {
        let mut lines = if whole {
            whole_command(&self.text, &self.description, self.right.clone(), width)
        } else {
            command_head(&self.text, &self.description, self.right.clone(), width)
        };
        lines.extend(self.last.iter().map(|l| Line::of(format!("  {l}"), Ink::Mute).cut(width)));
        let mut changes: Vec<Line> = self.diffs.iter().flat_map(|d| d.lines(width)).collect();
        if !whole && changes.len() > CHANGED_ROWS + 1 {
            let more = format!("  +{} LINES", changes.len() - CHANGED_ROWS);
            changes.truncate(CHANGED_ROWS);
            changes.push(Line::of(more, Ink::Dim).and_right(Line::of("(CTRL+O) SHOW", Ink::Dim), width));
        }
        lines.extend(changes);
        lines
    }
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
