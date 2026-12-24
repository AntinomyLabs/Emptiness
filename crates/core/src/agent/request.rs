//! Getting one reply of the model: what a request costs and how long it may take, and what is done when it fails.

use std::cell::Cell;
use std::io;
use std::time::{Duration, Instant, SystemTime};

use super::cache::CacheEntry;
use super::{Agent, End, Event};
use crate::journal::{self, Record};
use crate::message::{Raw, TOKEN_CHARS, said};
use crate::provider::{Delta, Failure, Model, Reply, Request, Thinking, Usage};

/// How often a request is tried when the service answers with an error: for about four minutes, unless it asks for more.
const ATTEMPTS: u32 = 12;
/// How often it is tried when replies break off halfway, or stand still for too long. Each may be paid for.
const LOST: u32 = 5;
/// How often it is tried when the service cannot be reached: for about a quarter of an hour.
const REACHES: u32 = 30;
/// The longest wait that a service can ask for. If it wants more, as when a limit for the day is reached, the turn ends.
const LONGEST_WAIT: Duration = Duration::from_secs(5 * 60);
/// The least a reply may be long, in tokens. With less there is no use in asking.
pub(super) const SHORTEST: u64 = 1000;

impl Agent {
    /// One reply, through retries and through an edit that the API does not accept.
    pub(super) async fn request_reply(&mut self) -> io::Result<Result<Reply, End>> {
        let (mut failed, mut unreached, mut lost, mut undone) = (0, 0, 0, None);
        let (mut stripped, mut shortened) = (false, false);
        loop {
            if self.affordable() < SHORTEST {
                let spent = self.meta.cost;
                let why = format!("the rest of the budget does not pay for another request: ${spent:.2} are spent");
                return Ok(Err(End::stopped(why)));
            }
            self.emit(Event::Thinking);
            let started = Instant::now();
            let failure = match self.send().await {
                Some(Ok(reply)) => {
                    if started.elapsed() < self.settings.lull {
                        self.stalls = self.stalls.saturating_sub(1);
                    }
                    self.transcript.accepted()?;
                    return Ok(Ok(reply));
                }
                Some(Err(failure)) => failure,
                None => return Ok(Err(End::Interrupted)),
            };
            self.learn_from(&failure);
            if failure.rejects_thinking() && !stripped {
                stripped = true;
                self.transcript.strip_thinking(0);
                self.transcript.save()?;
                continue;
            }
            if failure.context_full() && !std::mem::replace(&mut shortened, true) && self.shorten(true)? {
                self.flush_notes();
                self.transcript.save()?;
                continue;
            }
            if failure.rejects_request() {
                if let Some(edited) = self.roll_back(&failure)? {
                    undone = Some(edited);
                    continue;
                }
                // The context before the edit is refused as well, so it was not for the edit, which is good still.
                if let Some((edited, context)) = undone.take() {
                    self.transcript.replace(edited, true)?;
                    self.meta.told.context = context;
                }
            }
            let (tried, most) = match failure.status {
                _ if failure.begun => (&mut lost, LOST),
                0 => (&mut unreached, REACHES),
                _ => (&mut failed, ATTEMPTS),
            };
            *tried += 1;
            if !failure.retry || *tried == most || failure.context_full() || long_wait(&failure).is_some() {
                return Ok(Err(explain(&failure)));
            }
            if !self.wait_to_retry(failure, *tried).await {
                return Ok(Err(End::Interrupted));
            }
        }
    }

    /// Waits before the next try, so many having failed. Says whether the person let it.
    pub(super) async fn wait_to_retry(&mut self, failure: Failure, tried: u32) -> bool {
        let wait = failure.retry_after.unwrap_or(self.settings.retry_after * (1 << (tried - 1).min(5)));
        self.log(Record::Retried { why: failure.text.clone(), wait: wait.as_secs_f64() });
        self.emit(Event::Retrying { why: failure.text, wait });
        tokio::select! {
            _ = tokio::time::sleep(wait) => true,
            _ = self.cancel.cancelled() => false,
        }
    }

    /// How long the next reply may stand still: twice as long after each that did, until the service is quick again.
    pub(super) fn lull(&self) -> Duration {
        self.settings.lull * (1 << self.stalls)
    }

    pub(super) fn learn_from(&mut self, failure: &Failure) {
        self.stalls = (self.stalls + u32::from(failure.stalled)).min(2);
    }

    /// How long a reply may be now. Many services refuse a request if the context and the longest reply together do not
    /// fit into the window. A twentieth of it is left for what came since the context was counted.
    pub(super) fn longest_reply(&self) -> u32 {
        let left = self.model.window.saturating_sub(self.meta.told.context + self.model.window / 20);
        left.clamp(SHORTEST, self.model.max_tokens.max(SHORTEST as u32).into()).min(self.affordable()) as u32
    }

    /// How many tokens of a reply the rest of the budget pays for, once the context is sent.
    pub(super) fn affordable(&self) -> u64 {
        let price = self.model.cost(&Usage { output: 1, ..Usage::default() });
        let Some(budget) = self.settings.budget.filter(|_| price > 0.0) else { return u64::MAX };
        let sending = self.model.cost(&self.sending());
        ((budget - self.meta.cost - sending) / price) as u64 // nothing when it is less than that
    }

    /// The context as it was counted last, and whether the next request finds it in the cache.
    pub(super) fn sending(&self) -> Usage {
        match self.meta.told.context {
            0 => Usage { cache_write: self.transcript.tokens() as u64, ..Usage::default() },
            context if self.edited || self.cache_gone() => Usage { cache_write: context, ..Usage::default() },
            context => Usage { cache_read: context, ..Usage::default() },
        }
    }

    /// A request with some of the messages. The rest of it is always the same, or nothing of it would be in the cache.
    pub(super) fn request<'a>(
        &'a self,
        items: &'a [Raw],
        ends: &'a [usize],
        spent: &'a Cell<Option<Usage>>,
    ) -> Request<'a> {
        Request {
            model: Model { max_tokens: self.longest_reply(), ..self.model },
            effort: self.first_effort(),
            prompt: &self.meta.told.prompt,
            tool: &self.meta.told.tool,
            items,
            ends,
            session: self.session.name(),
            // Where nobody watches, the record is all that shows later why the model did something.
            thoughts: self.alone,
            spent,
            lull: self.lull(),
        }
    }

    /// Sends the context once. `None` when the person stopped it; what they could read until then is kept. A reply that did
    /// not come to its end is paid for here.
    async fn send(&mut self) -> Option<Result<Reply, Failure>> {
        let (sent, read_at, started) = (self.transcript.items().len(), SystemTime::now(), Instant::now());
        let (mut heard, mut thought_for) = (String::new(), Duration::ZERO);
        let (spent, sending) = (Cell::new(None), self.sending());
        let thoughts = self.alone;
        let mut on = |delta: Delta| {
            let _ = self.events.send(match delta {
                Delta::Text(t) => {
                    heard.push_str(&t);
                    Event::Text(t)
                }
                Delta::Update(t) if !thoughts => Event::Update(t),
                Delta::Update(t) | Delta::Thought(t) => {
                    thought_for = started.elapsed();
                    Event::Thought(t)
                }
                Delta::Command(t) => Event::Writing(t),
                Delta::Alive => Event::Alive,
            });
        };
        let request = self.request(self.transcript.items(), &self.ends, &spent);
        let reply = async {
            let provider = self.accounts.provider(&self.model);
            let auth = self.accounts.auth(&*provider).await?;
            provider.send(&auth, request, &mut on).await
        };
        let outcome = tokio::select! {
            outcome = reply => Some(outcome),
            _ = self.cancel.cancelled() => None,
        };
        if !matches!(outcome, Some(Ok(_))) {
            self.meta.cost += self.model.cost_so_far(spent.get(), sending);
        }
        match &outcome {
            Some(Ok(reply)) => {
                let tokens = reply.usage.cache_read + reply.usage.cache_write;
                let ends = self.ends.clone();
                self.cache_entry = (tokens > 0).then_some(CacheEntry { sent, ends, read_at, tokens, spent: 0.0 });
                self.ends.push(sent);
                if self.ends.len() > 3 {
                    self.ends.remove(0);
                }
                let thoughts = thoughts || self.model.thinking != Thinking::Signed;
                let seconds = thought_for.as_secs_f64();
                let records = reply.message.iter().flat_map(|m| journal::of_reply(m, thoughts, seconds));
                records.for_each(|record| self.log(record));
            }
            Some(Err(_)) => {}
            None => {
                if !heard.trim().is_empty() {
                    self.transcript.push(said(heard.trim_end()));
                    self.log(Record::Answer { text: heard });
                }
            }
        }
        outcome
    }

    /// Undoes an edit that the API refused. Returns the edited context, and how large it was.
    fn roll_back(&mut self, failure: &Failure) -> io::Result<Option<(Vec<Raw>, u64)>> {
        let beside = self.beside() / TOKEN_CHARS;
        let edited = (beside + self.transcript.tokens()) as u64;
        let Some(items) = self.transcript.rollback()? else { return Ok(None) };
        let undone = (items, self.meta.told.context);
        self.meta.told.context = undone.1 * (beside + self.transcript.tokens()) as u64 / edited.max(1);
        self.note(&format!(
            "the API refused your edited context, so the last accepted one is back. What you did since then \
             is missing from it, but its effects on disk remain. The error: {}",
            failure.text
        ));
        self.flush_notes();
        self.transcript.save()?;
        self.log(Record::EditRefused { why: failure.text.clone() });
        self.emit(Event::EditRefused(failure.text.clone()));
        Ok(Some(undone))
    }
}

/// Why a turn ended, for the person.
fn explain(failure: &Failure) -> End {
    if failure.context_full() {
        return End::context_full();
    }
    let status = if failure.status > 200 { format!("HTTP {}: ", failure.status) } else { String::new() };
    let wait = long_wait(failure).map(|wait| format!("\n{wait}")).unwrap_or_default();
    End::Stopped { why: status + &failure.text + &wait, remedy: failure.remedy() }
}

/// When the work can go on, if the service asks for a longer wait than makes sense here.
pub(super) fn long_wait(failure: &Failure) -> Option<String> {
    let minutes = failure.retry_after.filter(|wait| *wait > LONGEST_WAIT)?.as_secs().div_ceil(60);
    let time = if minutes < 120 { format!("{minutes} minutes") } else { format!("{} hours", minutes.div_ceil(60)) };
    Some(format!("It can go on in {time}, says the service."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::By;
    use crate::{Accounts, Mode, Sandbox, Session};

    /// The prompt is part of the size before and after, and does not grow with the messages that come back.
    #[test]
    fn after_a_refused_edit_the_context_is_as_large_as_it_was() {
        let dir = std::env::temp_dir().join(format!("emptiness-refused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let session = Session::create(&dir, &dir).unwrap();
        let sandbox = Sandbox::new(Mode::Workspace, &dir, &dir);
        let events = tokio::sync::mpsc::unbounded_channel().0;
        let accounts = Accounts::with(&dir, crate::provider::all());
        let mut agent =
            Agent::new(accounts, session, Model::find("deepseek").unwrap(), "high", sandbox, events).unwrap();
        agent.begin_with_instructions();
        agent.transcript.push_user("the task");
        agent.transcript.push(said(&"what was found ".repeat(20_000)));
        agent.transcript.save().unwrap();
        agent.transcript.accepted().unwrap();
        agent.meta.told.context = 100_000;

        let file = agent.transcript.path().to_path_buf();
        let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        v["messages"].as_array_mut().unwrap().truncate(1);
        std::fs::write(&file, v.to_string()).unwrap();
        agent.adopt_edit(By::Person).unwrap();
        assert!((500..5_000).contains(&agent.meta.told.context), "{}", agent.meta.told.context);
        agent.roll_back(&Failure::fatal("no")).unwrap().unwrap();
        assert!((90_000..110_000).contains(&agent.meta.told.context), "{}", agent.meta.told.context);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
