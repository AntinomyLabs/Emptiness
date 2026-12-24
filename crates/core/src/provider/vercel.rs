//! The AI Gateway of Vercel, which passes a request on to whoever serves the model. It takes the Claude Messages format.
//! <https://vercel.com/docs/ai-gateway/sdks-and-apis/anthropic-messages-api>

use std::cmp::Reverse;

use anthropic::ClientBuilder;
use serde_json::{Value, json};

use super::deepseek::{self, DEEPSEEK};
use super::list::{PATIENCE, words};
use super::messages::{Connection, address};
use super::{
    BoxFuture, Delta, Failure, Listed, Model, Prices, Provider, Reply, Request, SignIn, ask_for_key, from_env,
    names_another,
};
use crate::ask::Person;
use crate::auth::{Auth, Key, Secret};

const ID: &str = "vercel";
const VARIABLE: &str = "AI_GATEWAY_API_KEY";
const URL: &str = "https://ai-gateway.vercel.sh";
const OTHER_URL: &str = "AI_GATEWAY_BASE_URL";

/// DeepSeek models by their dates: the name that DeepSeek itself has for them means another one after every release. The
/// prices are those in the gateway's list; what is paid in the end depends on who serves the request.
pub const MODELS: [Model; 2] = [
    Model {
        id: "deepseek/deepseek-v4.1-flash-1214",
        input: 0.25,
        output: 1.0,
        cache_read: 0.005,
        cache_write: 0.25,
        ..HERE
    },
    Model {
        id: "deepseek/deepseek-v4.1-flash-1017",
        input: 0.3,
        output: 1.2,
        cache_read: 0.007,
        cache_write: 0.3,
        ..HERE
    },
];

const HERE: Model = Model { provider: ID, peak_hours: &[], ..DEEPSEEK };

pub struct Vercel {
    base_url: String,
    connection: Connection,
}

impl Default for Vercel {
    /// `AI_GATEWAY_BASE_URL` can name another server.
    fn default() -> Self {
        Self::at(&from_env(OTHER_URL).unwrap_or(URL.into()))
    }
}

impl Vercel {
    pub fn at(url: &str) -> Self {
        Self { base_url: address(url).into(), connection: Connection::default() }
    }
}

impl Provider for Vercel {
    fn id(&self) -> &'static str {
        ID
    }

    fn name(&self) -> &'static str {
        "Vercel AI Gateway"
    }

    fn variable(&self) -> &'static str {
        VARIABLE
    }

    fn sign_in<'a>(&'a self, person: &'a Person) -> BoxFuture<'a, SignIn> {
        let text = "An API key from the AI Gateway page of vercel.com. Usage is taken from the Token Pass of that team, \
                    if it has one, and then from its credits. A key that is restricted to the Token Pass never costs more.";
        Box::pin(ask_for_key(person, "sign in to Vercel AI Gateway", text))
    }

    fn ambient(&self) -> Option<Auth> {
        let key = std::env::var(VARIABLE).ok().filter(|k| !k.is_empty())?;
        Some(Auth { key: Key::Api(Secret::new(key)), source: VARIABLE.into() })
    }

    fn elsewhere(&self) -> bool {
        names_another(OTHER_URL, "ai-gateway.vercel.sh")
    }

    /// Claude models are left out: what they need to find a conversation in the cache is not sent here.
    fn list<'a>(&'a self, auth: &'a Auth) -> BoxFuture<'a, Result<Vec<Listed>, Failure>> {
        Box::pin(async move {
            let builder = || ClientBuilder::new().base_url(&self.base_url).max_redirects(0);
            let list = self.connection.client(auth, builder)?.get::<Value>("/v1/models").timeout(PATIENCE).await?;
            let mut all: Vec<&Value> = list["data"].as_array().into_iter().flatten().collect();
            all.sort_by_key(|m| Reverse(m["released"].as_u64()));
            Ok(all.into_iter().filter_map(read).collect())
        })
    }

    fn unknown(&self) -> Model {
        Model { thinks_aloud: false, ..HERE }
    }

    fn send<'a>(
        &'a self,
        auth: &'a Auth,
        request: Request<'a>,
        on: &'a mut dyn FnMut(Delta),
    ) -> BoxFuture<'a, Result<Reply, Failure>> {
        Box::pin(async move {
            let builder = || ClientBuilder::new().base_url(&self.base_url).max_redirects(0);
            let body = deepseek::body(&request, json!({"type": "adaptive"}), true);
            let mut call = self.connection.client(auth, builder)?.post("/v1/messages").json_body(&body);
            // Without it, requests of one conversation may go where its cache is not.
            if !request.session.is_empty() {
                call = call.header("x-session-affinity", request.session);
            }
            self.connection.send(call, &request, on).await
        })
    }
}

/// One of the list, if it can use a tool.
fn read(m: &Value) -> Option<Listed> {
    let has = |list: &Value, word: &str| list.as_array().map(|list| list.iter().any(|w| w == word));
    let usable = m["type"] == "language" && has(&m["tags"], "tool-use") == Some(true) && m["owned_by"] != "anthropic";
    let options = m["reasoning_options"].as_array().into_iter().flatten();
    let price = |key: &str| m["pricing"][key].as_str()?.parse::<f64>().ok().map(|dollars| dollars * 1e6);
    let input = price("input")?;
    Some(Listed {
        id: m["id"].as_str().filter(|_| usable)?.into(),
        window: m["context_window"].as_u64(),
        max_tokens: m["max_tokens"].as_u64().map(|most| most as u32),
        efforts: options
            .filter(|option| option["type"] == "effort")
            .flat_map(|option| words(&option["values"]))
            .collect(),
        sees: has(&m["modalities"]["input"], "image"),
        prices: Some(Prices {
            input,
            output: price("output")?,
            cache_read: price("input_cache_read").unwrap_or(input),
            cache_write: price("input_cache_write").unwrap_or(input),
        }),
        ..Listed::default()
    })
}
