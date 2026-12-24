//! What the harness tells the model, besides what commands print: at the beginning, after each round, and when something
//! has changed.

use std::time::Duration;

use super::Agent;
use crate::bash;
use crate::journal::Record;
use crate::message::{HARNESS, STATUS};

/// What every model is told at the beginning.
const ALONE: &str = include_str!("../prompt.md").trim_ascii_end();
/// What only concerns one that works for somebody who is there.
const PERSON: &str = include_str!("../person.md").trim_ascii_end();
pub(super) const PROMPT: &str =
    concat!(include_str!("../prompt.md"), "\n", include_str!("../person.md")).trim_ascii_end();
/// How many files the model is told about by name at once.
const NAMED: usize = 20;

impl Agent {
    pub(crate) fn instructions(&self) -> &'static str {
        if self.alone { ALONE } else { PROMPT }
    }

    pub(super) fn begin_with_instructions(&mut self) {
        let now = self.instructions();
        (self.meta.told.prompt, self.meta.told.instructions) = (now.into(), now.into());
        (self.meta.told.tool, self.meta.told.tool_heard) = (bash::spec(), bash::spec());
    }

    /// Tells the model what a newer version of the program says. At the beginning it would cost the whole cache.
    pub(super) fn note_instructions(&mut self) {
        let (now, tool, told) = (self.instructions(), bash::spec(), &mut self.meta.told);
        let mut old = now.to_string();
        // More than one needs who works alone does no harm.
        if told.instructions != PROMPT {
            old = std::mem::replace(&mut told.instructions, old);
        }
        if old == ALONE && !self.alone {
            told.notes.push(format!("{HARNESS}somebody is there to answer you from now on.\n{PERSON}"));
            old = now.into();
        }
        let heard = std::mem::replace(&mut told.tool_heard, tool.clone());
        if old != now || heard != tool {
            self.note(&newer_instructions(&format!("{old}\n{heard:#}"), &format!("{now}\n{tool:#}")));
        }
    }

    /// Where a change of the effort can be said inside the conversation it is, and what came before stays in the cache.
    pub(super) fn note_effort(&mut self) {
        let wanted = self.model.effort(&self.effort);
        if self.meta.told.effort.is_empty() || self.transcript.is_empty() {
            self.meta.told.effort = wanted.into();
        } else if self.model.effort_inside && self.transcript.effort().unwrap_or(self.first_effort().into()) != wanted {
            self.transcript.push_effort(wanted);
        }
    }

    /// The effort at the beginning of every request.
    pub(super) fn first_effort(&self) -> &str {
        self.model.effort(if self.model.effort_inside { &self.meta.told.effort } else { &self.effort })
    }

    /// Tells the model which files are not as its context says, after the person took turns back.
    pub(super) fn note_stale(&mut self) {
        let files = std::mem::take(&mut self.meta.told.stale);
        if !files.is_empty() {
            self.note(&format!("files that may no longer be as you know them: {}", listed(files)));
        }
    }

    /// Tells the model something along with the person's next message.
    pub fn note(&mut self, text: &str) {
        self.meta.told.notes.push(format!("{HARNESS}{text}"));
    }

    /// Tells the model about the sandbox again after something about it changed.
    pub(super) fn note_limits(&mut self) {
        let limits = self.sandbox.describe();
        if self.meta.told.limits != limits {
            self.note(&format!("sandbox: {limits}"));
            self.meta.told.limits = limits;
        }
    }

    /// Once a fifth of the time is left, the model hears it, so that the work is not cut off half done.
    pub(super) fn note_time(&mut self) {
        let Some((begun, limit)) = self.time else { return };
        let left = limit.saturating_sub(begun.elapsed());
        if !self.warned && left <= limit / 5 {
            self.warned = true;
            let (left, all) = (minutes(left), minutes(limit));
            self.note(&format!(
                "{left} of {all} minutes are left. What you have by then should work and be where it belongs."
            ));
        }
    }

    /// What the model is told after every round. What it has cost is for the person: the model can do nothing about it.
    /// How much more would fit is no reason to keep what is of no use, so that comes only when it gets tight.
    pub(super) fn status(&self, seconds: f64) -> String {
        let time = match self.time {
            Some((begun, limit)) => format!("{:.1} of {} min", begun.elapsed().as_secs_f64() / 60.0, minutes(limit)),
            None => format!("{:.1} min", seconds / 60.0),
        };
        format!("{STATUS}{} tokens | {time}", grouped(self.meta.told.context))
    }

    pub(super) fn flush_notes(&mut self) {
        if !self.meta.told.notes.is_empty() {
            let text = std::mem::take(&mut self.meta.told.notes).join("\n");
            self.transcript.push_note(&text, self.model.system_notes);
            self.log(Record::Note { text });
        }
    }
}

/// What changed in the instructions, or all of them where that is shorter.
fn newer_instructions(old: &str, new: &str) -> String {
    let diff = similar::TextDiff::from_lines(old, new).unified_diff().context_radius(0).to_string();
    if diff.len() < new.len() {
        format!(
            "this program is newer now. Its instructions differ from those you had so far as this diff \
             shows, with the line numbers of those:\n{diff}"
        )
    } else {
        format!("this program is newer now. In place of what it said at the beginning:\n{new}")
    }
}

/// Such as 15, or 1.7 where that is nearer.
pub fn minutes(time: Duration) -> String {
    let minutes = time.as_secs_f64() / 60.0;
    if (minutes - minutes.round()).abs() < 0.05 { format!("{minutes:.0}") } else { format!("{minutes:.1}") }
}

/// Names of files for the model, the first of them if there are many.
pub(super) fn listed(mut names: Vec<String>) -> String {
    if names.len() > NAMED {
        let more = format!("{} more", names.len() - NAMED);
        names.truncate(NAMED);
        names.push(more);
    }
    names.join(", ")
}

pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_program_says_only_what_changed_in_its_instructions() {
        assert!(PROMPT.starts_with(ALONE) && PROMPT.ends_with(PERSON));
        let old = PROMPT.replacen("Every round", "Each round", 1);
        let note = newer_instructions(&old, PROMPT);
        assert!(note.len() < PROMPT.len() / 2, "{note}");
        assert!(note.contains("\n-Each round") && note.contains("\n+Every round"), "{note}");
        assert!(
            newer_instructions("Old words.", PROMPT).ends_with(PROMPT),
            "a diff as long as all of it is not shorter"
        );
    }
}
