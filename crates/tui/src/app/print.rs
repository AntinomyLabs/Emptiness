//! What goes into the scrollback: messages, answers, commands, and what the program itself has to say.

use std::io::Write;

use emptiness_core::transcript::{Raw, role, text_of};
use serde_json::Value;

use super::{App, Block};
use crate::format::indented;
use crate::line::{Ink, Line, Style};
use crate::markdown::Stream;

impl<W: Write> App<W> {
    pub fn print(&mut self, lines: impl IntoIterator<Item = Line>) {
        self.end_stream();
        self.start_block(Block::Other);
        self.pending.extend(lines);
        self.dirty = true;
    }

    pub(super) fn start_block(&mut self, next: Block) {
        if let Some(opening) = self.opening.take() {
            self.pending.push(Line::new());
            self.pending.extend(opening.text);
            self.last_block = Block::Other;
        }
        if self.last_block != Block::Nothing && !(self.last_block == Block::Command && next == Block::Command) {
            self.pending.push(Line::new());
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
            self.start_block(Block::Other);
            self.stream = Some((Stream::new(if update { Ink::Mute } else { Ink::Full }), update));
        }
        if let Some((stream, _)) = &mut self.stream {
            stream.push(text);
        }
    }

    pub(super) fn end_stream(&mut self) {
        if let Some((mut stream, _)) = self.stream.take() {
            self.pending.extend(stream.finish(self.width));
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
                self.write_stream(&text_of(item), false);
                self.end_stream();
                let v: Value = serde_json::from_str(item.get()).unwrap_or_default();
                for call in v["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "tool_use") {
                    let (command, description) = (&call["input"]["command"], &call["input"]["description"]);
                    self.start_block(Block::Command);
                    let lines = command_lines(
                        command.as_str().unwrap_or_default(),
                        description.as_str().unwrap_or_default(),
                        Line::new(),
                        self.width,
                    );
                    self.pending.extend(lines);
                }
            }
        }
    }
}

/// What a command is for, then the command itself: it runs without asking, so it is always there to see.
pub(super) fn command_lines(command: &str, description: &str, right: Line, width: usize) -> Vec<Line> {
    let mut lines = command.trim().lines();
    let first = lines.next().unwrap_or_default();
    let more = lines.count();
    let mut code = Line::of(first, Ink::Dim);
    if more > 0 {
        let count = format!("  +{more} LINES");
        code = code.cut(width.saturating_sub(count.len() + 2)).with(count, Ink::Dim);
    }
    if description.trim().is_empty() {
        return vec![Line::of("↳ ", Ink::Dim).with(first, Ink::Mute).and_right(right, width)];
    }
    let mut second = Line::of("  ", Ink::Full);
    second.append(code);
    vec![Line::of("↳ ", Ink::Dim).with(description.trim(), Ink::Mute).and_right(right, width), second.cut(width)]
}
