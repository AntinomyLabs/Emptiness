//! DeepSeek, through the interface it offers in the Claude Messages format.
//! <https://api-docs.deepseek.com/guides/anthropic_api>

use anthropic::ClientBuilder;
use serde::ser::{Serialize, SerializeSeq, Serializer};
use serde_json::{Value, json};

use super::list::{PATIENCE, words};
use super::messages::{Body, Connection, Pictures, address, parse, takes_note};
use super::{
    BoxFuture, Delta, Failure, Listed, Model, Provider, Reply, Request, SignIn, Thinking, ask_for_key, from_env,
    names_another,
};
use crate::ask::Person;
use crate::auth::{Auth, Key, Secret};
use crate::transcript::{Raw, effort_in, role};

const ID: &str = "deepseek";
const VARIABLE: &str = "DEEPSEEK_API_KEY";
const URL: &str = "https://api.deepseek.com/anthropic";
const OTHER_URL: &str = "DEEPSEEK_BASE_URL";
const HOST: &str = "api.deepseek.com";

/// What the models have in common.
pub(super) const DEEPSEEK: Model = Model {
    id: "",
    provider: ID,
    window: 1_000_000,
    max_tokens: 128_000,
    input: 0.0,
    output: 0.0,
    cache_read: 0.0,
    cache_write: 0.0,
    // Except on public holidays in China, when the cost shown is too high.
    peak_hours: &[1..4, 6..10],
    cache_life: None,
    efforts: &["low", "high", "max"],
    default_effort: "high",
    effort_inside: false,
    thinking: Thinking::Plain,
    thinks_aloud: true,
    // Only the list says which models take them; to the others they would be a new prompt.
    system_notes: false,
    sees: true,
    retires: None,
    deputy: None,
    long_from: None,
};

/// The prices are those outside the peak hours. Writing to the cache costs nothing extra.
pub const MODELS: [Model; 2] = [
    Model { id: "deepseek-flash", input: 0.15, output: 0.6, cache_read: 0.003, cache_write: 0.15, ..DEEPSEEK },
    Model {
        id: "deepseek-v4-pro",
        input: 0.66,
        output: 1.98,
        cache_read: 0.022,
        cache_write: 0.66,
        sees: false,
        ..DEEPSEEK
    },
];

pub struct DeepSeek {
    base_url: String,
    connection: Connection,
}

impl Default for DeepSeek {
    /// `DEEPSEEK_BASE_URL` can name another server. For the official one it often holds the address of another format.
    fn default() -> Self {
        let other = from_env(OTHER_URL).filter(|_| names_another(OTHER_URL, HOST));
        Self::at(&other.unwrap_or(URL.into()))
    }
}

impl DeepSeek {
    pub fn at(url: &str) -> Self {
        Self { base_url: address(url).into(), connection: Connection::default() }
    }
}

impl DeepSeek {
    /// What the server says about the account. That is not under the address for the Messages format.
    async fn beside(&self, auth: &Auth, path: &str) -> Result<Value, Failure> {
        let base = self.base_url.trim_end_matches("/anthropic");
        let builder = || ClientBuilder::new().base_url(base).max_redirects(0);
        Ok(Connection::default().client(auth, builder)?.get::<Value>(path).timeout(PATIENCE).await?)
    }
}

impl Provider for DeepSeek {
    fn id(&self) -> &'static str {
        ID
    }

    fn name(&self) -> &'static str {
        "DeepSeek"
    }

    fn variable(&self) -> &'static str {
        VARIABLE
    }

    fn sign_in<'a>(&'a self, person: &'a Person) -> BoxFuture<'a, SignIn> {
        let text = "An API key from platform.deepseek.com. Usage is billed to that account.";
        Box::pin(ask_for_key(person, "sign in to DeepSeek", text))
    }

    fn ambient(&self) -> Option<Auth> {
        let key = std::env::var(VARIABLE).ok().filter(|k| !k.is_empty())?;
        Some(Auth { key: Key::Api(Secret::new(key)), source: VARIABLE.into() })
    }

    fn elsewhere(&self) -> bool {
        names_another(OTHER_URL, HOST)
    }

    fn list<'a>(&'a self, auth: &'a Auth) -> BoxFuture<'a, Result<Vec<Listed>, Failure>> {
        Box::pin(async move {
            let list = self.beside(auth, "/models").await?;
            let read = |m: &Value| {
                let notes = m["api_capabilities"]["anthropic_messages"]["system_prompt_update"].as_str();
                Some(Listed {
                    id: m["id"].as_str()?.into(),
                    window: m["context_window"].as_u64(),
                    max_tokens: m["max_output_tokens"].as_u64().map(|most| most as u32),
                    efforts: words(&m["effort"]["supported_levels"]),
                    default_effort: m["effort"]["default_level"].as_str().map(str::to_string),
                    sees: m["input_modalities"].as_array().map(|kinds| kinds.iter().any(|kind| kind == "image")),
                    system_notes: notes.map(|how| how == "in-history"),
                    ..Listed::default()
                })
            };
            Ok(list["data"].as_array().into_iter().flatten().filter_map(read).collect())
        })
    }

    fn balance<'a>(&'a self, auth: &'a Auth) -> BoxFuture<'a, Result<Option<String>, Failure>> {
        Box::pin(async move {
            let answer = self.beside(auth, "/user/balance").await?;
            let read = |v: &Value| Some(format!("{} {}", v["total_balance"].as_str()?, v["currency"].as_str()?));
            let sums: Vec<String> = answer["balance_infos"].as_array().into_iter().flatten().filter_map(read).collect();
            let short = if answer["is_available"] == false { ", too little for a request" } else { "" };
            Ok((!sums.is_empty()).then(|| format!("{} left{short}", sums.join(" and "))))
        })
    }

    fn unknown(&self) -> Model {
        DEEPSEEK
    }

    fn send<'a>(
        &'a self,
        auth: &'a Auth,
        request: Request<'a>,
        on: &'a mut dyn FnMut(Delta),
    ) -> BoxFuture<'a, Result<Reply, Failure>> {
        Box::pin(async move {
            // Not `from_env`, which would add what is meant for Anthropic. No redirects: the key stays with this server.
            let builder = || ClientBuilder::new().base_url(&self.base_url).max_redirects(0);
            let call = self.connection.client(auth, builder)?.post("/v1/messages").json_body(&body(
                &request,
                json!({"type": "enabled"}),
                true,
            ));
            self.connection.send(call, &request, on).await
        })
    }
}

/// `thinking` is how the server wants to be told that the model is to think, and `always` whether it refuses a reply
/// without any thoughts.
pub(super) fn body<'a>(request: &Request<'a>, thinking: Value, always: bool) -> Body<'a, Conversation<'a>> {
    Body {
        model: request.model.id,
        max_tokens: request.model.max_tokens,
        stream: true,
        system: request.prompt,
        tools: [request.tool.clone()],
        thinking,
        output_config: json!({"effort": request.effort}),
        cache_control: None, // it caches by itself, for hours
        messages: Conversation {
            items: request.items,
            pictures: Pictures::of(request.items, request.model.sees),
            system_notes: request.model.system_notes,
            always,
        },
    }
}

/// The conversation as it goes out: never two messages of one side in a row. Where a reply without thoughts is refused,
/// those that came from somewhere else get empty ones. System messages become user text where the model does not take
/// them.
pub(super) struct Conversation<'a> {
    items: &'a [Raw],
    /// For a model that sees none, this service has words of its own, which would not say where the image is.
    pictures: Pictures,
    system_notes: bool,
    always: bool,
}

impl Serialize for Conversation<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let items = self.items.iter().enumerate().filter(|(_, item)| effort_in(item).is_none());
        let sides: Vec<(&str, &Raw)> = items
            .map(|(i, item)| match role(item).as_str() {
                "assistant" => ("assistant", item),
                "system" if self.system_notes && takes_note(self.items, i) => ("system", item),
                _ => ("user", item),
            })
            .collect();
        let mut seq = s.serialize_seq(None)?;
        for turn in sides.chunk_by(|a, b| a.0 == b.0) {
            match turn {
                [(side, item)] if role(item) == *side && !self.lacks_thoughts(turn) => {
                    match self.pictures.put_in(item) {
                        Some(v) => seq.serialize_element(&v)?,
                        None => seq.serialize_element(item)?,
                    }
                }
                _ => seq.serialize_element(&self.joined(turn))?,
            }
        }
        seq.end()
    }
}

/// Without parsing: inside a string the quotes would be escaped.
fn has_thoughts(item: &Raw) -> bool {
    item.get().contains("\"thinking\"")
}

impl Conversation<'_> {
    fn lacks_thoughts(&self, turn: &[(&str, &Raw)]) -> bool {
        self.always && turn[0].0 == "assistant" && !turn.iter().any(|(_, item)| has_thoughts(item))
    }

    /// The messages of one side as one.
    fn joined(&self, turn: &[(&str, &Raw)]) -> Value {
        let mut blocks = Vec::new();
        if self.lacks_thoughts(turn) {
            blocks.push(json!({"type": "thinking", "thinking": "", "signature": ""}));
        }
        for (_, item) in turn {
            match self.pictures.put_in(item).unwrap_or_else(|| parse(item))["content"].take() {
                Value::Array(content) => blocks.extend(content),
                text => blocks.push(json!({"type": "text", "text": text})),
            }
        }
        json!({"role": turn[0].0, "content": blocks})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{message, said};

    fn sent(items: &[Raw], system_notes: bool) -> Value {
        let pictures = Pictures::of(items, true);
        serde_json::to_value(Conversation { items, pictures, system_notes, always: true }).unwrap()
    }

    #[test]
    fn empty_thoughts_are_only_for_those_who_ask_for_them() {
        let items = [message("user", "hi".into()), said("No thoughts."), message("user", "and?".into())];
        let body = |always| {
            let pictures = Pictures::of(&items, true);
            serde_json::to_value(Conversation { items: &items, pictures, system_notes: false, always }).unwrap()
        };
        assert_eq!(body(true)[1]["content"][0]["type"], "thinking");
        assert_eq!(body(false)[1], parse(&items[1]), "as it came");
    }

    fn roles(v: &Value) -> Vec<&str> {
        v.as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect()
    }

    #[test]
    fn a_conversation_from_elsewhere_is_put_in_order() {
        let thought = json!({"type": "thinking", "thinking": "Hm."});
        let items = [
            message("user", json!([{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}])),
            message("system", "a note".into()),
            said("No thoughts."),
            message("user", "and?".into()),
            message("assistant", json!([thought])),
        ];
        let v = sent(&items, false);
        assert_eq!(roles(&v), ["user", "assistant", "user", "assistant"]);
        assert_eq!(v[0]["content"][0]["type"], "tool_result", "results come before any text");
        assert_eq!(v[0]["content"][1], json!({"type": "text", "text": "a note"}));
        assert_eq!(v[1]["content"][0], json!({"type": "thinking", "thinking": "", "signature": ""}));
        assert_eq!((&v[2]["content"], &v[3]["content"][0]), (&"and?".into(), &thought), "the rest goes out as it is");
    }

    #[test]
    fn a_note_stays_one_where_the_model_takes_it() {
        let items = [
            message("user", "go".into()),
            message("system", "a note".into()),
            said("Done."),
            message("system", "lost its place in an edit".into()),
            message("user", "and?".into()),
        ];
        let v = sent(&items, true);
        assert_eq!(roles(&v), ["user", "system", "assistant", "user"]);
        assert_eq!((&v[1]["content"], &v[3]["content"][1]["text"]), (&"a note".into(), &"and?".into()));
    }
}
