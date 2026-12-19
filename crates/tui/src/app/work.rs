//! What the agent is doing right now.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use emptiness_core::bash;

use super::entry::{Unfolded, command_head};
use crate::format::{indent, indented, seconds};
use crate::highlight;
use crate::line::{Ink, Line};

/// How many rows are shown of the output of a command, of one that is being written, and of a thought.
const OUTPUT_ROWS: usize = 3;
const WRITING_ROWS: usize = 8;
const THOUGHT_ROWS: usize = 12;
/// No more of a thought than this is laid out to show its end, in bytes.
const THOUGHT_TAIL: usize = 4000;

pub(super) struct Work {
    label: &'static str,
    since: Instant,
    /// When the request was sent whose thoughts these are.
    asked: Instant,
    thought: String,
    /// The command as far as it is written: its input, as JSON.
    pub(super) writing: String,
    pub(super) running: Option<Running>,
}

pub(super) struct Running {
    pub(super) command: String,
    pub(super) description: String,
    pub(super) output: PathBuf,
    pub(super) since: Instant,
}

impl Work {
    pub(super) fn new() -> Self {
        let now = Instant::now();
        let (thought, writing) = (String::new(), String::new());
        Self { label: "THINKING", since: now, asked: now, thought, writing, running: None }
    }

    pub(super) fn set_label(&mut self, label: &'static str) {
        self.label = label;
    }

    /// A new request. What is left of the last one belongs to a reply that failed.
    pub(super) fn start_over(&mut self, label: &'static str) {
        (self.label, self.asked) = (label, Instant::now());
        self.thought.clear();
        self.writing.clear();
    }

    pub(super) fn add_thought(&mut self, text: &str) {
        self.thought.push_str(text);
    }

    /// The thought, when there is one and it is over, and how long it took.
    pub(super) fn take_thought(&mut self) -> Option<(String, Duration)> {
        let thought = std::mem::take(&mut self.thought);
        (!thought.trim().is_empty()).then(|| (thought, self.asked.elapsed()))
    }

    pub(super) fn lines(&self, unfolded: Unfolded, width: usize) -> Vec<Line> {
        let stop = |since: Instant| Line::of(seconds(since.elapsed()), Ink::Mute).with("   (ESC) STOP", Ink::Dim);
        if let Some(run) = &self.running {
            let mut lines = command_head(&run.command, &run.description, stop(run.since), width);
            let output = bash::last_lines(&run.output, OUTPUT_ROWS);
            lines.extend(output.iter().map(|l| Line::of(format!("  {l}"), Ink::Mute).cut(width)));
            return lines;
        }
        // Full and empty in turn.
        let square = if self.since.elapsed().as_secs().is_multiple_of(2) { "■" } else { "□" };
        let mut head = Line::of(format!("{square} {}", self.label), Ink::Full);
        let mut lines = Vec::new();
        if !self.writing.is_empty() {
            let code = highlight::command(&bash::unfinished(&self.writing), Ink::Mute);
            let end = code.into_iter().rev().take(WRITING_ROWS).map(|line| {
                let mut whole = indent();
                whole.append(line);
                whole.cut(width)
            });
            lines.extend(end);
            lines.reverse();
        } else if !self.thought.is_empty() && unfolded.thoughts {
            let start = self.thought.floor_char_boundary(self.thought.len().saturating_sub(THOUGHT_TAIL));
            let text = self.thought[start..].lines().filter(|l| !l.trim().is_empty());
            lines.extend(text.flat_map(|l| indented(l, Ink::Dim, width)));
            lines.drain(..lines.len().saturating_sub(THOUGHT_ROWS));
        } else if !self.thought.is_empty() {
            head = head.with("   (CTRL+T) SHOW", Ink::Dim);
        }
        lines.insert(0, head.and_right(stop(self.since), width));
        lines
    }
}
