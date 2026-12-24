//! The Claude Messages format: the raw transcript out, the streamed reply back in. More than one service speaks it. What
//! is special about each of them is in its own module.
//!
//! The official SDK does the transport and errors. The body and the reply stay JSON, because a typed copy of the
//! conversation would cost memory and could lose a field that has to be sent back unchanged.

use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{fs, slice};

use anthropic::error::RequestError;
use anthropic::streaming::{ServerSentEvent, ServerSentEvents};
use anthropic::{ApiResponse, CallError, Client, ClientBuilder, StreamError, transport};
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use tokio::time::timeout;

use super::{Call, Delta, Failure, Reply, Request, Stop, Thinking, Usage, plain};
use crate::auth::{Auth, Key};
use crate::bash;
use crate::picture::{self, Picture};
use crate::transcript::{Raw, effort_in, message, role};

/// The client for the sign-in used last, which keeps connections open.
#[derive(Default)]
pub struct Connection(Mutex<Option<(Auth, Client)>>);

impl Connection {
    /// `builder` sets what the service needs; the key comes from `auth`.
    pub fn client(&self, auth: &Auth, builder: impl Fn() -> ClientBuilder) -> Result<Client, Failure> {
        let mut kept = self.0.lock().unwrap();
        if let Some((_, client)) = kept.as_ref().filter(|k| k.0 == *auth) {
            return Ok(client.clone());
        }
        let builder = || {
            // The loop has its own retries, which the person can see.
            let builder = builder().max_retries(0);
            match &auth.key {
                Key::Api(key) => builder.api_key(key.reveal()),
                Key::Bearer(token) => builder.auth_token(token.reveal()),
                Key::Ambient => builder,
            }
        };
        let client = builder().build();
        #[cfg(target_os = "linux")]
        let client = client.or_else(|_| super::certificates::bring(builder())?.build());
        let client = client.map_err(|e| Failure::fatal(e.to_string()))?;
        *kept = Some((auth.clone(), client.clone()));
        Ok(client)
    }

    /// Sends a request and reads the reply as it comes.
    pub async fn send(
        &self,
        call: anthropic::Call<Value>,
        request: &Request<'_>,
        on: &mut dyn FnMut(Delta),
    ) -> Result<Reply, Failure> {
        self.send_as(call, request, as_it_is, on).await
    }

    /// The same, for a service whose reply comes in a format of its own.
    pub async fn send_as(
        &self,
        call: anthropic::Call<Value>,
        request: &Request<'_>,
        translate: Translate,
        on: &mut dyn FnMut(Delta),
    ) -> Result<Reply, Failure> {
        let most = request.lull * AT_FIRST;
        match timeout(most, call.raw()).await.map_err(|_| stalled(most))? {
            Ok(reply) => read(reply, request, translate, on).await,
            Err(e) => {
                let failure = Failure::from(e);
                if failure.status == 401 {
                    *self.0.lock().unwrap() = None; // the sign-in is looked for again next time
                }
                Err(failure)
            }
        }
    }
}

/// Hands on what an event of a service means as events of this format, or says why there will be no more of them.
pub type Translate = fn(&Value, &mut dyn FnMut(&Value)) -> Result<(), Failure>;

fn as_it_is(v: &Value, hand_on: &mut dyn FnMut(&Value)) -> Result<(), Failure> {
    // DeepSeek reports a timeout with an error that has no type.
    if v["error"].is_object() {
        let error = &v["error"];
        let kind = error["type"].as_str().unwrap_or("timeout_error");
        return Err(Failure {
            status: if kind == "invalid_request_error" { 400 } else { 200 },
            retry: matches!(kind, "overloaded_error" | "api_error" | "rate_limit_error" | "timeout_error"),
            ..Failure::fatal(error["message"].as_str().unwrap_or(kind))
        });
    }
    hand_on(v);
    Ok(())
}

/// Whether a system message can be at `i`: after what the person said, and before an answer or at the end. An edit can
/// leave it anywhere.
pub fn takes_note(items: &[Raw], i: usize) -> bool {
    !next_is("assistant", items[..i].iter().rev()) && next_is("assistant", items[i + 1..].iter())
}

/// Whether the next message that says something is from them, or there is none.
fn next_is<'a>(who: &str, mut messages: impl Iterator<Item = &'a Raw>) -> bool {
    messages.find(|m| effort_in(m).is_none()).is_none_or(|m| role(m) == who)
}

/// A request. `M` is the conversation in the form the service wants it.
#[derive(Serialize)]
pub struct Body<'a, M> {
    pub model: &'a str,
    pub max_tokens: u32,
    pub stream: bool,
    pub system: &'a str,
    pub tools: [Value; 1],
    pub thinking: Value,
    pub output_config: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<Value>,
    pub messages: M,
}

/// What went wrong, without the advice to whoever programs with the library, as in "(raise read_timeout on the client)".
fn told(error: &impl ToString) -> String {
    let text = error.to_string();
    let parts = text.split_once(" (raise ").and_then(|(before, rest)| Some((before, rest.split_once(')')?.1)));
    parts.map(|(before, after)| format!("{before}{after}")).unwrap_or(text)
}

impl From<CallError> for Failure {
    fn from(e: CallError) -> Self {
        match &e {
            CallError::Api(api) => Self {
                status: api.status().as_u16(),
                retry: api.is_retryable() && !used_up(&parse_text(api.raw_body())["error"]),
                retry_after: api.retry_after(),
                ..Self::fatal(api.message().map_or_else(|| api.to_string(), str::to_string))
            },
            // It was reached, and may be at work.
            CallError::Timeout(late) if !late.is_connect() => Self { begun: true, ..Self::unreached(told(&e)) },
            CallError::Timeout(_) | CallError::Connection(_) => Self::unreached(told(&e)),
            CallError::Request(RequestError::MissingCredentials { .. }) => {
                Self::signed_out("the sign-in is no longer there")
            }
            _ => Self::fatal(e.to_string()),
        }
    }
}

impl From<StreamError> for Failure {
    fn from(e: StreamError) -> Self {
        match &e {
            StreamError::Event(event) => Self {
                status: if event.is_client_error() { 400 } else { 200 },
                retry: event.is_retryable(),
                retry_after: event.retry_after(),
                ..Self::fatal(event.message().map_or_else(|| event.to_string(), str::to_string))
            },
            StreamError::Timeout(_) => Self { begun: true, ..Self::lost(told(&e)) },
            StreamError::Connection(_) | StreamError::Decode(_) => Self::lost(e.to_string()),
            _ => Self::fatal(e.to_string()),
        }
    }
}

/// The address of a server, to which the path is added: it is often given with the beginning of that.
pub fn address(url: &str) -> &str {
    url.trim().trim_end_matches('/').trim_end_matches("/v1")
}

pub fn parse(item: &RawValue) -> Value {
    parse_text(item.get())
}

fn parse_text(json: &str) -> Value {
    serde_json::from_str(json).unwrap_or_default()
}

/// Whether an error means that the account has nothing left to spend. OpenAI gives it the status of a request that came
/// too soon, but no waiting helps.
pub fn used_up(error: &Value) -> bool {
    let code = error["code"].as_str().unwrap_or_default();
    matches!(code, "insufficient_quota" | "credit_balance_exhausted")
        || code.ends_with("_spend_limit_exceeded")
        || code.ends_with("_usage_limit_exceeded")
        || error["type"] == "insufficient_quota"
}

/// How many messages of a request can be marked as ends of what is in the cache.
const CACHE_POINTS: usize = 3;

/// Where the last requests ended, at a message that can be marked.
///
/// The service itself caches each request whole. After an edit that entry no longer matches, and without an older one
/// the entire context would be written to the cache again at a higher price than plain input.
pub fn cache_points(ends: &[usize], items: &[Raw], can_be: impl Fn(&RawValue) -> bool) -> Vec<usize> {
    let mut points = Vec::new();
    for &end in ends.iter().rev() {
        let end = end.min(items.len().saturating_sub(1));
        if let Some(i) = (0..end).rev().find(|&i| can_be(&items[i]))
            && !points.contains(&i)
            && points.len() < CACHE_POINTS
        {
            points.push(i);
        }
    }
    points
}

/// How much all pictures of a request may take, in base64. The services refuse a request of more than 32 MB.
const MOST_PICTURES: u64 = 20_000_000;

/// How the pictures of a conversation go out in this format.
pub struct Pictures {
    sees: bool,
    /// The oldest, when there are too many to send them all.
    left_out: HashSet<String>,
}

impl Pictures {
    pub fn of(items: &[Raw], sees: bool) -> Self {
        let mut messages: Vec<Value> = items.iter().filter(|_| sees).filter_map(|item| pictured(item)).collect();
        let paths = messages.iter_mut().flat_map(blocks).filter_map(|block| Some(path_in(block)?.to_string()));
        let size = |path: String| (fs::metadata(&path).map_or(0, |file| file.len() * 4 / 3), path);
        Self { sees, left_out: oldest(paths.map(size), MOST_PICTURES) }
    }

    /// A message with its pictures in it, if it has any.
    pub fn put_in(&self, item: &RawValue) -> Option<Value> {
        let mut v = pictured(item)?;
        blocks(&mut v).for_each(|block| self.put(block));
        Some(v)
    }

    /// Puts what is in the file in the place of where it is.
    fn put(&self, block: &mut Value) {
        let Some(path) = path_in(block) else { return };
        let instead = |why: String| json!({"type": "text", "text": why});
        *block = if !self.sees {
            instead(format!("[you cannot see images; this one is in {path}]"))
        } else if self.left_out.contains(path) {
            instead(format!("[an image was here. There are too many now; to see it again, run look {path}]"))
        } else {
            match picture::load(Path::new(path)) {
                None => instead(format!("[there is no image in {path} any more]")),
                Some(Picture { media_type, data }) => {
                    json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}})
                }
            }
        };
    }
}

/// The message, if it may have pictures: a word in a text has no such quotes around it.
fn pictured(item: &RawValue) -> Option<Value> {
    item.get().contains("\"image\"").then(|| parse(item))
}

/// The blocks of a message, and in the place of a result those in it.
fn blocks(message: &mut Value) -> impl Iterator<Item = &mut Value> {
    message["content"].as_array_mut().into_iter().flatten().flat_map(|block| {
        if block["content"].is_array() {
            block["content"].as_array_mut().unwrap().iter_mut()
        } else {
            slice::from_mut(block).iter_mut()
        }
    })
}

fn path_in(block: &Value) -> Option<&str> {
    block["path"].as_str().filter(|_| block["type"] == "image")
}

/// Which to leave out, so that the others take no more than `most`. Half of them go at once: what comes after the first
/// that goes is not in the cache any more, and that should not happen with every new one.
fn oldest(pictures: impl Iterator<Item = (u64, String)>, most: u64) -> HashSet<String> {
    let (mut kept, mut total, mut gone) = (VecDeque::new(), 0, HashSet::new());
    for (size, path) in pictures {
        total += size;
        kept.push_back((size, path));
        if total > most {
            while total > most / 2 && kept.len() > 1 {
                let (size, path) = kept.pop_front().unwrap();
                total -= size;
                gone.insert(path);
            }
        }
    }
    gone
}

/// The counters in a reply. Later events only repeat what changed.
pub fn count(usage: &mut Usage, v: &Value) {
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

/// How long a server may say that it is there, and nothing else. A model that thinks in silence can take many minutes.
const SILENCE: Duration = Duration::from_secs(20 * 60);

async fn read(
    answer: ApiResponse<Value>,
    request: &Request<'_>,
    translate: Translate,
    on: &mut dyn FnMut(Delta),
) -> Result<Reply, Failure> {
    let mut reply = Assembly::new(request.model.thinking);
    match follow(Line::open(answer), &mut reply, request, translate, on).await {
        Ok(()) => Ok(reply.finish()),
        Err(failure) => Err(Failure { begun: failure.begun || reply.spent().is_some(), ..failure }),
    }
}

async fn follow(
    mut line: Line,
    reply: &mut Assembly,
    request: &Request<'_>,
    translate: Translate,
    on: &mut dyn FnMut(Delta),
) -> Result<(), Failure> {
    let mut heard = Instant::now();
    while let Some(event) = line.next(reply.pause.map(|times| request.lull * times), heard, on).await? {
        let v: Value = match event.data() {
            "" => Value::Null,
            data => serde_json::from_str(data).map_err(|e| Failure::lost(format!("unreadable event: {e}")))?,
        };
        // Something between that only keeps the connection open, which it could do forever.
        if v.is_null() || event.event() == "ping" || v["type"] == "ping" || v["type"] == "keepalive" {
            on(Delta::Alive);
            continue;
        }
        heard = Instant::now();
        let outcome = translate(&v, &mut |v| reply.event(v, on));
        request.spent.set(reply.spent());
        outcome?;
        if reply.finished {
            return Ok(());
        }
    }
    Err(Failure::lost("the stream ended before the reply did"))
}

/// How many times the usual pause it may take until a reply begins, or the next piece of a command comes: a service may
/// have others to serve first, and some hand on a command in large pieces.
const AT_FIRST: u32 = 2;
/// How often it is looked whether the service is still there.
const LOOK: Duration = Duration::from_secs(5);

/// A connection can be lost without any sign of it, as behind a proxy or while the computer slept.
fn stalled(time: Duration) -> Failure {
    Failure { begun: true, ..Failure::lost(format!("nothing has come for {} seconds", time.as_secs())) }
}

/// The events of a reply, and when anything at all came last. That may be less than an event: many services send comments
/// to say that a request waits for its turn.
struct Line {
    events: ServerSentEvents,
    last: Arc<Mutex<Instant>>,
}

impl Line {
    fn open(answer: ApiResponse<Value>) -> Self {
        let last = Arc::new(Mutex::new(Instant::now()));
        let is_stream = answer.header("content-type").is_some_and(|kind| kind.starts_with("text/event-stream"));
        let events = if is_stream {
            let mark = last.clone();
            let bytes = answer.into_stream().inspect(move |_| *mark.lock().unwrap() = Instant::now());
            ServerSentEvents::from_body(transport::Body::from_stream(bytes))
        } else {
            answer.into_events() // which says what it is instead
        };
        Self { events, last }
    }

    /// The next event, unless nothing comes for longer than the `limit`, or nothing but signs of life since the model was
    /// `heard`.
    async fn next(
        &mut self,
        limit: Option<Duration>,
        heard: Instant,
        on: &mut dyn FnMut(Delta),
    ) -> Result<Option<ServerSentEvent>, Failure> {
        let look = limit.unwrap_or(LOOK).min(LOOK);
        while heard.elapsed() < SILENCE {
            if let Ok(event) = timeout(look, self.events.try_next()).await {
                return Ok(event?);
            }
            let still = self.last.lock().unwrap().elapsed();
            if limit.is_some_and(|limit| still >= limit) {
                return Err(stalled(still));
            }
            if still < look {
                on(Delta::Alive);
            }
        }
        Err(Failure { begun: true, ..Failure::lost("nothing of the reply has come for a long time") })
    }
}

struct Assembly {
    thinking: Thinking,
    blocks: Vec<Value>,
    /// What the stream says of each block besides the block itself.
    parts: Vec<Part>,
    /// The block whose input was shown last.
    shown: Option<usize>,
    /// The calls finished so far, with the place of their block.
    calls: Vec<(usize, Call)>,
    usage: Usage,
    model: String,
    served_by: String,
    id: String,
    stop: String,
    refusal: String,
    /// How many times the usual pause may pass before the next piece. `None` where the model may think and not show it.
    pause: Option<u32>,
    finished: bool,
}

impl Assembly {
    fn new(thinking: Thinking) -> Self {
        Self {
            thinking,
            blocks: Vec::new(),
            parts: Vec::new(),
            shown: None,
            calls: Vec::new(),
            usage: Usage::default(),
            model: String::new(),
            served_by: String::new(),
            id: String::new(),
            stop: String::new(),
            refusal: String::new(),
            pause: Some(AT_FIRST),
            finished: false,
        }
    }

    /// What a reply has cost that ends here, if the model has begun with it. The server counts what was written only at
    /// the end, so until then it is three characters a token of what came; thoughts that stay hidden are not among them.
    fn spent(&self) -> Option<Usage> {
        if self.blocks.is_empty() && self.usage.sent() == 0 {
            return None;
        }
        if self.finished {
            return Some(self.usage);
        }
        let said =
            |block: &Value| ["text", "thinking"].iter().filter_map(|key| block[key].as_str()).map(str::len).sum();
        let written: usize = self.blocks.iter().map(said).chain(self.parts.iter().map(|p| p.input.len())).sum();
        Some(Usage { output: self.usage.output.max(written as u64 / 3), ..self.usage })
    }

    fn event(&mut self, v: &Value, on: &mut dyn FnMut(Delta)) {
        let has = |key: &str| v["delta"][key].as_str().is_some_and(|piece| !piece.is_empty());
        let shows_thoughts = self.thinking == Thinking::Plain;
        self.pause = match self.pause {
            _ if v["type"] != "content_block_delta" => shows_thoughts.then_some(AT_FIRST),
            _ if has("text") || shows_thoughts && has("thinking") => Some(1),
            _ if has("partial_json") => Some(AT_FIRST),
            pause => pause,
        };
        match v["type"].as_str().unwrap_or_default() {
            "message_start" => {
                count(&mut self.usage, &v["message"]["usage"]);
                self.model = v["message"]["model"].as_str().unwrap_or_default().to_string();
                self.id = v["message"]["id"].as_str().unwrap_or_default().to_string();
            }
            "content_block_start" => {
                let mut block = v["content_block"].clone();
                if let Some(fields) = block.as_object_mut() {
                    fields.retain(|_, v| !v.is_null());
                }
                if block["type"] == "tool_use" {
                    self.shown = Some(self.blocks.len());
                    on(Delta::Command(String::new()));
                }
                self.blocks.push(block);
                self.parts.push(Part { index: v["index"].as_u64(), input: String::new() });
            }
            "content_block_delta" => {
                let Some(at) = self.place(v) else { return };
                let (delta, block) = (&v["delta"], &mut self.blocks[at]);
                let between_commands = block["phase"] == "commentary";
                let mut append = |key: &str| {
                    let piece = delta[key].as_str().unwrap_or_default();
                    match &mut block[key] {
                        Value::String(s) => s.push_str(piece),
                        other => *other = piece.into(),
                    }
                    piece.to_string()
                };
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" if between_commands => on(Delta::Update(append("text"))),
                    "text_delta" => on(Delta::Text(append("text"))),
                    "thinking_delta" => {
                        let piece = append("thinking");
                        if !piece.is_empty() {
                            on(match self.thinking {
                                Thinking::Signed => Delta::Update(piece),
                                Thinking::Plain | Thinking::Sealed => Delta::Thought(piece),
                            });
                        }
                    }
                    "signature_delta" => drop(append("signature")),
                    "input_json_delta" => {
                        let piece = delta["partial_json"].as_str().unwrap_or_default();
                        let input = &mut self.parts[at].input;
                        input.push_str(piece);
                        if self.shown != Some(at) && !piece.is_empty() {
                            // Another call goes on: it is shown again from its beginning.
                            self.shown = Some(at);
                            on(Delta::Command(String::new()));
                            on(Delta::Command(input.clone()));
                        } else if !piece.is_empty() {
                            on(Delta::Command(piece.into()));
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some(at) = self.place(v) {
                    self.close_call(at);
                }
            }
            "message_delta" => {
                count(&mut self.usage, &v["usage"]);
                // There can be several, and not each of them says everything.
                if let Some(reason) = v["delta"]["stop_reason"].as_str() {
                    self.stop = reason.to_string();
                    self.refusal = plain(v["delta"]["stop_details"]["category"].as_str().unwrap_or("unspecified"));
                }
                if let Some(name) = v["provider_metadata"]["gateway"]["routing"]["finalProvider"].as_str() {
                    self.served_by = name.to_string();
                }
            }
            "message_stop" => self.finished = true,
            _ => {}
        }
    }

    /// The block an event is about: the one with its index, as several tool calls can be written at once, or else the
    /// last one.
    fn place(&self, v: &Value) -> Option<usize> {
        let index = v["index"].as_u64();
        index.and_then(|i| self.parts.iter().rposition(|p| p.index == Some(i))).or(self.blocks.len().checked_sub(1))
    }

    fn close_call(&mut self, at: usize) {
        let block = &mut self.blocks[at];
        if block["type"] != "tool_use" || self.calls.iter().any(|(done, _)| *done == at) {
            return;
        }
        let json = match self.parts[at].input.as_str() {
            "" => "{}",
            json => json,
        };
        let name = block["name"].as_str().unwrap_or_default();
        let input = if name == "bash" { bash::Input::parse(json) } else { Err(format!("there is no tool {name}")) };
        block["input"] = serde_json::from_str(json).ok().filter(Value::is_object).unwrap_or_else(|| json!({}));
        // Where the call goes back as text it has to be the same one, or what follows is not in the cache any more.
        if self.thinking == Thinking::Sealed {
            let again = block["input"].to_string();
            if again != json {
                block["arguments"] = json.into();
            }
        }
        self.calls.push((at, Call { id: block["id"].as_str().unwrap_or_default().to_string(), input }));
    }

    fn finish(mut self) -> Reply {
        // Not every server says where a block ends, and a call without a result would be refused from then on.
        (0..self.blocks.len()).for_each(|at| self.close_call(at));
        let stop = match self.stop.as_str() {
            "refusal" => Stop::Refusal(self.refusal),
            "max_tokens" => Stop::MaxTokens,
            "model_context_window_exceeded" => Stop::ContextFull,
            _ => Stop::Done,
        };
        if stop != Stop::Done {
            for (_, call) in &mut self.calls {
                call.input = Err("not run: the reply ended in the middle of this call".into());
            }
        }
        // What came before a refusal is not to be used.
        if matches!(stop, Stop::Refusal(_)) {
            self.blocks.clear();
            self.calls.clear();
        }
        // In the order the model wrote them, which need not be the order in which they ended.
        self.calls.sort_by_key(|(at, _)| *at);
        let calls = self.calls.into_iter().map(|(_, call)| call).collect();
        // An empty text block is refused, and so is a signed thinking block that was cut off before its signature.
        self.blocks.retain(|b| match b["type"].as_str() {
            Some("text") => b["text"] != "",
            Some("thinking") if self.thinking != Thinking::Plain => {
                b["signature"].as_str().is_some_and(|s| !s.is_empty())
            }
            _ => true,
        });
        // Thoughts alone are no message, as after a cut in the middle of them.
        if self.thinking != Thinking::Signed && self.blocks.iter().all(|b| b["type"] == "thinking") {
            self.blocks.clear();
        }
        let text = self.blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
        let message = (!self.blocks.is_empty()).then(|| message("assistant", Value::Array(self.blocks)));
        Reply {
            message,
            calls,
            text,
            stop,
            usage: self.usage,
            model: self.model,
            served_by: self.served_by,
            id: self.id,
        }
    }
}

/// What the stream says of a block besides the block itself.
struct Part {
    /// The number the stream gives the block, which its later events name.
    index: Option<u64>,
    /// The input of a tool call so far, as JSON text.
    input: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assemble(thinking: Thinking, events: &[Value]) -> (Reply, Vec<Delta>) {
        let (mut a, mut seen) = (Assembly::new(thinking), Vec::new());
        events.iter().for_each(|e| a.event(e, &mut |d| seen.push(d)));
        (a.finish(), seen)
    }

    #[test]
    fn the_oldest_pictures_stay_at_home_when_there_are_too_many() {
        let left_out = |count: u64| {
            let mut gone: Vec<u64> =
                oldest((0..count).map(|n| (30, n.to_string())), 100).iter().map(|n| n.parse().unwrap()).collect();
            gone.sort();
            gone
        };
        assert_eq!((left_out(3), left_out(4)), (vec![], vec![0, 1, 2]));
        assert_eq!((left_out(6), left_out(7)), (vec![0, 1, 2], vec![0, 1, 2, 3, 4, 5]), "it changes seldom");
        assert!(oldest([(300, "1".to_string())].into_iter(), 100).is_empty(), "the newest always goes out");
    }

    fn start(block: Value) -> Value {
        json!({"type": "content_block_start", "content_block": block})
    }

    fn delta(d: Value) -> Value {
        json!({"type": "content_block_delta", "delta": d})
    }

    #[test]
    fn a_call_counts_when_the_server_does_not_say_that_it_is_whole() {
        let call = |id: &str| start(json!({"type": "tool_use", "id": id, "name": "bash", "input": {}}));
        let written = |json: &str| delta(json!({"type": "input_json_delta", "partial_json": json}));
        let end = json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}});
        let events = [call("a"), written(r#"{"command": "ls"}"#), call("b"), written(r#"{"command": "l"#), end];
        let (reply, _) = assemble(Thinking::Plain, &events);
        assert_eq!(reply.calls[0].input.as_ref().unwrap().command, "ls");
        assert!(reply.calls[1].id == "b" && reply.calls[1].input.is_err(), "half of one gets an answer too");
    }

    #[test]
    fn a_pause_is_only_short_where_the_model_cannot_be_thinking() {
        let text = |piece: &str| delta(json!({"type": "text_delta", "text": piece}));
        let end = json!({"type": "content_block_stop"});
        // After each of these: with thoughts that are shown, and with others.
        let events = [
            (json!({"type": "message_start", "message": {"model": "m-1"}}), Some(2), None),
            (start(json!({"type": "thinking", "thinking": ""})), Some(2), None),
            (delta(json!({"type": "thinking_delta", "thinking": ""})), Some(2), None),
            (delta(json!({"type": "thinking_delta", "thinking": "Checking."})), Some(1), None),
            (end.clone(), Some(2), None),
            (start(json!({"type": "text", "text": ""})), Some(2), None),
            (text("Half"), Some(1), Some(1)),
            (text(""), Some(1), Some(1)),
            (end, Some(2), None),
            (start(json!({"type": "tool_use", "id": "a", "name": "bash", "input": {}})), Some(2), None),
            (delta(json!({"type": "input_json_delta", "partial_json": "{"})), Some(2), Some(2)),
        ];
        for thinking in [Thinking::Plain, Thinking::Signed, Thinking::Sealed] {
            let mut reply = Assembly::new(thinking);
            assert_eq!(reply.pause, Some(2), "nothing has come yet");
            for (event, shown, hidden) in &events {
                reply.event(event, &mut |_| {});
                assert_eq!(reply.pause, if thinking == Thinking::Plain { *shown } else { *hidden }, "{event}");
            }
        }
    }

    #[test]
    fn advice_for_programmers_is_not_handed_on() {
        let late =
            "connection to a.b timed out after 5s (raise connect_timeout on the client to wait longer) (request r1)";
        assert_eq!(told(&late), "connection to a.b timed out after 5s (request r1)");
        assert_eq!(told(&"connection refused (raise"), "connection refused (raise");
    }

    #[test]
    fn a_server_that_passes_requests_on_says_who_answered() {
        let routing = json!({"resolvedProvider": "planned", "finalProvider": "answered"});
        let end = json!({"type": "message_delta", "provider_metadata": {"gateway": {"routing": routing}}});
        let begin = json!({"type": "message_start", "message": {"id": "gen_1", "model": "m-1"}});
        let (reply, _) = assemble(Thinking::Plain, &[begin.clone(), end]);
        assert_eq!((&*reply.id, &*reply.model, &*reply.served_by), ("gen_1", "m-1", "answered"));
        assert_eq!(assemble(Thinking::Plain, &[begin]).0.served_by, "");
    }

    #[test]
    fn why_a_reply_ended_is_not_forgotten_when_only_counters_follow() {
        let end = |delta: Value| json!({"type": "message_delta", "delta": delta, "usage": {"output_tokens": 5}});
        let refusal = json!({"stop_reason": "refusal", "stop_details": {"category": "cyber"}});
        let half = start(json!({"type": "text", "text": "Half"}));
        let (reply, _) = assemble(Thinking::Plain, &[half, end(refusal), end(json!({}))]);
        assert_eq!((reply.stop, reply.message.is_none()), (Stop::Refusal("cyber".into()), true));
    }

    #[tokio::test]
    async fn a_request_that_was_taken_and_not_answered_is_not_one_that_got_nowhere() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let failure = async |address| {
            let client = ClientBuilder::new().base_url(format!("http://{address}")).api_key("k").max_retries(0);
            let call = client.build().unwrap().get::<Value>("/").timeout(Duration::from_millis(200));
            Failure::from(call.await.unwrap_err())
        };
        let address = silent.local_addr().unwrap();
        let late = failure(address).await;
        drop(silent);
        let refused = failure(address).await;
        assert_eq!([late.begun, refused.begun], [true, false]);
        assert!(late.retry && refused.retry);
    }

    #[test]
    fn a_reply_is_put_together_with_fields_it_does_not_know() {
        let (reply, seen) = assemble(
            Thinking::Signed,
            &[
                json!({"type": "message_start", "message": {"model": "m-1", "usage": {"input_tokens": 5, "cache_read_input_tokens": 90}}}),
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
            ],
        );
        let pieces = ["", "{\"command\": \"l", "s\", \"description\": \"list\"}"].map(|p| Delta::Command(p.into()));
        assert_eq!(seen[0], Delta::Update("Checking.".into()));
        assert_eq!(seen[1..], pieces);
        assert_eq!(reply.calls[0].input.as_ref().unwrap().command, "ls");
        assert_eq!((reply.usage.context(), reply.model.as_str()), (102, "m-1"));
        let m = reply.message.unwrap();
        assert!(m.get().contains(r#""caller":{"type":"direct"}"#) && m.get().contains(r#""signature":"sig""#));
        assert!(!m.get().contains("\"x\""));
    }

    #[test]
    fn calls_written_at_once_are_told_apart_by_their_index() {
        let at = |i: u64, mut event: Value| {
            event["index"] = i.into();
            event
        };
        let call = |i, id: &str| at(i, start(json!({"type": "tool_use", "id": id, "name": "bash", "input": {}})));
        let piece = |i, json: &str| at(i, delta(json!({"type": "input_json_delta", "partial_json": json})));
        let stop = |i| at(i, json!({"type": "content_block_stop"}));
        let (reply, seen) = assemble(
            Thinking::Signed,
            &[
                at(0, start(json!({"type": "text", "text": ""}))),
                at(0, delta(json!({"type": "text_delta", "text": "Two."}))),
                call(1, "a"),
                piece(1, "{\"command\": \"mkdir x\""),
                call(2, "b"),
                piece(2, "{\"command\": \"ls\", \"description\": \"list\"}"),
                piece(1, ", \"description\": \"make\"}"),
                stop(2),
                stop(0),
                stop(1),
                stop(1),
                json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {}}),
            ],
        );
        let calls: Vec<_> = reply.calls.iter().map(|c| (&*c.id, c.input.as_ref().unwrap().command.as_str())).collect();
        assert_eq!(calls, [("a", "mkdir x"), ("b", "ls")]);
        let m: Value = serde_json::from_str(reply.message.unwrap().get()).unwrap();
        assert_eq!([1, 2].map(|n| &m["content"][n]["input"]["description"]), ["make", "list"]);
        let first = "{\"command\": \"mkdir x\", \"description\": \"make\"}";
        assert_eq!(seen[seen.len() - 2..], [Delta::Command(String::new()), Delta::Command(first.into())]);
    }

    #[test]
    fn a_call_that_was_cut_off_is_not_run() {
        let (reply, _) = assemble(
            Thinking::Signed,
            &[
                start(json!({"type": "tool_use", "id": "t1", "name": "bash", "input": {}})),
                delta(json!({"type": "input_json_delta", "partial_json": "{\"command\": \"rm -rf bui"})),
                json!({"type": "content_block_stop"}),
                json!({"type": "message_delta", "delta": {"stop_reason": "max_tokens"}, "usage": {}}),
            ],
        );
        assert_eq!(reply.stop, Stop::MaxTokens);
        assert!(reply.calls[0].input.is_err());
        assert!(reply.message.unwrap().get().contains(r#""input":{}"#));
    }

    #[test]
    fn plain_thoughts_are_kept_unless_there_is_nothing_else() {
        let thought = [
            start(json!({"type": "thinking", "thinking": ""})),
            delta(json!({"type": "thinking_delta", "thinking": "Hm."})),
            json!({"type": "content_block_stop"}),
        ];
        let (alone, seen) = assemble(Thinking::Plain, &thought);
        assert_eq!(seen, [Delta::Thought("Hm.".into())]);
        assert!(alone.message.is_none());

        let call = start(json!({"type": "tool_use", "id": "t1", "name": "bash", "input": {}}));
        let events: Vec<Value> = thought.into_iter().chain([call]).collect();
        let reply = assemble(Thinking::Plain, &events).0.message.unwrap();
        assert!(reply.get().contains(r#"{"type":"thinking","thinking":"Hm."}"#), "{reply}");
    }
}
