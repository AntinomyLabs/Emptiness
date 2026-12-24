//! The last step before the window is full, or when the person wants it: the model writes down what it needs to go on, and
//! that takes the place of everything before the last rounds, except what the person said.

use std::cell::Cell;
use std::io;

use super::{Agent, By, End, Event, HARNESS, SHORTEST, grouped, long_wait};
use crate::journal::Record;
use crate::provider::Reply;
use crate::transcript::from_person;

/// How often a summary is asked for when the service has trouble.
const TRIES: u32 = 3;
/// How much stays as it is when the person asks for a summary, in tokens, and never more than a quarter of all.
const RECENT: u64 = 20_000;

impl Agent {
    /// The person wants a shorter context now, between two turns. `focus` is what they want to be kept above all, and may
    /// be empty.
    pub async fn compact(&mut self, focus: &str) -> io::Result<End> {
        self.cancel.reset();
        self.adopt_edit(By::Person)?;
        let context = self.meta.told.context;
        let recent = RECENT.min(context / 4);
        if !self.transcript.has_old(recent as f64 / context.max(1) as f64) {
            return Ok(End::stopped("there is nothing to summarize yet"));
        }
        // Before and after it: a question on the side reads the file, and thoughts that an edit made invalid are only taken
        // out of what is in memory.
        self.transcript.save()?;
        let outcome = self.summarize(recent, Some(focus.trim())).await?;
        self.transcript.save()?;
        self.session.save(&self.meta)?;
        Ok(match outcome {
            Ok(()) => End::Done,
            Err(_) if self.cancel.is_cancelled() => End::Interrupted,
            Err(why) => End::stopped(format!("the context stays as it is: {why}")),
        })
    }

    /// Asks for a summary and goes on with it, or says why there is none. With a `focus` the person asked for it.
    pub(super) async fn summarize(&mut self, recent: u64, focus: Option<&str>) -> io::Result<Result<(), String>> {
        let reply = match self.ask_for_summary(recent, focus.unwrap_or_default()).await {
            Ok(reply) => reply,
            Err(why) => return Ok(Err(why)),
        };
        self.count_summary(&reply);
        let Some(summary) = between(&reply.text, "<summary>", "</summary>") else {
            return Ok(Err("the model wrote no summary".into()));
        };
        let why =
            if focus.is_some() { "the person wanted a shorter context" } else { "your context had grown too large" };
        let text = format!(
            "{HARNESS}{why}, so this summary, which you wrote, is in the place of what came \
             before the last rounds. What the person said is above, word for word.\n\n{summary}"
        );
        let share = recent as f64 / self.meta.told.context.max(1) as f64;
        if !self.transcript.summarize(share.min(1.0), &text)? {
            return Ok(Err("with the summary it would not be shorter".into()));
        }
        self.adopt_edit(By::Summary { text: summary.into(), wanted: focus.is_some() })?;
        // What the harness had said is gone with the rest, and so is what earlier commands left running.
        self.begin_with_instructions();
        self.meta.told.limits.clear();
        self.note_limits();
        self.note_jobs();
        Ok(Ok(()))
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
    async fn ask_for_summary(&mut self, recent: u64, focus: &str) -> Result<Reply, String> {
        let focus = match focus {
            "" => String::new(),
            focus => format!("The person asked for this summary, and it should say most about this: \"{focus}\"\n"),
        };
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
             {focus}Be exact with paths, names, commands and numbers, and do not write down as done what is not. Leave \
             this request out: once you have answered it, you run commands as before. Put all of it \
             between <summary> and </summary>.",
            grouped(self.meta.told.context),
            grouped(recent)
        );
        let mut tried = 0;
        loop {
            if self.affordable() < SHORTEST {
                return Err("the rest of the budget does not pay for a summary".into());
            }
            self.emit(Event::Summarizing);
            let aside = self.on_the_side();
            let (mut items, mut nobody_hears) = (aside.context(), |_| {});
            items.push(from_person(&ask, self.transcript.path()));
            let spent = Cell::new(None);
            let failure = tokio::select! {
                reply = aside.request(&items, self.lull(), &spent, &mut nobody_hears) => match reply {
                    Ok(reply) => return Ok(reply),
                    Err(failure) => Some(failure),
                },
                _ = self.cancel.cancelled() => None,
            };
            self.meta.cost += aside.cost(&spent);
            let Some(failure) = failure else { return Err("it was stopped".into()) };
            self.learn_from(&failure);
            tried += 1;
            if !failure.retry || tried == TRIES || long_wait(&failure).is_some() {
                return Err(failure.text);
            }
            let wait = failure.retry_after.unwrap_or(self.settings.retry_after * (1 << (tried - 1)));
            self.emit(Event::Retrying { why: failure.text, wait });
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.cancel.cancelled() => return Err("it was stopped".into()),
            }
        }
    }
}

/// What is between two marks, if both are there and something is between them.
fn between<'a>(text: &'a str, begin: &str, end: &str) -> Option<&'a str> {
    let text = text.split_once(begin)?.1.rsplit_once(end)?.0.trim();
    (!text.is_empty()).then_some(text)
}
