//! The models of OpenAI, through its Responses API.
//! <https://developers.openai.com/api/docs/guides/migrate-to-responses>

use std::cmp::Reverse;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anthropic::{Client, ClientBuilder};
use serde_json::Value;

use super::list::PATIENCE;
use super::messages::Connection;
use super::{
    BoxFuture, Delta, EFFORTS, Failure, Listed, Model, Provider, Reply, Request, SignIn, Thinking, ask_for_key,
    responses,
};
use crate::ask::Person;
use crate::auth::{Auth, Key, Secret};

const ID: &str = "openai";
const VARIABLE: &str = "OPENAI_API_KEY";
const URL: &str = "https://api.openai.com";

/// What the models have in common.
const OPENAI: Model = Model {
    id: "",
    provider: ID,
    window: 1_050_000,
    max_tokens: 128_000,
    input: 0.0,
    output: 0.0,
    cache_read: 0.0,
    cache_write: 0.0,
    peak_hours: &[],
    cache_life: Some(Duration::from_secs(30 * 60)),
    efforts: &EFFORTS,
    default_effort: "high",
    effort_inside: true,
    thinking: Thinking::Sealed,
    system_notes: true,
    sees: true,
    retires: None,
    deputy: None,
    long_from: Some(272_000),
};

/// The first is the one to begin with. Older ones are left out: they cost more, or can do less.
pub const MODELS: [Model; 4] = [
    Model { id: "gpt-6.2-sol", input: 2.0, output: 10.0, cache_read: 0.1, cache_write: 2.5, ..OPENAI },
    Model { id: "gpt-6.3-astra", input: 8.0, output: 40.0, cache_read: 0.4, cache_write: 10.0, ..OPENAI },
    Model { id: "gpt-6.1-terra", input: 1.0, output: 5.0, cache_read: 0.05, cache_write: 1.25, ..OPENAI },
    Model { id: "gpt-6-luna", input: 0.1, output: 0.5, cache_read: 0.01, cache_write: 0.125, ..OPENAI },
];

pub struct OpenAi {
    base_url: String,
    connection: Connection,
    /// The service sums up thoughts only for organizations it has verified. This one is not.
    unverified: AtomicBool,
}

impl Default for OpenAi {
    /// `OPENAI_BASE_URL` can name another server, for which the key in the environment is then meant.
    fn default() -> Self {
        let other = std::env::var("OPENAI_BASE_URL").ok();
        Self::at(&other.filter(|url| !url.is_empty()).unwrap_or(URL.into()))
    }
}

impl OpenAi {
    pub fn at(url: &str) -> Self {
        // The path is added to the address, which is usually given with the beginning of it.
        let base_url = url.trim_end_matches('/').trim_end_matches("/v1").into();
        Self { base_url, connection: Connection::default(), unverified: AtomicBool::new(false) }
    }

    fn client(&self, auth: &Auth) -> Result<Client, Failure> {
        self.connection.client(auth, || ClientBuilder::new().base_url(&self.base_url).max_redirects(0))
    }
}

impl Provider for OpenAi {
    fn id(&self) -> &'static str {
        ID
    }

    fn name(&self) -> &'static str {
        "OpenAI"
    }

    fn variable(&self) -> &'static str {
        VARIABLE
    }

    fn sign_in<'a>(&'a self, person: &'a Person) -> BoxFuture<'a, SignIn> {
        let text = "An API key from platform.openai.com. Usage is billed to that account; a ChatGPT plan does not \
                    cover it.";
        Box::pin(ask_for_key(person, "sign in to OpenAI", text))
    }

    fn ambient(&self) -> Option<Auth> {
        let key = std::env::var(VARIABLE).ok().filter(|k| !k.is_empty())?;
        Some(Auth { key: Key::Api(Secret::new(key)), source: VARIABLE.into() })
    }

    /// The list has everything the service ever made, and nothing but names.
    fn list<'a>(&'a self, auth: &'a Auth) -> BoxFuture<'a, Result<Vec<Listed>, Failure>> {
        Box::pin(async move {
            let list = self.client(auth)?.get::<Value>("/v1/models").timeout(PATIENCE).await?;
            let mut all: Vec<&Value> = list["data"].as_array().into_iter().flatten().collect();
            all.sort_by_key(|m| Reverse(m["created"].as_u64()));
            let read = |m: &Value| {
                Some(Listed {
                    id: m["id"].as_str().filter(|id| is_current(id))?.into(),
                    efforts: EFFORTS.map(String::from).to_vec(),
                    retires: m["shutdown_date"].as_str().and_then(|day| day.get(..10)).map(str::to_string),
                    ..Listed::default()
                })
            };
            Ok(all.into_iter().filter_map(read).collect())
        })
    }

    fn unknown(&self) -> Model {
        OPENAI
    }

    fn send<'a>(
        &'a self,
        auth: &'a Auth,
        request: Request<'a>,
        on: &'a mut dyn FnMut(Delta),
    ) -> BoxFuture<'a, Result<Reply, Failure>> {
        Box::pin(async move {
            loop {
                let summaries = !self.unverified.load(Ordering::Relaxed);
                let body = responses::body(&request, summaries);
                let call = self.client(auth)?.post("/v1/responses").json_body(&body);
                match self.connection.send_as(call, request.model.thinking, responses::translate, on).await {
                    Err(failure) if summaries && refuses_summaries(&failure) => {
                        self.unverified.store(true, Ordering::Relaxed);
                    }
                    outcome => return outcome,
                }
            }
        })
    }
}

fn refuses_summaries(failure: &Failure) -> bool {
    failure.status == 400 && failure.text.contains("verified") && failure.text.contains("summar")
}

/// Whether a model is one of those here, or a newer one of the same line, which takes the same requests.
fn is_current(id: &str) -> bool {
    let Some((version, line)) = version_and_line(id) else { return false };
    MODELS.iter().filter_map(|m| version_and_line(m.id)).any(|known| known.1 == line && known.0 <= version)
}

/// Of a name such as `gpt-6.2-sol`.
fn version_and_line(id: &str) -> Option<((u32, u32), &str)> {
    let (version, line) = id.strip_prefix("gpt-")?.split_once('-')?;
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    Some(((major.parse().ok()?, minor.parse().ok()?), line))
}
