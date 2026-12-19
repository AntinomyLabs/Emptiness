//! What the agent is doing right now.

use std::path::PathBuf;
use std::time::Instant;

use emptiness_core::bash;

use super::print::command_lines;
use crate::format::{indented, seconds};
use crate::line::{Ink, Line};

/// How much of a thought is kept to show the end of it, in bytes.
const THOUGHT_BYTES: usize = 2000;
/// How many rows of a thought or of a command's output are shown.
const ROWS: usize = 3;

pub(super) struct Work {
    label: &'static str,
    /// The end of what the model is thinking. It is shown while it lasts and not printed.
    thought: String,
    since: Instant,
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
        Self { label: "THINKING", thought: String::new(), since: Instant::now(), running: None }
    }

    pub(super) fn set_label(&mut self, label: &'static str) {
        self.label = label;
        self.thought.clear();
    }

    pub(super) fn add_thought(&mut self, text: &str) {
        self.thought.push_str(text);
        let start = self.thought.floor_char_boundary(self.thought.len().saturating_sub(THOUGHT_BYTES));
        self.thought.drain(..start);
    }

    pub(super) fn lines(&self, width: usize) -> Vec<Line> {
        let stop = |since: Instant| Line::of(seconds(since.elapsed()), Ink::Mute).with("   (ESC) STOP", Ink::Dim);
        if let Some(run) = &self.running {
            let mut lines = command_lines(&run.command, &run.description, stop(run.since), width);
            let output = bash::last_lines(&run.output, ROWS);
            lines.extend(output.iter().map(|l| Line::of(format!("  {l}"), Ink::Mute).cut(width)));
            return lines;
        }
        // Full and empty in turn.
        let square = if self.since.elapsed().as_secs().is_multiple_of(2) { "■" } else { "□" };
        let mut lines =
            vec![Line::of(format!("{square} {}", self.label), Ink::Full).and_right(stop(self.since), width)];
        let thought = self.thought.lines().filter(|l| !l.trim().is_empty());
        let thought: Vec<Line> = thought.flat_map(|l| indented(l, Ink::Dim, width)).collect();
        lines.extend_from_slice(&thought[thought.len().saturating_sub(ROWS)..]);
        lines
    }
}
