//! What goes into the scrollback: messages, answers, commands, and what the program itself has to say.

use std::io::Write;
use std::time::Duration;

use emptiness_core::agent::from_harness;
use emptiness_core::provider::Usage;
use emptiness_core::{Answer, Edit, Finished, Miss, Record, Remedy, picture};

use super::entry::{Entry, Unfolded};
use super::{App, Block};
use crate::diff::Diff;
use crate::format::{advice, dollars, indented, names, short};
use crate::line::{Ink, Line, Style};
use crate::markdown::Stream;

/// How many of the person's own messages are named when the model removes them.
const MAX_FORGOTTEN: usize = 3;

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

    pub(super) fn print_command(&mut self, mut done: Finished) {
        self.end_stream();
        self.start_block(Block::Command);
        let diffs = std::mem::take(&mut done.changes).iter().map(|c| Diff::of(c, &self.agent.cwd)).collect();
        self.pending.push(Entry::Command(done, diffs));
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

    /// The person said something new: what is in the window stays as it is from now on.
    pub(super) fn begin_message(&mut self) {
        self.pending.push(Entry::Turn);
        self.thought_for = None;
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

    /// What a turn begins with: the person's message, or news of a command that went on.
    pub(super) fn print_user_message(&mut self, text: &str) {
        if let Some(news) = from_harness(text) {
            return self.notice("a command is over", news);
        }
        self.turns += 1;
        let number = Line::of(format!("({:02})", self.turns), Ink::Dim);
        let bold = Style { bold: true, ..Style::default() };
        let rule = Line::of("─".repeat(self.width), Ink::Rule);
        self.print([rule, Line::of("■ YOU", bold).and_right(number, self.width)]);
        self.pending.push(Entry::Said(text.trim_end().into()));
    }

    /// The answer to a question on the side.
    pub(super) fn print_aside(&mut self, answer: &Answer) {
        let head =
            Line::of("○ BY THE WAY  ", Ink::Mute).with(picture::shown(&answer.question), Ink::Dim).cut(self.width);
        let mut lines = vec![head];
        match &answer.text {
            Ok(text) => {
                let mut stream = Stream::new(Ink::Mute);
                stream.push(text);
                lines.extend(stream.finish(self.width));
            }
            Err(why) => {
                lines.extend(indented(why, Ink::Dim, self.width));
                lines.extend(answer.remedy.map(advice).into_iter().flat_map(|a| indented(a, Ink::Dim, self.width)));
            }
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
        // They did not break into the text.
        for answer in std::mem::take(&mut self.answers) {
            self.print_aside(&answer);
        }
    }

    /// An edit of the context, and what it took out.
    pub(super) fn print_edit(&mut self, edit: &Edit, by_person: bool) {
        let (before, after) = (edit.tokens_before as f64, edit.tokens_after as f64);
        let verb = match (by_person, after <= before) {
            (true, _) => "EDITED BY YOU",
            _ if edit.summary.is_some() => "SUMMARIZED",
            _ if edit.forced => "SHORTENED",
            (_, true) => "EMPTIED",
            _ => "REWRITTEN",
        };
        let change = format!("{:+.0}%", (after - before) / before.max(1.0) * 100.0).replace('-', "−");
        let line = Line::of(format!("○ {verb}  "), Style { bold: true, ..Style::default() })
            .with(format!("{} → {}", short(before as u64), short(after as u64)), Ink::Full)
            .with(format!("  {} → {} MESSAGES", edit.messages_before, edit.messages_after), Ink::Dim)
            .and_right(Line::of(change, Ink::Full), self.width);
        let mut lines = vec![line];
        if !by_person {
            lines.extend(self.forgotten(edit));
        }
        self.print(lines);
        let width = self.width;
        let summary = edit.summary.iter().flat_map(|text| indented(text, Ink::Dim, width));
        let removed = edit.removed.iter().map(|r| Line::of(format!("  − {r}"), Ink::Mute).cut(width));
        self.pending.push(Entry::Details(summary.chain(removed).collect()));
    }

    /// What the person said and the model will not see again. A wish could be among it, so this is never folded.
    fn forgotten(&self, edit: &Edit) -> Vec<Line> {
        let said: Vec<&str> = edit.said().collect();
        let mut lines: Vec<Line> = said
            .iter()
            .take(MAX_FORGOTTEN)
            .map(|text| Line::of("  − YOU SAID  ", Ink::Caution).with(text, Ink::Mute).cut(self.width))
            .collect();
        if said.len() > MAX_FORGOTTEN {
            lines.push(Line::of(format!("  − {} MORE OF YOUR MESSAGES", said.len() - MAX_FORGOTTEN), Ink::Caution));
        }
        lines
    }

    /// Part of the context had to be paid in full, which nothing else on the screen explains.
    pub(super) fn print_miss(&mut self, miss: &Miss) {
        let paid = format!("{} TOKENS PAID IN FULL AGAIN, {}", short(miss.tokens), dollars(miss.cost));
        let mut lines = vec![Line::of("○ CACHE MISSED  ", Ink::Full).with(paid, Ink::Mute).cut(self.width)];
        lines.extend(indented(&miss.why, Ink::Dim, self.width));
        self.print(lines);
    }

    pub(super) fn print_refused_edit(&mut self, why: &str) {
        let mut lines = vec![Line::of("○ CONTEXT KEPT", Ink::Full).with("  the edit could not be used", Ink::Mute)];
        lines.extend(indented(why, Ink::Dim, self.width));
        self.print(lines);
    }

    pub(super) fn print_stopped(&mut self, why: &str, remedy: Option<Remedy>) {
        let mut lines = vec![Line::of(" STOPPED ", Style { invert: true, ..Style::default() })];
        lines.extend(why.lines().flat_map(|l| indented(l, Ink::Full, self.width)));
        lines.extend(remedy.map(advice).into_iter().flat_map(|a| indented(a, Ink::Mute, self.width)));
        self.print(lines);
    }

    /// Prints what happened in a session, from its last `turns` messages on.
    pub fn replay(&mut self, records: &[Record], turns: usize) {
        let messages: Vec<usize> =
            (0..records.len()).filter(|&i| matches!(records[i], Record::Message { .. })).collect();
        let earlier = messages.len().saturating_sub(turns);
        let from = if earlier > 0 { messages[earlier] } else { 0 };
        if earlier > 0 {
            self.print([Line::of(format!("○ {earlier} EARLIER MESSAGES"), Ink::Mute).with("   /history", Ink::Dim)]);
        }
        self.turns = earlier;
        for (i, record) in records.iter().enumerate().skip(from) {
            match record {
                Record::Message { text } => {
                    self.begin_message();
                    self.print_user_message(text);
                }
                Record::Thought { text, seconds } => {
                    let next = records[i + 1..].iter().find(|r| !matches!(r, Record::Round { .. }));
                    let next = if matches!(next, Some(Record::Command(_))) { Block::Command } else { Block::Other };
                    self.print_thought(text.clone(), Duration::try_from_secs_f64(*seconds).unwrap_or_default(), next);
                }
                Record::Update { text } => self.write_stream(text, true),
                Record::Answer { text } => self.write_stream(text, false),
                Record::Command(done) => self.print_command(done.clone()),
                Record::Edited { edit, by_person } => self.print_edit(edit, *by_person),
                Record::EditRefused { why } => self.print_refused_edit(why),
                Record::Round { round, usage, cost, .. } => self.print_request(&format!("round {round}"), usage, *cost),
                Record::Summary { usage, cost, .. } => self.print_request("summary", usage, *cost),
                Record::Missed(miss) => self.print_miss(miss),
                Record::Interrupted => self.print([Line::of("□ STOPPED", Ink::Mute)]),
                Record::Stopped { why, remedy } => self.print_stopped(why, *remedy),
                Record::Undone { files, .. } => {
                    self.notice("undo", format!("Taken back.\n{}", names(files)).trim_end())
                }
                Record::Redone { files } => self.notice("redo", format!("Brought back.\n{}", names(files)).trim_end()),
                Record::Began { .. }
                | Record::Note { .. }
                | Record::Retried { .. }
                | Record::Changed { .. }
                | Record::Unkept { .. }
                | Record::Ended => {}
            }
        }
        self.end_stream();
    }

    /// What an answered request took.
    fn print_request(&mut self, name: &str, usage: &Usage, cost: f64) {
        let cached = usage.hit_rate().unwrap_or_default();
        let text = format!("  {name}   {} context   {cached:.1}% cached   ${cost:.4}", short(usage.context()));
        self.end_stream();
        self.pending.push(Entry::Details(vec![Line::of(text, Ink::Dim).cut(self.width)]));
    }

    /// Everything that was to be printed, as text with colours.
    pub fn into_text(mut self) -> Vec<u8> {
        let lines: Vec<Line> = self.pending.iter().flat_map(|e| e.lines(self.unfolded, self.width)).collect();
        self.screen.text(&lines)
    }
}
