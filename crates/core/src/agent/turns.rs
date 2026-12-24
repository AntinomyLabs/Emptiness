//! Keeps what a turn changes, so that the person can take it back: the context, and the files of the project.

use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::notes::listed;
use super::{Agent, By, Doing};
use crate::journal::Record;
use crate::message::{Raw, text_of};
use crate::session::Told;
use crate::undo::{Restored, Turn, Undo, turns};

/// Stands for files that a turn may have changed, and that nobody knows.
const UNKNOWN: &str = "some that cannot be named";

/// The context at some point, and what was true of it.
#[derive(Serialize, Deserialize)]
struct Kept {
    told: Told,
    messages: Vec<Raw>,
    /// The API had not accepted it yet.
    #[serde(default)]
    pending: bool,
}

impl Agent {
    /// A turn begins. It can be taken back as far as this can be kept.
    pub(super) async fn begin_turn(&mut self) -> io::Result<()> {
        let context = self.context()?;
        let context = self.aside(move |undo| undo.begin(&context)).await.flatten();
        let tool = self.transcript.is_empty().then(|| self.meta.told.tool.clone());
        self.log(Record::Began { context, tool });
        self.in_turn = true;
        self.is_doing(Doing::Next);
        Ok(())
    }

    /// Keeps the files `command` may change.
    pub(super) async fn keep_files(&mut self, command: &str) {
        let command = command.to_string();
        self.aside(move |undo| undo.cover(&command)).await;
    }

    /// The turn is over: what it changed can be taken back from now on.
    pub(super) async fn finish_turn(&mut self) {
        let records = self.aside(Undo::finish).await.unwrap_or_default();
        self.write_down(records);
    }

    fn write_down(&mut self, records: Vec<Record>) {
        records.into_iter().chain([Record::Ended]).for_each(|record| self.log(record));
        self.in_turn = false;
        self.is_doing(Doing::Nothing);
    }

    /// The program ends, maybe in the middle of a turn, whose commands are over by now. What it changed until then can be
    /// taken back like that of any other.
    pub fn leave_turn(&mut self) {
        // While `aside` was at work, what is known of the files is not here.
        if self.in_turn && !self.undo.git.as_os_str().is_empty() {
            let records = self.undo.finish();
            self.write_down(records);
        }
    }

    /// Looking at many files can take a moment, in which the interface goes on.
    async fn aside<T: Send + 'static>(&mut self, work: impl FnOnce(&mut Undo) -> T + Send + 'static) -> Option<T> {
        self.undo.git = self.sandbox.program("git"); // folders may have been added
        let mut undo = std::mem::take(&mut self.undo);
        let done = tokio::task::spawn_blocking(move || {
            let result = work(&mut undo);
            (undo, result)
        });
        let (undo, result) = done.await.ok()?;
        self.undo = undo;
        Some(result)
    }

    /// Takes back the last turn that was not taken back yet: what was said in it, and what it did to files. `None` when
    /// there is none.
    pub fn undo(&mut self) -> io::Result<Option<(Turn, Restored)>> {
        self.adopt_edit(By::Person)?;
        let Some(turn) = turns(&self.history()).0.pop() else { return Ok(None) };
        self.undo.git = self.sandbox.program("git");
        // Without it there would be no way back to the context of now.
        let now = turn.context.is_some().then(|| self.undo.keep(&self.context()?)).transpose()?;
        let restored = self.go_to(&turn, false)?;
        self.log(Record::Undone { files: restored.files.clone(), context: now });
        Ok(Some((turn, restored)))
    }

    /// Brings again what was taken back last.
    pub fn redo(&mut self) -> io::Result<Option<(Turn, Restored)>> {
        self.adopt_edit(By::Person)?;
        let Some(turn) = turns(&self.history()).1.pop() else { return Ok(None) };
        self.undo.git = self.sandbox.program("git");
        let restored = self.go_to(&turn, true)?;
        self.log(Record::Redone { files: restored.files.clone() });
        Ok(Some((turn, restored)))
    }

    /// Makes the files and the context as they were before a turn, or after it.
    fn go_to(&mut self, turn: &Turn, after: bool) -> io::Result<Restored> {
        let context = if after { &turn.context_after } else { &turn.context };
        // Read before anything is changed: without it, nothing should be.
        let kept = context.as_ref().map(|name| self.undo.kept(name)).transpose()?;
        let restored = match &turn.files {
            Some(files) => self.undo.restore(files, after)?,
            None => Restored::default(),
        };
        let names = |files: &[PathBuf]| -> Vec<String> { files.iter().map(|f| f.display().to_string()).collect() };
        if let Some(kept) = kept {
            // The model does not know of the turn any more, or knows of it again. These files do not fit to that.
            let mut stale = if after { Vec::new() } else { std::mem::take(&mut self.meta.told.stale) };
            let ran = self.meta.told.ran.clone();
            self.set_context(&kept)?;
            // What the person ran since then is not taken back. A turn that is brought back may know of it.
            let items = self.transcript.items();
            let new = ran.into_iter().filter(|ran| !(after && items.iter().any(|item| text_of(item) == *ran)));
            let new: Vec<String> = new.filter(|ran| !self.meta.told.ran.contains(ran)).collect();
            self.meta.told.ran.extend(new);
            stale.extend(self.meta.told.stale.drain(..).chain(names(&restored.kept)));
            stale.extend(turn.unkept.iter().filter(|_| !after).map(|_| UNKNOWN.to_string()));
            let fits = names(&restored.files);
            stale.retain(|file| !fits.contains(file));
            stale.sort();
            stale.dedup();
            self.meta.told.stale = stale;
        } else if !restored.files.is_empty() {
            let what = if after { "brought your changes back in" } else { "took back what you changed in" };
            self.note(&format!("the person {what}: {}", listed(names(&restored.files))));
        }
        self.goes_on_alone = false; // nothing begins now but what the person wants
        self.note_jobs();
        self.session.save(&self.meta)?;
        Ok(restored)
    }

    fn context(&self) -> io::Result<Vec<u8>> {
        let kept = Kept {
            told: self.meta.told.clone(),
            messages: self.transcript.items().to_vec(),
            pending: self.transcript.edit_pending(),
        };
        Ok(serde_json::to_vec(&kept)?)
    }

    /// Goes on with another context. What it begins with is in the cache still, as far as the two are the same.
    fn set_context(&mut self, kept: &[u8]) -> io::Result<()> {
        let Kept { mut told, messages, pending } = serde_json::from_slice(kept)?;
        if told.tool.is_null() {
            // From before it was kept: then it was the same.
            (told.tool, told.tool_heard) = (self.meta.told.tool.clone(), self.meta.told.tool_heard.clone());
        }
        self.ends.retain(|end| *end <= messages.len());
        (self.edited, self.cache_entry) = (pending, None);
        self.meta.told = told;
        self.transcript.replace(messages, pending)
    }
}
