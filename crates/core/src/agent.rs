//! The loop. It sends the context, runs the commands the model asks for, and adds what they print. Everything else is
//! the model's decision.

use std::collections::{HashSet, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use crate::Cancel;
use crate::ask::Person;
use crate::auth::Accounts;
use crate::bash;
use crate::provider::{Call, Delta, Failure, Model, Reply, Request, Stop, Usage};
use crate::sandbox::{Access, Sandbox};
use crate::session::{Meta, Session};
use crate::transcript::{Adopted, Edit, Transcript, message, said};

const ATTEMPTS: u32 = 6;
/// When an entry is refreshed, counted from the last time it was read.
pub const REFRESH_AFTER: Duration = Duration::from_secs(240);

/// The last request, as far as its cache entry can still be kept alive.
struct Warm {
    /// How many messages it had, and where the ones before it ended: enough to send the same request again.
    sent: usize,
    ends: Vec<usize>,
    /// By the wall clock, which goes on while the computer sleeps.
    read_at: SystemTime,
    tokens: u64,
    /// What keeping it alive has cost so far.
    spent: f64,
}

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
    /// The model is writing a command.
    Writing,
    Started {
        command: String,
        description: String,
        output: PathBuf,
    },
    Finished {
        label: String,
        ok: bool,
        took: Duration,
        last: Vec<String>,
    },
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
    pub sandbox: Sandbox,
    /// Who decides about a command that needs more than the sandbox gives. Without anyone it is not run.
    pub person: Person,
    /// Commands the person let out of the sandbox for the rest of the session, word for word.
    allowed: HashSet<String>,
    accounts: Accounts,
    transcript: Transcript,
    meta: Meta,
    prompt: String,
    ends: Vec<usize>,
    warm: Option<Warm>,
    notes: Vec<String>,
    events: UnboundedSender<Event>,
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
        let transcript = Transcript::open(&session.dir, &session.trace)?;
        let prompt =
            include_str!("prompt.md").trim_end().replace("{transcript}", &transcript.path().display().to_string());
        Ok(Self {
            model,
            effort: effort.to_string(),
            meta: session.load(),
            session,
            cancel: Cancel::new(),
            inbox: Inbox::default(),
            refresh_after: Some(REFRESH_AFTER),
            sandbox,
            person: Person::default(),
            allowed: HashSet::new(),
            accounts,
            transcript,
            prompt,
            ends: Vec::new(),
            warm: None,
            notes: Vec::new(),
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
            context: m.context,
            window: self.model.window,
            cost: m.cost,
            usage: m.usage,
            last: m.last,
            refreshes: m.refreshes,
            refresh_cost: m.refresh_cost,
        }
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// One turn: the person's message, then rounds until the model replies without a command.
    pub async fn turn(&mut self, text: &str) -> io::Result<End> {
        let started = Instant::now();
        self.cancel.reset();
        self.adopt(true)?;
        if self.meta.provider != self.model.provider {
            self.transcript.hand_over();
            self.meta.provider = self.model.provider.into();
        }
        let limits = self.sandbox.describe();
        if self.meta.title.is_empty() {
            self.meta.title = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect();
        }
        if self.transcript.is_empty() {
            self.transcript.push_user(&(self.session.environment(&limits) + text));
            self.meta.limits = limits;
        } else {
            self.transcript.push_user(text);
            self.tell_limits();
        }
        self.flush_notes();
        self.transcript.save()?;
        let before = self.meta.seconds;
        let end = self.rounds(started, before).await;
        self.meta.seconds = before + started.elapsed().as_secs_f64();
        self.adopt(true)?; // saving must not overwrite what the person changed during the last reply
        self.transcript.save()?;
        self.session.save(&self.meta)?;
        end
    }

    async fn rounds(&mut self, started: Instant, before: f64) -> io::Result<End> {
        let mut empty = 0;
        loop {
            let reply = match self.call().await? {
                Ok(reply) => reply,
                Err(end) => return Ok(end),
            };
            self.account(&reply);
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
                let (results, stopped) = self.run(reply.calls).await?;
                self.transcript.push(message("user", results));
                self.adopt(false)?;
                if stopped {
                    self.notes.push("[harness] the person interrupted you.".into());
                    return Ok(End::Interrupted);
                }
            }
            match reply.stop {
                Stop::ContextFull => {
                    return Ok(End::Stopped("the context is full: shorten it with /context, or /new".into()));
                }
                Stop::MaxTokens => self.notes.push("[harness] your reply was cut off at the output limit.".into()),
                _ if matches!(self.transcript.items().last(), Some(m) if crate::transcript::role(m) == "assistant") => {
                    return Ok(End::Done);
                }
                _ => {}
            }

            let waiting: Vec<String> = self.inbox.lock().unwrap().drain(..).collect();
            for text in waiting {
                self.transcript.push_user(&text);
                self.emit(Event::Delivered(text));
            }
            let seconds = before + started.elapsed().as_secs_f64();
            self.notes.push(self.status(seconds));
            self.flush_notes();
            self.transcript.save()?;
            self.session.save(&self.meta)?;
        }
    }

    pub fn cwd(&self) -> &std::path::Path {
        &self.session.cwd
    }

    /// Tells the model about the sandbox again after something about it changed.
    fn tell_limits(&mut self) {
        let limits = self.sandbox.describe();
        if self.meta.limits != limits {
            self.notes.push(format!("[harness] sandbox: {limits}"));
            self.meta.limits = limits;
        }
    }

    /// What the model is told about its own use of context, money and time.
    fn status(&self, seconds: f64) -> String {
        let m = &self.meta;
        format!(
            "[harness] round {} | context {} / {} tokens | in {} (cached {}) out {} | ${:.2} | {:.1} min",
            m.round,
            grouped(m.context),
            grouped(self.model.window),
            grouped(m.usage.sent()),
            grouped(m.usage.cache_read),
            grouped(m.usage.output),
            m.cost,
            seconds / 60.0
        )
    }

    fn flush_notes(&mut self) {
        if !self.notes.is_empty() {
            let text = std::mem::take(&mut self.notes).join("\n");
            self.transcript.push_note(&text, self.model.system_notes);
        }
    }

    fn adopt(&mut self, by_person: bool) -> io::Result<()> {
        match self.transcript.adopt_edit(self.meta.context as usize, self.model.thinking)? {
            Adopted::Unchanged => {}
            Adopted::Ignored(why) => {
                self.notes.push(format!("[harness] the edit of your context was not used, the old one stays: {why}"));
                self.emit(Event::EditRefused(why));
            }
            Adopted::Edited(edit) => {
                self.meta.context = edit.tokens_after as u64;
                self.notes.push(format!(
                    "[harness] your edited context is in use: {} -> {} messages, about {} tokens.",
                    edit.messages_before,
                    edit.messages_after,
                    grouped(self.meta.context)
                ));
                self.emit(Event::Edited { edit, by_person });
                self.emit(Event::Meter(self.meter()));
            }
        }
        Ok(())
    }

    /// Runs the calls in order: one may depend on what the one before it did. Returns the results, and whether the
    /// person stopped them.
    async fn run(&mut self, calls: Vec<Call>) -> io::Result<(Value, bool)> {
        let mut results = Vec::new();
        let mut stopped = false;
        for (k, call) in calls.into_iter().enumerate() {
            let result = |text: String, error: bool| {
                let mut v = json!({"type": "tool_result", "tool_use_id": call.id, "content": text});
                if error {
                    v["is_error"] = true.into();
                }
                v
            };
            if stopped {
                results.push(result("[not run: interrupted by the person]".into(), true));
                continue;
            }
            let input = match &call.input {
                Ok(input) => input,
                Err(why) => {
                    results.push(result(why.clone(), true));
                    continue;
                }
            };
            let access = match self.permit(input).await {
                Permit::Run(access) => access,
                Permit::Refused(why) => {
                    results.push(result(why.into(), true));
                    continue;
                }
                Permit::Stop => {
                    stopped = true;
                    results.push(result("[not run: interrupted by the person]".into(), true));
                    continue;
                }
            };
            let path = bash::output_path(&self.session.dir, self.meta.round, k + 1);
            self.emit(Event::Started {
                command: input.command.clone(),
                description: input.description.clone(),
                output: path.clone(),
            });
            let finished = |label: String, ok, took| {
                let last = if ok { Vec::new() } else { bash::last_lines(&path, 3) };
                Event::Finished { label, ok, took, last }
            };
            let begun = Instant::now();
            let outcome = match self.sandbox.command(&input.command, access, &self.session.dir) {
                Ok(mut command) => {
                    command.current_dir(&self.session.cwd).env("EMPTINESS_SESSION", &self.session.dir);
                    let cancel = self.cancel.clone();
                    self.meanwhile(bash::run(command, input.timeout_s, &path, &cancel)).await
                }
                Err(e) => Err(e),
            };
            match outcome {
                Ok(Some(mut out)) => {
                    let held = self.sandbox.lacks(Access::Full) && access != Some(Access::Full);
                    if held && out.code != Some(0) && looks_blocked(&out.text) {
                        out.text += "\n[the sandbox may have stopped this; if the command needs it, ask with access]";
                    }
                    let label = match (out.timed_out, out.code) {
                        (true, _) => "timeout".into(),
                        (_, Some(code)) => format!("exit {code}"),
                        (_, None) => "signal".into(),
                    };
                    self.emit(finished(label, out.code == Some(0) && !out.timed_out, out.took));
                    results.push(result(out.text, false));
                }
                Ok(None) => {
                    stopped = true;
                    self.emit(finished("stopped".into(), false, begun.elapsed()));
                    results.push(result("[interrupted by the person before this finished]".into(), true));
                }
                Err(e) => {
                    self.emit(finished("not run".into(), false, Duration::ZERO));
                    results.push(result(format!("bash could not be started: {e}"), true));
                }
            }
        }
        Ok((Value::Array(results), stopped))
    }

    /// Whether a command may run, and how. The person decides about what goes beyond the sandbox.
    async fn permit(&mut self, input: &bash::Input) -> Permit {
        let Some(access) = input.access.filter(|a| self.sandbox.lacks(*a)) else {
            return Permit::Run(input.access);
        };
        if access == Access::Full && self.allowed.contains(&input.command) {
            return Permit::Run(Some(access));
        }
        if !self.person.is_there() {
            return Permit::Refused("[not run: it needs more than the sandbox gives, and there is nobody to ask]");
        }
        let (title, session) = match access {
            Access::Network => ("needs the network", "open it for this session"),
            Access::Full => ("needs to leave the sandbox", "always allow this exact command in this session"),
        };
        let choices = [('y', "allow once"), ('a', session), ('n', "no")];
        let (person, cancel) = (self.person.clone(), self.cancel.clone());
        let answer = self
            .meanwhile(async {
                tokio::select! {
                    answer = person.choose(title, &input.reason, Some(&input.command), &choices) => Some(answer),
                    _ = cancel.cancelled() => None,
                }
            })
            .await;
        match answer {
            None => Permit::Stop,
            Some(Some('y')) => Permit::Run(Some(access)),
            Some(Some('a')) => {
                match access {
                    Access::Network => self.sandbox.network = true,
                    Access::Full => drop(self.allowed.insert(input.command.clone())),
                }
                self.tell_limits();
                Permit::Run(Some(access))
            }
            Some(_) => Permit::Refused("[not run: the person said no]"),
        }
    }

    /// Waits for something that takes its time, and keeps the prompt cache alive for as long.
    async fn meanwhile<T>(&mut self, work: impl Future<Output = T>) -> T {
        let mut work = std::pin::pin!(work);
        loop {
            tokio::select! {
                biased;
                done = &mut work => return done,
                _ = wait(self.refresh_in()) => {}
            }
            // The work does not wait for the refresh, whatever becomes of it.
            tokio::select! {
                biased;
                done = &mut work => return done,
                _ = self.refresh() => {}
            }
        }
    }

    /// How long until the cache entry of the last request should be read again. `None` when it is not worth it.
    ///
    /// Without this, a command that runs longer than the entry lives makes the next request write the whole context
    /// again. A refresh only reads it, which is far cheaper, until many of them together cost what they save.
    fn refresh_in(&self) -> Option<Duration> {
        let (after, warm, life) = (self.refresh_after?, self.warm.as_ref()?, self.model.cache_life?);
        let (read, write) = self.model.cache_cost(warm.tokens);
        let age = warm.read_at.elapsed().unwrap_or_default();
        (age < life && warm.spent + read < write - read).then(|| after.saturating_sub(age))
    }

    async fn refresh(&mut self) {
        // Looked at again: the computer may have slept since.
        let Some(warm) = self.warm.as_ref().filter(|_| self.refresh_in().is_some()) else {
            self.warm = None;
            return;
        };
        let read_at = SystemTime::now();
        let request = Request {
            model: self.model,
            effort: self.model.effort(&self.effort),
            prompt: &self.prompt,
            items: &self.transcript.items()[..warm.sent],
            ends: &warm.ends,
        };
        let provider = self.accounts.provider(&self.model);
        let outcome = match self.accounts.auth(&*provider).await {
            Ok(auth) => provider.keep_cache(&auth, request).await,
            Err(failure) => Err(failure),
        };
        let Some(mut warm) = self.warm.take() else { return };
        match outcome {
            Ok(usage) => {
                let cost = self.model.cost(&usage);
                self.meta.refreshes += 1;
                self.meta.refresh_cost += cost;
                self.meta.cost += cost;
                self.emit(Event::Meter(self.meter()));
                // If something was written the entry was gone already, and another refresh would save nothing.
                if usage.cache_read >= warm.tokens && usage.cache_write == 0 {
                    (warm.read_at, warm.spent) = (read_at, warm.spent + cost);
                    self.warm = Some(warm);
                }
            }
            // A gateway that does not know such requests will not learn it.
            Err(failure) if matches!(failure.status, 400 | 404 | 422) => self.refresh_after = None,
            // Any other failure lets the entry expire. It is not worth a second attempt, or the person's attention.
            Err(_) => {}
        }
    }

    fn account(&mut self, reply: &Reply) {
        let (m, u) = (&mut self.meta, &reply.usage);
        m.round += 1;
        m.context = u.context();
        m.usage.add(u);
        m.last = *u;
        m.cost += self.model.cost(u);
        self.emit(Event::Meter(self.meter()));
    }

    /// One reply, through retries and through an edit that the API does not accept.
    async fn call(&mut self) -> io::Result<Result<Reply, End>> {
        let (mut attempt, mut stripped) = (0, false);
        loop {
            self.emit(Event::Thinking);
            let mut heard = String::new();
            let sent = self.transcript.items().len();
            let read_at = SystemTime::now();
            let outcome = {
                let request = Request {
                    model: self.model,
                    effort: self.model.effort(&self.effort),
                    prompt: &self.prompt,
                    items: self.transcript.items(),
                    ends: &self.ends,
                };
                let events = self.events.clone();
                let mut on = |delta: Delta| {
                    let _ = events.send(match delta {
                        Delta::Text(t) => {
                            heard.push_str(&t);
                            Event::Text(t)
                        }
                        Delta::Update(t) => Event::Update(t),
                        Delta::Thought(t) => Event::Thought(t),
                        Delta::Command => Event::Writing,
                    });
                };
                let provider = self.accounts.provider(&self.model);
                let reply = async {
                    let auth = self.accounts.auth(&*provider).await?;
                    provider.send(&auth, request, &mut on).await
                };
                tokio::select! {
                    outcome = reply => Some(outcome),
                    _ = self.cancel.cancelled() => None,
                }
            };
            let failure = match outcome {
                Some(Ok(reply)) => {
                    self.transcript.accepted()?;
                    let tokens = reply.usage.cache_read + reply.usage.cache_write;
                    let ends = self.ends.clone();
                    self.warm = (tokens > 0).then_some(Warm { sent, ends, read_at, tokens, spent: 0.0 });
                    self.ends.push(sent);
                    if self.ends.len() > 3 {
                        self.ends.remove(0);
                    }
                    return Ok(Ok(reply));
                }
                Some(Err(failure)) => failure,
                None => {
                    if !heard.trim().is_empty() {
                        self.transcript.push(said(heard.trim_end()));
                    }
                    self.notes.push("[harness] the person interrupted you.".into());
                    return Ok(Err(End::Interrupted));
                }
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
            if failure.context_full() {
                return Ok(Err(End::Stopped("the context is full: shorten it with /context, or /new".into())));
            }
            attempt += 1;
            if !failure.retry || attempt == ATTEMPTS {
                let status = if failure.status > 200 { format!("HTTP {}: ", failure.status) } else { String::new() };
                return Ok(Err(End::Stopped(format!("{status}{}", failure.text))));
            }
            let wait = failure.retry_after.unwrap_or(Duration::from_secs(1 << (attempt - 1).min(5)));
            self.emit(Event::Retrying { why: failure.text, wait });
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.cancel.cancelled() => return Ok(Err(End::Interrupted)),
            }
        }
    }

    fn roll_back(&mut self, failure: &Failure) -> io::Result<bool> {
        if !self.transcript.rollback()? {
            return Ok(false);
        }
        self.notes.push(format!(
            "[harness] the API refused your edited context, so the last accepted one is back. What you did since then \
             is missing from it, but its effects on disk remain. The error: {}",
            failure.text
        ));
        self.flush_notes();
        self.transcript.save()?;
        self.emit(Event::EditRefused(failure.text.clone()));
        Ok(true)
    }
}

/// What became of the question whether a command may run.
enum Permit {
    Run(Option<Access>),
    Refused(&'static str),
    Stop,
}

/// Whether a failed command reads as if the sandbox was the reason. Only a hint for the model.
fn looks_blocked(output: &str) -> bool {
    let signs =
        ["peration not permitted", "EPERM", "ould not resolve host", "nodename nor servname", "PermissionError"];
    signs.iter().any(|s| output.contains(s))
}

async fn wait(time: Option<Duration>) {
    match time {
        Some(time) => tokio::time::sleep(time).await,
        None => std::future::pending().await,
    }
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
    fn the_cache_is_kept_only_while_that_is_worth_it() {
        let dir = std::env::temp_dir().join(format!("emptiness-agent-{}", std::process::id()));
        let session = Session::create(&dir, &dir).unwrap();
        let sandbox = Sandbox::new(crate::Mode::Workspace, &dir, &dir);
        let events = tokio::sync::mpsc::unbounded_channel().0;
        let mut agent =
            Agent::new(Accounts::new(&dir), session, Model::find("opus").unwrap(), "high", sandbox, events).unwrap();
        assert!(agent.refresh_in().is_none(), "nothing was sent yet");

        let warm = |age: u64, spent: f64| {
            let read_at = SystemTime::now() - Duration::from_secs(age);
            Some(Warm { sent: 1, ends: Vec::new(), read_at, tokens: 100_000, spent })
        };
        agent.warm = warm(100, 0.0);
        assert!((139..=140).contains(&agent.refresh_in().unwrap().as_secs()));
        agent.warm = warm(250, 0.0);
        assert_eq!(agent.refresh_in(), Some(Duration::ZERO));
        agent.warm = warm(301, 0.0);
        assert!(agent.refresh_in().is_none(), "expired, for example while the computer slept");

        // 100,000 tokens: $0.02 to read, $0.50 to write again.
        agent.warm = warm(100, 0.45);
        assert!(agent.refresh_in().is_some());
        agent.warm = warm(100, 0.47);
        assert!(agent.refresh_in().is_none(), "more refreshes would cost what they save");
        agent.warm = warm(100, 0.0);
        agent.model = Model::find("deepseek").unwrap();
        assert!(agent.refresh_in().is_none(), "its cache lives for hours");
        agent.model = Model::find("opus").unwrap();
        agent.refresh_after = None;
        assert!(agent.refresh_in().is_none());
    }
}
