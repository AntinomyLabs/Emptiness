//! The last step before the window is full: the model writes down what it needs to go on, and that takes the place of
//! everything before the last rounds, except what the person said.

use std::io;

use super::{Agent, By, Event, HARNESS, grouped};
use crate::journal::Record;
use crate::provider::Reply;
use crate::transcript::from_person;

/// How often a summary is asked for when the service has trouble.
const TRIES: u32 = 3;

impl Agent {
    /// Asks for a summary and goes on with it. Says whether there was one.
    pub(super) async fn summarize(&mut self, recent: u64) -> io::Result<bool> {
        let Some(reply) = self.ask_for_summary(recent).await else { return Ok(false) };
        self.count_summary(&reply);
        let Some(summary) = between(&reply.text, "<summary>", "</summary>") else { return Ok(false) };
        let text = format!(
            "{HARNESS}your context had grown too large, so this summary, which you wrote, is in the place of what came \
             before the last rounds. What the person said is above, word for word.\n\n{summary}"
        );
        let share = recent as f64 / self.meta.told.context.max(1) as f64;
        if !self.transcript.summarize(share.min(1.0), &text)? {
            return Ok(false);
        }
        self.adopt_edit(By::Summary(summary.into()))?;
        // What the harness had said is gone with the rest, and so is what earlier commands left running.
        self.begin_with_instructions();
        self.meta.told.limits.clear();
        self.note_limits();
        self.note_jobs();
        Ok(true)
    }

    /// What it took is part of the session like any round, and the rest of the budget is smaller by it.
    fn count_summary(&mut self, reply: &Reply) {
        let (usage, cost) = (reply.usage, reply.cost(&self.model));
        self.meta.usage.add(&usage);
        self.meta.cost += cost;
        let (model, served_by, id) = (reply.model.clone(), reply.served_by.clone(), reply.id.clone());
        self.log(Record::Summary { usage, cost, model, served_by, id });
        self.emit(Event::Meter(self.meter()));
    }

    /// The model has everything before it that it was sent last, so the cache has it too.
    async fn ask_for_summary(&mut self, recent: u64) -> Option<Reply> {
        let ask = format!(
            "{HARNESS}your context has reached {} tokens, and a summary that you write now will take the place of most \
             of it. Run no command: none would be run. What the person said stays word for word, and so do the last \
             rounds, about {} tokens. Everything else goes. Write down what you need to go on without it:\n\
             1. What the person wants, with every limit they set and everything they corrected.\n\
             2. What you found out and decided, and why.\n\
             3. The files that matter: what you read, changed or made in each. Where the exact words count, the code.\n\
             4. What went wrong, and how it was solved.\n\
             5. What is done and checked, and what is still to do.\n\
             6. What you were doing just now, and the next step.\n\
             Be exact with paths, names, commands and numbers, and do not write down as done what is not. Leave this \
             request out: once you have answered it, you run commands as before. Put all of it \
             between <summary> and </summary>.",
            grouped(self.meta.told.context),
            grouped(recent)
        );
        for tried in 0..TRIES {
            self.emit(Event::Thinking);
            let aside = self.on_the_side();
            let (ask, mut nobody_hears) = (vec![from_person(&ask, self.transcript.path())], |_| {});
            let failure = tokio::select! {
                reply = aside.request(ask, &mut nobody_hears) => match reply {
                    Ok(reply) => return Some(reply),
                    Err(failure) => failure,
                },
                _ = self.cancel.cancelled() => return None,
            };
            self.meta.cost += self.model.cost(&failure.spent);
            if !failure.retry || tried + 1 == TRIES {
                break;
            }
            let wait = failure.retry_after.unwrap_or(self.settings.retry_after * (1 << tried));
            self.emit(Event::Retrying { why: failure.text, wait });
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.cancel.cancelled() => return None,
            }
        }
        None
    }
}

/// What is between two marks, if both are there and something is between them.
fn between<'a>(text: &'a str, begin: &str, end: &str) -> Option<&'a str> {
    let text = text.split_once(begin)?.1.rsplit_once(end)?.0.trim();
    (!text.is_empty()).then_some(text)
}
