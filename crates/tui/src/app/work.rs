//! What the agent is doing right now.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use emptiness_core::bash;

use super::entry::{OUTPUT_ROWS, command_head, gist};
use super::speed::Speed;
use crate::format::{indent, indented, seconds};
use crate::line::{Click, Ink, Line};
use crate::tail::Tail;
use crate::{highlight, motion};

/// How many rows are shown of a command that is being written, and of a thought.
const WRITING_ROWS: usize = 8;
const THOUGHT_ROWS: usize = 12;
/// No more of a thought than this is laid out to show its end, in bytes.
const THOUGHT_TAIL: usize = 4000;
/// How often the output of a command is looked at.
const LOOK: Duration = Duration::from_millis(200);

pub(super) struct Work {
    /// `None` while it only thinks.
    label: Option<&'static str>,
    pub(super) since: Instant,
    /// When the request was sent whose thoughts these are.
    asked: Instant,
    /// When the first piece of the reply came.
    first: Option<Instant>,
    pub(super) speed: Speed,
    thought: String,
    /// The person opened or closed the thought under way, and with it those that follow in this turn. When it is over it
    /// is folded like the others.
    pub(super) open: Option<bool>,
    /// Another word for thinking each time.
    seed: usize,
    /// The command as far as it is written: its input, as JSON.
    pub(super) writing: String,
    pub(super) running: Option<Running>,
    /// How many commands have run, and what the session had cost before.
    pub(super) commands: usize,
    pub(super) cost: f64,
    /// Nothing is said about how long it took: the person ran a command themself.
    pub(super) quiet: bool,
}

pub(super) struct Running {
    pub(super) command: String,
    pub(super) description: String,
    pub(super) output: PathBuf,
    pub(super) since: Instant,
    /// The end of what it has printed, and when that was looked at.
    seen: Option<(Instant, Tail)>,
}

impl Running {
    pub(super) fn new(command: String, description: String, output: PathBuf) -> Self {
        Self { command, description, output, since: Instant::now(), seen: None }
    }
}

impl Work {
    pub(super) fn new(cost: f64) -> Self {
        let now = Instant::now();
        Self {
            label: None,
            since: now,
            asked: now,
            first: None,
            speed: Speed::default(),
            thought: String::new(),
            open: None,
            seed: motion::seed(),
            writing: String::new(),
            running: None,
            commands: 0,
            cost,
            quiet: false,
        }
    }

    pub(super) fn set_label(&mut self, label: &'static str) {
        self.label = Some(label);
    }

    /// A new request. What is left of the last one belongs to a reply that failed.
    pub(super) fn start_over(&mut self, label: Option<&'static str>) {
        (self.label, self.asked, self.seed) = (label, Instant::now(), motion::seed());
        self.first = None;
        self.thought.clear();
        self.writing.clear();
    }

    /// A piece of the reply is there.
    pub(super) fn hear(&mut self) {
        self.first.get_or_insert_with(Instant::now);
    }

    /// The reply is there, with so many tokens. `all_seen` says that its thoughts were among the pieces.
    pub(super) fn end_reply(&mut self, tokens: u64, all_seen: bool) {
        let written = self.first.take().filter(|_| all_seen).map(|first| first.elapsed());
        self.speed.count(tokens, written, self.asked.elapsed());
    }

    pub(super) fn add_thought(&mut self, text: &str) {
        self.thought.push_str(text);
    }

    /// The thought, when there is one and it is over, and how long it took.
    pub(super) fn take_thought(&mut self) -> Option<(String, Duration)> {
        let thought = std::mem::take(&mut self.thought);
        (!thought.trim().is_empty()).then(|| (thought, self.asked.elapsed()))
    }

    /// Looks at what the command has printed, if it is time to.
    pub(super) fn look(&mut self) {
        if let Some(run) = &mut self.running
            && run.seen.as_ref().is_none_or(|seen| seen.0.elapsed() >= LOOK)
        {
            run.seen = Some((Instant::now(), Tail::of(&run.output, OUTPUT_ROWS)));
        }
    }

    /// Its rows. `open` shows thoughts, and `moves` lets the circle turn.
    pub(super) fn lines(&self, open: bool, moves: bool, width: usize) -> Vec<Line> {
        let stop = |since: Instant| Line::of(seconds(since.elapsed()), Ink::Mute).with("   (ESC) STOP", Ink::Dim);
        // In step, whatever is under way.
        let time = self.since.elapsed();
        if let Some(run) = &self.running {
            let mark = if moves { motion::circle(time).with(" ", Ink::Full) } else { Line::of("↳ ", Ink::Ochre) };
            let mut lines = command_head(&run.command, &run.description, mark, stop(run.since), width);
            let printed = run.seen.iter().flat_map(|seen| &seen.1.lines);
            lines.extend(printed.map(|l| Line::of(format!("  {l}"), Ink::Mute).cut(width)));
            return lines;
        }
        let word = self.label.unwrap_or_else(|| motion::word(self.seed, self.asked.elapsed()));
        let head = if moves {
            let mut head = motion::circle(time).with(" ", Ink::Full);
            head.append(motion::lit(word, time));
            head
        } else {
            // Full and empty in turn.
            let square = if time.as_secs().is_multiple_of(2) { "■ " } else { "□ " };
            Line::of(square, Ink::Ochre).with(word, Ink::Full)
        };
        let mut right = self.speed.of_last().map(|speed| speed.with("   ", Ink::Dim)).unwrap_or_default();
        right.append(stop(self.since));
        let mut lines = vec![head.and_right(right, width)];
        if !self.writing.is_empty() {
            let code = highlight::command(&bash::unfinished(&self.writing), Ink::Mute);
            let first = code.len().saturating_sub(WRITING_ROWS);
            lines.extend(code.into_iter().skip(first).map(|line| {
                let mut whole = indent();
                whole.append(line);
                whole.cut(width)
            }));
        } else if !self.thought.trim().is_empty() {
            if self.open.unwrap_or(open) {
                let start = self.thought.floor_char_boundary(self.thought.len().saturating_sub(THOUGHT_TAIL));
                let text = self.thought[start..].lines().filter(|l| !l.trim().is_empty());
                let text: Vec<Line> = text.flat_map(|l| indented(l, Ink::Mute, width)).collect();
                let first = text.len().saturating_sub(THOUGHT_ROWS);
                lines.extend(text.into_iter().skip(first));
            } else if let Some(last) = self.thought.trim_end().rsplit('\n').next() {
                // How its last line begins: that stands still while the rest is written.
                let mut line = Line::of("  ", Ink::Full);
                line.append(gist(last));
                lines.push(line.cut(width));
            }
            lines.iter_mut().for_each(|line| line.click = Some(Click::Thinking));
        }
        lines
    }
}
