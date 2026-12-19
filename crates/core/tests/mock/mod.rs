//! A stand-in for the Messages API on localhost: it streams scripted replies and keeps what it was sent.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

pub enum Answer {
    /// Content blocks, and the pause between two pieces of them.
    Reply(Vec<Value>, Duration),
    Error(u16, &'static str),
    /// Starts to stream these words and drops the connection.
    Cut(&'static str),
    /// Streams these words and then nothing more.
    Hang(&'static str),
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
            let mut before = Vec::new();
            for stream in listener.incoming().flatten() {
                let Some((head, body)) = read(&stream) else { continue };
                if body["max_tokens"] == 0 {
                    let usage = cached(&mut before.clone(), &body);
                    kept_refreshes.lock().unwrap().push(body);
                    let answer = *answer_refresh.lock().unwrap();
                    let _ = refreshed(stream, usage, answer);
                    continue;
                }
                let n = kept.lock().unwrap().len();
                let answer = script(n, &body);
                let usage = cached(&mut before, &body);
                kept.lock().unwrap().push(body);
                kept_heads.lock().unwrap().push(head);
                std::thread::spawn(move || drop(write(stream, answer, usage)));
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

/// What the API's prompt cache would do: what is the same as in the last request, from the start on, is read; the rest
/// is written. About four characters are a token.
fn cached(before: &mut Vec<String>, body: &Value) -> Value {
    let mut now = vec![format!("{}{}", body["system"], body["tools"])];
    now.extend(body["messages"].as_array().into_iter().flatten().map(|m| {
        let mut m = m.clone();
        for block in m["content"].as_array_mut().into_iter().flatten() {
            block.as_object_mut().map(|b| b.remove("cache_control"));
        }
        m.to_string()
    }));
    let same = now.iter().zip(before.iter()).take_while(|(a, b)| a == b).count();
    let tokens = |parts: &[String]| parts.iter().map(String::len).sum::<usize>() / 4;
    let (read, written) = (tokens(&now[..same]), tokens(&now[same..]));
    *before = now;
    json!({"input_tokens": 3, "cache_read_input_tokens": read, "cache_creation_input_tokens": written})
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

fn write(mut s: TcpStream, answer: Answer, usage: Value) -> std::io::Result<()> {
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
        Answer::Reply(blocks, pause) => (blocks, pause, true),
        Answer::GivesUp(why) => {
            let error = json!({"error": {"message": why}});
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close";
            return write!(s, "{head}\r\n\r\n: keep-alive\n\ndata: {error}\n\n");
        }
        Answer::Cut(text) | Answer::Hang(text) if text.is_empty() => (vec![], Duration::ZERO, false),
        Answer::Cut(text) => (vec![say(text)], Duration::ZERO, false),
        Answer::Hang(text) => {
            stream(&mut s, &[say(text)], Duration::ZERO, usage)?;
            std::thread::sleep(Duration::from_secs(30));
            return Ok(());
        }
    };
    stream(&mut s, &blocks, pause, usage)?;
    if end {
        let stop = if blocks.iter().any(|b| b["type"] == "tool_use") { "tool_use" } else { "end_turn" };
        event(
            &mut s,
            json!({"type": "message_delta", "delta": {"stop_reason": stop}, "usage": {"output_tokens": 50}}),
        )?;
        event(&mut s, json!({"type": "message_stop"}))?;
    }
    Ok(())
}

fn stream(s: &mut TcpStream, blocks: &[Value], pause: Duration, usage: Value) -> std::io::Result<()> {
    s.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n")?;
    event(s, json!({"type": "message_start", "message": {"usage": usage}}))?;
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
        event(s, json!({"type": "content_block_stop", "index": i}))?;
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
