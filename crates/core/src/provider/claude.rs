//! Claude, through the API of Anthropic.

use std::time::Duration;

use anthropic::credentials::profiles::ConfigDir;
use anthropic::{Client, ClientBuilder};
use serde::ser::{Serialize, SerializeSeq, Serializer};
use serde_json::value::RawValue;
use serde_json::{Value, json};

use super::list::PATIENCE;
use super::messages::{Body, Connection, Pictures, count, parse, takes_note};
use super::{
    BoxFuture, Delta, EFFORTS, Failure, Listed, Model, Provider, Reply, Request, SignIn, Thinking, Usage, ask_for_key,
};
use crate::ask::Person;
use crate::auth::{Auth, Key};
use crate::bash;
use crate::transcript::{Raw, effort_in, role};

const ID: &str = "claude";
/// `thinking-binding-controls`: an invalid thinking block is dropped and reported instead of failing the request.
/// `thinking-display-updates`: what the model says between commands arrives as text.
/// `mid-conversation-output-config`: the effort can change without a new beginning.
const BETAS: &str = "thinking-binding-controls-2026-08-01,thinking-display-updates-2026-08-18,\
                     mid-conversation-output-config-2026-07-01";
/// The API allows four cache breakpoints; the automatic one on the last message is the fourth.
const CACHE_POINTS: usize = 3;

/// What the models have in common.
const CLAUDE: Model = Model {
    id: "",
    provider: ID,
    window: 1_000_000,
    max_tokens: 128_000,
    input: 0.0,
    output: 0.0,
    cache_read: 0.0,
    cache_write: 0.0,
    peak_hours: &[],
    cache_life: Some(Duration::from_secs(300)),
    efforts: &EFFORTS,
    default_effort: "high",
    effort_inside: true,
    thinking: Thinking::Signed,
    system_notes: true,
    sees: true,
    retires: None,
    deputy: None,
};

/// The newest first: a name such as `sonnet` finds the first that fits.
pub const MODELS: [Model; 7] = [
    Model { id: "claude-opus-5-6", deputy: Some("claude-opus-5-5"), ..OPUS },
    Model {
        id: "claude-fable-5-2",
        input: 8.0,
        output: 40.0,
        cache_read: 0.2,
        cache_write: 10.0,
        deputy: OPUS.deputy,
        ..CLAUDE
    },
    Model { id: "claude-sonnet-5-6", deputy: Some("claude-sonnet-5-5"), ..SONNET },
    OPUS,
    SONNET,
    Model { id: "claude-opus-5", input: 5.0, output: 25.0, cache_read: 0.5, cache_write: 6.25, ..CLAUDE },
    Model { id: "claude-sonnet-5", cache_read: 0.2, effort_inside: false, system_notes: false, deputy: None, ..SONNET },
];

const OPUS: Model = Model {
    id: "claude-opus-5-5",
    input: 4.0,
    output: 20.0,
    cache_read: 0.2,
    cache_write: 5.0,
    deputy: Some("claude-opus-5"),
    ..CLAUDE
};

const SONNET: Model = Model {
    id: "claude-sonnet-5-5",
    input: 2.0,
    output: 10.0,
    cache_read: 0.1,
    cache_write: 2.5,
    deputy: Some("claude-sonnet-5"),
    ..CLAUDE
};

/// These say what they do between commands in thinking blocks, which `display: "updates"` makes readable. The older ones
/// do it in text blocks, and refuse that.
const WITH_UPDATES: [&str; 5] =
    ["claude-opus-5-6", "claude-fable-5-2", "claude-sonnet-5-6", "claude-opus-5-5", "claude-sonnet-5-5"];

/// Signs in with an API key, or with whatever the SDK finds: environment variables, or the Claude Console account that
/// `ant auth login` signed in to.
#[derive(Default)]
pub struct Claude {
    /// Instead of the address the SDK would use.
    pub base_url: Option<String>,
    connection: Connection,
}

impl Claude {
    pub fn at(url: &str) -> Self {
        Self { base_url: Some(url.into()), ..Self::default() }
    }

    fn client(&self, auth: &Auth) -> Result<Client, Failure> {
        self.connection.client(auth, || {
            let builder = ClientBuilder::from_env();
            match &self.base_url {
                Some(url) => builder.base_url(url),
                None => builder,
            }
        })
    }
}

impl Provider for Claude {
    fn id(&self) -> &'static str {
        ID
    }

    fn name(&self) -> &'static str {
        "Claude"
    }

    fn variable(&self) -> &'static str {
        "ANTHROPIC_API_KEY"
    }

    fn sign_in<'a>(&'a self, person: &'a Person) -> BoxFuture<'a, SignIn> {
        Box::pin(async {
            let ways = [('1', "Claude Console account, in the browser"), ('2', "API key")];
            match person.choose("sign in to Claude", "Usage is billed to your Claude Console.", None, &ways).await {
                Some('1') => SignIn::Elsewhere(
                    "In another terminal, run\n  ant auth login\nand come back when it is done. It is found by itself.\n\
                     If ant is missing: brew install anthropics/tap/ant"
                        .into(),
                ),
                Some('2') => ask_for_key(person, "API key", "From platform.claude.com, under API keys.").await,
                _ => SignIn::Cancelled,
            }
        })
    }

    fn ambient(&self) -> Option<Auth> {
        let set = |name: &&str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
        let source = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_PROFILE", "ANTHROPIC_FEDERATION_RULE_ID"]
            .iter()
            .find(|name| set(name))
            .map(|name| name.to_string())
            .or_else(|| {
                let dir = ConfigDir::from_env().ok()?;
                let profile = dir.active_profile().ok()?;
                dir.load(&profile).ok().map(|_| "ant auth login".to_string())
            })?;
        Some(Auth { key: Key::Ambient, source })
    }

    fn list<'a>(&'a self, auth: &'a Auth) -> BoxFuture<'a, Result<Vec<Listed>, Failure>> {
        Box::pin(async move {
            let list = self.client(auth)?.get::<Value>("/v1/models?limit=1000").timeout(PATIENCE).await?;
            let read = |m: &Value| {
                let can = &m["capabilities"];
                let efforts = EFFORTS.iter().filter(|level| can["effort"][level]["supported"] == true);
                let adaptive = can["thinking"]["types"]["adaptive"]["supported"] == true;
                let usable = adaptive && m["lifecycle"] != "retired";
                Some(Listed {
                    id: m["id"].as_str().filter(|_| usable)?.into(),
                    window: m["max_input_tokens"].as_u64(),
                    max_tokens: m["max_tokens"].as_u64().map(|most| most as u32),
                    efforts: efforts.map(|level| level.to_string()).collect(),
                    sees: can["image_input"]["supported"].as_bool(),
                    retires: m["retires_at"].as_str().and_then(|time| time.get(..10)).map(str::to_string),
                    ..Listed::default()
                })
            };
            Ok(list["data"].as_array().into_iter().flatten().filter_map(read).collect())
        })
    }

    /// Not every model takes messages of the system and other efforts inside the conversation.
    fn unknown(&self) -> Model {
        Model { effort_inside: false, system_notes: false, ..CLAUDE }
    }

    fn send<'a>(
        &'a self,
        auth: &'a Auth,
        request: Request<'a>,
        on: &'a mut dyn FnMut(Delta),
    ) -> BoxFuture<'a, Result<Reply, Failure>> {
        Box::pin(async move {
            let body = body(&request, request.model.max_tokens);
            let call = self.client(auth)?.post("/v1/messages").json_body(&body).header("anthropic-beta", BETAS);
            self.connection.send(call, request.model.thinking, on).await
        })
    }

    fn keep_cache<'a>(&'a self, auth: &'a Auth, request: Request<'a>) -> BoxFuture<'a, Result<Usage, Failure>> {
        Box::pin(async move {
            let body = body(&request, 0);
            let call = self.client(auth)?.post::<Value>("/v1/messages").json_body(&body);
            let reply = call.header("anthropic-beta", BETAS).timeout(Duration::from_secs(30)).await?;
            let mut usage = Usage::default();
            count(&mut usage, &reply["usage"]);
            Ok(usage)
        })
    }
}

fn body<'a>(request: &Request<'a>, max_tokens: u32) -> Body<'a, Conversation<'a>> {
    let display = match WITH_UPDATES.contains(&request.model.id) {
        _ if request.thoughts => "summarized",
        true => "updates",
        false => "omitted",
    };
    let mut tool = bash::spec();
    tool["eager_input_streaming"] = true.into();
    Body {
        model: request.model.id,
        max_tokens,
        stream: max_tokens > 0, // the API refuses to stream nothing
        system: request.prompt,
        tools: [tool],
        thinking: json!({
            "type": "adaptive", "display": display,
            "block_binding": {"prefix_mismatch_behavior": "drop_block"}
        }),
        output_config: json!({"effort": request.effort}),
        cache_control: Some(json!({"type": "ephemeral"})),
        messages: Conversation {
            items: request.items,
            marked: cache_points(request.ends, request.items),
            pictures: Pictures::of(request.items, request.model.sees),
            model: request.model,
        },
    }
}

/// The conversation as it goes out: the transcript as it is, with cache marks. Where the API does not take them, system
/// messages become user text, and changes of the effort are left out.
struct Conversation<'a> {
    items: &'a [Raw],
    /// The messages that get a mark.
    marked: Vec<usize>,
    pictures: Pictures,
    model: Model,
}

impl Serialize for Conversation<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(None)?;
        for (i, item) in self.items.iter().enumerate() {
            if effort_in(item).is_some() {
                if self.model.effort_inside {
                    seq.serialize_element(item)?;
                }
            } else if role(item) == "system" && !(self.model.system_notes && takes_note(self.items, i)) {
                let mut v = parse(item);
                v["role"] = "user".into();
                seq.serialize_element(&v)?;
            } else {
                let pictured = self.pictures.put_in(item);
                match (pictured, self.marked.contains(&i)) {
                    (pictured, true) => seq.serialize_element(&with_mark(pictured.unwrap_or_else(|| parse(item))))?,
                    (Some(v), false) => seq.serialize_element(&v)?,
                    (None, false) => seq.serialize_element(item)?,
                }
            }
        }
        seq.end()
    }
}

/// Where the last requests ended.
///
/// The automatic breakpoint caches each request whole. After an edit that entry no longer matches, and without an
/// older one the entire context would be written to the cache again at a higher price than plain input.
fn cache_points(ends: &[usize], items: &[Raw]) -> Vec<usize> {
    let mut points = Vec::new();
    for &end in ends.iter().rev() {
        let end = end.min(items.len().saturating_sub(1));
        if let Some(i) = (0..end).rev().find(|&i| cacheable(&items[i]))
            && !points.contains(&i)
            && points.len() < CACHE_POINTS
        {
            points.push(i);
        }
    }
    points
}

fn cacheable(item: &RawValue) -> bool {
    let v = parse(item);
    let last = v["content"].as_array().and_then(|c| c.last());
    v["role"] != "system"
        && last.is_some_and(|b| {
            !matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking"))
                && b.get("cache_control").is_none()
                && b["text"] != ""
        })
}

fn with_mark(mut v: Value) -> Value {
    if let Some(last) = v["content"].as_array_mut().and_then(|c| c.last_mut()) {
        last["cache_control"] = json!({"type": "ephemeral"});
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::message;

    #[test]
    fn system_messages_and_cache_marks_on_the_wire() {
        let text = |role: &str, t: &str| message(role, json!([{"type": "text", "text": t}]));
        let items = vec![
            text("user", "a"),
            message("system", "kept".into()),
            text("assistant", "b"),
            text("user", "c"),
            message("system", "moved".into()),
            text("user", "d"),
            message("system", "last".into()),
        ];
        let send = |name: &str, items: &[Raw]| {
            let (marked, model) = (cache_points(&[2, 4], items), Model::find(name).unwrap());
            serde_json::to_value(Conversation { items, marked, pictures: Pictures::of(items, true), model }).unwrap()
        };
        let roles = |v: &Value| {
            v.as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        };
        let v = send("opus", &items);
        assert_eq!(roles(&v), ["user", "system", "assistant", "user", "user", "user", "system"]);
        let marks: Vec<usize> = (0..7).filter(|&i| v[i]["content"][0].get("cache_control").is_some()).collect();
        assert_eq!(marks, [0, 3]);
        assert!(!roles(&send("claude-sonnet-5", &items)).contains(&"system".to_string()));

        let effort =
            crate::transcript::raw(&json!({"role": "system", "content": [], "output_config": {"effort": "low"}}));
        let items =
            [&items[..1], std::slice::from_ref(&effort), &items[1..3], std::slice::from_ref(&effort), &items[3..4]]
                .concat();
        let v = send("opus", &items);
        assert_eq!(roles(&v), ["user", "system", "system", "assistant", "system", "user"]);
        assert_eq!((&v[2]["content"], &v[4]["output_config"]["effort"]), (&"kept".into(), &"low".into()));
        assert_eq!(roles(&send("claude-sonnet-5", &items)), ["user", "user", "assistant", "user"]);
    }

    #[test]
    fn reading_the_cache_is_much_cheaper_than_writing_it() {
        let (read, write) = Model::find("opus").unwrap().cache_cost(1_000_000);
        assert!((read - 0.2).abs() < 1e-9 && (write - 5.0).abs() < 1e-9);
    }

    #[test]
    fn models_and_cost() {
        assert_eq!(["opus", "sonnet"].map(|m| Model::find(m).unwrap().id), ["claude-opus-5-6", "claude-sonnet-5-6"]);
        assert_eq!(Model::find("claude-opus-5").unwrap().id, "claude-opus-5");
        assert!(Model::find("").is_none() && Model::find("gpt").is_none());
        let u = Usage { input: 1_000_000, cache_read: 1_000_000, cache_write: 1_000_000, output: 1_000_000 };
        assert!((Model::find("opus").unwrap().cost(&u) - 29.2).abs() < 1e-9);
    }
}
