//! The loop. It sends the context, runs the commands the model asks for, and adds what they print. Everything else is
//! the model's decision.

mod aside;
mod cache;
mod commands;
mod jobs;
mod long;
mod notes;
mod reader;
mod request;
mod room;
mod summary;
mod turns;

use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;

use crate::Cancel;
use crate::ask::Person;
use crate::auth::Accounts;
use crate::bash;
use crate::jobs::Job;
use crate::journal::{Finished, Journal, Miss, Record};
use crate::message::{Part, message, parts, role, said, text_of};
use crate::picture;
use crate::provider::{LULL, Model, Remedy, Reply, Stop, Usage, models};
use crate::sandbox::{Sandbox, Search};
use crate::search::Searches;
use crate::session::{Meta, Session};
use crate::transcript::{Adopted, Edit, Transcript};
use crate::undo::Undo;
use cache::CacheEntry;
use long::Long;
use notes::PROMPT;

pub use crate::message::{HARNESS, from_harness};
use aside::Doing;
pub use aside::{Answer, Aside, Look, Progress};
pub use cache::{Loss, REFRESH_AFTER, WORTH_A_WORD};
pub use notes::{grouped, minutes};

/// How many replies in a row may be empty or cut off before the turn ends. Each of them is paid for.
const IDLE: u32 = 3;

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
    /// How long nothing may come from the service before it is asked again, see [`LULL`].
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
            self.cache_entry = None;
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
        if matches!(end, Ok(End::Interrupted)) {
            self.note("the person interrupted you.");
        }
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

    /// From now on the work may take this long, as when something else ends it then.
    pub fn limit_time(&mut self, limit: Duration) {
        (self.time, self.warned) = (Some((Instant::now(), limit)), false);
    }

    pub fn time_limit(&self) -> Option<Duration> {
        self.time.map(|(_, limit)| limit)
    }

    /// How much every request holds beside the messages, in characters: the prompt and the tool. No edit changes them.
    fn beside(&self) -> usize {
        self.meta.told.prompt.len() + self.meta.told.tool.to_string().len()
    }

    fn adopt_edit(&mut self, by: By) -> io::Result<()> {
        let by_person = by == By::Person;
        let effort = self.transcript.effort();
        let (context, beside) = (self.meta.told.context as usize, self.beside());
        match self.transcript.adopt_edit(context, beside, self.model.thinking, by == By::Model)? {
            Adopted::Unchanged => {}
            Adopted::Ignored(why) => {
                self.note(&format!("the edit of your context was not used, the old one stays: {why}"));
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
                self.note(&match by {
                    By::Rule(gone) => format!(
                        "your context had grown too large, so {gone} were taken out: {before} -> about {now} \
                         tokens. All that was said is still there, and so are your files. Go on from there, and look up \
                         again only what the next step cannot do without."
                    ),
                    By::Summary { text, wanted } => {
                        edit.summary = Some(text);
                        let next = if wanted { "" } else { " Go on with the next step." };
                        format!(
                            "your summary is in use: {before} -> about {now} tokens.{next} What \
                             earlier commands printed is still in $EMPTINESS_SESSION/outputs."
                        )
                    }
                    _ => format!(
                        "your edited context is in use: {} -> {} messages, about {now} tokens.{price}",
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
}
