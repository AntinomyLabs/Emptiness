//! What a message of the conversation is, and what is in it. Messages stay the raw JSON text they arrived as, in the
//! format of the Claude Messages API.

use std::path::Path;

use serde_json::value::RawValue;
use serde_json::{Value, json};

use crate::picture;

pub type Raw = Box<RawValue>;

/// What one image is worth in the estimate after an edit. Its base64 says nothing about its tokens.
pub const IMAGE_TOKENS: usize = 1500;
/// About as many characters as there are in a token.
pub const TOKEN_CHARS: usize = 3;
/// The kind of a part that holds what the person said.
pub const SAID: &str = "message";
/// How a message begins that is not from the person.
pub const HARNESS: &str = "[harness] ";
/// And how the line begins that follows every round.
pub const STATUS: &str = "[harness] context ";
/// And how the words begin that stand before what a command printed between two rounds: one that took long, or one of the
/// person. They name the file that has all of it.
pub const ENDED: &str = "[harness] output of ";
pub const RAN: &str = "[harness] before this message the person ran a command themself";

/// A block of a message: what it is, how it begins, and how much room it takes.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub kind: &'static str,
    pub text: String,
    /// In characters, with an image at what its tokens are worth.
    pub size: usize,
}

pub fn raw(v: &Value) -> Raw {
    serde_json::value::to_raw_value(v).expect("a JSON value always serializes")
}

pub fn message(role: &str, content: Value) -> Raw {
    raw(&json!({"role": role, "content": content}))
}

/// What the person says, with the pictures that are named in it. `path` is the file of the context.
pub fn from_person(text: &str, path: &Path) -> Raw {
    let sessions = path.ancestors().nth(2).unwrap_or(path);
    let mut content = vec![json!({"type": "text", "text": text})];
    content.extend(picture::blocks(text, sessions));
    message("user", content.into())
}

/// A reply the person stopped, kept as far as they could read it.
pub fn said(text: &str) -> Raw {
    raw(&json!({"role": "assistant", "content": [{"type": "text", "text": text}]}))
}

pub fn effort_message(effort: &str) -> Raw {
    raw(&json!({"role": "system", "content": [], "output_config": {"effort": effort}}))
}

pub fn role(m: &RawValue) -> String {
    #[derive(serde::Deserialize)]
    struct Role {
        #[serde(default)]
        role: String,
    }
    serde_json::from_str::<Role>(m.get()).map(|r| r.role).unwrap_or_default()
}

/// What the harness says where the person would, such as that a command is over. `None` when it is the person's.
pub fn from_harness(text: &str) -> Option<&str> {
    text.strip_prefix(HARNESS)
}

/// Whether the person says something in a message, or a note does: more than what commands returned.
pub fn has_input(m: &Raw) -> bool {
    let v: Value = serde_json::from_str(m.get()).unwrap_or_default();
    let more = |blocks: &Vec<Value>| blocks.iter().any(|b| b["type"] != "tool_result");
    v["role"] == "user" && (v["content"].is_string() || v["content"].as_array().is_some_and(more))
}

/// The effort a message asks for, if that is all it does.
pub fn effort_in(m: &RawValue) -> Option<String> {
    if !m.get().contains("\"output_config\"") {
        return None;
    }
    let v: Value = serde_json::from_str(m.get()).ok()?;
    let alone = v["content"].as_array().is_some_and(Vec::is_empty);
    v["output_config"]["effort"].as_str().filter(|_| alone).map(str::to_string)
}

/// The text a person would read in a message: its text blocks.
pub fn text_of(m: &RawValue) -> String {
    let v: Value = serde_json::from_str(m.get()).unwrap_or_default();
    text_in(&v["content"])
}

/// The text in the content of a message or of a result.
pub fn text_in(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Without the description of the environment, which stands before the first message of the person.
pub fn without_environment(text: &str) -> &str {
    text.rsplit_once("</environment>").map_or(text, |(_, text)| text)
}

/// What a message consists of.
pub fn parts(m: &RawValue) -> Vec<Part> {
    let v: Value = serde_json::from_str(m.get()).unwrap_or_default();
    let role = role(m);
    let blocks = match &v["content"] {
        Value::Array(blocks) => blocks.clone(),
        text => vec![json!({"type": "text", "text": text})],
    };
    let part = |b: &Value| {
        let field = |name: &str| b[name].as_str().unwrap_or_default();
        let (kind, text) = match field("type") {
            "thinking" | "redacted_thinking" => ("thinking", field("thinking").to_string()),
            "tool_use" => {
                let input = |name: &str| b["input"][name].as_str().filter(|t| !t.trim().is_empty());
                ("command", input("description").or(input("command")).unwrap_or_default().to_string())
            }
            "tool_result" => ("output", text_in(&b["content"])),
            "image" => ("image", String::new()),
            // What the model wrote beside an image.
            _ if blocks.iter().any(|b| b["type"] == "image") && picture::named_in(field("text")).is_empty() => {
                ("image", field("text").to_string())
            }
            _ if role == "assistant" => ("answer", field("text").to_string()),
            _ if role == "system" || field("text").starts_with("[harness]") => ("harness", field("text").to_string()),
            _ => (SAID, picture::shown(without_environment(field("text")))),
        };
        let (mut size, mut images) = (0, 0);
        weigh_value(b, &mut size, &mut images);
        let text: String = text.split_whitespace().take(40).collect::<Vec<_>>().join(" ").chars().take(200).collect();
        Part { kind, text, size: size + images * IMAGE_TOKENS * TOKEN_CHARS }
    };
    blocks.iter().map(part).collect()
}

pub fn block_ids(m: &RawValue, kind: &str, key: &str) -> Vec<String> {
    if !m.get().contains(kind) {
        return Vec::new();
    }
    let v: Value = serde_json::from_str(m.get()).unwrap_or_default();
    let blocks = v["content"].as_array().map(Vec::as_slice).unwrap_or_default();
    blocks.iter().filter(|b| b["type"] == kind).filter_map(|b| b[key].as_str().map(String::from)).collect()
}

pub fn same(a: &RawValue, b: &RawValue) -> bool {
    let value = |m: &RawValue| serde_json::from_str::<Value>(m.get()).ok();
    a.get() == b.get() || value(a) == value(b)
}

/// What the API would refuse, found before it is asked. `tail` is the round under way, which follows `items`.
pub fn check(items: &[Raw], tail: &[Raw]) -> Result<(), String> {
    let mut open: Vec<String> = Vec::new();
    for (i, m) in items.iter().chain(tail).enumerate() {
        let role = role(m);
        if !matches!(role.as_str(), "user" | "assistant" | "system") {
            return Err(format!("messages[{i}] has no valid role"));
        }
        if i == 0 && role != "user" {
            return Err("the first message must be a user message".into());
        }
        let results = block_ids(m, "tool_result", "tool_use_id");
        if let Some(id) = results.iter().find(|id| !open.contains(id)) {
            return Err(format!("messages[{i}] has a tool_result for {id}, whose tool_use is not right before it"));
        }
        open.retain(|id| !results.contains(id));
        if (role != "user" || results.is_empty())
            && let Some(id) = open.first()
        {
            return Err(format!("the tool_use {id} before messages[{i}] has no tool_result"));
        }
        if role == "assistant" {
            open = block_ids(m, "tool_use", "id");
        }
    }
    match open.first() {
        Some(id) => Err(format!("the tool_use {id} at the end has no tool_result")),
        None => Ok(()),
    }
}

/// Takes the thinking out of a message. Returns how many blocks that were, and whether anything is left.
pub fn without_thinking(item: &mut Raw) -> (usize, bool) {
    let mut v: Value = serde_json::from_str(item.get()).unwrap_or_default();
    let Some(blocks) = v["content"].as_array_mut() else { return (0, true) };
    let had = blocks.len();
    blocks.retain(|b| !matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking")));
    let (gone, left) = (had - blocks.len(), !blocks.is_empty());
    if gone > 0 {
        *item = raw(&v);
    }
    (gone, left || gone == 0)
}

/// Takes the fields out of the calls and the text of a reply that only one provider knows.
fn without_extras(item: &mut Raw) {
    if role(item) != "assistant" {
        return;
    }
    let mut v: Value = serde_json::from_str(item.get()).unwrap_or_default();
    for block in v["content"].as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
        block.retain(|k, _| matches!(k.as_str(), "type" | "text" | "id" | "name" | "input"));
    }
    *item = raw(&v);
}

/// The conversation for another provider: thinking, the effort and extra fields mean nothing outside the one they are
/// from, or are refused there.
pub fn handed_over(mut items: Vec<Raw>) -> Vec<Raw> {
    items.retain_mut(|item| effort_in(item).is_none() && (role(item) != "assistant" || without_thinking(item).1));
    items.iter_mut().for_each(without_extras);
    items
}

/// In characters, with an image at what its tokens are worth.
pub fn size(items: &[Raw]) -> usize {
    let (text, images) = weigh(items);
    text + images * IMAGE_TOKENS * TOKEN_CHARS
}

/// (characters without image data, images) of some messages.
pub fn weigh<'a>(items: impl IntoIterator<Item = &'a Raw>) -> (usize, usize) {
    let (mut size, mut images) = (0, 0);
    for item in items {
        weigh_value(&serde_json::from_str(item.get()).unwrap_or_default(), &mut size, &mut images);
    }
    (size, images)
}

fn weigh_value(v: &Value, size: &mut usize, images: &mut usize) {
    match v {
        Value::Object(_) if v["type"] == "image" => *images += 1,
        Value::Object(m) => m.iter().for_each(|(k, v)| {
            *size += k.len();
            weigh_value(v, size, images);
        }),
        Value::Array(a) => a.iter().for_each(|v| weigh_value(v, size, images)),
        Value::String(s) => *size += s.chars().count(),
        _ => *size += 4,
    }
}
