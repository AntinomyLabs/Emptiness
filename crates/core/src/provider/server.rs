//! A server that the person names, with the model it has: a gateway, or one that runs an open model. It has to speak the
//! Claude Messages format. Nothing can be asked of it but replies, so what else there is to know is told too.

use std::sync::LazyLock;

use serde_json::json;

use super::deepseek::{self, DEEPSEEK};
use super::list::forever;
use super::messages::{Connection, address};
use super::{BoxFuture, Delta, EFFORTS, Failure, Listed, Model, Provider, Reply, Request, SignIn, ask_for_key};
use crate::ask::Person;
use crate::auth::{Auth, Key};

const ID: &str = "server";
pub const VARIABLE: &str = "EMPTINESS_SERVER_API_KEY";

/// What to assume where nothing was said.
const UNKNOWN: Model = Model {
    provider: ID,
    window: 200_000,
    max_tokens: 32_000,
    peak_hours: &[],
    efforts: &EFFORTS,
    thinks_aloud: false,
    ..DEEPSEEK
};

/// Where it is, and its model.
#[derive(Debug, Clone, PartialEq)]
pub struct Named {
    pub url: String,
    pub model: Model,
}

/// The one that the environment names.
pub fn named() -> &'static Result<Option<Named>, String> {
    static NAMED: LazyLock<Result<Option<Named>, String>> =
        LazyLock::new(|| read(|name| std::env::var(name).ok().filter(|value| !value.is_empty())));
    &NAMED
}

fn read(set: impl Fn(&str) -> Option<String>) -> Result<Option<Named>, String> {
    let (url, model) = match (set("EMPTINESS_SERVER_URL"), set("EMPTINESS_SERVER_MODEL")) {
        (None, None) => return Ok(None),
        (Some(url), Some(model)) => (url, model),
        _ => return Err("EMPTINESS_SERVER_URL and EMPTINESS_SERVER_MODEL need each other".into()),
    };
    let tokens = |name: &str, usual: u64| match set(name).map(|text| text.parse()) {
        None => Ok(usual),
        Some(Ok(number @ 1..)) => Ok(number),
        Some(_) => Err(format!("{name} is a number of tokens, such as {usual}")),
    };
    let window = tokens("EMPTINESS_SERVER_WINDOW", UNKNOWN.window)?;
    // Many servers want room for the longest reply beside what they are sent.
    let longest = tokens("EMPTINESS_SERVER_MAX_TOKENS", u64::from(UNKNOWN.max_tokens).min(window / 2))?;
    if longest >= window {
        return Err("EMPTINESS_SERVER_MAX_TOKENS has to be less than EMPTINESS_SERVER_WINDOW".into());
    }
    let max_tokens = u32::try_from(longest).map_err(|_| "EMPTINESS_SERVER_MAX_TOKENS is too large")?;
    // A model that cannot see refuses the whole request, so there has to be a way to send it none.
    let sees = match set("EMPTINESS_SERVER_IMAGES").as_deref() {
        None | Some("on") => true,
        Some("off") => false,
        Some(_) => return Err("EMPTINESS_SERVER_IMAGES is off, if the model cannot see images, or on".into()),
    };
    let url = address(&url).to_string();
    Ok(Some(Named { url, model: Model { id: forever(&model), window, max_tokens, sees, ..UNKNOWN } }))
}

pub struct Server {
    base_url: String,
    connection: Connection,
}

impl Server {
    pub fn at(url: &str) -> Self {
        Self { base_url: url.into(), connection: Connection::default() }
    }
}

impl Provider for Server {
    fn id(&self) -> &'static str {
        ID
    }

    fn name(&self) -> &'static str {
        "your own server"
    }

    fn variable(&self) -> Option<&'static str> {
        Some(VARIABLE)
    }

    fn sign_in<'a>(&'a self, person: &'a Person) -> BoxFuture<'a, SignIn> {
        Box::pin(ask_for_key(person, "sign in to your own server", "The API key that the server wants."))
    }

    /// It is always the environment that names it.
    fn elsewhere(&self) -> bool {
        true
    }

    /// There is only the one that was named.
    fn list<'a>(&'a self, _auth: &'a Auth) -> BoxFuture<'a, Result<Vec<Listed>, Failure>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn unknown(&self) -> Model {
        UNKNOWN
    }

    fn send<'a>(
        &'a self,
        auth: &'a Auth,
        request: Request<'a>,
        on: &'a mut dyn FnMut(Delta),
    ) -> BoxFuture<'a, Result<Reply, Failure>> {
        Box::pin(async move {
            // DeepSeek wants thoughts in every reply. Claude refuses empty ones, and it may be behind a gateway.
            let always = request.model.id.to_lowercase().contains("deepseek");
            let body = deepseek::body(&request, json!({"type": "adaptive"}), always);
            let mut call = self.connection.client_at(&self.base_url, auth)?.post("/v1/messages").json_body(&body);
            // Some look for the key in the one header, some in the other. The SDK adds none where there is one.
            if let Key::Api(key) = &auth.key {
                call = call.header("x-api-key", key.reveal());
                call = call.header("authorization", format!("Bearer {}", key.reveal()));
            }
            self.connection.send(call, &request, on).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(set: &[(&str, &str)]) -> Result<Option<Named>, String> {
        let find = |name: &str| set.iter().find(|(end, _)| name == format!("EMPTINESS_SERVER_{end}"));
        read(|name| find(name).map(|(_, value)| value.to_string()))
    }

    #[test]
    fn a_server_is_described_by_the_environment() {
        assert_eq!(told(&[]), Ok(None));
        let (url, model) = (("URL", "http://localhost:8000/v1/"), ("MODEL", "zai-org/GLM-5.3-Flash"));
        let usual = told(&[url, model]).unwrap().unwrap();
        assert_eq!((&*usual.url, usual.model.id), ("http://localhost:8000", "zai-org/GLM-5.3-Flash"));
        assert_eq!((usual.model.window, usual.model.max_tokens, usual.model.sees), (200_000, 32_000, true));
        let more = [url, model, ("WINDOW", "262144"), ("MAX_TOKENS", "65536"), ("IMAGES", "off")];
        let other = told(&more).unwrap().unwrap().model;
        assert_eq!((other.window, other.max_tokens, other.sees, other.has_price()), (262_144, 65_536, false, false));
        assert_eq!(told(&[url, model, ("WINDOW", "32768")]).unwrap().unwrap().model.max_tokens, 16_384);
    }

    #[test]
    fn what_makes_no_sense_is_said_at_once() {
        let (url, model) = (("URL", "http://localhost:8000"), ("MODEL", "m"));
        let but = |name, value| vec![url, model, (name, value)];
        for wrong in [vec![url], vec![model], but("WINDOW", "200k"), but("WINDOW", "0"), but("IMAGES", "yes")] {
            assert!(told(&wrong).unwrap_err().contains("EMPTINESS_SERVER_"), "{wrong:?}");
        }
        assert!(told(&[url, model, ("WINDOW", "1000"), ("MAX_TOKENS", "1000")]).is_err());
    }
}
