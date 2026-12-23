//! The part of the screen that changes: the work under way, the input, and the line below it.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use emptiness_core::picture;

use super::entry::Entry;
use super::keys::KEYS;
use super::suggest::Suggest;
use super::{App, Block, MAX_LIST_ROWS, Opening};
use crate::format::{dollars, help, indent, short};
use crate::input::INDENT;
use crate::line::{Ink, Line, Picture};
use crate::opening::{STILL, circle};
use crate::thumbnail::{Place, Thumbnail};

/// How long the circle moves after the last key.
const ANIMATE_FOR: Duration = Duration::from_secs(120);

impl<W: Write> App<W> {
    /// When the screen should be drawn next. `None` while nothing moves: an idle program does no work at all.
    pub fn next_draw(&self) -> Option<Instant> {
        let wait = match &self.work {
            _ if self.dirty => 16,
            _ if self.drawn_context != self.agent.meter.context as f64 => 33,
            _ if self.files.busy() => 30,
            _ if self.is_animating() => 50,
            _ if self.question.is_some() => return None,
            Some(w) if w.running.is_some() => 250,
            Some(_) => 500,
            None => return None,
        };
        Some(self.last_draw + Duration::from_millis(wait))
    }

    pub fn draw(&mut self) -> io::Result<()> {
        self.move_meter();
        if let Some((stream, _)) = &mut self.stream {
            let settled = stream.settle(self.width);
            if !settled.is_empty() {
                self.put(settled);
            }
        }
        let mut done = Vec::new();
        for entry in std::mem::take(&mut self.pending) {
            if matches!(entry, Entry::Turn) {
                self.printed.clear();
                self.printed_rows = 0;
                self.screen.settle();
            }
            let lines = self.with_images(entry.lines(self.unfolded, self.width));
            self.printed_rows += lines.len();
            done.extend(lines);
            self.printed.push(entry);
        }
        self.update_suggestions();
        let (bottom, (mut row, mut column)) = self.bottom();
        let room = self.height.saturating_sub(bottom.len() + 1);
        let mut lines = self.top(room);
        row += lines.len();
        if let Some(asked) = self.question.as_ref().filter(|a| !a.is_secret()) {
            (row, column) = (lines.len().saturating_sub(asked.rows_below_choice()), 0);
        }
        lines.extend(bottom);
        self.screen.draw(&done, lines, (row, column))?;
        (self.dirty, self.last_draw) = (false, Instant::now());
        Ok(())
    }

    /// Puts the images in their places.
    fn with_images(&self, lines: Vec<Line>) -> Vec<Line> {
        let rows = |line: Line| match line.picture() {
            Some(Picture::In(file)) => self.image(file).map(Thumbnail::lines).unwrap_or_default(),
            _ => vec![line],
        };
        lines.into_iter().flat_map(rows).collect()
    }

    /// The image in a file that the model or the person named. Nothing is fetched from anywhere.
    fn image(&self, named: &Path) -> Option<Thumbnail> {
        let name = named.to_str()?.trim_start_matches("file://").replace("%20", " ");
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let file = match (name.strip_prefix("~/"), home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => self.agent.cwd.join(&name),
        };
        let size = crossterm::terminal::window_size().ok().filter(|s| s.columns > 0 && s.rows > 0);
        let character = size.map(|s| (u32::from(s.width / s.columns), u32::from(s.height / s.rows)));
        let (ground, sharp) = (self.screen.theme.ground(), self.screen.graphics.is_some());
        Thumbnail::of(&file, &Place { columns: self.width, rows: self.height, character, ground, sharp })
    }

    /// Brings the line that shows the context closer to where it belongs.
    fn move_meter(&mut self) {
        let target = self.agent.meter.context as f64;
        self.drawn_context += (target - self.drawn_context) * 0.3;
        if (target - self.drawn_context).abs() < self.agent.meter.window as f64 / self.width.max(1) as f64 / 4.0 {
            self.drawn_context = target;
        }
    }

    /// What is under way, or the first screen, in at most `room` rows.
    fn top(&self, room: usize) -> Vec<Line> {
        let mut lines = match &self.opening {
            Some(opening) => self.opening_lines(opening),
            None => self.activity(room),
        };
        if let Some((stream, _)) = &self.stream {
            // The end of the text stays in sight.
            let mut text = stream.tail(self.width);
            text.retain(|line| line.picture().is_none());
            text.drain(..text.len().saturating_sub(room.saturating_sub(lines.len())));
            text.append(&mut lines);
            lines = text;
        }
        if self.opening.is_some() {
            lines.drain(..lines.len().saturating_sub(room));
        }
        lines.truncate(room);
        lines
    }

    /// The input, or the list in its place, and the row and column of the cursor in it.
    fn bottom(&mut self) -> (Vec<Line>, (usize, usize)) {
        let mut lines = vec![Line::new(), self.rule()];
        let above = lines.len();
        // Two rows stay for what is above.
        let rows = |input: usize| self.height.saturating_sub(input + 6).clamp(1, MAX_LIST_ROWS);
        if let Some(picker) = &mut self.picker {
            let (list, (row, column)) = picker.view(self.width, rows(1));
            lines.extend(list);
            return (lines, (above + row, column));
        }
        let (input, (row, column)) = match &self.question {
            Some(asked) if asked.is_secret() => {
                let (line, column) = asked.secret_line(self.width);
                (vec![line], (0, column))
            }
            _ => {
                let placeholder = match self.work {
                    Some(_) => "Add a message while it works",
                    None => "Describe a task   / commands   @ files   ! run   ? keys",
                };
                self.input.view(self.width, placeholder)
            }
        };
        let rows = rows(input.len());
        lines.extend(input);
        lines.extend(self.footer(rows));
        (lines, (above + row, column))
    }

    fn is_animating(&self) -> bool {
        self.opening.is_some() && self.animated && self.focused && self.last_input.elapsed() < ANIMATE_FOR
    }

    /// The first screen, in the same height whatever stands below it, so that a menu does not change the picture.
    fn opening_lines(&self, opening: &Opening) -> Vec<Line> {
        let t = if self.animated { opening.since.elapsed().as_secs_f32() } else { STILL };
        let mut lines = vec![Line::new()];
        lines.extend(circle(self.width, self.height.saturating_sub(opening.text.len() + 8), t));
        if lines.len() > 1 {
            lines.push(Line::new());
        }
        lines.extend(opening.text.iter().cloned());
        lines
    }

    /// The line above the input is the context: the bright part is in use.
    fn rule(&self) -> Line {
        let used = (self.drawn_context / self.agent.meter.window as f64 * self.width as f64).ceil() as usize;
        let used = used.min(self.width);
        Line::of("─".repeat(used), Ink::Full).with("─".repeat(self.width - used), Ink::Rule)
    }

    fn footer(&mut self, rows: usize) -> Vec<Line> {
        if let Some(hint) = &self.hint {
            return vec![indent().with(hint, Ink::Full).cut(self.width)];
        }
        if self.show_keys {
            let keys = KEYS.iter().take(rows);
            let line = |k: &(&str, &str)| indent().with(format!("{:<14}", k.0), Ink::Full).with(k.1, Ink::Mute);
            return keys.map(|k| line(k).cut(self.width)).collect();
        }
        let enter = match self.suggesting {
            Suggest::Nothing => "",
            Suggest::Commands => "enter run   tab complete",
            Suggest::Files(_) => "enter insert",
            Suggest::Folders => "enter open",
        };
        if !enter.is_empty() {
            let (mut lines, _) = self.suggestions.view(self.width, rows);
            lines.push(help(enter, "esc close").cut(self.width));
            return lines;
        }
        let model = Line::of(self.agent.model.to_uppercase(), Ink::Mute)
            .with(format!(" / {}", self.agent.effort.to_uppercase()), Ink::Dim);
        let mut reach = self.agent.reach.clone();
        match self.agent.jobs.iter().filter(|job| job.is_running()).count() {
            0 => {}
            1 => reach = reach.with("   1 JOB", Ink::Mute),
            n => reach = reach.with(format!("   {n} JOBS"), Ink::Mute),
        }
        // In a narrow window the rest gives way: what commands may do is always there to read.
        let room = |right: &Line| self.width.saturating_sub(INDENT + reach.width() + right.width() + 5);
        let size = Line::of(short(self.agent.meter.context), Ink::Mute);
        let full = self.usage(size.clone().with(format!(" / {}", short(self.agent.meter.window)), Ink::Dim));
        let right = if model.width() <= room(&full) { full } else { self.usage(size) };
        let fits = INDENT + reach.width() + right.width() + 2 <= self.width;
        // The line above the input shows the size too.
        let right = if fits { right } else { self.usage(Line::new()) };
        let mut left = indent();
        if room(&right) > 5 {
            left.append(model.cut(room(&right)).with("   ", Ink::Dim));
        }
        left.append(reach);
        vec![left.and_right(right, self.width)]
    }

    /// The `size` of the context, how much of the last request came from the cache, and the cost.
    fn usage(&self, size: Line) -> Line {
        let rate = self.agent.meter.last.hit_rate();
        let cache = rate.map(|rate| Line::of("CACHE ", Ink::Dim).with(format!("{rate:.1}%"), Ink::Mute));
        let mut line = size;
        for part in cache.into_iter().chain([Line::of(dollars(self.agent.meter.cost), Ink::Mute)]) {
            if line.width() > 0 {
                line.push("   ", Ink::Dim.into());
            }
            line.append(part);
        }
        line
    }

    /// The question, or the work under way and the messages that wait for it.
    fn activity(&self, room: usize) -> Vec<Line> {
        if let Some(asked) = &self.question {
            let esc = if self.work.is_some() { "esc stop" } else { "esc cancel" };
            return asked.lines(self.width, room, esc);
        }
        let mut lines = Vec::new();
        let asked = self
            .asked
            .iter()
            .map(|q| Line::of("↳ ASKING  ", Ink::Dim).with(picture::shown(q), Ink::Mute).cut(self.width));
        let Some(work) = &self.work else {
            lines.extend((!self.asked.is_empty()).then(Line::new));
            lines.extend(asked);
            return lines;
        };
        // Commands stand close together.
        let joined = work.running.is_some() && self.last_block == Block::Command;
        if !joined && (self.stream.is_some() || self.last_block != Block::Nothing) {
            lines.push(Line::new());
        }
        lines.extend(work.lines(self.unfolded, self.width));
        for text in self.agent.inbox.waiting() {
            let text = picture::shown(&text);
            let next = Line::of("↳ NEXT  ", Ink::Dim).with(text.lines().next().unwrap_or_default(), Ink::Mute);
            lines.push(next.and_right(Line::of("(↑) EDIT", Ink::Dim), self.width));
        }
        lines.extend(asked);
        lines
    }
}
