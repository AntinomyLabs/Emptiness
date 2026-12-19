//! Keeping the files of the project, so that the person can take back what a turn did to them.

use std::io;
use std::path::PathBuf;

use super::Agent;
use crate::journal::Record;
use crate::undo::{Restored, Turn, Undo, turns};

/// How many files the model is told about by name.
const NAMED: usize = 20;

impl Agent {
    /// Keeps what `command` may change.
    pub(super) async fn keep_files(&mut self, command: &str) {
        let command = command.to_string();
        self.undo.git = self.sandbox.program("git"); // folders may have been added
        self.aside(move |undo| undo.cover(&command)).await;
    }

    /// The turn is over: what it changed can be taken back from now on.
    pub(super) async fn finish_files(&mut self) {
        if let Some(record) = self.aside(Undo::finish).await.flatten() {
            self.log(record);
        }
    }

    /// Looking at many files can take a moment, in which the interface goes on.
    async fn aside<T: Send + 'static>(&mut self, work: impl FnOnce(&mut Undo) -> T + Send + 'static) -> Option<T> {
        let mut undo = std::mem::take(&mut self.undo);
        let done = tokio::task::spawn_blocking(move || {
            let result = work(&mut undo);
            (undo, result)
        });
        let (undo, result) = done.await.ok()?;
        self.undo = undo;
        Some(result)
    }

    /// Takes back what the last turn changed that was not taken back yet. `None` when there is none.
    pub fn undo(&mut self) -> io::Result<Option<(Turn, Restored)>> {
        let Some(turn) = turns(&self.history()).0.pop() else { return Ok(None) };
        let restored = self.undo.restore(&turn, false)?;
        self.log(Record::Undone { files: restored.files.clone() });
        self.note_files("took back what you changed in", &restored.files)?;
        Ok(Some((turn, restored)))
    }

    /// Brings again what was taken back last.
    pub fn redo(&mut self) -> io::Result<Option<(Turn, Restored)>> {
        let Some(turn) = turns(&self.history()).1.pop() else { return Ok(None) };
        let restored = self.undo.restore(&turn, true)?;
        self.log(Record::Redone { files: restored.files.clone() });
        self.note_files("brought your changes back in", &restored.files)?;
        Ok(Some((turn, restored)))
    }

    /// Why some files of this session could not be kept.
    pub fn undo_gap(&self) -> Option<String> {
        let recorded = |r: &Record| if let Record::Unkept { why } = r { Some(why.clone()) } else { None };
        self.undo.gap.clone().or_else(|| self.history().iter().rev().find_map(recorded))
    }

    /// The model hears of it with the next message.
    fn note_files(&mut self, what: &str, files: &[PathBuf]) -> io::Result<()> {
        if !files.is_empty() {
            let mut names: Vec<String> = files.iter().take(NAMED).map(|f| f.display().to_string()).collect();
            if files.len() > NAMED {
                names.push(format!("{} more", files.len() - NAMED));
            }
            self.meta.told.notes.push(format!("[harness] the person {what}: {}", names.join(", ")));
            self.session.save(&self.meta)?;
        }
        Ok(())
    }
}
