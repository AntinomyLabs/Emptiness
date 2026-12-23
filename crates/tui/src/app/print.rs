//! What goes into the scrollback: messages, answers, commands, and what the program itself has to say.

use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;
use std::time::Duration;

use emptiness_core::agent::from_harness;
use emptiness_core::provider::Usage;
use emptiness_core::{Answer, Edit, Finished, Miss, Record, Remedy};

use super::entry::{Entry, OUTPUT_ROWS, Unfolded};
use super::work::Work;
use super::{App, Block, Fold, LookBack, Writing};
use crate::diff::Diff;
use crate::format::{advice, dollars, indented, names, seconds, short};
use crate::line::{Ink, Line, Style};
use crate::markdown::Stream;
use crate::motion;
use crate::tail::Tail;

/// How many of the person's own messages are named when the model removes them.
const MAX_FORGOTTEN: usize = 3;
/// How many entries can be opened by a click, the latest of all.
const MOST_FOLDS: usize = 5000;
/// A turn that was shorter needs no word on how long it took, unless there is a speed to tell.
const WORTH_A_LINE: Duration = Duration::from_secs(5);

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
        if let Some(work) = &mut self.work {
            work.commands += 1;
        }
        let diffs: Vec<Diff> = std::mem::take(&mut done.changes).iter().map(|c| Diff::of(c, &self.agent.cwd)).collect();
        let printed = done.output.as_deref().map(|file| Tail::of(file, OUTPUT_ROWS)).unwrap_or_default();
        let last = Tail { lines: std::mem::take(&mut done.last), ..Tail::default() };
        let tail = if printed.lines.is_empty() { last } else { printed };
        if !(tail.lines.is_empty() && diffs.is_empty() && done.pictures.is_empty()) {
            self.last_block = Block::Other;
        }
        self.pending.push(Entry::Command(Box::new(done), diffs, tail));
    }

    /// Prints a thought that is over, before something of the kind `next`. A command stands close below it.
    pub(super) fn print_thought(&mut self, text: String, took: Duration, next: Block) {
        self.end_stream();
        let apart = self.last_block != Block::Nothing;
        self.pending.push(Entry::Thought { text, took, apart });
        self.last_block = next;
    }

    pub(super) fn end_thought(&mut self, next: Block) {
        let Some(work) = &mut self.work else { return };
        if let Some((text, took)) = work.take_thought() {
            self.print_thought(text, took, next);
        }
    }

    /// Gives an entry that folds a number, under which it can be opened and closed.
    pub(super) fn keep_entry(&mut self, entry: Entry) -> Entry {
        if !entry.folds() {
            return entry;
        }
        self.last_fold += 1;
        self.folds.insert(self.last_fold, Fold { entry: Rc::new(entry), open: None, images: RefCell::default() });
        Entry::Kept(self.last_fold)
    }

    /// The rows of an entry as it is to be seen now.
    pub(super) fn rows_of(&self, entry: &Entry) -> Vec<Line> {
        let Entry::Kept(number) = entry else {
            return self.with_images(entry.lines(entry.is_open(self.unfolded), 0, self.width), &RefCell::default());
        };
        let Some(fold) = self.folds.get(number) else { return Vec::new() };
        let open = fold.open.unwrap_or_else(|| fold.entry.is_open(self.unfolded));
        let mut rows = self.with_images(fold.entry.lines(open, *number, self.width), &fold.images);
        rows.iter_mut().for_each(|row| row.entry = Some(*number));
        rows
    }

    /// Opens or closes one entry where it stands.
    pub(super) fn turn_over(&mut self, number: u32) {
        let unfolded = self.unfolded;
        let Some(fold) = self.folds.get_mut(&number) else { return };
        fold.open = Some(!fold.open.unwrap_or_else(|| fold.entry.is_open(unfolded)));
        let rows = self.rows_of(&Entry::Kept(number));
        let Some(window) = &mut self.screen.window else { return };
        let more = window.rewrite(number, rows);
        if self.printed.iter().any(|entry| matches!(entry, Entry::Kept(n) if *n == number)) {
            self.printed_rows = self.printed_rows.saturating_add_signed(more);
        }
    }

    /// The person said something new: what is in the window stays as it is from now on.
    pub(super) fn begin_message(&mut self) {
        self.pending.push(Entry::Turn);
        while self.folds.len() > MOST_FOLDS {
            self.folds.pop_first();
        }
    }

    /// Folds or unfolds, in what was printed since the person's last message and in everything to come.
    pub(super) fn unfold(&mut self, unfolded: Unfolded) {
        self.unfolded = unfolded;
        self.screen.replace(std::mem::take(&mut self.printed_rows));
        self.printed.append(&mut self.pending);
        self.pending = std::mem::take(&mut self.printed);
        // What was opened or closed by itself goes with the rest.
        for entry in &self.pending {
            if let Entry::Kept(number) = entry
                && let Some(fold) = self.folds.get_mut(number)
            {
                fold.open = None;
            }
        }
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
        let mut lines = vec![Line::of("■ ", Ink::Azure).with(label.to_uppercase(), Ink::Full)];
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
        self.end_stream();
        self.start_block(Block::Other);
        self.pending.push(Entry::Said(text.trim_end().into(), self.turns));
        self.dirty = true;
    }

    /// What a turn took, below its answer.
    pub(super) fn print_effort(&mut self, work: &Work) {
        let took = work.since.elapsed();
        let speed = work.speed.of_all();
        if work.quiet || (took < WORTH_A_LINE && speed.is_none()) {
            return;
        }
        let commands = match work.commands {
            0 => String::new(),
            1 => "   1 COMMAND".into(),
            n => format!("   {n} COMMANDS"),
        };
        let mut line = Line::of(format!("  {}{commands}   ", seconds(took)), Ink::Dim);
        if let Some(speed) = speed {
            line.append(speed.with("   ", Ink::Dim));
        }
        self.put([Line::new(), line.with(dollars(self.agent.meter.cost - work.cost), Ink::Dim)]);
    }

    /// Where things stand, for someone who comes back. If nobody wanted it, nobody has to know that there is none, and
    /// after the next turn it would be of the past.
    pub fn print_recap(&mut self, answer: &Answer, asked: &LookBack) {
        if asked.images != self.agent.images {
            return; // of another session
        }
        (self.agent.meter.cost, self.dirty) = (self.agent.meter.cost + answer.cost, true);
        if !asked.wanted && (answer.text.is_err() || self.work.is_some() || self.turns != asked.turn) {
            return;
        }
        if asked.wanted {
            self.hint = None;
        }
        let text = match &answer.text {
            Ok(text) => text,
            Err(why) => return self.notice("recap", why),
        };
        let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let line = Line::of("RECAP  ", Ink::Ochre).with(words, Ink::Mute);
        self.print(line.wrap(self.width, &Line::of("○ ", Ink::Ochre), &Line::of("  ", Ink::Full)));
    }

    pub(super) fn write_stream(&mut self, text: &str, update: bool) {
        if self.stream.as_ref().is_none_or(|s| s.update != update) {
            // Nothing is printed for a piece that is only white space.
            if text.trim().is_empty() {
                return;
            }
            self.end_stream();
            if !update {
                self.end_thought(Block::Other);
            }
            self.start_block(Block::Other);
            let stream = Stream::new(if update { Ink::Mute } else { Ink::Full });
            self.stream = Some(Writing { stream, update, coming: String::new() });
        }
        if let Some(writing) = &mut self.stream {
            writing.coming.push_str(text);
        }
    }

    /// Shows a little more of what has arrived.
    pub(super) fn write_on(&mut self) {
        let Some(writing) = &mut self.stream else { return };
        let end = if self.animated { motion::pace(&writing.coming) } else { writing.coming.len() };
        writing.stream.push(&writing.coming[..end]);
        writing.coming.drain(..end);
        let settled = writing.stream.settle(self.width);
        if !settled.is_empty() {
            self.put(settled);
        }
    }

    pub(super) fn end_stream(&mut self) {
        if let Some(mut writing) = self.stream.take() {
            writing.stream.push(&writing.coming);
            self.put(writing.stream.finish(self.width));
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
        let more = if edit.summary.is_some() || !edit.removed.is_empty() { "  ⋯" } else { "" };
        let line = Line::of(format!("○ {verb}  "), Style { ink: Ink::Ochre, bold: true, ..Style::default() })
            .with(format!("{} → {}", short(before as u64), short(after as u64)), Ink::Full)
            .with(format!("  {} → {} MESSAGES{more}", edit.messages_before, edit.messages_after), Ink::Dim)
            .and_right(Line::of(change, Ink::Full), self.width);
        let mut lines = vec![line];
        if !by_person {
            lines.extend(self.forgotten(edit));
        }
        let width = self.width;
        let summary = edit.summary.iter().flat_map(|text| indented(text, Ink::Mute, width));
        let removed = edit.removed.iter().map(|r| Line::of(format!("  − {r}"), Ink::Mute).cut(width));
        let more = summary.chain(removed).collect();
        self.end_stream();
        self.start_block(Block::Other);
        self.pending.push(Entry::More(lines, more));
        self.dirty = true;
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
        let mut lines = vec![Line::of("○ CACHE MISSED  ", Ink::Ochre).with(paid, Ink::Mute).cut(self.width)];
        lines.extend(indented(&miss.why, Ink::Dim, self.width));
        self.print(lines);
    }

    pub(super) fn print_refused_edit(&mut self, why: &str) {
        let mut lines = vec![Line::of("○ CONTEXT KEPT", Ink::Full).with("  the edit could not be used", Ink::Mute)];
        lines.extend(indented(why, Ink::Dim, self.width));
        self.print(lines);
    }

    pub(super) fn print_stopped(&mut self, why: &str, remedy: Option<Remedy>) {
        let mut lines = vec![Line::of(" STOPPED ", Style { ink: Ink::Removed, invert: true, ..Style::default() })];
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
        let lines: Vec<Line> =
            self.pending.iter().flat_map(|e| e.lines(e.is_open(self.unfolded), 0, self.width)).collect();
        self.screen.text(&lines)
    }
}
