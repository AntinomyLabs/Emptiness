//! Commands that take longer than a call waits for them. They go on, and the model hears how they end.

use std::future::pending;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::time::sleep;

use super::commands::{Outcome, for_model};
use super::jobs::waiting_for;
use super::{Agent, Event, Inbox};
use crate::bash::{Input, Running, Waited};
use crate::jobs::Job;
use crate::journal::{Finished, Record};
use crate::message::{ENDED, HARNESS};

const INTERRUPTED: &str = "[the person interrupted you while you waited; what you waited for goes on]";
/// How long a command runs at least before the person's next message gets ahead of it. Most are over by then.
const AT_LEAST: Duration = Duration::from_secs(5);
/// How often something is looked at whose change nobody reports.
const LOOK_EVERY: Duration = Duration::from_millis(200);

pub(super) struct Long {
    pub command: String,
    pub running: Running,
}

impl Agent {
    /// Waits for something that commands left running, named by the number of any process in it.
    pub(super) async fn wait_for(&mut self, id: i32, input: &Input) -> Outcome {
        let (description, patience) = (&*input.description, self.patience(input));
        let job = self.jobs().iter().find(|job| job.processes().iter().any(|p| p.id == id)).cloned();
        let session = job.as_ref().map_or(id, Job::session);
        let long = self.long.iter().position(|long| long.running.session == session).map(|at| self.long.remove(at));
        let begun = Instant::now();
        let outcome = match (long, job) {
            (Some(long), _) => {
                self.show_waiting(&long.command, description, &long.running.output);
                self.wait_for_command(id, long, description, patience).await
            }
            (None, Some(job)) => {
                self.show_waiting(&job.command, description, Path::new(""));
                let (outcome, result) = self.wait_for_job(id, &job, patience).await;
                self.show_waited(id, &job.command, description, result, begun.elapsed(), None);
                outcome
            }
            (None, None) => Outcome::Ran(format!("[{id} is not running any more]"), Vec::new()),
        };
        self.show_jobs();
        outcome
    }

    async fn wait_for_command(&mut self, id: i32, long: Long, description: &str, patience: Duration) -> Outcome {
        let Long { command, running } = long;
        let (output, begun) = (running.output.clone(), Instant::now());
        let (cancel, enough) = (self.cancel.clone(), enough(patience, self.inbox.clone()));
        let (searches, session, refused) = (self.searches.clone(), self.session.dir.clone(), self.no_search(None));
        let waiting = searches.during(&session, refused, running.wait(enough, &cancel));
        let (outcome, result) = match self.keeping_cache(waiting).await {
            Ok(Waited::Cancelled(running)) => {
                self.long.push(Long { command: command.clone(), running });
                (Outcome::Stopped(INTERRUPTED.into()), "stopped".into())
            }
            Ok(Waited::For(mut out)) => {
                let result = out.result();
                match out.rest.take() {
                    Some(running) => {
                        self.long.push(Long { command: command.clone(), running });
                        (Outcome::GoesOn(out.text + &self.meanwhile(out.session)), result)
                    }
                    None => {
                        let left = self.remember_job(&command, out.session).await;
                        (Outcome::Ran(out.text + &left.unwrap_or_default(), Vec::new()), result)
                    }
                }
            }
            Err(e) => (Outcome::NotRun(format!("[{id} could not be waited for: {e}]")), "unknown".into()),
        };
        self.show_waited(id, &command, description, &result, begun.elapsed(), Some(output));
        outcome
    }

    /// What the model does best while a command goes on. Some start it a second time, or look at it every few seconds.
    pub(super) fn meanwhile(&self, id: i32) -> String {
        let idle = match self.alone {
            true => format!("call bash with {}", waiting_for(id)), // it would be ended with the turn
            false => "end your turn: you go on by yourself then".into(),
        };
        // In the line that says that it goes on: only the last one stays when an old output is taken out.
        format!(
            " [Do not start it again, nor look at it again and again: you get the rest when it is over. Do meanwhile \
             what does not need it. With nothing left to do, {idle}. One that hangs is never over: call bash with \
             \"stop\": [{id}] to end it]"
        )
    }

    /// One that was detached prints to a file of its own, and its exit code is lost.
    async fn wait_for_job(&mut self, id: i32, job: &Job, patience: Duration) -> (Outcome, &'static str) {
        let (cancel, enough) = (self.cancel.clone(), enough(patience, self.inbox.clone()));
        let over = async {
            while job.is_running() {
                sleep(LOOK_EVERY).await;
            }
        };
        let not_yet = format!("[{id} is not over yet, and goes on. Call bash with {} to wait on]", waiting_for(id));
        let waiting = async {
            tokio::select! {
                biased;
                _ = over => (Outcome::Ran(format!("[{id} has ended]"), Vec::new()), "over"),
                _ = cancel.cancelled() => (Outcome::Stopped(INTERRUPTED.into()), "stopped"),
                _ = enough => (Outcome::GoesOn(not_yet), "running"),
            }
        };
        self.keeping_cache(waiting).await
    }

    /// Resolves when something has ended that went on after the model's last reply, with the words that begin the next
    /// turn. Not after a turn that the person stopped, or that failed: then they go on when they want to.
    pub async fn next_end(&self) -> String {
        if !self.goes_on_alone {
            return pending().await;
        }
        loop {
            let long = self.long.iter().find(|long| long.running.is_over());
            let long = long.map(|long| (long.running.session, &long.command));
            let is_long = |job: &&Job| self.long.iter().any(|long| long.running.session == job.session());
            let job = self.jobs_seen().iter().filter(|job| !is_long(job)).find(|job| !job.is_running());
            if let Some((id, command)) = long.or(job.map(|job| (job.number(), &job.command))) {
                return format!("{HARNESS}{id} has ended: {}", first_line(command));
            }
            sleep(LOOK_EVERY).await;
        }
    }

    /// What the model has not been told yet about commands that have ended since.
    pub(super) async fn ended_meanwhile(&mut self) -> Option<String> {
        let mut news = Vec::new();
        while let Some(at) = self.long.iter().position(|long| long.running.is_over()) {
            let Long { command, running } = self.long.remove(at);
            let (id, file) = (running.session, for_model(&running.output));
            if let Ok(Waited::For(out)) = running.wait(pending(), &self.cancel).await {
                let (left, line) = (self.remember_job(&command, id).await.unwrap_or_default(), first_line(&command));
                news.push(format!("{ENDED}{id} (all of it in {file}), which has ended: {line}\n{}{left}", out.text));
            }
        }
        if !news.is_empty() {
            self.show_jobs();
        }
        (!news.is_empty()).then(|| news.join("\n\n"))
    }

    fn show_waiting(&self, command: &str, description: &str, output: &Path) {
        let (command, description) = (command.into(), description.into());
        self.emit(Event::Started { command, description, output: output.into() });
    }

    fn show_waited(
        &self,
        id: i32,
        command: &str,
        description: &str,
        result: &str,
        waited: Duration,
        output: Option<PathBuf>,
    ) {
        let done = Finished {
            call: self.call.clone(),
            command: format!("wait {id} # {}", first_line(command)),
            description: description.into(),
            result: result.into(),
            ok: matches!(result, "exit 0" | "running" | "over"),
            seconds: waited.as_secs_f64(),
            output,
            ..Finished::default()
        };
        self.log(Record::Command(done.clone()));
        self.emit(Event::Finished(done));
    }
}

fn first_line(command: &str) -> &str {
    command.trim().lines().next().unwrap_or_default()
}

/// Until a call returns although its command goes on: it took long, or the person has something to say.
pub(super) async fn enough(patience: Duration, inbox: Inbox) {
    let said = async {
        sleep(AT_LEAST.min(patience)).await;
        while inbox.is_empty() {
            sleep(LOOK_EVERY).await;
        }
    };
    tokio::select! {
        _ = sleep(patience) => {}
        _ = said => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn the_person_gets_ahead_of_a_command_that_takes_long() {
        let inbox = Inbox::default();
        let took = async |patience| {
            let started = tokio::time::Instant::now();
            enough(patience, inbox.clone()).await;
            started.elapsed().as_secs()
        };
        assert_eq!(took(Duration::from_secs(120)).await, 120);
        inbox.add("stop that");
        assert_eq!(took(Duration::from_secs(120)).await, 5, "most commands are over by then");
        assert_eq!(took(Duration::from_secs(1)).await, 1);
    }
}
