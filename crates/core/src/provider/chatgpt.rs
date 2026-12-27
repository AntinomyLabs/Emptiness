//! The models of OpenAI on the ChatGPT plan of the person, through the sign-in that OpenAI has for open programs which
//! run on people's own computers. <https://developers.openai.com/siwc/token-sharing-open-source/>
//!
//! Server and format are those of [`super::openai`]. But a plan has models of its own and takes fewer fields, and what a
//! request costs is not known.

mod callback;
mod tokens;

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::list::PATIENCE;
use super::messages::Connection;
use super::openai::{OPENAI, is_current};
use super::{BoxFuture, Delta, Failure, Listed, Model, Provider, Renewal, Reply, Request, SignIn, responses};
use crate::ask::Person;
use crate::auth::{Auth, Credential, OAuth};
use callback::{Callback, Said};
use tokens::Attempt;

const ID: &str = "chatgpt";
const URL: &str = "https://api.openai.com";
const ISSUER: &str = "https://auth.openai.com";
/// Where a person sees what is left of their plan.
const LEFT: &str = "https://chatgpt.com/settings/usage";

const CHATGPT: Model = Model {
    provider: ID,
    // The most that the list allows for each of them.
    window: 872_000,
    effort_inside: false,
    long_from: None,
    plan: true,
    ..OPENAI
};

/// The first is the one to begin with.
pub const MODELS: [Model; 4] = [
    Model { id: "gpt-6.2-sol", ..CHATGPT },
    Model { id: "gpt-6.3-astra", ..CHATGPT },
    Model { id: "gpt-6.1-terra", ..CHATGPT },
    Model { id: "gpt-6-luna", ..CHATGPT },
];

pub struct ChatGpt {
    base_url: String,
    issuer: String,
    /// This program's directory.
    home: PathBuf,
    connection: Connection,
}

impl Default for ChatGpt {
    fn default() -> Self {
        Self::at(URL, ISSUER, &crate::session::home())
    }
}

impl ChatGpt {
    pub fn at(url: &str, issuer: &str, home: &Path) -> Self {
        Self { base_url: url.into(), issuer: issuer.into(), home: home.into(), connection: Connection::default() }
    }

    async fn ask(&self, person: &Person, before: Option<&OAuth>) -> Result<SignIn, Failure> {
        let broken = |e: std::io::Error| Failure::fatal(e.to_string());
        let callback = Callback::open(tokens::secret_word().map_err(broken)?).await.map_err(broken)?;
        let (state, back) = (&*callback.state, &*callback.address);
        let attempt = Attempt::new(&self.issuer, &self.home, state, back, before).map_err(broken)?;
        let other = if attempt.is_again() { " For another account, /logout first." } else { "" };
        let text = format!(
            "OpenAI asks in your browser whether Emptiness may use your ChatGPT plan. What the models do here then counts \
             against the limits of the plan, and nothing is billed.{other}\n\
             Is the browser on another computer? Copy the address there, and when the last page does not load, paste \
             its address here."
        );
        let said = tokio::select! {
            said = callback.heard() => said,
            address = person.open("sign in with ChatGPT", &text, &attempt.page) => match address {
                Some(address) => callback.read(&address).ok_or_else(|| Failure::fatal(format!(
                    "that is not where this sign-in ended: the address begins with {back}"
                )))?,
                None => return Ok(SignIn::Cancelled),
            },
        };
        match said {
            Said::Yes { code, client } => {
                Ok(SignIn::Done(Credential::Oauth(attempt.finish(&self.issuer, &code, client).await?)))
            }
            Said::No(why) => Err(Failure::fatal(format!("ChatGPT did not allow it: {why}"))),
        }
    }
}

impl Provider for ChatGpt {
    fn id(&self) -> &'static str {
        ID
    }

    fn name(&self) -> &'static str {
        "ChatGPT (OAuth)"
    }

    fn sign_in<'a>(&'a self, person: &'a Person) -> BoxFuture<'a, SignIn> {
        Box::pin(async { self.ask(person, None).await.unwrap_or_else(|failure| SignIn::Failed(failure.text)) })
    }

    fn sign_in_again<'a>(&'a self, person: &'a Person, before: &'a OAuth) -> BoxFuture<'a, SignIn> {
        Box::pin(async { self.ask(person, Some(before)).await.unwrap_or_else(|failure| SignIn::Failed(failure.text)) })
    }

    fn renew(&self, old: OAuth) -> Renewal {
        Box::pin(tokens::renew(self.issuer.clone(), old))
    }

    fn sign_out<'a>(&'a self, old: &'a OAuth) -> BoxFuture<'a, Result<(), Failure>> {
        Box::pin(tokens::give_back(&self.issuer, old))
    }

    /// Those that this account can use.
    fn list<'a>(&'a self, auth: &'a Auth) -> BoxFuture<'a, Result<Vec<Listed>, Failure>> {
        Box::pin(async move {
            let list =
                self.connection.client_at(&self.base_url, auth)?.get::<Value>("/v1/models").timeout(PATIENCE).await?;
            Ok(list["models"].as_array().into_iter().flatten().filter_map(read).collect())
        })
    }

    /// The service does not tell a program how much is used, only the person.
    fn balance<'a>(&'a self, _auth: &'a Auth) -> BoxFuture<'a, Result<Option<String>, Failure>> {
        Box::pin(async { Ok(Some(format!("usage: {}", LEFT.trim_start_matches("https://")))) })
    }

    fn unknown(&self) -> Model {
        CHATGPT
    }

    fn send<'a>(
        &'a self,
        auth: &'a Auth,
        request: Request<'a>,
        on: &'a mut dyn FnMut(Delta),
    ) -> BoxFuture<'a, Result<Reply, Failure>> {
        Box::pin(async move {
            let body = responses::body(&request, true);
            let mut call = self.connection.client_at(&self.base_url, auth)?.post("/v1/responses").json_body(&body);
            // Leads the requests of one conversation to where its cache is.
            if !request.session.is_empty() {
                call = call.header("session-id", request.session);
            }
            self.connection.send_as(call, &request, responses::translate, on).await.map_err(|failure| {
                let used_up = failure.status == 429 && !failure.retry;
                let text =
                    if used_up { format!("{}\nWhat is left of your plan: {LEFT}", failure.text) } else { failure.text };
                Failure { text, ..failure }
            })
        })
    }
}

/// One of the list, if it is for people and takes what is sent here.
fn read(m: &Value) -> Option<Listed> {
    let usable = m["visibility"] == "list" && m["supported_in_api"] != false;
    let levels = m["supported_reasoning_levels"].as_array().into_iter().flatten();
    Some(Listed {
        id: m["slug"].as_str().filter(|id| usable && is_current(id))?.into(),
        // The smaller number is only where Codex sums up. How large a context may get here is decided elsewhere.
        window: m["max_context_window"].as_u64().or(m["context_window"].as_u64()),
        efforts: levels.filter_map(|level| level["effort"].as_str().map(str::to_string)).collect(),
        sees: m["input_modalities"].as_array().map(|kinds| kinds.iter().any(|kind| kind == "image")),
        ..Listed::default()
    })
}
