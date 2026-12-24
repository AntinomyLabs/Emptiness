//! The loop. It sends the context, runs the commands the model asks for, and adds what they print. Everything else is
//! the model's decision.

mod aside;
mod cache;
mod commands;
mod jobs;
mod long;
mod reader;
mod room;
mod summary;
mod turns;

use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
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
use crate::provider::{Delta, Failure, LULL, Model, Remedy, Reply, Request, Stop, Thinking, Usage, models};
use crate::sandbox::{Sandbox, Search};
use crate::search::Searches;
use crate::session::{Meta, Session};
use crate::transcript::{Adopted, Edit, Part, Raw, Transcript, message, parts, role, said, text_of};
use crate::undo::Undo;
use cache::CacheEntry;
use long::Long;

use aside::Doing;
pub use aside::{Answer, Aside, Look, Progress};
pub use cache::{Loss, REFRESH_AFTER, WORTH_A_WORD};

/// What every model is told at the beginning.
const ALONE: &str = include_str!("prompt.md").trim_ascii_end();
/// What only concerns one that works for somebody who is there.
const PERSON: &str = include_str!("person.md").trim_ascii_end();
const PROMPT: &str = concat!(include_str!("prompt.md"), "\n", include_str!("person.md")).trim_ascii_end();
/// How often a request is tried when the service answers with an error: for about four minutes, unless it asks for more.
const ATTEMPTS: u32 = 12;
/// How often it is tried when replies break off halfway, or nothing comes for ten minutes. Each may be paid for.
const LOST: u32 = 5;
/// How often it is tried when the service cannot be reached: for about a quarter of an hour.
const REACHES: u32 = 30;
/// The longest wait that a service can ask for. If it wants more, as when a limit for the day is reached, the turn ends.
const LONGEST_WAIT: Duration = Duration::from_secs(5 * 60);
/// How many replies in a row may be empty or cut off before the turn ends. Each of them is paid for.
const IDLE: u32 = 3;
/// The least a reply may be long, in tokens. With less there is no use in asking.
const SHORTEST: u64 = 1000;
/// How a message begins that is not from the person.
pub const HARNESS: &str = "[harness] ";
/// And how the line begins that follows every round.
pub const STATUS: &str = "[harness] context ";
/// And how the words begin that stand before what a command printed between two rounds: one that took long, or one of the
/// person. They name the file that has all of it.
pub(crate) const ENDED: &str = "[harness] output of ";
pub(crate) const RAN: &str = "[harness] before this message the person ran a command themself";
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
    /// So is one for a summary of the context.
    Summarizing,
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
    /// A safety classifier declined, and another model is asked instead: why, and which one.
    Declined(String),
    /// A message typed while the model worked has reached it.
    Delivered(String),
    Meter(Meter),
    Missed(Miss),
    /// The service says that it is there, and nothing else.
    Alive,
    /// What commands have left running, whenever that changes.
    Jobs(Vec<Job>),
}

/// Who changed the context.
#[derive(PartialEq)]
enum By {
    Person,
    Model,
    /// The harness, with what it took out.
    Rule(&'static str),
    /// The harness too, with what the model wrote for it, or the person who `wanted` that.
    Summary {
        text: String,
        wanted: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum End {
    Done,
    Interrupted,
    /// The turn stopped for this reason, and what the person can do about it.
    Stopped {
        why: String,
        remedy: Option<Remedy>,
    },
}

impl End {
    fn stopped(why: impl Into<String>) -> Self {
        Self::Stopped { why: why.into(), remedy: None }
    }

    fn context_full() -> Self {
        Self::Stopped { why: "the context is full".into(), remedy: Some(Remedy::Shorten) }
    }
}

/// Messages typed while the model works. They reach it after the commands under way.
#[derive(Clone, Default)]
pub struct Inbox(Arc<Mutex<VecDeque<String>>>);

impl Inbox {
    pub fn add(&self, text: impl Into<String>) {
        self.0.lock().unwrap().push_back(text.into());
    }

    /// Takes back what was said last.
    pub fn take_last(&self) -> Option<String> {
        self.0.lock().unwrap().pop_back()
    }

    pub fn take_all(&self) -> Vec<String> {
        self.0.lock().unwrap().drain(..).collect()
    }

    /// What is waiting, without taking it.
    pub fn waiting(&self) -> Vec<String> {
        self.0.lock().unwrap().iter().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }
}

/// How the agent works, whatever session it is.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Keeps the prompt cache alive during long commands, this long after it was last read. `None` lets it expire.
    pub refresh_after: Option<Duration>,
    /// The wait before a failed request is tried again. It doubles each time, five times at most.
    pub retry_after: Duration,
    /// How long a reply may stand still in the middle of a text before it is asked for again.
    pub lull: Duration,
    /// How long a call waits for a command before it returns, and the command goes on.
    pub patience: Duration,
    /// The work ends when the session has cost so many dollars.
    pub budget: Option<f64>,
    /// How large the context may get, in tokens, before old outputs are taken out of it, if not as usual.
    pub context_limit: Option<u64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            refresh_after: Some(REFRESH_AFTER),
            retry_after: Duration::from_secs(1),
            lull: LULL,
            patience: bash::PATIENCE,
            budget: None,
            context_limit: None,
        }
    }
}

pub struct Agent {
    pub model: Model,
    pub effort: String,
    pub session: Session,
    pub cancel: Cancel,
    pub inbox: Inbox,
    pub settings: Settings,
    /// When the time began that the work may take, and how long that is.
    time: Option<(Instant, Duration)>,
    /// The model was told that little of it is left.
    warned: bool,
    /// Nobody is there to answer.
    alone: bool,
    /// How large the context was when the model was last asked about it, and how large it has to be to be shortened again.
    asked_at: u64,
    full_at: u64,
    pub sandbox: Sandbox,
    /// Whether the network and the search were open from the start.
    open_at_first: (bool, Search),
    /// Who decides about a command that needs more than the sandbox gives. Without anyone it is not run.
    pub person: Person,
    /// Puts what commands look for on the web to the search service.
    pub searches: Searches,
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
    /// How often in a row nothing came of a reply for too long. The next one gets twice the time, as the service may only
    /// be slow.
    stalls: u32,
    /// Commands that took longer than their call.
    long: Vec<Long>,
    /// The last turn ended by itself, so the model goes on when one of them has ended.
    goes_on_alone: bool,
    /// The call whose command is under way. Empty when it is one of the person.
    call: String,
    /// A turn is under way, and what it did to files is not written down yet.
    in_turn: bool,
    /// What questions on the side have cost and is not in `meta` yet.
    spent_aside: Arc<Mutex<f64>>,
    /// For questions on the side.
    doing: Arc<Mutex<Doing>>,
    /// The person has allowed searches, in the work or on the side. Both know it from the other.
    searching: Arc<AtomicBool>,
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
        if meta.told.tool.is_null() {
            (meta.told.tool, meta.told.tool_heard) = (bash::spec(), bash::spec());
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
            settings: Settings::default(),
            open_at_first: (sandbox.network, sandbox.search),
            time: None,
            warned: false,
            alone: false,
            asked_at: 0,
            full_at: 0,
            edited: transcript.edit_pending(),
            sandbox,
            person: Person::default(),
            searches: Searches::default(),
            allowed: HashSet::new(),
            tried_inside: HashSet::new(),
            accounts,
            transcript,
            journal,
            undo,
            ends: Vec::new(),
            cache_entry: None,
            stalls: 0,
            long: Vec::new(),
            goes_on_alone: false,
            call: String::new(),
            in_turn: false,
            spent_aside: Arc::default(),
            doing: Arc::default(),
            searching: Arc::default(),
            _lock: lock,
            events,
        })
    }

    /// An agent for another session. It goes on with the same settings and with what commands have left running. What the
    /// person allowed in this session is over.
    pub fn for_session(&mut self, session: Session) -> io::Result<Self> {
        self.keep_cost()?;
        let mut sandbox = self.sandbox.clone();
        (sandbox.network, sandbox.search) = self.open_at_first;
        sandbox.outside.clear();
        let mut new =
            Self::new(self.accounts.clone(), session, self.model, &self.effort, sandbox, self.events.clone())?;
        (new.settings, new.person, new.time) = (self.settings.clone(), self.person.clone(), self.time);
        new.searches = self.searches.clone();
        new.take_jobs(self);
        Ok(new)
    }

    /// Writes down what was asked on the side since the last round, before nobody goes on here. Nothing else is saved: a
    /// round may be under way.
    pub fn keep_cost(&mut self) -> io::Result<()> {
        let spent = std::mem::take(&mut *self.spent_aside.lock().unwrap());
        if spent == 0.0 {
            return Ok(());
        }
        self.meta.cost += spent;
        let mut saved = self.session.load();
        saved.cost += spent;
        self.session.save(&saved)
    }

    /// The last thing the model said in words.
    pub fn last_answer(&self) -> Option<String> {
        let answers = self.transcript.items().iter().rev().filter(|m| role(m) == "assistant");
        answers.map(|m| text_of(m)).find(|text| !text.trim().is_empty())
    }

    /// What the context consists of.
    pub fn parts(&self) -> Vec<Part> {
        self.transcript.items().iter().flat_map(|item| parts(item)).collect()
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
        match &event {
            Event::Started { command, .. } if self.in_turn => self.is_doing(Doing::Running(command.clone())),
            Event::Finished(_) if self.in_turn => self.is_doing(Doing::Next),
            _ => {}
        }
        let _ = self.events.send(event);
    }

    fn is_doing(&self, now: Doing) {
        *self.doing.lock().unwrap() = now;
    }

    /// A journal that cannot be written is no reason to stop.
    fn log(&self, record: Record) {
        let _ = self.journal.add(&record);
    }

    /// One turn: the person's message, then rounds until the model replies without a command.
    pub async fn turn(&mut self, text: &str) -> io::Result<End> {
        let started = Instant::now();
        self.cancel.reset();
        self.adopt_edit(By::Person)?;
        if self.cache_gone() {
            self.tidy_after_pause()?;
        }
        self.make_room().await?;
        self.begin_turn().await?;
        if self.meta.told.provider != self.model.provider {
            self.transcript.hand_over();
            self.meta.told.provider = self.model.provider.into();
            // Nothing of it is in the cache there.
            self.begin_with_instructions();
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
        // Not among the notes, which can be messages of the system: what a command printed has no such weight.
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
        let (before, chosen) = (self.meta.seconds, self.model);
        let end = self.rounds(started, before).await;
        self.model = chosen; // another one may have stood in for it
        self.meta.seconds = before + started.elapsed().as_secs_f64();
        self.adopt_edit(By::Person)?; // saving must not overwrite what the person changed during the last reply
        self.transcript.save()?;
        self.session.save(&self.meta)?;
        self.finish_turn().await;
        self.goes_on_alone = matches!(end, Ok(End::Done));
        match &end {
            Ok(End::Interrupted) => self.log(Record::Interrupted),
            Ok(End::Stopped { why, remedy }) => self.log(Record::Stopped { why: why.clone(), remedy: *remedy }),
            _ => {}
        }
        end
    }

    async fn rounds(&mut self, started: Instant, before: f64) -> io::Result<End> {
        let (mut idle, chosen) = (0, self.model.name());
        loop {
            let limit = self.longest_reply();
            let reply = match self.request_reply().await? {
                Ok(reply) => reply,
                Err(end) => return Ok(end),
            };
            self.count_usage(&reply);
            self.meta.told.model.clone_from(&chosen);
            if let Stop::Refusal(category) = &reply.stop {
                let why = format!("declined by a safety classifier ({category})");
                let Some(other) = self.model.stand_in(category) else {
                    return Ok(End::stopped(format!("{why}; nothing of it was kept")));
                };
                self.model = other;
                let why = format!("{why}; {} answers for the rest of this turn", other.id);
                self.log(Record::Retried { why: why.clone(), wait: 0.0 });
                self.emit(Event::Declined(why));
                continue;
            }
            let silent = reply.message.is_none() || (reply.calls.is_empty() && reply.text.trim().is_empty());
            let empty = silent && reply.stop == Stop::Done;
            idle = if empty || reply.stop == Stop::MaxTokens { idle + 1 } else { 0 };
            let stuck = || End::stopped(format!("{IDLE} replies in a row were empty or cut off at the output limit"));
            if empty {
                if idle == IDLE {
                    return Ok(stuck());
                }
                continue;
            }
            self.transcript.push(reply.message.unwrap_or_else(|| said("[cut off]")));

            if !reply.calls.is_empty() {
                self.transcript.save_round()?;
                self.session.save(&self.meta)?; // its cost, and its number, which the files of its outputs have
                let (results, stopped) = self.run_calls(reply.calls).await?;
                self.transcript.push(message("user", results));
                self.adopt_edit(By::Model)?;
                if stopped {
                    self.meta.told.notes.push("[harness] the person interrupted you.".into());
                    return Ok(End::Interrupted);
                }
            }
            match reply.stop {
                Stop::ContextFull if !self.shorten(true)? => return Ok(End::context_full()),
                Stop::ContextFull => self.note("your reply was cut off, because the context was full."),
                Stop::MaxTokens if idle == IDLE => return Ok(stuck()),
                Stop::MaxTokens => self.note(&format!(
                    "your reply was cut off at the output limit of {} tokens, thoughts included, and none of its \
                     commands ran. Take a smaller step.",
                    grouped(limit.into())
                )),
                _ if matches!(self.transcript.items().last(), Some(m) if role(m) == "assistant") => {
                    return Ok(End::Done);
                }
                _ => {}
            }

            for text in self.inbox.take_all() {
                self.transcript.push_user(&text);
                self.log(Record::Message { text: text.clone() });
                self.emit(Event::Delivered(text));
            }
            self.make_room().await?;
            let seconds = before + started.elapsed().as_secs_f64();
            self.meta.told.notes.push(self.status(seconds));
            self.note_time();
            self.note_size();
            self.flush_notes();
            self.transcript.save()?;
            self.session.save(&self.meta)?;
        }
    }

    pub fn cwd(&self) -> &std::path::Path {
        &self.session.cwd
    }

    /// Nobody can answer the model in this run, so it need not hear how to work with somebody.
    pub fn work_alone(&mut self) {
        self.alone = true;
        if self.sandbox.search == Search::Ask {
            self.sandbox.search = Search::Off;
        }
        if self.transcript.is_empty() {
            self.begin_with_instructions();
        }
    }

    pub(crate) fn instructions(&self) -> &'static str {
        if self.alone { ALONE } else { PROMPT }
    }

    fn begin_with_instructions(&mut self) {
        let now = self.instructions();
        (self.meta.told.prompt, self.meta.told.instructions) = (now.into(), now.into());
        (self.meta.told.tool, self.meta.told.tool_heard) = (bash::spec(), bash::spec());
    }

    /// Tells the model what a newer version of the program says. At the beginning it would cost the whole cache.
    fn note_instructions(&mut self) {
        let (now, tool, told) = (self.instructions(), bash::spec(), &mut self.meta.told);
        let mut old = now.to_string();
        // More than one needs who works alone does no harm.
        if told.instructions != PROMPT {
            old = std::mem::replace(&mut told.instructions, old);
        }
        if old == ALONE && !self.alone {
            told.notes.push(format!("[harness] somebody is there to answer you from now on.\n{PERSON}"));
            old = now.into();
        }
        let heard = std::mem::replace(&mut told.tool_heard, tool.clone());
        if old != now || heard != tool {
            told.notes.push(newer_instructions(&format!("{old}\n{heard:#}"), &format!("{now}\n{tool:#}")));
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
                "{left} of {all} minutes are left. What you have by then should work and be where it belongs."
            ));
        }
    }

    /// What the model is told after every round. What it has cost is for the person: the model can do nothing about it.
    /// How much more would fit is no reason to keep what is of no use, so that comes only when it gets tight.
    fn status(&self, seconds: f64) -> String {
        let time = match self.time {
            Some((begun, limit)) => format!("{:.1} of {} min", begun.elapsed().as_secs_f64() / 60.0, minutes(limit)),
            None => format!("{:.1} min", seconds / 60.0),
        };
        format!("{STATUS}{} tokens | {time}", grouped(self.meta.told.context))
    }

    fn flush_notes(&mut self) {
        if !self.meta.told.notes.is_empty() {
            let text = std::mem::take(&mut self.meta.told.notes).join("\n");
            self.transcript.push_note(&text, self.model.system_notes);
            self.log(Record::Note { text });
        }
    }

    fn adopt_edit(&mut self, by: By) -> io::Result<()> {
        let by_person = by == By::Person;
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
            Adopted::Edited(mut edit) => {
                edit.forced = matches!(by, By::Rule(_) | By::Summary { .. });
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
                let (now, before) = (grouped(self.meta.told.context), grouped(edit.tokens_before as u64));
                self.meta.told.notes.push(match by {
                    By::Rule(gone) => format!(
                        "[harness] your context had grown too large, so {gone} were taken out: {before} -> about {now} \
                         tokens. All that was said is still there, and so are your files. Go on from there, and look up \
                         again only what the next step cannot do without."
                    ),
                    By::Summary { text, wanted } => {
                        edit.summary = Some(text);
                        let next = if wanted { "" } else { " Go on with the next step." };
                        format!(
                            "[harness] your summary is in use: {before} -> about {now} tokens.{next} What \
                             earlier commands printed is still in $EMPTINESS_SESSION/outputs."
                        )
                    }
                    _ => format!(
                        "[harness] your edited context is in use: {} -> {} messages, about {now} tokens.{price}",
                        edit.messages_before, edit.messages_after,
                    ),
                });
                self.log(Record::Edited { edit: edit.clone(), by_person });
                self.emit(Event::Edited { edit, by_person });
                self.emit(Event::Meter(self.meter()));
            }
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
        let cost = reply.cost(&self.model);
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
            let outcome = self.send().await;
            self.learn_pace(started.elapsed(), matches!(outcome, Some(Ok(_))));
            let failure = match outcome {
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
            let wait = failure.retry_after.unwrap_or(self.settings.retry_after * (1 << (*tried - 1).min(5)));
            self.log(Record::Retried { why: failure.text.clone(), wait: wait.as_secs_f64() });
            self.emit(Event::Retrying { why: failure.text, wait });
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.cancel.cancelled() => return Ok(Err(End::Interrupted)),
            }
        }
    }

    /// How long the next reply may stand still.
    fn lull(&self) -> Duration {
        self.settings.lull * (1 << self.stalls)
    }

    /// A reply took so long, and it came or not. Without a long wait there is no reason to be patient any more.
    fn learn_pace(&mut self, took: Duration, came: bool) {
        if !came && took >= self.lull() {
            self.stalls = (self.stalls + 1).min(3);
        } else if came && took < self.settings.lull {
            self.stalls = 0;
        }
    }

    /// How long a reply may be now. Many services refuse a request if the context and the longest reply together do not
    /// fit into the window. A twentieth of it is left for what came since the context was counted.
    fn longest_reply(&self) -> u32 {
        let left = self.model.window.saturating_sub(self.meta.told.context + self.model.window / 20);
        left.clamp(SHORTEST, self.model.max_tokens.max(SHORTEST as u32).into()).min(self.affordable()) as u32
    }

    /// How many tokens of a reply the rest of the budget pays for, once the context is sent.
    fn affordable(&self) -> u64 {
        let price = self.model.cost(&Usage { output: 1, ..Usage::default() });
        let Some(budget) = self.settings.budget.filter(|_| price > 0.0) else { return u64::MAX };
        let sending = self.model.cost(&self.sending());
        ((budget - self.meta.cost - sending) / price) as u64 // nothing when it is less than that
    }

    /// The context as it was counted last, and whether the next request finds it in the cache.
    fn sending(&self) -> Usage {
        match self.meta.told.context {
            0 => Usage { cache_write: self.transcript.tokens() as u64, ..Usage::default() },
            context if self.edited || self.cache_gone() => Usage { cache_write: context, ..Usage::default() },
            context => Usage { cache_read: context, ..Usage::default() },
        }
    }

    /// Sends the context once. `None` when the person stopped it; what they could read until then is kept. A reply that did
    /// not come to its end is paid for here.
    async fn send(&mut self) -> Option<Result<Reply, Failure>> {
        let (sent, read_at, started) = (self.transcript.items().len(), SystemTime::now(), Instant::now());
        let (mut heard, mut thought_for) = (String::new(), Duration::ZERO);
        let (spent, sending) = (Cell::new(None), self.sending());
        // Where nobody watches, the record is all that shows later why the model did something.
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
        let request = Request {
            model: Model { max_tokens: self.longest_reply(), ..self.model },
            effort: self.first_effort(),
            prompt: &self.meta.told.prompt,
            tool: &self.meta.told.tool,
            items: self.transcript.items(),
            ends: &self.ends,
            session: self.session.name(),
            thoughts,
            spent: &spent,
            lull: self.lull(),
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
                self.meta.told.notes.push("[harness] the person interrupted you.".into());
            }
        }
        outcome
    }

    /// Undoes an edit that the API refused. Returns the edited context, and how large it was.
    fn roll_back(&mut self, failure: &Failure) -> io::Result<Option<(Vec<Raw>, u64)>> {
        let edited = self.transcript.tokens() as u64;
        let Some(items) = self.transcript.rollback()? else { return Ok(None) };
        let undone = (items, self.meta.told.context);
        self.meta.told.context = undone.1 * self.transcript.tokens() as u64 / edited.max(1);
        self.meta.told.notes.push(format!(
            "[harness] the API refused your edited context, so the last accepted one is back. What you did since then \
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
fn long_wait(failure: &Failure) -> Option<String> {
    let minutes = failure.retry_after.filter(|wait| *wait > LONGEST_WAIT)?.as_secs().div_ceil(60);
    let time = if minutes < 120 { format!("{minutes} minutes") } else { format!("{} hours", minutes.div_ceil(60)) };
    Some(format!("It can go on in {time}, says the service."))
}

/// What the harness says where the person would, such as that a command is over. `None` when it is the person's.
pub fn from_harness(text: &str) -> Option<&str> {
    text.strip_prefix(HARNESS)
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
        assert!(PROMPT.starts_with(ALONE) && PROMPT.ends_with(PERSON));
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
