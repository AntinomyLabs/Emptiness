//! DeepSeek, through the interface it offers in the Claude Messages format.
//! <https://api-docs.deepseek.com/guides/anthropic_api>

use anthropic::ClientBuilder;
use serde::ser::{Serialize, SerializeSeq, Serializer};
use serde_json::{Value, json};

use super::messages::{Body, Connection, Pictures, parse};
use super::{BoxFuture, Delta, Failure, Model, Provider, Reply, Request, SignIn, Thinking, ask_for_key};
use crate::ask::Person;
use crate::auth::{Auth, Key, Secret};
use crate::bash;
use crate::transcript::{Raw, role};

const ID: &str = "deepseek";
const VARIABLE: &str = "DEEPSEEK_API_KEY";
const URL: &str = "https://api.deepseek.com/anthropic";
/// Its thoughts count too, and they can be long.
const MAX_TOKENS: u32 = 128_000;

/// What the models have in common.
const DEEPSEEK: Model = Model {
    id: "",
    provider: ID,
    window: 1_000_000,
    input: 0.0,
    output: 0.0,
    cache_read: 0.0,
    cache_write: 0.0,
    // Except on public holidays in China, when the cost shown is too high.
    peak_hours: &[1..4, 6..10],
    cache_life: None,
    efforts: &["low", "high", "max"],
    effort_inside: false,
    thinking: Thinking::Plain,
    // There a system message would take the place of the prompt.
    system_notes: false,
    sees: true,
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

/// One under the name that a gateway has for it, such as `deepseek/deepseek-v4.1-flash-1214`. The gateway is the server
/// in `DEEPSEEK_BASE_URL`.
pub fn at_gateway(name: &str) -> Option<Model> {
    let (_, id) = name.split_once('/').filter(|(maker, _)| *maker == ID)?;
    let like = MODELS[usize::from(id.contains("-pro"))];
    // The other names live as long as the program too. The peak hours are those of DeepSeek's own server.
    Some(Model { id: String::leak(name.into()), peak_hours: &[], ..like })
}

pub struct DeepSeek {
    base_url: String,
    connection: Connection,
}

impl Default for DeepSeek {
    /// `DEEPSEEK_BASE_URL` can name another server. For the official one it often holds the address of another format.
    fn default() -> Self {
        let other = std::env::var("DEEPSEEK_BASE_URL").ok();
        Self::at(&other.filter(|u| !u.is_empty() && !u.contains("api.deepseek.com")).unwrap_or(URL.into()))
    }
}

impl DeepSeek {
    pub fn at(url: &str) -> Self {
        Self { base_url: url.into(), connection: Connection::default() }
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

    fn send<'a>(
        &'a self,
        auth: &'a Auth,
        request: Request<'a>,
        on: &'a mut dyn FnMut(Delta),
    ) -> BoxFuture<'a, Result<Reply, Failure>> {
        Box::pin(async move {
            // Not `from_env`, which would add what is meant for Anthropic. No redirects: the key stays with this server.
            let builder = || ClientBuilder::new().base_url(&self.base_url).max_redirects(0);
            let call = self.connection.client(auth, builder)?.post("/v1/messages").json_body(&body(&request));
            self.connection.send(call, request.model.thinking, on).await
        })
    }
}

fn body<'a>(request: &Request<'a>) -> Body<'a, Conversation<'a>> {
    Body {
        model: request.model.id,
        max_tokens: MAX_TOKENS,
        stream: true,
        system: request.prompt,
        tools: [bash::spec()],
        thinking: json!({"type": "enabled"}),
        output_config: json!({"effort": request.effort}),
        cache_control: None, // it caches by itself, for hours
        messages: Conversation { items: request.items, pictures: Pictures::of(request.items, request.model.sees) },
    }
}

/// The conversation as it goes out: no system messages, never two messages of one side in a row, and thoughts in every
/// reply, because a reply without any is refused. Those that came from somewhere else get empty ones.
struct Conversation<'a> {
    items: &'a [Raw],
    /// For a model that sees none, this service has words of its own, which would not say where the image is.
    pictures: Pictures,
}

impl Serialize for Conversation<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let is_reply = |item: &Raw| role(item) == "assistant";
        let mut seq = s.serialize_seq(None)?;
        for turn in self.items.chunk_by(|a, b| is_reply(a) == is_reply(b)) {
            match turn {
                [item] if has_thoughts(item) || role(item) == "user" => match self.pictures.put_in(item) {
                    Some(v) => seq.serialize_element(&v)?,
                    None => seq.serialize_element(item)?,
                },
                _ => seq.serialize_element(&joined(turn, is_reply(&turn[0]), &self.pictures))?,
            }
        }
        seq.end()
    }
}

/// Without parsing: inside a string the quotes would be escaped.
fn has_thoughts(item: &Raw) -> bool {
    item.get().contains("\"thinking\"")
}

fn joined(turn: &[Raw], is_reply: bool, pictures: &Pictures) -> Value {
    let mut blocks = Vec::new();
    if is_reply && !turn.iter().any(has_thoughts) {
        blocks.push(json!({"type": "thinking", "thinking": "", "signature": ""}));
    }
    for item in turn {
        match pictures.put_in(item).unwrap_or_else(|| parse(item))["content"].take() {
            Value::Array(content) => blocks.extend(content),
            text => blocks.push(json!({"type": "text", "text": text})),
        }
    }
    json!({"role": if is_reply { "assistant" } else { "user" }, "content": blocks})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{message, said};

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
        let v = serde_json::to_value(Conversation { items: &items, pictures: Pictures::of(&items, true) }).unwrap();
        let roles: Vec<&str> = v.as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "assistant", "user", "assistant"]);
        assert_eq!(v[0]["content"][0]["type"], "tool_result", "results come before any text");
        assert_eq!(v[0]["content"][1], json!({"type": "text", "text": "a note"}));
        assert_eq!(v[1]["content"][0], json!({"type": "thinking", "thinking": "", "signature": ""}));
        assert_eq!((&v[2]["content"], &v[3]["content"][0]), (&"and?".into(), &thought), "the rest goes out as it is");
    }
}
