//! What goes into the scrollback: messages, answers, commands, and what the program itself has to say.

use std::io::Write;
use std::time::Duration;

use emptiness_core::transcript::{Raw, role, text_of};
use serde_json::Value;

use super::entry::{Command, Entry, Unfolded};
use super::{App, Block};
use crate::format::indented;
use crate::line::{Ink, Line, Style};
use crate::markdown::Stream;

impl<W: Write> App<W> {
    pub fn print(&mut self, lines: impl IntoIterator<Item = Line>) {
        self.end_stream();
        self.start_block(Block::Other);
        self.put(lines);
        self.dirty = true;
    }

    /// Hands over lines that are finished.
    pub(super) fn put(&mut self, lines: impl IntoIterator<Item = Line>) {
        match self.pending.last_mut() {
            Some(Entry::Lines(last)) => last.extend(lines),
            _ => self.pending.push(Entry::Lines(lines.into_iter().collect())),
        }
    }

    pub(super) fn print_command(&mut self, command: Command) {
        self.start_block(Block::Command);
        self.pending.push(Entry::Command(command));
    }

    /// Prints a thought that is over, before something of the kind `next`.
    pub(super) fn print_thought(&mut self, text: String, took: Duration, next: Block) {
        self.end_stream();
        let between_commands = next == Block::Command && self.last_block == Block::Command;
        self.thought_for = Some(self.thought_for.unwrap_or_default() + took);
        self.pending.push(Entry::Thought { text, took, between_commands });
    }

    pub(super) fn end_thought(&mut self, next: Block) {
        if let Some((text, took)) = self.work.as_mut().and_then(|w| w.take_thought()) {
            self.print_thought(text, took, next);
        }
        if next == Block::Other
            && let Some(took) = self.thought_for.take()
        {
            self.pending.push(Entry::FoldedThoughts(took));
        }
    }

    /// Folds or unfolds, in what was printed since the person's last message and in everything to come.
    pub(super) fn unfold(&mut self, unfolded: Unfolded) {
        self.unfolded = unfolded;
        self.screen.replace(std::mem::take(&mut self.printed_rows));
        self.printed.append(&mut self.pending);
        self.pending = std::mem::take(&mut self.printed);
    }

    pub(super) fn start_block(&mut self, next: Block) {
        if let Some(opening) = self.opening.take() {
            self.put([Line::new()]);
            self.put(opening.text);
            self.last_block = Block::Other;
        }
        if self.last_block != Block::Nothing && !(self.last_block == Block::Command && next == Block::Command) {
            self.put([Line::new()]);
        }
        self.last_block = next;
    }

    /// Prints text under a label, as everything the program itself has to say.
    pub fn notice(&mut self, label: &str, text: &str) {
        let mut lines = vec![Line::of(format!("■ {}", label.to_uppercase()), Ink::Full)];
        for line in text.lines() {
            lines.extend(indented(line, Ink::Mute, self.width));
        }
        self.print(lines);
    }

    pub(super) fn print_user_message(&mut self, text: &str) {
        self.turns += 1;
        let number = Line::of(format!("({:02})", self.turns), Ink::Dim);
        let bold = Style { bold: true, ..Style::default() };
        let mut lines =
            vec![Line::of("─".repeat(self.width), Ink::Rule), Line::of("■ YOU", bold).and_right(number, self.width)];
        for line in text.trim_end().lines() {
            lines.extend(indented(line, Ink::Full, self.width));
        }
        self.print(lines);
    }

    pub(super) fn write_stream(&mut self, text: &str, update: bool) {
        if self.stream.as_ref().is_none_or(|s| s.1 != update) {
            // Nothing is printed for a piece that is only white space.
            if text.trim().is_empty() {
                return;
            }
            self.end_stream();
            if !update {
                self.end_thought(Block::Other);
            }
            self.start_block(Block::Other);
            self.stream = Some((Stream::new(if update { Ink::Mute } else { Ink::Full }), update));
        }
        if let Some((stream, _)) = &mut self.stream {
            stream.push(text);
        }
    }

    pub(super) fn end_stream(&mut self) {
        if let Some((mut stream, _)) = self.stream.take() {
            self.put(stream.finish(self.width));
        }
    }

    /// The last turns of a session that is taken up again.
    pub fn replay(&mut self, items: &[Raw]) {
        let said = |m: &Raw| {
            let text = text_of(m);
            let text = text.rsplit_once("</environment>").map_or(text.as_str(), |t| t.1).trim().to_string();
            (role(m) == "user" && !text.is_empty() && !text.starts_with("[harness]")).then_some(text)
        };
        let turns: Vec<usize> = (0..items.len()).filter(|&i| said(&items[i]).is_some()).collect();
        let from = turns[turns.len().saturating_sub(3)..].first().copied().unwrap_or(0);
        self.turns = turns.iter().filter(|&&i| i < from).count();
        for item in &items[from..] {
            if let Some(text) = said(item) {
                self.print_user_message(&text);
            } else if role(item) == "assistant" {
                let v: Value = serde_json::from_str(item.get()).unwrap_or_default();
                let blocks = || v["content"].as_array().into_iter().flatten();
                let text = text_of(item);
                let next = if text.trim().is_empty() { Block::Command } else { Block::Other };
                for thought in blocks().filter_map(|b| b["thinking"].as_str()).filter(|t| !t.trim().is_empty()) {
                    self.print_thought(thought.into(), Duration::ZERO, next);
                }
                self.write_stream(&text, false);
                self.end_stream();
                for call in blocks().filter(|b| b["type"] == "tool_use") {
                    let field = |name: &str| call["input"][name].as_str().unwrap_or_default().to_string();
                    let (text, description) = (field("command"), field("description"));
                    let (last, diffs) = (Vec::new(), Vec::new());
                    self.print_command(Command { text, description, right: Line::new(), last, diffs });
                }
            }
        }
    }
}
