//! What the loop needs from a service that runs models, and the parts every one of them shares.
//!
//! A provider knows three things: its models, how to sign in to it, and how to send a request. It neither stores
//! sign-ins nor talks to the terminal: [`crate::auth`] keeps what `sign_in` returns and hands it back with each request,
//! and questions go through [`Person`]. To add one, implement [`Provider`] and name it in [`all`].

pub mod claude;

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ask::Person;
use crate::auth::{Auth, Credential, OAuth};
use crate::bash;
use crate::transcript::Raw;

pub type Later<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

pub trait Provider {
    /// Its name in the file of sign-ins and in [`Model::provider`].
    fn id(&self) -> &'static str;

    /// Its name for the person.
    fn name(&self) -> &'static str;

    /// The environment variable that can hold its key.
    fn variable(&self) -> &'static str;

    /// Asks the person for whatever it takes to sign in: a key, or a visit to the browser.
    fn sign_in<'a>(&'a self, person: &'a Person) -> Later<'a, SignIn>;

    /// A sign-in that is there without this program's doing, such as an environment variable.
    fn ambient(&self) -> Option<Auth>;

    /// A new access token for one that runs out. Called with the file of sign-ins locked.
    fn renew<'a>(&'a self, _old: &'a OAuth) -> Later<'a, Result<OAuth, Failure>> {
        Box::pin(async { Err(Failure::fatal("this sign-in cannot be renewed; sign in again with /login")) })
    }

    fn send<'a>(
        &'a self,
        auth: &'a Auth,
        request: Request<'a>,
        on: &'a mut dyn FnMut(Delta),
    ) -> Later<'a, Result<Reply, Failure>>;

    /// Sends a request again for no reply, which only starts the lifetime of its prompt cache anew.
    fn keep_cache<'a>(&'a self, _auth: &'a Auth, _request: Request<'a>) -> Later<'a, Result<Usage, Failure>> {
        Box::pin(async { Err(Failure { status: 404, ..Failure::fatal("no such request") }) })
    }
}

/// How an attempt to sign in ended.
#[derive(Debug)]
pub enum SignIn {
    Done(Credential),
    /// It goes on somewhere else, as this text says.
    Elsewhere(String),
    Failed(String),
    Cancelled,
}

pub fn all() -> Vec<Arc<dyn Provider>> {
    vec![Arc::new(claude::Claude::default())]
}

pub fn models() -> Vec<Model> {
    claude::MODELS.to_vec()
}

pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// What differs between models: context window, dollars per million tokens, and what a request may contain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Model {
    pub id: &'static str,
    /// The [`Provider`] that serves it.
    pub provider: &'static str,
    pub window: u64,
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    /// Takes system messages inside the conversation.
    pub system_notes: bool,
    /// Returns what it says between commands as thinking blocks, which `display: "updates"` makes readable.
    pub updates: bool,
}

impl Model {
    /// By its ID, or by a part of it such as `sonnet`: the first match is the newest.
    pub fn find(name: &str) -> Option<Self> {
        let name = name.trim().to_lowercase();
        let all = models();
        let exact = all.iter().find(|m| m.id == name);
        exact.or_else(|| all.iter().find(|m| !name.is_empty() && m.id.contains(&name))).copied()
    }

    /// What it costs to read `tokens` from the cache, and what it costs to write them again.
    pub fn cache_cost(&self, tokens: u64) -> (f64, f64) {
        let read = Usage { cache_read: tokens, ..Usage::default() };
        let write = Usage { cache_write: tokens, ..Usage::default() };
        (self.cost(&read), self.cost(&write))
    }

    pub fn cost(&self, u: &Usage) -> f64 {
        let dollars = u.input as f64 * self.input
            + u.cache_write as f64 * self.cache_write
            + u.cache_read as f64 * self.cache_read
            + u.output as f64 * self.output;
        dollars / 1e6
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Input that was neither read from nor written to the cache.
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

impl Usage {
    /// Everything that was sent, cached or not.
    pub fn sent(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }

    /// The percentage of what was sent that came from the cache. `None` before the first request.
    pub fn hit_rate(&self) -> Option<u64> {
        (self.cache_read * 100).checked_div(self.sent())
    }

    pub fn add(&mut self, other: &Usage) {
        self.input += other.input;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.output += other.output;
    }

    /// The size of the context after this reply.
    pub fn context(&self) -> u64 {
        self.sent() + self.output
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stop {
    /// The model said what it had to say, or called a tool.
    Done,
    /// Cut off at the output limit.
    MaxTokens,
    ContextFull,
    Refusal(String),
}

#[derive(Debug)]
pub struct Call {
    pub id: String,
    pub input: Result<bash::Input, String>,
}

#[derive(Debug)]
pub struct Reply {
    /// The assistant message exactly as it has to be sent back. `None` when it is empty.
    pub message: Option<Raw>,
    pub calls: Vec<Call>,
    pub text: String,
    pub stop: Stop,
    pub usage: Usage,
}

/// What arrives while the reply is being written.
#[derive(Debug, Clone, PartialEq)]
pub enum Delta {
    /// A piece of the reply.
    Text(String),
    /// A piece of what the model says between commands.
    Update(String),
    /// The model has begun to write a command.
    Command,
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub status: u16,
    pub text: String,
    pub retry: bool,
    pub retry_after: Option<Duration>,
}

impl Failure {
    pub fn fatal(text: impl Into<String>) -> Self {
        Self { status: 0, text: text.into(), retry: false, retry_after: None }
    }

    pub fn lost(text: impl Into<String>) -> Self {
        Self { status: 0, text: text.into(), retry: true, retry_after: None }
    }

    /// The history itself was refused, which an edit can cause.
    pub fn rejects_history(&self) -> bool {
        let names = ["messages", "tool_", "image"];
        self.status == 400 && !self.context_full() && names.iter().any(|n| self.text.contains(n))
    }

    pub fn rejects_thinking(&self) -> bool {
        self.status == 400 && self.text.contains("thinking") && self.text.contains("signature")
    }

    pub fn context_full(&self) -> bool {
        self.status == 413 || self.text.contains("prompt is too long") || self.text.contains("exceed context limit")
    }
}

/// The conversation and how to answer it. The messages are in the format of the Claude Messages API, which is also the
/// one the model edits; a provider that speaks another turns them into its own.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub model: Model,
    pub effort: &'a str,
    pub prompt: &'a str,
    pub items: &'a [Raw],
    /// How many messages each of the last requests had.
    pub ends: &'a [usize],
}
