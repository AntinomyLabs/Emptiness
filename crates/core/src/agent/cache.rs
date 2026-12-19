//! Keeps the prompt cache alive while a command runs or a question waits.

use std::time::{Duration, SystemTime};

use super::{Agent, Event, PROMPT};
use crate::provider::Request;

/// When an entry is refreshed, counted from the last time it was read.
pub const REFRESH_AFTER: Duration = Duration::from_secs(240);

/// The last request, as far as its cache entry can still be kept alive.
pub(super) struct CacheEntry {
    /// How many messages it had, and where the ones before it ended: enough to send the same request again.
    pub(super) sent: usize,
    pub(super) ends: Vec<usize>,
    /// By the wall clock, which goes on while the computer sleeps.
    pub(super) read_at: SystemTime,
    pub(super) tokens: u64,
    /// What keeping it alive has cost so far.
    pub(super) spent: f64,
}

impl Agent {
    /// Waits for something that takes its time, and keeps the prompt cache alive for as long.
    pub(super) async fn keeping_cache<T>(&mut self, work: impl Future<Output = T>) -> T {
        let mut work = std::pin::pin!(work);
        loop {
            tokio::select! {
                biased;
                done = &mut work => return done,
                _ = sleep(self.time_to_refresh()) => {}
            }
            // The work does not wait for the refresh, whatever becomes of it.
            tokio::select! {
                biased;
                done = &mut work => return done,
                _ = self.refresh_cache() => {}
            }
        }
    }

    /// How long until the cache entry of the last request should be read again. `None` when it is not worth it.
    ///
    /// Without this, a command that runs longer than the entry lives makes the next request write the whole context
    /// again. A refresh only reads it, which is far cheaper, until many of them together cost what they save.
    fn time_to_refresh(&self) -> Option<Duration> {
        let (after, cache_entry, life) = (self.refresh_after?, self.cache_entry.as_ref()?, self.model.cache_life?);
        let (read, write) = self.model.cache_cost(cache_entry.tokens);
        let age = cache_entry.read_at.elapsed().unwrap_or_default();
        (age < life && cache_entry.spent + read < write - read).then(|| after.saturating_sub(age))
    }

    async fn refresh_cache(&mut self) {
        // Looked at again: the computer may have slept since.
        let Some(cache_entry) = self.cache_entry.as_ref().filter(|_| self.time_to_refresh().is_some()) else {
            self.cache_entry = None;
            return;
        };
        let read_at = SystemTime::now();
        let request = Request {
            model: self.model,
            effort: self.model.effort(&self.effort),
            prompt: PROMPT,
            items: &self.transcript.items()[..cache_entry.sent],
            ends: &cache_entry.ends,
        };
        let provider = self.accounts.provider(&self.model);
        let outcome = match self.accounts.auth(&*provider).await {
            Ok(auth) => provider.keep_cache(&auth, request).await,
            Err(failure) => Err(failure),
        };
        let Some(mut cache_entry) = self.cache_entry.take() else { return };
        match outcome {
            Ok(usage) => {
                let cost = self.model.cost(&usage);
                self.meta.refreshes += 1;
                self.meta.refresh_cost += cost;
                self.meta.cost += cost;
                self.emit(Event::Meter(self.meter()));
                // If something was written the entry was gone already, and another refresh would save nothing.
                if usage.cache_read >= cache_entry.tokens && usage.cache_write == 0 {
                    (cache_entry.read_at, cache_entry.spent) = (read_at, cache_entry.spent + cost);
                    self.cache_entry = Some(cache_entry);
                }
            }
            // A gateway that does not know such requests will not learn it.
            Err(failure) if matches!(failure.status, 400 | 404 | 422) => self.refresh_after = None,
            // Any other failure lets the entry expire. It is not worth a second attempt, or the person's attention.
            Err(_) => {}
        }
    }
}

async fn sleep(time: Option<Duration>) {
    match time {
        Some(time) => tokio::time::sleep(time).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Accounts, Model, Sandbox, Session};

    #[test]
    fn the_cache_is_kept_only_while_that_is_worth_it() {
        let dir = std::env::temp_dir().join(format!("emptiness-agent-{}", std::process::id()));
        let session = Session::create(&dir, &dir).unwrap();
        let sandbox = Sandbox::new(crate::Mode::Workspace, &dir, &dir);
        let events = tokio::sync::mpsc::unbounded_channel().0;
        let mut agent = Agent::new(
            Accounts::with(&dir, crate::provider::all()),
            session,
            Model::find("opus").unwrap(),
            "high",
            sandbox,
            events,
        )
        .unwrap();
        assert!(agent.time_to_refresh().is_none(), "nothing was sent yet");

        let cache_entry = |age: u64, spent: f64| {
            let read_at = SystemTime::now() - Duration::from_secs(age);
            Some(CacheEntry { sent: 1, ends: Vec::new(), read_at, tokens: 100_000, spent })
        };
        agent.cache_entry = cache_entry(100, 0.0);
        assert!((139..=140).contains(&agent.time_to_refresh().unwrap().as_secs()));
        agent.cache_entry = cache_entry(250, 0.0);
        assert_eq!(agent.time_to_refresh(), Some(Duration::ZERO));
        agent.cache_entry = cache_entry(301, 0.0);
        assert!(agent.time_to_refresh().is_none(), "expired, for example while the computer slept");

        // 100,000 tokens: $0.02 to read, $0.50 to write again.
        agent.cache_entry = cache_entry(100, 0.45);
        assert!(agent.time_to_refresh().is_some());
        agent.cache_entry = cache_entry(100, 0.47);
        assert!(agent.time_to_refresh().is_none(), "more refreshes would cost what they save");
        agent.cache_entry = cache_entry(100, 0.0);
        agent.model = Model::find("deepseek").unwrap();
        assert!(agent.time_to_refresh().is_none(), "its cache lives for hours");
        agent.model = Model::find("opus").unwrap();
        agent.refresh_after = None;
        assert!(agent.time_to_refresh().is_none());
    }
}
