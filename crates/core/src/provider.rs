//! What the loop needs from a service that runs models, and the parts every one of them shares.
//!
//! A provider knows three things: its models, how to sign in to it, and how to send a request. It neither stores
//! sign-ins nor talks to the terminal: [`crate::auth`] keeps what `sign_in` returns and hands it back with each request,
//! and questions go through [`Person`]. To add one, implement [`Provider`] and name it in [`all`].

#[cfg(target_os = "linux")]
pub(crate) mod certificates;
pub mod chatgpt;
pub mod claude;
pub mod deepseek;
mod list;
mod messages;
pub mod openai;
mod responses;
pub mod server;
pub mod vercel;

use std::cell::Cell;
use std::ops::Range;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ask::Person;
use crate::auth::{Auth, Credential, Key, OAuth, Secret};
use crate::bash;
use crate::message::Raw;

pub use list::{Listed, Prices, keep, load, models, old};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;
/// Needs nobody to wait for it, and goes on without them.
pub type Renewal = Pin<Box<dyn Future<Output = Result<OAuth, Failure>> + Send>>;

pub trait Provider {
    /// Its name in the file of sign-ins and in [`Model::provider`].
    fn id(&self) -> &'static str;

    /// Its name for the person.
    fn name(&self) -> &'static str;

    /// The environment variable that can hold its key, if there is one.
    fn variable(&self) -> Option<&'static str> {
        None
    }

    /// Asks the person for whatever it takes to sign in: a key, or a visit to the browser.
    fn sign_in<'a>(&'a self, person: &'a Person) -> BoxFuture<'a, SignIn>;

    /// The same where there is a sign-in already, good or not.
    fn sign_in_again<'a>(&'a self, person: &'a Person, _before: &'a OAuth) -> BoxFuture<'a, SignIn> {
        self.sign_in(person)
    }

    /// Tells the service that a sign-in is not used any more.
    fn sign_out<'a>(&'a self, _old: &'a OAuth) -> BoxFuture<'a, Result<(), Failure>> {
        Box::pin(async { Ok(()) })
    }

    /// A sign-in that is there without this program's doing, such as an environment variable.
    fn ambient(&self) -> Option<Auth> {
        let variable = self.variable()?;
        Some(Auth { key: Key::Api(Secret::new(from_env(variable)?)), source: variable.into() })
    }

    /// Whether the environment names another server in the place of the provider's own. A key that is there too is for
    /// that server, and a stored one is not.
    fn elsewhere(&self) -> bool {
        false
    }

    /// A new access token for one that runs out. Called with the file of sign-ins locked.
    fn renew(&self, _old: OAuth) -> Renewal {
        Box::pin(async { Err(Failure::signed_out("this sign-in cannot be renewed")) })
    }

    /// The models it has now and that this program can talk to, the newest first.
    fn list<'a>(&'a self, auth: &'a Auth) -> BoxFuture<'a, Result<Vec<Listed>, Failure>>;

    /// What to assume of a listed model that this program does not know, where the list says nothing.
    fn unknown(&self) -> Model;

    /// What is left to spend, where the provider tells.
    fn balance<'a>(&'a self, _auth: &'a Auth) -> BoxFuture<'a, Result<Option<String>, Failure>> {
        Box::pin(async { Ok(None) })
    }

    fn send<'a>(
        &'a self,
        auth: &'a Auth,
        request: Request<'a>,
        on: &'a mut dyn FnMut(Delta),
    ) -> BoxFuture<'a, Result<Reply, Failure>>;

    /// Sends a request again for no reply, which only starts the lifetime of its prompt cache anew.
    fn keep_cache<'a>(&'a self, _auth: &'a Auth, _request: Request<'a>) -> BoxFuture<'a, Result<Usage, Failure>> {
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

/// What a variable holds, if anything.
fn from_env(variable: &str) -> Option<String> {
    std::env::var(variable).ok().filter(|value| !value.trim().is_empty())
}

/// Whether a variable names a server that is not the provider's own, at `host` or in one of its regions.
fn names_another(variable: &str, host: &str) -> bool {
    let own = |url: String| Some(reqwest::Url::parse(url.trim()).ok()?.host_str()?.ends_with(host));
    from_env(variable).is_some_and(|url| own(url) != Some(true))
}

async fn ask_for_key(person: &Person, title: &str, text: &str) -> SignIn {
    match person.secret(title, text).await {
        Some(key) if key.chars().any(char::is_whitespace) => {
            SignIn::Failed("an API key is one word; nothing was stored".into())
        }
        Some(key) => SignIn::Done(Credential::ApiKey { key: Secret::new(key) }),
        None => SignIn::Cancelled,
    }
}

/// The first there is a sign-in for is used if nobody chose. Whoever names a server of their own means to use it, so it
/// comes first.
pub fn all() -> Vec<Arc<dyn Provider>> {
    let mut all: Vec<Arc<dyn Provider>> = vec![
        Arc::new(claude::Claude::default()),
        Arc::new(deepseek::DeepSeek::default()),
        Arc::new(openai::OpenAi::default()),
        Arc::new(chatgpt::ChatGpt::default()),
        Arc::new(vercel::Vercel::default()),
    ];
    if let Ok(Some(named)) = server::named() {
        all.insert(0, Arc::new(server::Server::at(&named.url)));
    }
    all
}

pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// What the thinking blocks in a reply are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Thinking {
    /// Signed and valid only after the messages they were written for. Their text, if any, is meant for the person.
    Signed,
    /// The model's thoughts in plain text. They have to be sent back.
    Plain,
    /// Encrypted, and valid only after the messages they were written for. Their text sums up what the model thought.
    Sealed,
}

/// What differs between models.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Model {
    pub id: &'static str,
    /// The [`Provider`] that serves it.
    pub provider: &'static str,
    /// The size of the context in tokens.
    pub window: u64,
    /// How long a reply may be, thoughts included.
    pub max_tokens: u32,
    /// Dollars per million tokens. Nothing where the price is not known.
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    /// The hours in UTC, Monday to Friday, in which everything costs twice as much.
    pub peak_hours: &'static [Range<u64>],
    /// How long an entry of the prompt cache lives that nobody reads. `None` when that is hours.
    pub cache_life: Option<Duration>,
    /// Those of [`EFFORTS`] that it knows.
    pub efforts: &'static [&'static str],
    /// The effort to use as long as nobody chose one.
    pub default_effort: &'static str,
    /// Takes a change of the effort inside the conversation. Elsewhere it is at the beginning of every request, and a
    /// change costs the whole cache.
    pub effort_inside: bool,
    pub thinking: Thinking,
    /// Is known to show its thoughts as they come, so that silence never means that it thinks.
    pub thinks_aloud: bool,
    /// Takes system messages inside the conversation.
    pub system_notes: bool,
    /// Can look at pictures.
    pub sees: bool,
    /// The day it goes out of service, such as `2027-02-05`, once that is known.
    pub retires: Option<&'static str>,
    /// The one to ask when a safety classifier declines what this one was asked.
    pub deputy: Option<&'static str>,
    /// With more tokens sent than this, all of them cost twice as much, and the reply half as much again.
    pub long_from: Option<u64>,
    /// A subscription pays for it, so there are no prices.
    pub plan: bool,
}

impl Model {
    /// By its ID, or by a part of it such as `sonnet`. The first match is the newest. `vercel:` before it means the one of
    /// that provider, since several can have a model of the same name.
    pub fn find(name: &str) -> Option<Self> {
        let name = name.trim().to_lowercase();
        let all = models();
        let whole = all.iter().find(|m| m.id.eq_ignore_ascii_case(&name));
        let (provider, name) = match name.split_once(':') {
            Some((provider, name)) if all.iter().any(|m| m.provider == provider) => (provider, name),
            _ => ("", &*name),
        };
        let first = |fits: &dyn Fn(&str) -> bool| {
            let mut theirs = all.iter().filter(|m| provider.is_empty() || m.provider == provider);
            theirs.find(|m| !name.is_empty() && fits(&m.id.to_lowercase()))
        };
        let found = whole.or_else(|| first(&|id| id == name));
        // Gateways have the maker before the name.
        let found = found.or_else(|| first(&|id| id.rsplit_once('/').is_some_and(|(_, own)| own == name)));
        found.or_else(|| first(&|id| id.contains(name))).copied()
    }

    /// With its provider: [`Self::find`] has no other under this name.
    pub fn name(&self) -> String {
        format!("{}:{}", self.provider, self.id)
    }

    /// `wanted`, if it knows that one.
    pub fn effort<'a>(&self, wanted: &'a str) -> &'a str {
        if self.efforts.contains(&wanted) { wanted } else { self.default_effort }
    }

    /// Who may answer after a refusal of this category. For these two the provider wants the refusal to stand.
    pub fn stand_in(&self, category: &str) -> Option<Self> {
        let stands = matches!(category, "general_harms" | "reasoning_extraction");
        self.deputy.filter(|_| !stands).and_then(|deputy| Self::find(&format!("{}:{deputy}", self.provider)))
    }

    pub fn has_price(&self) -> bool {
        self.input > 0.0 || self.output > 0.0
    }

    /// What it costs to read `tokens` from the cache, and what it costs to write them again.
    pub fn cache_cost(&self, tokens: u64) -> (f64, f64) {
        let read = Usage { cache_read: tokens, ..Usage::default() };
        let write = Usage { cache_write: tokens, ..Usage::default() };
        (self.cost(&read), self.cost(&write))
    }

    /// What a reply has cost so far, also when it broke off or was stopped there. Not every service says at its beginning
    /// what was sent: then it is `sending`.
    pub fn cost_so_far(&self, spent: Option<Usage>, sending: Usage) -> f64 {
        spent.map_or(0.0, |spent| {
            self.cost(&if spent.sent() > 0 { spent } else { Usage { output: spent.output, ..sending } })
        })
    }

    /// In dollars, at the prices of this moment.
    pub fn cost(&self, u: &Usage) -> f64 {
        self.cost_at(u, SystemTime::now())
    }

    fn cost_at(&self, u: &Usage, when: SystemTime) -> f64 {
        let sent = u.input as f64 * self.input
            + u.cache_write as f64 * self.cache_write
            + u.cache_read as f64 * self.cache_read;
        let written = u.output as f64 * self.output;
        let long = self.long_from.is_some_and(|most| u.sent() > most);
        let dollars = if long { sent * 2.0 + written * 1.5 } else { sent + written };
        let hours = when.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() / 3600;
        let weekday = (hours / 24 + 3) % 7; // Monday is 0; 1970 began on a Thursday
        let peak = weekday < 5 && self.peak_hours.iter().any(|h| h.contains(&(hours % 24)));
        dollars / 1e6 * if peak { 2.0 } else { 1.0 }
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

    /// The percentage of what was sent that came from the cache, to one decimal. It is rounded down: 100 means all of
    /// it. `None` before the first request.
    pub fn hit_rate(&self) -> Option<f64> {
        (self.cache_read * 1000).checked_div(self.sent()).map(|rate| rate as f64 / 10.0)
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
    /// The one that answered, by the server's account. Empty when it does not say.
    pub model: String,
    /// Who ran the model, where the server passes requests on. Empty when it does not say.
    pub served_by: String,
    /// The server's name for this reply.
    pub id: String,
}

impl Reply {
    /// A refusal before the first word costs nothing, except in these categories.
    pub fn is_free(&self) -> bool {
        let billed = ["bio", "frontier_llm", "reasoning_extraction"];
        self.usage.output == 0 && matches!(&self.stop, Stop::Refusal(category) if !billed.contains(&&**category))
    }

    /// In dollars, from this model.
    pub fn cost(&self, model: &Model) -> f64 {
        if self.is_free() { 0.0 } else { model.cost(&self.usage) }
    }
}

/// What arrives while the reply is being written.
#[derive(Debug, Clone, PartialEq)]
pub enum Delta {
    /// A piece of the reply.
    Text(String),
    /// A piece of what the model says between commands.
    Update(String),
    /// A piece of what it thinks.
    Thought(String),
    /// A piece of the command it writes, as JSON. An empty one begins the command.
    Command(String),
    /// The service says that it is there, and nothing else.
    Alive,
}

/// How long a service may send nothing at all before its connection is taken for lost. Some write a whole command before
/// they hand on the first word of it.
pub const LULL: Duration = Duration::from_secs(180);

/// What the person can do about a failure. How that is done here, the interface says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Remedy {
    SignIn,
    /// Take something out of the context, or begin a new session.
    Shorten,
}

#[derive(Debug, Clone)]
pub struct Failure {
    /// 0 when no answer came.
    pub status: u16,
    pub text: String,
    pub retry: bool,
    pub retry_after: Option<Duration>,
    /// The service had begun with the reply, so it may be paid for all the same.
    pub begun: bool,
    /// Nothing came for longer than it should take. The service may only be slow.
    pub stalled: bool,
    /// There is no sign-in, or it is not good any more.
    pub signed_out: bool,
}

impl Failure {
    pub fn fatal(text: impl Into<String>) -> Self {
        Self {
            status: 0,
            text: plain(&text.into()),
            retry: false,
            retry_after: None,
            begun: false,
            stalled: false,
            signed_out: false,
        }
    }

    pub fn signed_out(text: impl Into<String>) -> Self {
        Self { signed_out: true, ..Self::fatal(text) }
    }

    /// The service could not be reached.
    pub fn unreached(text: impl Into<String>) -> Self {
        Self { retry: true, ..Self::fatal(text) }
    }

    /// It began to answer, and the rest did not come.
    pub fn lost(text: impl Into<String>) -> Self {
        Self { status: 200, ..Self::unreached(text) }
    }

    pub fn remedy(&self) -> Option<Remedy> {
        match self {
            _ if self.context_full() => Some(Remedy::Shorten),
            _ if self.signed_out || self.status == 401 => Some(Remedy::SignIn),
            _ => None,
        }
    }

    /// What was sent is not accepted as it is, which an edit of the context can cause. Every service says it in words of
    /// its own.
    pub fn rejects_request(&self) -> bool {
        matches!(self.status, 400 | 422) && !self.context_full()
    }

    pub fn rejects_thinking(&self) -> bool {
        let signed = self.text.contains("thinking") && self.text.contains("signature");
        self.status == 400 && (signed || self.text.to_lowercase().contains("encrypted content"))
    }

    pub fn context_full(&self) -> bool {
        let names = ["prompt is too long", "prompt too long", "context limit", "context length", "context window"];
        let text = self.text.to_lowercase();
        self.status == 413 || self.status != 429 && names.iter().any(|n| text.contains(n))
    }
}

/// Without the characters that could control the terminal: much of it is the word of a server.
fn plain(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}

/// The conversation and how to answer it. The messages are in the format of the Claude Messages API, which is also the
/// one the model edits; a provider that speaks another turns them into its own.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub model: Model,
    /// The one at the beginning. With [`Model::effort_inside`] later ones are among the items.
    pub effort: &'a str,
    pub prompt: &'a str,
    /// The description of the tool, see [`bash::spec`].
    pub tool: &'a Value,
    pub items: &'a [Raw],
    /// How many messages each of the last requests had.
    pub ends: &'a [usize],
    /// The name of the conversation, for a service that keeps its cache where the last request went.
    pub session: &'a str,
    /// What Claude thought is wanted too, in summary, and not only what it says between commands.
    pub thoughts: bool,
    /// Gets what the reply has cost so far, from its first word on. So it is known too when the reply never ends, or
    /// nobody waits for it any more. Until the end, what the model wrote is estimated.
    pub spent: &'a Cell<Option<Usage>>,
    /// When nothing comes for so long the connection is taken for lost, see [`LULL`]. Where the model may be thinking and
    /// not show it, it may take three times as long.
    pub lull: Duration,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_costs_twice_as_much_at_peak_hours() {
        let (flash, opus) = (Model::find("deepseek").unwrap(), Model::find("opus").unwrap());
        let million = Usage { input: 1_000_000, ..Usage::default() };
        let cost = |m: &Model, hours: u64| m.cost_at(&million, UNIX_EPOCH + Duration::from_secs(hours * 3600));
        let friday = 24; // 2 January 1970
        assert_eq!([0, 1, 3, 4, 6, 10].map(|h| cost(&flash, friday + h)), [0.15, 0.3, 0.3, 0.15, 0.3, 0.15]);
        assert_eq!(cost(&flash, friday + 24 + 1), 0.15, "not on a Saturday");
        assert_eq!(cost(&opus, friday + 1), 4.0);
    }

    #[test]
    fn a_long_context_costs_more_as_a_whole() {
        let sol = Model::find("sol").unwrap();
        let cost = |input, cache_read| sol.cost(&Usage { input, cache_read, output: 100_000, ..Usage::default() });
        assert!((cost(72_000, 200_000) - (0.144 + 0.02 + 1.0)).abs() < 1e-9);
        assert!((cost(100_000, 200_000) - (0.4 + 0.04 + 1.5)).abs() < 1e-9);
    }

    #[test]
    fn models_are_found_across_providers_and_know_their_efforts() {
        let flash = Model::find("flash").unwrap();
        assert_eq!((flash.id, flash.provider), ("deepseek-flash", "deepseek"));
        assert_eq!(Model::find("pro").unwrap().id, "deepseek-v4-pro");
        assert_eq!(["low", "medium", "xhigh", "max"].map(|e| flash.effort(e)), ["low", "high", "high", "max"]);
        assert_eq!(Model::find("opus").unwrap().effort("xhigh"), "xhigh");
    }

    #[test]
    fn a_gateway_has_models_of_others_by_their_dates() {
        let old = Model::find("1017").unwrap();
        assert_eq!((old.id, old.provider), ("deepseek/deepseek-v4.1-flash-1017", "vercel"));
        assert_eq!(Model::find("deepseek/deepseek-v4.1-flash-1214").unwrap().provider, "vercel");
        assert_eq!((old.effort("max"), old.effort("medium"), old.peak_hours.len()), ("max", "high", 0));
        assert!(Model::find("openai/gpt-6").is_none());
    }

    #[test]
    fn a_name_leads_to_the_provider_that_was_meant() {
        for model in models() {
            let found = Model::find(&model.name()).unwrap();
            assert_eq!((found.id, found.provider), (model.id, model.provider));
        }
        let id = |name| Model::find(name).map(|m| m.id);
        assert_eq!(id("vercel:1017"), Some("deepseek/deepseek-v4.1-flash-1017"));
        assert_eq!(id("deepseek-v4.1-flash-1017"), id("vercel:1017"), "the maker can be left out");
        assert_eq!(id("DeepSeek:flash"), Some("deepseek-flash"));
        assert!(id("deepseek:1017").is_none() && id("vercel:").is_none() && id("nobody:flash").is_none());
    }
}
