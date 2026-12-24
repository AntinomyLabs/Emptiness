//! A stand-in for the Messages API on localhost, and for the Responses API: it streams scripted replies and keeps what it
//! was sent.
#![allow(dead_code)]

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

pub enum Answer {
    /// Content blocks, and the pause between two pieces of them.
    Reply(Vec<Value>, Duration),
    /// Content blocks, and how the reply ends in the place of what they would mean.
    Ends(Vec<Value>, Value),
    /// Content blocks, after a context of so many tokens.
    Counted(Vec<Value>, u64),
    Error(u16, &'static str),
    /// Too many requests, and the seconds to wait.
    Later(u64),
    /// Drops the connection without an answer.
    Away,
    /// Starts to stream these words and drops the connection.
    Cut(&'static str),
    /// Streams these words and then nothing more, in the middle of a sentence.
    Hang(&'static str),
    /// Says for so long only that the request waits for its turn, and then these words.
    Queued(Duration, &'static str),
    /// Begins a stream, and then there is an error in its place.
    Instead(&'static str),
    /// Begins, thinks for so long without a sign, and then says these words.
    Ponders(Duration, &'static str),
    /// Says nothing at all for so long, and then these words.
    Slow(Duration, &'static str),
    /// Gives up with an error that has no type, as DeepSeek does when it is too busy to begin.
    GivesUp(&'static str),
}

pub type Script = Box<dyn FnMut(usize, &Value) -> Answer + Send>;

pub struct Mock {
    pub url: String,
    pub requests: Arc<Mutex<Vec<Value>>>,
    pub heads: Arc<Mutex<Vec<String>>>,
    /// The requests for no output, which only read the cache. They are not part of `requests`.
    pub refreshes: Arc<Mutex<Vec<Value>>>,
    /// What a refresh gets instead of a hit: a status and, when it is 200, the tokens that had to be written.
    pub refresh_answer: Arc<Mutex<Option<(u16, u64)>>>,
}

pub fn say(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

pub fn think(text: &str) -> Value {
    json!({"type": "thinking", "thinking": text, "signature": "c2lnbmF0dXJl"})
}

/// Thinking in plain text, without a signature.
pub fn thought(text: &str) -> Value {
    json!({"type": "thinking", "thinking": text})
}

pub fn bash(id: &str, description: &str, command: &str) -> Value {
    json!({"type": "tool_use", "id": id, "name": "bash", "input": {"command": command, "description": description}})
}

pub fn now(blocks: Vec<Value>) -> Answer {
    Answer::Reply(blocks, Duration::ZERO)
}

impl Mock {
    pub fn start(script: Script) -> Self {
        Self::on("0", script)
    }

    pub fn on(port: &str, mut script: Script) -> Self {
        let listener = TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (requests, heads) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
        let (kept, kept_heads) = (requests.clone(), heads.clone());
        let (refreshes, refresh_answer) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(None)));
        let (kept_refreshes, answer_refresh) = (refreshes.clone(), refresh_answer.clone());
        std::thread::spawn(move || {
            let mut known = HashSet::new();
            for stream in listener.incoming().flatten() {
                let Some((head, body)) = read(&stream) else { continue };
                if body["max_tokens"] == 0 {
                    let usage = cached(&mut known.clone(), &body);
                    kept_refreshes.lock().unwrap().push(body);
                    let answer = *answer_refresh.lock().unwrap();
                    let _ = refreshed(stream, usage, answer);
                    continue;
                }
                let n = kept.lock().unwrap().len();
                let answer = script(n, &body);
                let usage = cached(&mut known, &body);
                let responses = body.get("input").is_some();
                kept.lock().unwrap().push(body);
                kept_heads.lock().unwrap().push(head);
                std::thread::spawn(move || match responses {
                    true => drop(respond(stream, answer)),
                    false => drop(write(stream, answer, usage)),
                });
            }
        });
        Self { url, requests, heads, refreshes, refresh_answer }
    }
}

fn read(stream: &TcpStream) -> Option<(String, Value)> {
    let mut reader = BufReader::new(stream);
    let (mut head, mut length) = (String::new(), 0);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
            length = n.trim().parse().ok()?;
        }
        if line == "\r\n" {
            break;
        }
        head += &line;
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some((head, serde_json::from_slice(&body).ok()?))
}

/// What the prompt cache would do, with about four characters to a token. `known` holds what is in it, each entry as
/// the hash of everything up to its end.
///
/// With Claude an entry ends at a mark, and a request finds those that end at one of its own marks or up to twenty
/// places before it, where calls in a row are one place, and so are results. Others, which know no marks, keep
/// everything that was sent.
fn cached(known: &mut HashSet<u64>, body: &Value) -> Value {
    let marks = body.get("cache_control").is_some();
    let start = ["model", "system", "tools", "output_config"].map(|field| body[field].to_string()).concat();
    let mut blocks = vec![("start", start, false)];
    for message in body["messages"].as_array().into_iter().flatten() {
        if let Some(changed) = message.get("output_config") {
            blocks.push(("other", changed.to_string(), false));
        }
        let content = match &message["content"] {
            Value::Array(blocks) => blocks.clone(),
            text => vec![json!({"type": "text", "text": text})],
        };
        for mut block in content {
            let marked = block.as_object_mut().unwrap().remove("cache_control").is_some();
            let kind = match block["type"].as_str() {
                Some("tool_use") => "tool_use",
                Some("tool_result") => "tool_result",
                _ => "other",
            };
            blocks.push((kind, format!("{}{block}", message["role"]), marked || !marks));
        }
    }
    blocks.last_mut().unwrap().2 = true;

    let (mut hash, mut size) = (DefaultHasher::new(), 0);
    let ends: Vec<(u64, usize)> = blocks
        .iter()
        .map(|(_, text, _)| {
            text.hash(&mut hash);
            size += text.len() / 4;
            (hash.finish(), size)
        })
        .collect();
    let found = |mark: usize| {
        let mut places = 1;
        for at in (0..=mark).rev() {
            if known.contains(&ends[at].0) {
                return ends[at].1;
            }
            let in_a_row = at > 0 && blocks[at].0 == blocks[at - 1].0 && blocks[at].0 != "other";
            places += usize::from(!in_a_row);
            if places > 20 {
                break;
            }
        }
        0
    };
    let marked: Vec<usize> = (0..blocks.len()).filter(|at| blocks[*at].2).collect();
    let read = marked.iter().map(|mark| found(*mark)).max().unwrap_or(0);
    known.extend(marked.iter().map(|mark| ends[*mark].0));
    json!({"input_tokens": 3, "cache_read_input_tokens": read, "cache_creation_input_tokens": size - read})
}

fn refreshed(mut s: TcpStream, mut usage: Value, answer: Option<(u16, u64)>) -> std::io::Result<()> {
    let status = answer.map_or(200, |a| a.0);
    if let Some((_, written)) = answer {
        usage["cache_creation_input_tokens"] = written.into();
    }
    let body = match status {
        200 => json!({"type": "message", "content": [], "stop_reason": "max_tokens", "usage": usage}),
        _ => json!({"type": "error", "error": {"type": "invalid_request_error", "message": "max_tokens: must be at least 1"}}),
    }
    .to_string();
    let head = format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}", body.len());
    write!(s, "{head}\r\nconnection: close\r\n\r\n{body}")
}

fn write(mut s: TcpStream, answer: Answer, mut usage: Value) -> std::io::Result<()> {
    let whole = |blocks: &[Value]| {
        let calls = blocks.iter().any(|b| b["type"] == "tool_use");
        Some(json!({"stop_reason": if calls { "tool_use" } else { "end_turn" }}))
    };
    let (blocks, pause, end) = match answer {
        Answer::Error(status, text) => {
            let kind = if status == 400 { "invalid_request_error" } else { "overloaded_error" };
            let body = json!({"type": "error", "error": {"type": kind, "message": text}}).to_string();
            return write!(
                s,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
        Answer::Later(seconds) => {
            let head = format!("HTTP/1.1 429 X\r\nretry-after: {seconds}\r\ncontent-length: 2");
            return write!(s, "{head}\r\nconnection: close\r\n\r\n{{}}");
        }
        Answer::Reply(blocks, pause) => {
            let end = whole(&blocks);
            (blocks, pause, end)
        }
        Answer::Counted(blocks, tokens) => {
            usage = json!({"input_tokens": tokens});
            let end = whole(&blocks);
            (blocks, Duration::ZERO, end)
        }
        Answer::Ends(blocks, stop) => (blocks, Duration::ZERO, Some(stop)),
        Answer::Slow(time, text) => {
            std::thread::sleep(time);
            (vec![say(text)], Duration::ZERO, whole(&[]))
        }
        Answer::Queued(time, text) => {
            s.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n")?;
            for _ in 0..time.as_millis() / 20 {
                s.write_all(b": keep-alive\n\n")?;
                std::thread::sleep(Duration::from_millis(20));
            }
            events(&mut s, &[say(text)], Duration::ZERO, usage, true)?;
            event(&mut s, json!({"type": "message_delta", "delta": whole(&[]), "usage": {"output_tokens": 9}}))?;
            return event(&mut s, json!({"type": "message_stop"}));
        }
        Answer::Ponders(time, text) => {
            stream(&mut s, &[], Duration::ZERO, usage.clone(), true)?;
            std::thread::sleep(time);
            events(&mut s, &[say(text)], Duration::ZERO, usage, true)?;
            event(&mut s, json!({"type": "message_delta", "delta": whole(&[]), "usage": {"output_tokens": 9}}))?;
            return event(&mut s, json!({"type": "message_stop"}));
        }
        Answer::Instead(why) => {
            let error = json!({"type": "error", "error": {"type": "invalid_request_error", "message": why}});
            s.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n")?;
            return s.write_all(error.to_string().as_bytes());
        }
        Answer::Away => return Ok(()),
        Answer::GivesUp(why) => {
            let error = json!({"error": {"message": why}});
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close";
            return write!(s, "{head}\r\n\r\n: keep-alive\n\ndata: {error}\n\n");
        }
        Answer::Cut(text) | Answer::Hang(text) if text.is_empty() => (vec![], Duration::ZERO, None),
        Answer::Cut(text) => (vec![say(text)], Duration::ZERO, None),
        Answer::Hang(text) => {
            stream(&mut s, &[say(text)], Duration::ZERO, usage, false)?;
            std::thread::sleep(Duration::from_secs(30));
            return Ok(());
        }
    };
    stream(&mut s, &blocks, pause, usage, true)?;
    if let Some(stop) = end {
        let output = if blocks.is_empty() { 0 } else { 50 };
        event(&mut s, json!({"type": "message_delta", "delta": stop, "usage": {"output_tokens": output}}))?;
        event(&mut s, json!({"type": "message_stop"}))?;
    }
    Ok(())
}

/// An answer in the Responses format. An error is the JSON of its body there, and what [`Answer::Ends`] says of the end
/// are fields of the response.
fn respond(mut s: TcpStream, answer: Answer) -> std::io::Result<()> {
    let (blocks, end) = match answer {
        Answer::Reply(blocks, _) | Answer::Counted(blocks, _) => (blocks, Some(json!({"status": "completed"}))),
        Answer::Ends(blocks, end) => (blocks, Some(end)),
        Answer::Cut(text) => (vec![think(text)], None),
        Answer::Error(status, body) => {
            let head =
                format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}", body.len());
            return write!(s, "{head}\r\nconnection: close\r\n\r\n{body}");
        }
        _ => return Ok(()),
    };
    s.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n")?;
    event(&mut s, json!({"type": "response.created", "response": {"id": "resp_1", "model": "mock", "usage": null}}))?;
    for (i, block) in blocks.iter().enumerate() {
        let at = |mut v: Value| {
            v["output_index"] = i.into();
            v
        };
        let (mut item, kind, text) = match block["type"].as_str().unwrap() {
            "text" => {
                let item = json!({"type": "message", "id": format!("msg_{i}"), "phase": block["phase"], "content": []});
                (item, "response.output_text.delta", block["text"].as_str().unwrap().to_string())
            }
            "thinking" => {
                let item =
                    json!({"type": "reasoning", "id": format!("rs_{i}"), "summary": [], "encrypted_content": "half"});
                (item, "response.reasoning_summary_text.delta", block["thinking"].as_str().unwrap().to_string())
            }
            _ => {
                let item = json!({"type": "function_call", "id": format!("fc_{i}"), "call_id": block["id"], "name": "bash", "arguments": ""});
                let written = block["arguments"].as_str().map_or_else(|| block["input"].to_string(), str::to_string);
                (item, "response.function_call_arguments.delta", written)
            }
        };
        event(&mut s, at(json!({"type": "response.output_item.added", "item": item})))?;
        for piece in split(&text.into(), "", "delta") {
            event(&mut s, at(json!({"type": kind, "delta": piece["delta"]})))?;
        }
        if let Some(signature) = block.get("signature") {
            item["encrypted_content"] = signature.clone();
        }
        event(&mut s, at(json!({"type": "response.output_item.done", "item": item})))?;
    }
    let Some(mut response) = end else { return Ok(()) };
    let details = json!({"cached_tokens": 90, "cache_write_tokens": 7});
    response["usage"] = json!({"input_tokens": 100, "input_tokens_details": details, "output_tokens": 50});
    let kind = format!("response.{}", response["status"].as_str().unwrap());
    event(&mut s, json!({"type": kind, "response": response}))
}

/// `whole` says that the last block comes to its end.
fn stream(s: &mut TcpStream, blocks: &[Value], pause: Duration, usage: Value, whole: bool) -> std::io::Result<()> {
    s.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n")?;
    events(s, blocks, pause, usage, whole)
}

fn events(s: &mut TcpStream, blocks: &[Value], pause: Duration, usage: Value, whole: bool) -> std::io::Result<()> {
    event(s, json!({"type": "message_start", "message": {"model": "mock", "usage": usage}}))?;
    for (i, block) in blocks.iter().enumerate() {
        let (empty, pieces) = match block["type"].as_str().unwrap() {
            "text" => (json!({"type": "text", "text": ""}), split(&block["text"], "text_delta", "text")),
            "thinking" => {
                let mut p = split(&block["thinking"], "thinking_delta", "thinking");
                let mut empty = json!({"type": "thinking", "thinking": ""});
                if let Some(signature) = block.get("signature") {
                    p.push(json!({"type": "signature_delta", "signature": signature}));
                    empty["signature"] = "".into();
                }
                (empty, p)
            }
            _ => {
                let mut b = block.clone();
                b["input"] = json!({});
                (b, split(&block["input"].to_string().into(), "input_json_delta", "partial_json"))
            }
        };
        event(s, json!({"type": "content_block_start", "index": i, "content_block": empty}))?;
        for piece in pieces {
            event(s, json!({"type": "content_block_delta", "index": i, "delta": piece}))?;
            std::thread::sleep(pause);
        }
        if whole || i + 1 < blocks.len() {
            event(s, json!({"type": "content_block_stop", "index": i}))?;
        }
    }
    Ok(())
}

fn split(text: &Value, kind: &str, key: &str) -> Vec<Value> {
    let chars: Vec<char> = text.as_str().unwrap().chars().collect();
    chars.chunks(6).map(|c| json!({"type": kind, key: c.iter().collect::<String>()})).collect()
}

fn event(s: &mut TcpStream, v: Value) -> std::io::Result<()> {
    write!(s, "event: {}\ndata: {v}\n\n", v["type"].as_str().unwrap())?;
    s.flush()
}
