//! The part of the screen that changes: the work under way, the input, and the line below it.

use std::cell::RefCell;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use emptiness_core::picture;

use super::entry::Entry;
use super::keys::KEYS;
use super::side::color_prompt;
use super::suggest::Suggest;
use super::{App, Block, MAX_LIST_ROWS, Opening};
use crate::format::{dollars, help, indent, short};
use crate::input::{INDENT, ROWS};
use crate::line::{Click, Ink, Line, Picture};
use crate::motion;
use crate::opening::{STILL, circle};
use crate::thumbnail::{MARGIN, Place, Thumbnail};

/// What is in the line above the input when the end is out of sight.
const LATEST: &str = " ↓ LATEST ";
/// A wait that is shorter is not worth a word.
const NOTICED: Duration = Duration::from_millis(100);
/// How long the circle moves after the last key.
const ANIMATE_FOR: Duration = Duration::from_secs(120);
/// Between two frames, after a key or a turn of the wheel, and while something moves by itself.
const FASTEST: Duration = Duration::from_millis(8);
const SMOOTH: Duration = Duration::from_millis(16);

impl<W: Write> App<W> {
    /// When the screen should be drawn next. `None` while nothing moves: an idle program does no work at all.
    pub fn next_draw(&self) -> Option<Instant> {
        let gliding = self.screen.window.as_ref().is_some_and(|w| w.is_gliding()) || self.side.is_gliding();
        let wait = match &self.work {
            _ if self.dirty || gliding => FASTEST,
            _ if self.stream.as_ref().is_some_and(|s| !s.coming.is_empty()) => SMOOTH,
            _ if self.drawn_context != self.agent.meter.context as f64 => SMOOTH,
            _ if self.side.open && self.side.is_writing() => SMOOTH,
            _ if self.side.open && self.side.is_at_it() && self.moves() => motion::FRAME,
            _ if self.files.busy() => Duration::from_millis(30),
            _ if self.is_animating() => Duration::from_millis(50),
            _ if self.question.is_some() => return self.hint_ends(),
            Some(_) if self.moves() => motion::FRAME,
            Some(w) if w.running.is_some() => Duration::from_millis(250),
            Some(_) => Duration::from_millis(500),
            None => return self.hint_ends(),
        };
        Some(self.last_draw + wait)
    }

    fn hint_ends(&self) -> Option<Instant> {
        self.hint.as_ref()?.1
    }

    /// Whether what is under way is shown moving: for someone who looks at it.
    fn moves(&self) -> bool {
        self.animated && self.focused
    }

    pub fn draw(&mut self) -> io::Result<()> {
        self.move_meter();
        self.write_on();
        if let Some(work) = &mut self.work {
            work.look();
        }
        self.hint.take_if(|hint| hint.1.is_some_and(|end| end <= Instant::now()));
        self.update_suggestions();
        if self.screen.window.is_none() && self.suggesting == Suggest::Commands {
            // It goes with the command. The list would push some of it out of the window, where it stays.
            self.clear();
        }
        let mut done = Vec::new();
        for entry in std::mem::take(&mut self.pending) {
            if matches!(entry, Entry::Turn) {
                self.printed.clear();
                self.printed_rows = 0;
                self.screen.settle();
            }
            let entry = self.keep_entry(entry);
            let lines = self.rows_of(&entry);
            self.printed_rows += lines.len();
            done.extend(lines);
            self.printed.push(entry);
        }
        let (mut bottom, (mut row, mut column)) = self.bottom();
        let room = self.height.saturating_sub(bottom.len() + 1);
        if let Some(asked) = &mut self.question {
            asked.in_sight = asked.fits(room);
            if !asked.in_sight {
                let way = match (self.height < self.size.1, self.side.focused) {
                    (true, true) => "esc closes the talk",
                    (true, false) => "tab, then esc closes the talk",
                    _ => "enlarge the window, or press esc",
                };
                bottom.pop();
                bottom.push(indent().with(format!("No room for the question: {way}"), Ink::Caution).cut(self.width));
            }
        }
        let mut lines = self.top(room);
        row += lines.len();
        if let Some(asked) = self.question.as_ref().filter(|a| !a.is_secret()) {
            (row, column) = (lines.len().saturating_sub(asked.rows_below_choice()), 0);
        }
        let pinned = bottom.len();
        lines.extend(bottom);
        if self.side.open {
            let waits = self.question.is_some() || self.picker.is_some();
            self.screen.pane = Some(self.side.pane(self.moves(), waits));
        }
        self.screen.draw(&done, lines, pinned, (row, column))?;
        if self.screen.window.is_none() {
            // What the live lines have pushed out does not come back when there are fewer again.
            self.printed_rows = self.printed_rows.min(self.size.1.saturating_sub(self.screen.live_rows()));
        }
        self.fetched.clear();
        (self.dirty, self.last_draw) = (false, Instant::now());
        Ok(())
    }

    /// Makes the images of all that is about to be printed, side by side. One after the other, a long session would take
    /// seconds to open. If it can be noticed all the same, it says how far that is.
    pub fn fetch_images(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        let mut files: Vec<PathBuf> =
            pending.iter().flat_map(Entry::images).filter_map(|named| self.file(&named)).collect();
        files.sort();
        files.dedup();
        let (since, place) = (Instant::now(), self.place());
        let images = Thumbnail::all(&files, &place, |done| {
            if since.elapsed() >= NOTICED && self.last_draw.elapsed() >= motion::FRAME {
                self.fetching = Some((since, format!("{done} / {} IMAGES", files.len())));
                let _ = self.draw(); // a terminal that is gone is noticed at the next drawing
            }
        });
        let there = files.into_iter().zip(images).map(|(file, image)| (file, image.map(Rc::new)));
        (self.fetched, self.fetching) = (there.collect(), None);
        (self.pending, self.dirty) = (pending, true);
    }

    /// Puts the images in their places. Those that were `made` before stay, if they still fit: it takes long to read one,
    /// and the file may have another in it by now.
    pub(super) fn with_images(&self, lines: Vec<Line>, made: &RefCell<Vec<Weak<Thumbnail>>>) -> Vec<Line> {
        let fits = |image: &Rc<Thumbnail>| image.columns + 2 * MARGIN <= self.width;
        let mut before = made.take().into_iter();
        let rows = |line: Line| match line.picture() {
            Some(Picture::In(file)) => {
                let same = before.next().and_then(|image| image.upgrade()).filter(fits);
                let image = same.or_else(|| self.image(file));
                made.borrow_mut().push(image.as_ref().map(Rc::downgrade).unwrap_or_default());
                image.map(Thumbnail::lines).unwrap_or_default()
            }
            _ => vec![line],
        };
        lines.into_iter().flat_map(rows).collect()
    }

    fn image(&self, named: &Path) -> Option<Rc<Thumbnail>> {
        let file = self.file(named)?;
        match self.fetched.get(&file) {
            Some(fetched) => fetched.clone(),
            None => Thumbnail::of(&file, &self.place()).map(Rc::new),
        }
    }

    /// The file that the model or the person named. Nothing is fetched from anywhere.
    fn file(&self, named: &Path) -> Option<PathBuf> {
        let name = named.to_str()?.trim_start_matches("file://").replace("%20", " ");
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Some(match (name.strip_prefix("~/"), home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => self.agent.cwd.join(&name),
        })
    }

    /// Where images go.
    fn place(&self) -> Place {
        let size = crossterm::terminal::window_size().ok().filter(|s| s.columns > 0 && s.rows > 0);
        let character = size.map(|s| (u32::from(s.width / s.columns), u32::from(s.height / s.rows)));
        let (ground, sharp) = (self.screen.theme.ground(), self.screen.graphics.is_some());
        Place { columns: self.width, rows: self.height, character, ground, sharp }
    }

    /// Brings the line that shows the context closer to where it belongs.
    fn move_meter(&mut self) {
        let target = self.agent.meter.context as f64;
        self.drawn_context += (target - self.drawn_context) * 0.2;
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
        if let Some(writing) = &self.stream {
            // The end of the text stays in sight.
            let mut text = writing.stream.tail(self.width);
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
        let taken = 6 + usize::from(self.side.is_roomy);
        let rows = |input: usize| self.height.saturating_sub(input + taken).clamp(1, MAX_LIST_ROWS);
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
                // Tab goes to the talk on the side while there is one.
                let take_it = if self.side.open { "   (→)" } else { "   (TAB)" };
                let room = self.width.saturating_sub(INDENT + take_it.chars().count());
                let placeholder = match (&self.work, self.guessed()) {
                    (Some(_), _) => "Add a message while it works".into(),
                    (None, Some(guess)) => Line::of(guess, Ink::Dim).cut(room).text() + take_it,
                    (None, None) => "Describe a task   / commands   @ files   ! run   ? keys".into(),
                };
                // A question needs the room, and in a low terminal the line above it and the one below stay in sight.
                let most = if self.question.is_some() { 1 } else { ROWS.min(self.height.saturating_sub(4)).max(1) };
                let (mut input, at) = self.input.view(self.width, most, &placeholder);
                if self.side.focused {
                    color_prompt(&mut input, Ink::Dim);
                }
                (input, at)
            }
        };
        let rows = rows(input.len());
        lines.extend(input);
        lines.extend(self.side.is_roomy.then(Line::new));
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

    /// The line above the input is the context: the bright part is in use. Its colour says how much that is. When the end
    /// is out of sight, the way back is in it.
    fn rule(&self) -> Line {
        let share = self.drawn_context / self.agent.meter.window as f64;
        let used = ((share * self.width as f64).ceil() as usize).min(self.width);
        let ink = match share {
            0.9.. => Ink::Removed,
            0.5.. => Ink::Ochre,
            _ => Ink::Azure,
        };
        let line = Line::of("─".repeat(used), ink).with("─".repeat(self.width - used), Ink::Rule);
        if !self.screen.window.as_ref().is_some_and(|w| w.is_away()) || self.width < LATEST.len() + 4 {
            return line;
        }
        let room = self.width - LATEST.chars().count() - 2;
        let mut whole = line.part(0, room).with(LATEST, Ink::Azure);
        whole.append(line.part(self.width - 2, self.width));
        whole.on_click(Click::Latest)
    }

    fn footer(&mut self, rows: usize) -> Vec<Line> {
        if let Some((hint, ends)) = &self.hint {
            return vec![indent().with(hint, if ends.is_some() { Ink::Jade } else { Ink::Full }).cut(self.width)];
        }
        if self.show_keys {
            let keys = KEYS.iter().take(rows);
            let line = |k: &(&str, &str)| indent().with(format!("{:<14}", k.0), Ink::Azure).with(k.1, Ink::Mute);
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
        // The maker, which gateways put before the name, would look like the provider.
        let name = self.agent.model.rsplit('/').next().unwrap_or_default().to_uppercase();
        let model = Line::of(name, Ink::Azure).with(format!(" / {}", self.agent.effort.to_uppercase()), Ink::Dim);
        let via = if self.names_provider { format!("  VIA {}", self.agent.provider.to_uppercase()) } else { "".into() };
        let whole = model.clone().with(via, Ink::Dim);
        let mut reach = self.agent.reach.clone();
        match self.agent.jobs.iter().filter(|job| job.is_running()).count() {
            0 => {}
            1 => reach = reach.with("   1 JOB", Ink::Ochre),
            n => reach = reach.with(format!("   {n} JOBS"), Ink::Ochre),
        }
        // In a narrow window the rest gives way: what commands may do is always there to read.
        let room = |right: &Line| self.width.saturating_sub(INDENT + reach.width() + right.width() + 5);
        let size = Line::of(short(self.agent.meter.context), Ink::Mute);
        let full = self.usage(size.clone().with(format!(" / {}", short(self.agent.meter.window)), Ink::Dim));
        let less = self.usage(size);
        let choices = [(&whole, &full), (&whole, &less), (&model, &full)];
        let best = choices.into_iter().find(|(model, right)| model.width() <= room(right));
        let (model, right) = best.unwrap_or((&model, &less));
        let (model, right) = (model.clone(), right.clone());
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
        let ink = |rate: f64| if rate >= 50.0 { Ink::Jade } else { Ink::Mute };
        let cache = rate.map(|rate| Line::of("CACHE ", Ink::Dim).with(format!("{rate:.1}%"), ink(rate)));
        let mut line = size;
        for part in cache.into_iter().chain([Line::of(dollars(self.agent.meter.cost), Ink::Ochre)]) {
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
            return asked.lines(self.width, room, (!self.side.focused).then_some(esc));
        }
        let mut lines = Vec::new();
        if let Some((since, how_far)) = &self.fetching {
            let word = "OPENING THE SESSION";
            let head = if self.moves() {
                let mut head = motion::circle(since.elapsed()).with(" ", Ink::Full);
                head.append(motion::lit(word, since.elapsed()));
                head
            } else {
                Line::of("■ ", Ink::Ochre).with(word, Ink::Full)
            };
            return vec![head.and_right(Line::of(how_far, Ink::Mute), self.width)];
        }
        let Some(work) = &self.work else { return lines };
        // Commands stand close together.
        let joined = work.running.is_some() && self.last_block == Block::Command;
        if !joined && (self.stream.is_some() || self.last_block != Block::Nothing) {
            lines.push(Line::new());
        }
        lines.extend(work.lines(self.unfolded.thoughts, self.moves(), self.width));
        for text in self.agent.inbox.waiting() {
            let text = picture::shown(&text);
            let next = Line::of("↳ NEXT  ", Ink::Azure).with(text.lines().next().unwrap_or_default(), Ink::Mute);
            lines.push(next.and_right(Line::of("(↑) EDIT", Ink::Dim), self.width));
        }
        lines
    }
}
