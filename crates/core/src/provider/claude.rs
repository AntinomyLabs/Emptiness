//! The Claude Messages API: the raw transcript out, the streamed reply back in.
//!
//! The official SDK does the transport and errors. The body and the reply stay JSON, because a typed copy of the
//! conversation would cost memory and could lose a field that has to be sent back unchanged.

use std::sync::Mutex;
use std::time::Duration;

use anthropic::credentials::profiles::ConfigDir;
use anthropic::error::RequestError;
use anthropic::streaming::ServerSentEvents;
use anthropic::{CallError, Client, ClientBuilder, StreamError};
use serde::Serialize;
use serde::ser::{SerializeSeq, Serializer};
use serde_json::value::RawValue;
use serde_json::{Value, json};

use super::{Call, Delta, Failure, Later, Model, Provider, Reply, Request, SignIn, Stop, Usage};
use crate::ask::Person;
use crate::auth::{Auth, Credential, Key, Secret};
use crate::bash;
use crate::transcript::{Raw, message, role};

const ID: &str = "claude";
/// `thinking-binding-controls`: an invalid thinking block is dropped and reported instead of failing the request.
/// `thinking-display-updates`: what the model says between commands arrives as text.
const BETAS: &str = "thinking-binding-controls-2026-08-01,thinking-display-updates-2026-08-18";
const MAX_TOKENS: u32 = 64_000;
/// The API allows four cache breakpoints; the automatic one on the last message is the fourth.
const CACHE_POINTS: usize = 3;

/// The newest first: a name such as `sonnet` finds the first that fits.
pub const MODELS: [Model; 5] = [
    Model {
        id: "claude-opus-5-5",
        provider: ID,
        window: 1_000_000,
        input: 4.0,
        output: 20.0,
        cache_read: 0.2,
        cache_write: 5.0,
        system_notes: true,
        updates: true,
    },
    Model {
        id: "claude-fable-5-2",
        provider: ID,
        window: 1_000_000,
        input: 8.0,
        output: 40.0,
        cache_read: 0.2,
        cache_write: 10.0,
        system_notes: true,
        updates: true,
    },
    Model {
        id: "claude-sonnet-5-5",
        provider: ID,
        window: 1_000_000,
        input: 2.0,
        output: 10.0,
        cache_read: 0.1,
        cache_write: 2.5,
        system_notes: true,
        updates: true,
    },
    Model {
        id: "claude-opus-5",
        provider: ID,
        window: 1_000_000,
        input: 5.0,
        output: 25.0,
        cache_read: 0.5,
        cache_write: 6.25,
        system_notes: true,
        updates: false,
    },
    Model {
        id: "claude-sonnet-5",
        provider: ID,
        window: 1_000_000,
        input: 2.0,
        output: 10.0,
        cache_read: 0.2,
        cache_write: 2.5,
        system_notes: false,
        updates: false,
    },
];

/// Signs in with an API key, or with whatever the SDK finds: environment variables, or the Claude Console account that
/// `ant auth login` signed in to.
#[derive(Default)]
pub struct Claude {
    /// Instead of the address the SDK would use.
    pub base_url: Option<String>,
    /// The client for the sign-in used last: it keeps connections open.
    client: Mutex<Option<(Auth, Client)>>,
}

impl Claude {
    pub fn at(url: &str) -> Self {
        Self { base_url: Some(url.into()), ..Self::default() }
    }

    fn client(&self, auth: &Auth) -> Result<Client, Failure> {
        let mut kept = self.client.lock().unwrap();
        if let Some((_, client)) = kept.as_ref().filter(|k| k.0 == *auth) {
            return Ok(client.clone());
        }
        // The loop has its own retries, which the person can see.
        let mut builder = ClientBuilder::from_env().max_retries(0);
        if let Some(url) = &self.base_url {
            builder = builder.base_url(url);
        }
        builder = match &auth.key {
            Key::Api(key) => builder.api_key(key.reveal()),
            Key::Bearer(token) => builder.auth_token(token.reveal()),
            Key::Ambient => builder,
        };
        let client = builder.build().map_err(|e| Failure::fatal(e.to_string()))?;
        *kept = Some((auth.clone(), client.clone()));
        Ok(client)
    }

    /// Looks for the sign-in again next time, when this failure says that it was not good.
    fn check<T>(&self, result: Result<T, Failure>) -> Result<T, Failure> {
        if result.as_ref().is_err_and(|f| f.status == 401) {
            *self.client.lock().unwrap() = None;
        }
        result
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

    fn sign_in<'a>(&'a self, person: &'a Person) -> Later<'a, SignIn> {
        Box::pin(async {
            let ways = [('1', "Claude Console account, in the browser"), ('2', "API key")];
            match person.choose("sign in to Claude", "Usage is billed to your Claude Console.", None, &ways).await {
                Some('1') => SignIn::Elsewhere(
                    "In another terminal, run\n  ant auth login\nand come back when it is done. It is found by itself.\n\
                     If ant is missing: brew install anthropics/tap/ant"
                        .into(),
                ),
                Some('2') => match person.secret("API key", "From platform.claude.com, under API keys.").await {
                    Some(key) if key.chars().any(char::is_whitespace) => {
                        SignIn::Failed("an API key is one word; nothing was stored".into())
                    }
                    Some(key) => SignIn::Done(Credential::ApiKey { key: Secret::new(key) }),
                    None => SignIn::Cancelled,
                },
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

    fn send<'a>(
        &'a self,
        auth: &'a Auth,
        request: Request<'a>,
        on: &'a mut dyn FnMut(Delta),
    ) -> Later<'a, Result<Reply, Failure>> {
        Box::pin(async move {
            let (client, body) = (self.client(auth)?, body(&request, MAX_TOKENS));
            let call = client.post::<Value>("/v1/messages").json_body(&body).header("anthropic-beta", BETAS);
            match call.raw().await {
                Ok(reply) => read(reply.into_events(), on).await,
                Err(e) => self.check(Err(e.into())),
            }
        })
    }

    fn keep_cache<'a>(&'a self, auth: &'a Auth, request: Request<'a>) -> Later<'a, Result<Usage, Failure>> {
        Box::pin(async move {
            let (client, body) = (self.client(auth)?, body(&request, 0));
            let call = client.post::<Value>("/v1/messages").json_body(&body).header("anthropic-beta", BETAS);
            let reply = call.timeout(Duration::from_secs(30)).await?;
            let mut usage = Usage::default();
            count(&mut usage, &reply["usage"]);
            Ok(usage)
        })
    }
}

fn body<'a>(request: &Request<'a>, max_tokens: u32) -> Body<'a> {
    let display = if request.model.updates { "updates" } else { "omitted" };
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
        cache_control: json!({"type": "ephemeral"}),
        messages: Wire {
            items: request.items,
            points: cache_points(request.ends, request.items),
            system: request.model.system_notes,
        },
    }
}

impl From<CallError> for Failure {
    fn from(e: CallError) -> Self {
        match &e {
            CallError::Api(api) => Self {
                status: api.status().as_u16(),
                text: api.message().map_or_else(|| api.to_string(), str::to_string),
                retry: api.is_retryable(),
                retry_after: api.retry_after(),
            },
            CallError::Timeout(_) | CallError::Connection(_) => Self::lost(e.to_string()),
            CallError::Request(RequestError::MissingCredentials { .. }) => Self {
                status: 0,
                text: "the sign-in to Claude is no longer there; sign in again with /login".into(),
                retry: false,
                retry_after: None,
            },
            _ => Self { status: 0, text: e.to_string(), retry: false, retry_after: None },
        }
    }
}

impl From<StreamError> for Failure {
    fn from(e: StreamError) -> Self {
        match &e {
            StreamError::Event(event) => Self {
                status: if event.is_client_error() { 400 } else { 200 },
                text: event.message().map_or_else(|| event.to_string(), str::to_string),
                retry: event.is_retryable(),
                retry_after: event.retry_after(),
            },
            StreamError::Timeout(_) | StreamError::Connection(_) | StreamError::Decode(_) => Self::lost(e.to_string()),
            _ => Self { status: 0, text: e.to_string(), retry: false, retry_after: None },
        }
    }
}

/// The counters in a reply. Later events only repeat what changed.
fn count(usage: &mut Usage, v: &Value) {
    let set = |slot: &mut u64, key: &str| {
        if let Some(n) = v[key].as_u64() {
            *slot = n;
        }
    };
    set(&mut usage.input, "input_tokens");
    set(&mut usage.cache_read, "cache_read_input_tokens");
    set(&mut usage.cache_write, "cache_creation_input_tokens");
    set(&mut usage.output, "output_tokens");
}

#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    max_tokens: u32,
    stream: bool,
    system: &'a str,
    tools: [Value; 1],
    thinking: Value,
    output_config: Value,
    cache_control: Value,
    messages: Wire<'a>,
}

/// The messages as they go out. The transcript is sent as it is, except for cache marks and for system messages where
/// the API does not take one: those go as user text.
struct Wire<'a> {
    items: &'a [Raw],
    points: Vec<usize>,
    system: bool,
}

impl Serialize for Wire<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(self.items.len()))?;
        for (i, item) in self.items.iter().enumerate() {
            let next = self.items.get(i + 1).map(|m| role(m));
            if role(item) == "system" && !(self.system && matches!(next.as_deref(), None | Some("assistant"))) {
                let mut v: Value = serde_json::from_str(item.get()).unwrap_or_default();
                v["role"] = "user".into();
                seq.serialize_element(&v)?;
            } else if self.points.contains(&i) {
                seq.serialize_element(&marked(item))?;
            } else {
                seq.serialize_element::<RawValue>(item)?;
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
    let v: Value = serde_json::from_str(item.get()).unwrap_or_default();
    let last = v["content"].as_array().and_then(|c| c.last());
    v["role"] != "system"
        && last.is_some_and(|b| {
            !matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking"))
                && b.get("cache_control").is_none()
                && b["text"] != ""
        })
}

fn marked(item: &RawValue) -> Value {
    let mut v: Value = serde_json::from_str(item.get()).unwrap_or_default();
    if let Some(last) = v["content"].as_array_mut().and_then(|c| c.last_mut()) {
        last["cache_control"] = json!({"type": "ephemeral"});
    }
    v
}

async fn read(mut events: ServerSentEvents, on: &mut dyn FnMut(Delta)) -> Result<Reply, Failure> {
    let mut reply = Assembly::default();
    while let Some(event) = events.try_next().await? {
        let v: Value =
            serde_json::from_str(event.data()).map_err(|e| Failure::lost(format!("unreadable event: {e}")))?;
        if v["type"] == "error" {
            let error = &v["error"];
            let kind = error["type"].as_str().unwrap_or_default();
            return Err(Failure {
                status: if kind == "invalid_request_error" { 400 } else { 200 },
                text: error["message"].as_str().unwrap_or(kind).to_string(),
                retry: matches!(kind, "overloaded_error" | "api_error" | "rate_limit_error" | "timeout_error"),
                retry_after: None,
            });
        }
        reply.event(&v, on);
        if reply.finished {
            return Ok(reply.finish());
        }
    }
    Err(Failure::lost("the stream ended before the reply did"))
}

#[derive(Default)]
struct Assembly {
    blocks: Vec<Value>,
    /// The input of the tool call being written, as JSON text.
    input: String,
    calls: Vec<Call>,
    usage: Usage,
    stop: String,
    refusal: String,
    finished: bool,
}

impl Assembly {
    fn event(&mut self, v: &Value, on: &mut dyn FnMut(Delta)) {
        match v["type"].as_str().unwrap_or_default() {
            "message_start" => count(&mut self.usage, &v["message"]["usage"]),
            "content_block_start" => {
                let mut block = v["content_block"].clone();
                if let Some(fields) = block.as_object_mut() {
                    fields.retain(|_, v| !v.is_null());
                }
                if block["type"] == "tool_use" {
                    self.input.clear();
                    on(Delta::Command);
                }
                self.blocks.push(block);
            }
            "content_block_delta" => {
                let (delta, Some(block)) = (&v["delta"], self.blocks.last_mut()) else { return };
                let mut append = |key: &str| {
                    let piece = delta[key].as_str().unwrap_or_default();
                    match &mut block[key] {
                        Value::String(s) => s.push_str(piece),
                        other => *other = piece.into(),
                    }
                    piece.to_string()
                };
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => on(Delta::Text(append("text"))),
                    "thinking_delta" => {
                        let piece = append("thinking");
                        if !piece.is_empty() {
                            on(Delta::Update(piece));
                        }
                    }
                    "signature_delta" => drop(append("signature")),
                    "input_json_delta" => self.input.push_str(delta["partial_json"].as_str().unwrap_or_default()),
                    _ => {}
                }
            }
            "content_block_stop" => self.close_call(),
            "message_delta" => {
                count(&mut self.usage, &v["usage"]);
                self.stop = v["delta"]["stop_reason"].as_str().unwrap_or_default().to_string();
                self.refusal = v["delta"]["stop_details"]["category"].as_str().unwrap_or("unspecified").to_string();
            }
            "message_stop" => self.finished = true,
            _ => {}
        }
    }

    fn close_call(&mut self) {
        let Some(block) = self.blocks.last_mut().filter(|b| b["type"] == "tool_use") else { return };
        let json = if self.input.is_empty() { "{}" } else { &self.input };
        let name = block["name"].as_str().unwrap_or_default();
        let input = if name == "bash" { bash::Input::parse(json) } else { Err(format!("there is no tool {name}")) };
        block["input"] = serde_json::from_str(json).ok().filter(Value::is_object).unwrap_or_else(|| json!({}));
        self.calls.push(Call { id: block["id"].as_str().unwrap_or_default().to_string(), input });
        self.input.clear();
    }

    fn finish(mut self) -> Reply {
        let stop = match self.stop.as_str() {
            "refusal" => Stop::Refusal(self.refusal),
            "max_tokens" => Stop::MaxTokens,
            "model_context_window_exceeded" => Stop::ContextFull,
            _ => Stop::Done,
        };
        if stop != Stop::Done {
            for call in &mut self.calls {
                call.input = Err("not run: the reply ended in the middle of this call".into());
            }
        }
        // The API refuses an empty text block, and a thinking block that was cut off before its signature.
        self.blocks.retain(|b| match b["type"].as_str() {
            Some("text") => b["text"] != "",
            Some("thinking") => b["signature"].as_str().is_some_and(|s| !s.is_empty()),
            _ => true,
        });
        let text = self.blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
        let message = (!self.blocks.is_empty()).then(|| message("assistant", Value::Array(self.blocks)));
        Reply { message, calls: self.calls, text, stop, usage: self.usage }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assemble(events: &[Value]) -> (Reply, Vec<Delta>) {
        let (mut a, mut seen) = (Assembly::default(), Vec::new());
        events.iter().for_each(|e| a.event(e, &mut |d| seen.push(d)));
        (a.finish(), seen)
    }

    fn start(block: Value) -> Value {
        json!({"type": "content_block_start", "content_block": block})
    }

    fn delta(d: Value) -> Value {
        json!({"type": "content_block_delta", "delta": d})
    }

    #[test]
    fn a_reply_is_put_together_with_fields_it_does_not_know() {
        let (reply, seen) = assemble(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 5, "cache_read_input_tokens": 90}}}),
            start(json!({"type": "thinking", "thinking": "", "signature": ""})),
            delta(json!({"type": "thinking_delta", "thinking": "Checking."})),
            delta(json!({"type": "signature_delta", "signature": "sig"})),
            json!({"type": "content_block_stop"}),
            start(
                json!({"type": "tool_use", "id": "t1", "name": "bash", "input": {}, "caller": {"type": "direct"}, "x": null}),
            ),
            delta(json!({"type": "input_json_delta", "partial_json": "{\"command\": \"l"})),
            delta(json!({"type": "input_json_delta", "partial_json": "s\", \"description\": \"list\"}"})),
            json!({"type": "content_block_stop"}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 7}}),
        ]);
        assert_eq!(seen, [Delta::Update("Checking.".into()), Delta::Command]);
        assert_eq!(reply.calls[0].input.as_ref().unwrap().command, "ls");
        assert_eq!(reply.usage.context(), 102);
        let m = reply.message.unwrap();
        assert!(m.get().contains(r#""caller":{"type":"direct"}"#) && m.get().contains(r#""signature":"sig""#));
        assert!(!m.get().contains("\"x\""));
    }

    #[test]
    fn a_call_that_was_cut_off_is_not_run() {
        let (reply, _) = assemble(&[
            start(json!({"type": "tool_use", "id": "t1", "name": "bash", "input": {}})),
            delta(json!({"type": "input_json_delta", "partial_json": "{\"command\": \"rm -rf bui"})),
            json!({"type": "content_block_stop"}),
            json!({"type": "message_delta", "delta": {"stop_reason": "max_tokens"}, "usage": {}}),
        ]);
        assert_eq!(reply.stop, Stop::MaxTokens);
        assert!(reply.calls[0].input.is_err());
        assert!(reply.message.unwrap().get().contains(r#""input":{}"#));
    }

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
        let send = |system| {
            let wire = Wire { items: &items, points: cache_points(&[2, 4], &items), system };
            serde_json::to_value(&wire).unwrap()
        };
        let roles = |v: &Value| {
            v.as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        };
        let v = send(true);
        assert_eq!(roles(&v), ["user", "system", "assistant", "user", "user", "user", "system"]);
        let marks: Vec<usize> = (0..7).filter(|&i| v[i]["content"][0].get("cache_control").is_some()).collect();
        assert_eq!(marks, [0, 3]);
        assert!(!roles(&send(false)).contains(&"system".to_string()));
    }

    #[test]
    fn reading_the_cache_is_much_cheaper_than_writing_it() {
        let (read, write) = Model::find("opus").unwrap().cache_cost(1_000_000);
        assert!((read - 0.2).abs() < 1e-9 && (write - 5.0).abs() < 1e-9);
    }

    #[test]
    fn models_and_cost() {
        assert_eq!(Model::find("sonnet").unwrap().id, "claude-sonnet-5-5");
        assert_eq!(Model::find("claude-opus-5").unwrap().id, "claude-opus-5");
        assert!(Model::find("").is_none() && Model::find("gpt").is_none());
        let u = Usage { input: 1_000_000, cache_read: 1_000_000, cache_write: 1_000_000, output: 1_000_000 };
        assert!((Model::find("opus").unwrap().cost(&u) - 29.2).abs() < 1e-9);
    }
}
