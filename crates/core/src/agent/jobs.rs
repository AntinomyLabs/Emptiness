//! What commands leave running, and the part of localhost that is theirs.

use super::commands::looks_blocked;
use super::{Agent, Event};
use crate::bash::Output;
use crate::jobs::{Job, Process};
use crate::ports;
use crate::programs::kills_others;
use crate::sandbox::Mode;

impl Agent {
    /// What commands have left running and is still there.
    pub fn jobs(&mut self) -> &[Job] {
        self.meta.jobs.retain_mut(Job::look);
        &self.meta.jobs
    }

    /// The same as of the last look.
    pub fn jobs_seen(&self) -> &[Job] {
        &self.meta.jobs
    }

    /// What commands left running in another session goes on, and belongs to this one from now on.
    pub(super) fn take_jobs(&mut self, other: &mut Self) {
        for job in other.jobs() {
            if !self.jobs().contains(job) {
                self.meta.jobs.push(job.clone());
            }
        }
        self.note_jobs();
    }

    /// Tells the model what is running, where its context may not say so.
    pub(super) fn note_jobs(&mut self) {
        let running = self.running();
        if !running.is_empty() {
            self.note(&format!("earlier commands have left this running: {running}"));
        }
    }

    /// The running jobs by the numbers that end them, for the model. Empty when there are none.
    pub fn running(&mut self) -> String {
        self.jobs().iter().map(Job::named).collect::<Vec<_>>().join(", ")
    }

    /// The person ends something that commands left running. Returns what became of each.
    pub async fn stop_jobs(&mut self, ids: &[i32]) -> Vec<String> {
        let said = self.end_jobs(ids).await;
        self.long.retain(|long| !ids.contains(&long.running.session)); // no news for the model
        said
    }

    /// Ends processes that commands left running, and what those started. Returns what became of each.
    pub(super) async fn end_jobs(&mut self, ids: &[i32]) -> Vec<String> {
        let mut said = Vec::new();
        for id in ids {
            let mut jobs = self.jobs().to_vec();
            let found = jobs.iter_mut().find_map(|job| {
                let process = job.processes().iter().find(|p| p.id == *id)?.to_string();
                Some((job, process))
            });
            let Some((job, process)) = found else {
                said.push(format!("{id} is not running as a job"));
                continue;
            };
            job.stop(*id).await;
            said.push(format!("stopped {process}"));
        }
        self.show_jobs();
        said
    }

    /// Remembers what a command has left running. Returns a word about it for the model.
    pub(super) async fn remember_job(&mut self, command: &str, session: i32) -> Option<String> {
        let job = Job::left_by(command, session).await?;
        let named = job.named();
        self.meta.jobs.push(job);
        self.show_jobs();
        // The program may be killed before the round is over. The job goes on.
        let _ = self.session.save(&self.meta);
        Some(format!(
            "\n[still running: {named}. It goes on when you are done. Give bash its number as `wait` to wait for it, or as \
             `stop` to end it]"
        ))
    }

    /// A word for the model when a command in the sandbox was to end what an earlier one left running, and that goes on.
    /// Often nothing else says so: the command hides what `kill` prints.
    pub(super) fn spared(&mut self, command: &str, out: &Output) -> Option<String> {
        // On Linux commands do end each other's processes, but by numbers of their own, and the model is told others.
        let linux = cfg!(target_os = "linux");
        let refused = if linux { out.text.contains("No such process") } else { looks_blocked(&out.text) };
        let named = |p: &Process| command.split(|c: char| !c.is_ascii_digit()).any(|n| n.parse() == Ok(p.id));
        let tried = out.failed() && refused && command.contains("kill")
            || kills_others(command) && (!linux || self.jobs().iter().flat_map(Job::processes).any(named));
        let running = if tried { self.running() } else { String::new() };
        let why = if linux {
            "Commands number their processes apart from this computer, whose numbers these are. "
        } else {
            ""
        };
        (!running.is_empty()).then(|| {
            format!("\n[still running: {running}. {why}Only `stop` ends what an earlier command left running]")
        })
    }

    pub(super) fn show_jobs(&mut self) {
        let jobs = self.jobs().to_vec();
        self.emit(Event::Jobs(jobs));
    }

    /// Finds out where `command` may connect to on this computer.
    pub(super) async fn look_at_ports(&mut self, command: &str) {
        // Only Seatbelt opens ports one by one. On Linux a command has a localhost of its own.
        if cfg!(target_os = "macos") && self.sandbox.mode != Mode::Yolo && !self.sandbox.network {
            let own: Vec<i32> = self.jobs().iter().flat_map(Job::processes).map(|p| p.id).collect();
            let command = command.to_string();
            let ports = tokio::task::spawn_blocking(move || ports::for_command(&command, &own));
            self.sandbox.ports = ports.await.unwrap_or_default();
        }
    }
}
