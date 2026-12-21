//! The loop. It sends the context, runs the commands the model asks for, and adds what they print. Everything else is
//! the model's decision.

mod aside;
mod cache;
mod commands;
mod jobs;
mod long;
mod turns;

use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::mpsc::UnboundedSender;

use crate::Cancel;
use crate::ask::Person;
use crate::auth::Accounts;
use crate::bash;
use crate::jobs::Job;
use crate::journal::{self, Finished, Journal, Miss, Record};
use crate::picture;
use crate::provider::{Delta, Failure, Model, Reply, Request, Stop, Usage, models};
use crate::sandbox::Sandbox;
use crate::session::{Meta, Session};
use crate::transcript::{Adopted, Edit, LATER, Transcript, message, said};
use crate::undo::Undo;
use cache::CacheEntry;
use long::Long;

pub use aside::{Answer, Aside};
pub use cache::{REFRESH_AFTER, WORTH_A_WORD};

/// What a session is told at the beginning.
const PROMPT: &str = include_str!("prompt.md").trim_ascii_end();
/// How often a request is tried when the service answers with an error.
const ATTEMPTS: u32 = 6;
/// How often it is tried when no answer comes: for about a quarter of an hour.
const REACHES: u32 = 30;
/// How a message begins that is not from the person.
pub const HARNESS: &str = "[harness] ";
const CONTEXT_FULL: &str = "the context is full: shorten it with /context, or /new";
/// How many files the model is told about by name at once.
const NAMED: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Meter {
    pub round: u64,
    pub context: u64,
    pub window: u64,
    pub cost: f64,
    /// The whole session, and its last round.
    pub usage: Usage,
    pub last: Usage,
    pub refreshes: u64,
    pub refresh_cost: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A request is on its way.
    Thinking,
    Text(String),
    /// Something the model says between commands.
    Update(String),
    /// A piece of what the model thinks.
    Thought(String),
    /// A piece of the command the model is writing: of its input as JSON, see [`bash::unfinished`]. An empty one begins it.
    Writing(String),
    Started {
        command: String,
        description: String,
        output: PathBuf,
    },
    Finished(Finished),
    /// The person answered, and commands may do more from now on.
    Allowed(Sandbox),
    /// The model changed its context. `by_person` when it was edited between turns.
    Edited {
        edit: Edit,
        by_person: bool,
    },
    EditRefused(String),
    Retrying {
        why: String,
        wait: Duration,
    },
    /// A message typed while the model worked has reached it.
    Delivered(String),
    Meter(Meter),
    Missed(Miss),
    /// What commands have left running, whenever that changes.
    Jobs(Vec<Job>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum End {
    Done,
    Interrupted,
    /// The turn stopped for this reason.
    Stopped(String),
}

/// Messages typed while the model works. They reach it after the commands under way.
pub type Inbox = Arc<Mutex<VecDeque<String>>>;

pub struct Agent {
    pub model: Model,
    pub effort: String,
    pub session: Session,
    pub cancel: Cancel,
    pub inbox: Inbox,
    /// Keeps the prompt cache alive during long commands, this long after it was last read. `None` lets it expire.
    pub refresh_after: Option<Duration>,
    /// The wait before a failed request is tried again. It doubles each time, five times at most.
    pub retry_after: Duration,
    /// How long a call waits for a command before it returns, and the command goes on.
    pub patience: Duration,
    /// When the time began that the work may take, and how long that is.
    time: Option<(Instant, Duration)>,
    /// The model was told that little of it is left.
    warned: bool,
    pub sandbox: Sandbox,
    /// Who decides about a command that needs more than the sandbox gives. Without anyone it is not run.
    pub person: Person,
    /// Commands the person let out of the sandbox for the rest of the session, word for word.
    allowed: HashSet<String>,
    /// Commands that asked to leave the sandbox and ran in it, with the programs that were let out.
    tried_inside: HashSet<String>,
    accounts: Accounts,
    transcript: Transcript,
    journal: Journal,
    undo: Undo,
    meta: Meta,
    ends: Vec<usize>,
    cache_entry: Option<CacheEntry>,
    /// Commands that took longer than their call.
    long: Vec<Long>,
    /// The last turn ended by itself, so the model goes on when one of them has ended.
    goes_on_alone: bool,
    /// What questions on the side have cost and is not in `meta` yet.
    spent_aside: Arc<Mutex<f64>>,
    /// The context was edited since the last request.
    edited: bool,
    events: UnboundedSender<Event>,
    /// Two programs with the same context would take each other's messages for edits.
    _lock: File,
}

/// What changed in the instructions, or all of them where that is shorter.
fn newer_instructions(old: &str, new: &str) -> String {
    let diff = similar::TextDiff::from_lines(old, new).unified_diff().context_radius(0).to_string();
    if diff.len() < new.len() {
        format!(
            "[harness] this program is newer now. Its instructions differ from those you had so far as this diff \
             shows, with the line numbers of those:\n{diff}"
        )
    } else {
        format!("[harness] this program is newer now. In place of what it said at the beginning:\n{new}")
    }
}

/// Such as 15, or 1.7 where that is nearer.
pub fn minutes(time: Duration) -> String {
    let minutes = time.as_secs_f64() / 60.0;
    if (minutes - minutes.round()).abs() < 0.05 { format!("{minutes:.0}") } else { format!("{minutes:.1}") }
}

impl Agent {
    pub fn new(
        accounts: Accounts,
        session: Session,
        model: Model,
        effort: &str,
        sandbox: Sandbox,
        events: UnboundedSender<Event>,
    ) -> io::Result<Self> {
        let lock = session.lock()?;
        let transcript = Transcript::open(&session.dir, &session.trace)?;
        let undo = Undo::new(session.home(), &session.trace, &session.cwd);
        let mut meta = session.load();
        if meta.told.prompt.is_empty() {
            (meta.told.prompt, meta.told.instructions) = (PROMPT.into(), PROMPT.into());
        }
        let wrote = models().into_iter().find(|m| m.provider == meta.told.provider).unwrap_or(model);
        let journal = Journal::open(&session.trace, transcript.items(), wrote.thinking)?;
        Ok(Self {
            model,
            effort: effort.to_string(),
            meta,
            session,
            cancel: Cancel::new(),
            inbox: Inbox::default(),
            refresh_after: Some(REFRESH_AFTER),
            retry_after: Duration::from_secs(1),
            patience: bash::PATIENCE,
            time: None,
            warned: false,
            edited: transcript.edit_pending(),
            sandbox,
            person: Person::default(),
            allowed: HashSet::new(),
            tried_inside: HashSet::new(),
            accounts,
            transcript,
            journal,
            undo,
            ends: Vec::new(),
            cache_entry: None,
            long: Vec::new(),
            goes_on_alone: false,
            spent_aside: Arc::default(),
            _lock: lock,
            events,
        })
    }

    pub fn transcript(&self) -> &Transcript {
        &self.transcript
    }

    pub fn meter(&self) -> Meter {
        let m = &self.meta;
        Meter {
            round: m.round,
            context: m.told.context,
            window: self.model.window,
            cost: m.cost + *self.spent_aside.lock().unwrap(),
            usage: m.usage,
            last: m.last,
            refreshes: m.refreshes,
            refresh_cost: m.refresh_cost,
        }
    }

    /// Everything that has happened, what the model has removed from its context included.
    pub fn history(&self) -> Vec<Record> {
        self.journal.read()
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// A journal that cannot be written is no reason to stop.
    fn log(&self, record: Record) {
        let _ = self.journal.add(&record);
    }

    /// One turn: the person's message, then rounds until the model replies without a command.
    pub async fn turn(&mut self, text: &str) -> io::Result<End> {
        let started = Instant::now();
        self.cancel.reset();
        self.adopt_edit(true)?;
        if self.cache_gone() {
            self.take_later()?;
        }
        self.begin_turn().await?;
        if self.meta.told.provider != self.model.provider {
            self.transcript.hand_over();
            self.meta.told.provider = self.model.provider.into();
            // Nothing of it is in the cache there.
            (self.meta.told.prompt, self.meta.told.instructions) = (PROMPT.into(), PROMPT.into());
            self.meta.told.effort.clear();
        }
        self.note_effort();
        self.log(Record::Message { text: text.into() });
        let limits = self.sandbox.describe();
        if self.meta.told.title.is_empty() {
            self.meta.told.title =
                picture::shown(text).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
        }
        if self.transcript.is_empty() {
            let environment = self.session.environment(&self.sandbox);
            self.transcript.push_user(&(environment.clone() + text));
            self.log(Record::Note { text: environment });
            self.meta.told.limits = limits;
        } else {
            self.transcript.push_user(text);
            self.note_instructions();
            self.note_limits();
        }
        // Not among the notes: what a command printed is not for the harness to say.
        let ended = self.ended_meanwhile().await;
        self.jobs(); // an end that began this turn is told
        for ran in std::mem::take(&mut self.meta.told.ran).into_iter().chain(ended) {
            self.transcript.push_user(&ran);
            self.log(Record::Note { text: ran });
        }
        self.note_stale();
        self.flush_notes();
        self.transcript.save()?;
        self.session.save(&self.meta)?; // what it was told is known even if the turn never ends
        let before = self.meta.seconds;
        let end = self.rounds(started, before).await;
        self.meta.seconds = before + started.elapsed().as_secs_f64();
        self.adopt_edit(true)?; // saving must not overwrite what the person changed during the last reply
        self.transcript.save()?;
        self.session.save(&self.meta)?;
        self.finish_turn().await;
        self.goes_on_alone = matches!(end, Ok(End::Done));
        match &end {
            Ok(End::Interrupted) => self.log(Record::Interrupted),
            Ok(End::Stopped(why)) => self.log(Record::Stopped { why: why.clone() }),
            _ => {}
        }
        end
    }

    async fn rounds(&mut self, started: Instant, before: f64) -> io::Result<End> {
        let mut empty = 0;
        loop {
            let reply = match self.request_reply().await? {
                Ok(reply) => reply,
                Err(end) => return Ok(end),
            };
            self.count_usage(&reply);
            if let Stop::Refusal(category) = &reply.stop {
                return Ok(End::Stopped(format!(
                    "declined by a safety classifier ({category}); nothing of it was kept"
                )));
            }
            let silent = reply.message.is_none() || (reply.calls.is_empty() && reply.text.trim().is_empty());
            if silent && reply.stop == Stop::Done {
                empty += 1;
                if empty == 3 {
                    return Ok(End::Stopped("three empty replies in a row".into()));
                }
                continue;
            }
            empty = 0;
            self.transcript.push(reply.message.unwrap_or_else(|| said("[cut off]")));

            if !reply.calls.is_empty() {
                self.transcript.save_round()?;
                let (results, stopped) = self.run_calls(reply.calls).await?;
                self.transcript.push(message("user", results));
                self.adopt_edit(false)?;
                self.look_at_later();
                if stopped {
                    self.meta.told.notes.push("[harness] the person interrupted you.".into());
                    return Ok(End::Interrupted);
                }
            }
            match reply.stop {
                Stop::ContextFull => return Ok(End::Stopped(CONTEXT_FULL.into())),
                Stop::MaxTokens => {
                    self.meta.told.notes.push("[harness] your reply was cut off at the output limit.".into())
                }
                _ if matches!(self.transcript.items().last(), Some(m) if crate::transcript::role(m) == "assistant") => {
                    return Ok(End::Done);
                }
                _ => {}
            }

            let waiting: Vec<String> = self.inbox.lock().unwrap().drain(..).collect();
            for text in waiting {
                self.transcript.push_user(&text);
                self.log(Record::Message { text: text.clone() });
                self.emit(Event::Delivered(text));
            }
            let seconds = before + started.elapsed().as_secs_f64();
            self.meta.told.notes.push(self.status(seconds));
            self.note_time();
            self.flush_notes();
            self.transcript.save()?;
            self.session.save(&self.meta)?;
        }
    }

    pub fn cwd(&self) -> &std::path::Path {
        &self.session.cwd
    }

    /// Tells the model what a newer version of the program says. At the beginning it would cost the whole cache.
    fn note_instructions(&mut self) {
        if self.meta.told.instructions != PROMPT {
            let note = newer_instructions(&self.meta.told.instructions, PROMPT);
            self.meta.told.notes.push(note);
            self.meta.told.instructions = PROMPT.into();
        }
    }

    /// Where a change of the effort can be said inside the conversation it is, and what came before stays in the cache.
    fn note_effort(&mut self) {
        let wanted = self.model.effort(&self.effort);
        if self.meta.told.effort.is_empty() || self.transcript.is_empty() {
            self.meta.told.effort = wanted.into();
        } else if self.model.effort_inside && self.transcript.effort().unwrap_or(self.first_effort().into()) != wanted {
            self.transcript.push_effort(wanted);
        }
    }

    /// The effort at the beginning of every request.
    fn first_effort(&self) -> &str {
        self.model.effort(if self.model.effort_inside { &self.meta.told.effort } else { &self.effort })
    }

    /// Tells the model which files are not as its context says, after the person took turns back.
    fn note_stale(&mut self) {
        let files = std::mem::take(&mut self.meta.told.stale);
        if !files.is_empty() {
            self.note(&format!("files that may no longer be as you know them: {}", listed(files)));
        }
    }

    /// Tells the model something along with the person's next message.
    pub fn note(&mut self, text: &str) {
        self.meta.told.notes.push(format!("[harness] {text}"));
    }

    /// Tells the model about the sandbox again after something about it changed.
    fn note_limits(&mut self) {
        let limits = self.sandbox.describe();
        if self.meta.told.limits != limits {
            self.meta.told.notes.push(format!("[harness] sandbox: {limits}"));
            self.meta.told.limits = limits;
        }
    }

    /// From now on the work may take this long, as when something else ends it then.
    pub fn limit_time(&mut self, limit: Duration) {
        (self.time, self.warned) = (Some((Instant::now(), limit)), false);
    }

    pub fn time_limit(&self) -> Option<Duration> {
        self.time.map(|(_, limit)| limit)
    }

    /// Once a fifth of the time is left, the model hears it, so that the work is not cut off half done.
    fn note_time(&mut self) {
        let Some((begun, limit)) = self.time else { return };
        let left = limit.saturating_sub(begun.elapsed());
        if !self.warned && left <= limit / 5 {
            self.warned = true;
            let (left, all) = (minutes(left), minutes(limit));
            self.note(&format!(
                "{left} of {all} minutes are left: make sure that what you have works and is where it belongs, then \
                 reply."
            ));
        }
    }

    /// What the model is told about its own use of context, money and time.
    fn status(&self, seconds: f64) -> String {
        let m = &self.meta;
        let time = match self.time {
            Some((begun, limit)) => format!("{:.1} of {} min", begun.elapsed().as_secs_f64() / 60.0, minutes(limit)),
            None => format!("{:.1} min", seconds / 60.0),
        };
        format!(
            "[harness] round {} | context {} / {} tokens | in {} (cached {}) out {} | ${:.2} | {time}",
            m.round,
            grouped(m.told.context),
            grouped(self.model.window),
            grouped(m.usage.sent()),
            grouped(m.usage.cache_read),
            grouped(m.usage.output),
            m.cost,
        )
    }

    fn flush_notes(&mut self) {
        if !self.meta.told.notes.is_empty() {
            let text = std::mem::take(&mut self.meta.told.notes).join("\n");
            self.transcript.push_note(&text, self.model.system_notes);
            self.log(Record::Note { text });
        }
    }

    fn adopt_edit(&mut self, by_person: bool) -> io::Result<()> {
        let effort = self.transcript.effort();
        match self.transcript.adopt_edit(self.meta.told.context as usize, self.model.thinking)? {
            Adopted::Unchanged => {}
            Adopted::Ignored(why) => {
                self.meta
                    .told
                    .notes
                    .push(format!("[harness] the edit of your context was not used, the old one stays: {why}"));
                self.log(Record::EditRefused { why: why.clone() });
                self.emit(Event::EditRefused(why));
            }
            Adopted::Edited(edit) => {
                self.meta.told.context = edit.tokens_after as u64;
                (self.edited, self.cache_entry) = (true, None);
                // What comes before the change is in the cache still, and a mark there finds it.
                self.ends.retain(|end| *end < edit.first_changed);
                self.ends.push(edit.first_changed);
                // What the person chose is not for the model to change. After one of their edits it is said anew anyway.
                if let Some(effort) = effort.filter(|e| !by_person && self.transcript.effort().as_ref() != Some(e)) {
                    self.transcript.restore_effort(&effort, edit.first_changed);
                }
                // Paid in full once more only if the cache would still have it.
                let price = if self.cache_gone() { String::new() } else { self.price_of(&edit) };
                self.meta.told.notes.push(format!(
                    "[harness] your edited context is in use: {} -> {} messages, about {} tokens.{price}",
                    edit.messages_before,
                    edit.messages_after,
                    grouped(self.meta.told.context),
                ));
                self.log(Record::Edited { edit: edit.clone(), by_person });
                self.emit(Event::Edited { edit, by_person });
                self.emit(Event::Meter(self.meter()));
            }
        }
        Ok(())
    }

    /// Tells the model whether the edit it left for later can be used, when it is new.
    fn look_at_later(&mut self) {
        match self.transcript.look_at_later() {
            Some(Ok(())) => self.note(&format!("{LATER} is kept: it is used when the cache is gone anyway.")),
            Some(Err(why)) => self.note(&format!("{LATER} cannot be used as it is: {why}")),
            None => {}
        }
    }

    /// Uses the edit that the model left for when the cache is gone anyway.
    fn take_later(&mut self) -> io::Result<()> {
        match self.transcript.take_later() {
            Some(Ok(())) => {
                self.note(&format!("the cache was gone, so the edit in {LATER} is used now."));
                let edited = self.edited;
                self.adopt_edit(false)?;
                self.edited = edited; // the cache was lost for another reason
            }
            Some(Err(why)) => self.note(&format!("{LATER} was not used: {why}")),
            None => {}
        }
        Ok(())
    }

    fn count_usage(&mut self, reply: &Reply) {
        let miss = self.missed(&reply.usage);
        let (m, u) = (&mut self.meta, &reply.usage);
        m.round += 1;
        m.told.context = u.context();
        m.usage.add(u);
        m.last = *u;
        let cost = self.model.cost(u);
        m.cost += cost + std::mem::take(&mut *self.spent_aside.lock().unwrap());
        let round = m.round;
        let (model, served_by, id) = (reply.model.clone(), reply.served_by.clone(), reply.id.clone());
        self.log(Record::Round { round, usage: *u, cost, model, served_by, id });
        self.emit(Event::Meter(self.meter()));
        if let Some(miss) = miss {
            self.log(Record::Missed(miss.clone()));
            self.emit(Event::Missed(miss));
        }
    }

    /// One reply, through retries and through an edit that the API does not accept.
    async fn request_reply(&mut self) -> io::Result<Result<Reply, End>> {
        let (mut failed, mut unreached, mut stripped) = (0, 0, false);
        loop {
            self.emit(Event::Thinking);
            let failure = match self.send().await {
                Some(Ok(reply)) => {
                    self.transcript.accepted()?;
                    return Ok(Ok(reply));
                }
                Some(Err(failure)) => failure,
                None => return Ok(Err(End::Interrupted)),
            };
            if failure.rejects_thinking() && !stripped {
                stripped = true;
                self.transcript.strip_thinking(0);
                self.transcript.save()?;
                continue;
            }
            if failure.rejects_history() && self.roll_back(&failure)? {
                continue;
            }
            let (tried, most) = if failure.status == 0 { (&mut unreached, REACHES) } else { (&mut failed, ATTEMPTS) };
            *tried += 1;
            if !failure.retry || *tried == most || failure.context_full() {
                return Ok(Err(End::Stopped(explain(&failure))));
            }
            let wait = failure.retry_after.unwrap_or(self.retry_after * (1 << (*tried - 1).min(5)));
            self.log(Record::Retried { why: failure.text.clone(), wait: wait.as_secs_f64() });
            self.emit(Event::Retrying { why: failure.text, wait });
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.cancel.cancelled() => return Ok(Err(End::Interrupted)),
            }
        }
    }

    /// Sends the context once. `None` when the person stopped it; what they could read until then is kept.
    async fn send(&mut self) -> Option<Result<Reply, Failure>> {
        let (sent, read_at, started) = (self.transcript.items().len(), SystemTime::now(), Instant::now());
        let (mut heard, mut thought_for) = (String::new(), Duration::ZERO);
        let mut on = |delta: Delta| {
            let _ = self.events.send(match delta {
                Delta::Text(t) => {
                    heard.push_str(&t);
                    Event::Text(t)
                }
                Delta::Update(t) => Event::Update(t),
                Delta::Thought(t) => {
                    thought_for = started.elapsed();
                    Event::Thought(t)
                }
                Delta::Command(t) => Event::Writing(t),
            });
        };
        let request = Request {
            model: self.model,
            effort: self.first_effort(),
            prompt: &self.meta.told.prompt,
            items: self.transcript.items(),
            ends: &self.ends,
            session: self.session.name(),
        };
        let reply = async {
            let provider = self.accounts.provider(&self.model);
            let auth = self.accounts.auth(&*provider).await?;
            provider.send(&auth, request, &mut on).await
        };
        let outcome = tokio::select! {
            outcome = reply => Some(outcome),
            _ = self.cancel.cancelled() => None,
        };
        match &outcome {
            Some(Ok(reply)) => {
                let tokens = reply.usage.cache_read + reply.usage.cache_write;
                let ends = self.ends.clone();
                self.cache_entry = (tokens > 0).then_some(CacheEntry { sent, ends, read_at, tokens, spent: 0.0 });
                self.ends.push(sent);
                if self.ends.len() > 3 {
                    self.ends.remove(0);
                }
                let (thinking, seconds) = (self.model.thinking, thought_for.as_secs_f64());
                let records = reply.message.iter().flat_map(|m| journal::of_reply(m, thinking, seconds));
                records.for_each(|record| self.log(record));
            }
            Some(Err(_)) => {}
            None => {
                if !heard.trim().is_empty() {
                    self.transcript.push(said(heard.trim_end()));
                    self.log(Record::Answer { text: heard });
                }
                self.meta.told.notes.push("[harness] the person interrupted you.".into());
            }
        }
        outcome
    }

    fn roll_back(&mut self, failure: &Failure) -> io::Result<bool> {
        if !self.transcript.rollback()? {
            return Ok(false);
        }
        self.meta.told.notes.push(format!(
            "[harness] the API refused your edited context, so the last accepted one is back. What you did since then \
             is missing from it, but its effects on disk remain. The error: {}",
            failure.text
        ));
        self.flush_notes();
        self.transcript.save()?;
        self.log(Record::EditRefused { why: failure.text.clone() });
        self.emit(Event::EditRefused(failure.text.clone()));
        Ok(true)
    }
}

/// Why a turn ended, for the person.
fn explain(failure: &Failure) -> String {
    match failure.status {
        _ if failure.context_full() => CONTEXT_FULL.into(),
        401 => format!("HTTP 401: {}\nType /login to sign in again.", failure.text),
        status if status > 200 => format!("HTTP {status}: {}", failure.text),
        _ => failure.text.clone(),
    }
}

/// Names of files for the model, the first of them if there are many.
fn listed(mut names: Vec<String>) -> String {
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
