//! Keeps the prompt cache alive while a command runs or a question waits, and notices when it was lost all the same.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{Agent, Event, SHORTEST, grouped};
use crate::journal::Miss;
use crate::provider::{Model, Request, Usage};
use crate::transcript::Edit;

/// When an entry is refreshed, counted from the last time it was read.
pub const REFRESH_AFTER: Duration = Duration::from_secs(240);
/// An entry that lives as long as this outlasts whatever is waited for here.
const LONG_LIVED: Duration = Duration::from_secs(30 * 60);
/// Fewer tokens than this are not worth a word when the cache did not have them.
pub const WORTH_A_WORD: u64 = 4_000;
/// How long a cache may be counted on whose provider only says that it keeps it for hours.
const KEPT_FOR: Duration = Duration::from_secs(24 * 3600);
/// After a pause of so many minutes, the pause is the likely reason.
const PAUSE: u64 = 5;

/// What the model that answered last has in its cache and another one has to read again.
#[derive(Debug, Clone, PartialEq)]
pub struct Loss {
    pub from: Model,
    pub tokens: u64,
    /// What the next request pays for them, with that model and with the other. `None` where a price is not known.
    pub costs: Option<(f64, f64)>,
}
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
        let life = self.model.cache_life.filter(|life| *life < LONG_LIVED)?;
        // Another model or effort finds nothing of it, and would only write it anew.
        let cache_entry = self.cache_entry.as_ref().filter(|_| !self.cache_gone())?;
        let after = self.settings.refresh_after?;
        let (read, write) = self.model.cache_cost(cache_entry.tokens);
        let age = cache_entry.read_at.elapsed().unwrap_or_default();
        let worth = cache_entry.spent + read < write - read && self.affordable() >= SHORTEST;
        (age < life && worth).then(|| after.saturating_sub(age))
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
            effort: self.first_effort(),
            prompt: &self.meta.told.prompt,
            tool: &self.meta.told.tool,
            items: &self.transcript.items()[..cache_entry.sent],
            ends: &cache_entry.ends,
            session: self.session.name(),
            thoughts: self.alone,
            spent: &Default::default(),
            lull: self.lull(),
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
            Err(failure) if matches!(failure.status, 400 | 404 | 422) => self.settings.refresh_after = None,
            // Any other failure lets the entry expire. It is not worth a second attempt, or the person's attention.
            Err(_) => {}
        }
    }

    /// What the last request had sent and this one did not find in the cache. Called once for every reply.
    pub(super) fn missed(&mut self, usage: &Usage) -> Option<Miss> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let asked = format!("{} {}", self.model.id, self.first_effort());
        let edited = std::mem::take(&mut self.edited);
        let before = std::mem::replace(&mut self.meta.asked, asked);
        let answered_at = std::mem::replace(&mut self.meta.answered_at, now);

        let tokens = self.meta.last.sent().min(usage.sent()).saturating_sub(usage.cache_read);
        if tokens < WORTH_A_WORD {
            return None;
        }
        let minutes = if answered_at > 0 { now.saturating_sub(answered_at) / 60 } else { 0 };
        let why = if edited {
            "the context was edited".into()
        } else if !before.is_empty() && before != self.meta.asked {
            "the model or its effort was changed".into()
        } else if minutes >= 120 {
            format!("nothing was sent for {} h", minutes / 60)
        } else if minutes >= PAUSE {
            format!("nothing was sent for {minutes} min")
        } else {
            "the provider did not have it any more".into()
        };
        let (read, write) = self.model.cache_cost(tokens);
        Some(Miss { tokens, cost: write - read, why })
    }

    /// Until when the cache surely has the context, counted as the provider does it: from the beginning of the last request,
    /// not from the end of its reply. `None` if it does not say how long it keeps anything.
    pub fn cached_until(&self) -> Option<SystemTime> {
        let life = self.model.cache_life?;
        let cache_entry = self.cache_entry.as_ref().filter(|_| !self.cache_gone());
        Some(cache_entry.map_or(UNIX_EPOCH, |entry| entry.read_at + life))
    }

    /// Whether the next request finds nothing in the cache, whatever it sends: then an edit costs nothing more.
    pub(super) fn cache_gone(&self) -> bool {
        let asked = format!("{} {}", self.model.id, self.first_effort());
        let other = !self.meta.asked.is_empty() && self.meta.asked != asked;
        let expired = self.model.cache_life.is_some_and(|life| self.read_at().elapsed().unwrap_or_default() > life);
        other || expired || self.meta.told.provider != self.model.provider
    }

    /// When the cache was read last, as far as that is known.
    fn read_at(&self) -> SystemTime {
        let answered = UNIX_EPOCH + Duration::from_secs(self.meta.answered_at);
        self.cache_entry.as_ref().map_or(answered, |entry| entry.read_at)
    }

    /// The model that answered last, or for which another one stood in. It need not be the one in use: a session can be
    /// taken up with another.
    pub fn answered_by(&self) -> Option<Model> {
        let told = &self.meta.told;
        let name = match told.model.as_str() {
            // Of a session from before this was kept.
            "" => format!("{}:{}", told.provider, self.meta.asked.rsplit_once(' ')?.0),
            name => name.into(),
        };
        Model::find(&name).filter(|m| m.name() == name)
    }

    /// What is lost when `other` answers next. `None` if that is not worth a word.
    pub fn loss_with(&self, other: &Model) -> Option<Loss> {
        let from = self.answered_by().filter(|from| from.name() != other.name())?;
        let effort = from.effort(if from.effort_inside { &self.meta.told.effort } else { &self.effort });
        // Another provider may have been asked since, for which the context was changed, and has not answered.
        let same = !self.edited && self.meta.told.provider == from.provider;
        let there = same
            && self.meta.asked.ends_with(&format!(" {effort}"))
            && self.read_at().elapsed().unwrap_or_default() <= from.cache_life.unwrap_or(KEPT_FOR);
        let tokens = self.meter().context;
        let costs =
            (from.has_price() && other.has_price()).then(|| (from.cache_cost(tokens).0, other.cache_cost(tokens).1));
        let dearer = costs.is_none_or(|(stay, switch)| switch > stay);
        (there && tokens >= WORTH_A_WORD && dearer).then_some(Loss { from, tokens, costs })
    }

    /// What an edit of the context costs, so that the model can tell whether the next one is worth it.
    pub(super) fn price_of(&self, edit: &Edit) -> String {
        if edit.tokens_resent == 0 {
            return String::new();
        }
        let (read, write) = self.model.cache_cost(edit.tokens_resent as u64);
        let (saved, _) = self.model.cache_cost(edit.tokens_before.saturating_sub(edit.tokens_after) as u64);
        let resent = grouped(edit.tokens_resent as u64);
        let paid = format!(" About {resent} of them come after the first change and are paid in full once more");
        if saved > 0.0 {
            let rounds = ((write - read) / saved).ceil();
            format!("{paid}; what you removed makes up for that after {rounds:.0} rounds.")
        } else {
            format!("{paid}.")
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
    use crate::{Accounts, Sandbox, Session};

    fn agent(name: &str, model: &str) -> Agent {
        let dir = std::env::temp_dir().join(format!("emptiness-agent-{name}-{}", std::process::id()));
        let session = Session::create(&dir, &dir).unwrap();
        let sandbox = Sandbox::new(crate::Mode::Workspace, &dir, &dir);
        let events = tokio::sync::mpsc::unbounded_channel().0;
        let accounts = Accounts::with(&dir, crate::provider::all());
        Agent::new(accounts, session, Model::find(model).unwrap(), "high", sandbox, events).unwrap()
    }

    #[test]
    fn a_lost_cache_is_noticed_with_the_reason() {
        let mut agent = agent("missed", "deepseek");
        let found = Usage { input: 200, cache_read: 99_800, ..Usage::default() };
        let lost = Usage { input: 100_000, ..Usage::default() };
        let mut why = |change: &dyn Fn(&mut Agent)| {
            agent.missed(&found);
            agent.meta.last = found;
            change(&mut agent);
            agent.missed(&lost).map(|m| (m.tokens, m.why)).unwrap_or_default()
        };
        assert_eq!(why(&|a| a.edited = true), (100_000, "the context was edited".into()));
        assert_eq!(why(&|a| a.effort = "low".into()).1, "the model or its effort was changed");
        assert_eq!(why(&|a| a.meta.answered_at -= 39 * 60).1, "nothing was sent for 39 min");
        assert_eq!(why(&|a| a.meta.answered_at -= 5 * 3600).1, "nothing was sent for 5 h");
        assert_eq!(why(&|_| {}).1, "the provider did not have it any more");
        assert_eq!(
            why(&|a| a.meta.last = Usage::default()),
            (0, String::new()),
            "the first request has nothing to find"
        );
        assert!(agent.missed(&found).is_none());
    }

    #[test]
    fn an_edit_that_does_not_pay_says_so() {
        let agent = agent("price", "deepseek");
        let mut edit = Edit {
            first_changed: 2,
            messages_before: 40,
            messages_after: 36,
            tokens_before: 100_000,
            tokens_after: 94_000,
            tokens_resent: 12_000,
            forced: false,
            summary: None,
            thinking_dropped: 0,
            removed: Vec::new(),
        };
        // A token costs 50 times as much as one from the cache.
        let said = agent.price_of(&edit);
        assert!(said.contains("12,000 of them") && said.ends_with("makes up for that after 98 rounds."), "{said}");
        edit.tokens_after = 101_000;
        assert!(agent.price_of(&edit).ends_with("are paid in full once more."));
        edit.tokens_resent = 0;
        assert_eq!(agent.price_of(&edit), "");
    }

    #[test]
    fn another_model_loses_the_cache_only_where_there_is_one() {
        let mut agent = agent("switched", "deepseek:deepseek-flash");
        let find = |name| Model::find(name).unwrap();
        let (pro, gateway) = (find("deepseek-v4-pro"), find("vercel:deepseek/deepseek-v4.1-flash-1214"));
        let answered = |agent: &mut Agent, seconds: u64| {
            agent.meta.told.provider = agent.model.provider.into();
            agent.meta.told.model = agent.model.name();
            agent.meta.asked = format!("{} {}", agent.model.id, agent.first_effort());
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
            agent.meta.answered_at = now - seconds;
        };
        agent.meta.told.context = 100_000;
        assert_eq!(agent.loss_with(&pro), None, "nothing was sent yet");

        answered(&mut agent, 3600);
        let flash = agent.model;
        let loss = agent.loss_with(&pro).unwrap();
        let (stay, switch) = loss.costs.unwrap();
        assert!((loss.from.name(), loss.tokens) == (flash.name(), 100_000) && switch > 10.0 * stay, "{loss:?}");
        assert!(agent.loss_with(&gateway).is_some(), "each provider has a cache of its own");
        assert_eq!(agent.loss_with(&flash), None);

        // Chosen, or taken up with another, but not used yet.
        agent.model = pro;
        assert_eq!(agent.loss_with(&gateway).unwrap().from.name(), flash.name());
        assert_eq!(agent.loss_with(&flash), None, "the way back is free");
        agent.model = flash;

        // Another one stood in for it, which the person never chose.
        agent.meta.asked = agent.meta.asked.replace("flash", "other");
        assert_eq!(agent.answered_by().unwrap().name(), flash.name());
        assert!(agent.loss_with(&pro).is_some());
        agent.edited = true;
        assert_eq!(agent.loss_with(&pro), None, "after an edit both read it anew");
        agent.edited = false;
        // Another provider was asked, for which the context was changed, and did not answer.
        agent.meta.told.provider = "openai".into();
        assert_eq!((agent.answered_by(), agent.loss_with(&pro)), (Some(flash), None));
        agent.meta.told.model.clear();
        assert_eq!(agent.answered_by(), None);
        answered(&mut agent, 3600);
        agent.meta.told.model.clear();
        assert_eq!(agent.answered_by(), Some(flash), "a session from before the name was kept");
        answered(&mut agent, 3600);

        agent.model = find("claude:claude-opus-5");
        answered(&mut agent, 60);
        assert_eq!(agent.loss_with(&flash), None, "the other one costs less all the same");

        agent.meta.told.context = 1000;
        assert_eq!(agent.loss_with(&gateway), None, "not worth a word");
        agent.meta.told.context = 100_000;
        agent.model = flash;
        answered(&mut agent, 2 * 24 * 3600);
        assert_eq!(agent.loss_with(&gateway), None, "it is not there any more");
        agent.model = find("opus");
        answered(&mut agent, 3600);
        assert_eq!(agent.loss_with(&pro), None, "Claude forgets sooner");
    }

    #[test]
    fn the_cache_is_kept_only_while_that_is_worth_it() {
        let mut agent = agent("kept", "opus");
        assert!(agent.time_to_refresh().is_none(), "nothing was sent yet");
        agent.meta.told.provider = "claude".into();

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
        agent.model = Model::find("gpt").unwrap();
        assert!(agent.time_to_refresh().is_none(), "half an hour is long enough");
        agent.model = Model::find("opus").unwrap();
        assert!(agent.time_to_refresh().is_some());
        agent.settings.refresh_after = None;
        assert!(agent.time_to_refresh().is_none());
    }

    #[test]
    fn the_cache_is_not_kept_for_another_model() {
        let mut agent = agent("kept-for", "opus");
        let answered = agent.model;
        agent.meta.told.provider = "claude".into();
        agent.meta.asked = format!("{} {}", answered.id, agent.first_effort());
        let read_at = SystemTime::now() - Duration::from_secs(250);
        agent.cache_entry = Some(CacheEntry { sent: 1, ends: Vec::new(), read_at, tokens: 100_000, spent: 0.0 });
        assert_eq!(agent.time_to_refresh(), Some(Duration::ZERO));
        agent.model = Model::find("sonnet").unwrap();
        assert_eq!(agent.time_to_refresh(), None, "it would write all of it");
        agent.model = answered;
        assert_eq!(agent.time_to_refresh(), Some(Duration::ZERO));
    }
}
