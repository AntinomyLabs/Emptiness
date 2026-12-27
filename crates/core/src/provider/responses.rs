//! The Responses format of OpenAI. The conversation is kept in the Messages format like any other: it is translated when
//! it goes out, and so are the events of the reply when they come in.
//!
//! The service finds a conversation in its cache, and accepts the thoughts in it, only if everything before is as it
//! was. So the same message always has to become the same items.

use serde::Serialize;
use serde::ser::{SerializeSeq, Serializer};
use serde_json::{Value, json};

use super::messages::{Pictures, cache_points, parse, used_up};
use super::{Failure, Request};
use crate::message::{Raw, effort_in, role};

#[derive(Serialize)]
pub struct Body<'a> {
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
    /// Leads the requests of one conversation to where its cache is, if they cannot mark what is in there.
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_cache_key: Option<&'a str>,
    stream: bool,
    /// Nothing is left with the service, so its thoughts have to come along, encrypted.
    store: bool,
    include: [&'static str; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<[Value; 1]>,
    reasoning: Value,
    input: Input<'a>,
}

/// With `summaries` the service sums up what the model thinks.
pub fn body<'a>(request: &Request<'a>, summaries: bool) -> Body<'a> {
    let mut tool = request.tool.clone();
    // Strict, every call would have to name every field.
    let tool = json!({
        "type": "function", "name": tool["name"], "description": tool["description"],
        "parameters": tool["input_schema"].take(), "strict": false
    });
    let mut reasoning = json!({"effort": request.effort, "context": "all_turns"});
    if summaries {
        reasoning["summary"] = "auto".into();
    }
    // A plan does without a limit and without marks, and wants the tool inside the conversation.
    let plan = request.model.plan;
    let marked = || cache_points(request.ends, request.items, |item| role(item) == "user");
    Body {
        model: request.model.id,
        max_output_tokens: (!plan).then_some(request.model.max_tokens),
        prompt_cache_key: Some(request.session).filter(|name| plan && !name.is_empty()),
        stream: true,
        store: false,
        include: ["reasoning.encrypted_content"],
        tools: (!plan).then(|| [tool.clone()]),
        reasoning,
        input: Input {
            tool: plan.then_some(tool),
            prompt: request.prompt,
            items: request.items,
            marked: if plan { Vec::new() } else { marked() },
            pictures: Pictures::of(request.items, request.model.sees),
            effort_inside: request.model.effort_inside,
        },
    }
}

struct Input<'a> {
    tool: Option<Value>,
    prompt: &'a str,
    items: &'a [Raw],
    /// The messages that get a mark, as ends of what is in the cache.
    marked: Vec<usize>,
    pictures: Pictures,
    effort_inside: bool,
}

impl Serialize for Input<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(None)?;
        if let Some(tool) = &self.tool {
            seq.serialize_element(&json!({"type": "additional_tools", "role": "developer", "tools": [tool]}))?;
        }
        // The field for instructions would put them after the conversation, where they are never in the cache.
        seq.serialize_element(&json!({"role": "developer", "content": self.prompt}))?;
        for (i, item) in self.items.iter().enumerate() {
            self.translated(i, item).iter().try_for_each(|item| seq.serialize_element(item))?;
        }
        seq.end()
    }
}

impl Input<'_> {
    /// What a message is here: calls, their results and thoughts are items of their own.
    fn translated(&self, i: usize, item: &Raw) -> Vec<Value> {
        if let Some(effort) = effort_in(item) {
            let change = json!({"type": "configuration_update", "reasoning": {"effort": effort}});
            return if self.effort_inside { vec![change] } else { Vec::new() };
        }
        let mut message = self.pictures.put_in(item).unwrap_or_else(|| parse(item));
        let blocks = blocks(message["content"].take());
        let who = match message["role"].as_str() {
            Some("assistant") => return blocks.iter().filter_map(replied).collect(),
            Some("system") => "developer",
            _ => "user",
        };
        let mut items: Vec<Value> = Vec::new();
        for mut block in blocks {
            if block["type"] == "tool_result" {
                let output: Vec<Value> = self::blocks(block["content"].take()).iter().map(part).collect();
                items.push(json!({"type": "function_call_output", "call_id": block["tool_use_id"], "output": output}));
            } else if let Some(last) = items.last_mut().filter(|last| last["role"] == who) {
                last["content"].as_array_mut().unwrap().push(part(&block));
            } else {
                items.push(json!({"role": who, "content": [part(&block)]}));
            }
        }
        if self.marked.contains(&i)
            && let Some(last) = items.last_mut().and_then(Value::as_object_mut)
            && let Some(Value::Array(parts)) = last.values_mut().last()
            && let Some(end) = parts.last_mut()
        {
            end["prompt_cache_breakpoint"] = json!({"mode": "explicit"});
        }
        items
    }
}

fn blocks(content: Value) -> Vec<Value> {
    match content {
        Value::Array(blocks) => blocks,
        text => vec![json!({"type": "text", "text": text})],
    }
}

/// A text or an image that goes to the model.
fn part(block: &Value) -> Value {
    let field = |v: &Value| v.as_str().unwrap_or_default().to_string();
    if block["type"] == "image" {
        let source = &block["source"];
        let url = format!("data:{};base64,{}", field(&source["media_type"]), field(&source["data"]));
        return json!({"type": "input_image", "image_url": url, "detail": "auto"});
    }
    json!({"type": "input_text", "text": field(&block["text"])})
}

/// A block of what the model itself wrote. Calls and texts go without their IDs, which would tie them to the thoughts
/// before them: then those could not be taken out alone.
fn replied(block: &Value) -> Option<Value> {
    let field = |name: &str| block[name].as_str().filter(|text| !text.is_empty());
    match field("type")? {
        "thinking" => {
            let summary: Vec<Value> =
                field("thinking").map(|text| json!({"type": "summary_text", "text": text})).into_iter().collect();
            let sealed = field("signature")?;
            Some(json!({"type": "reasoning", "id": field("id")?, "summary": summary, "encrypted_content": sealed}))
        }
        "text" => {
            let mut said = json!({"role": "assistant", "content": field("text")?});
            if let Some(phase) = field("phase") {
                said["phase"] = phase.into();
            }
            Some(said)
        }
        "tool_use" => Some(json!({
            "type": "function_call", "call_id": block["id"], "name": block["name"], "arguments": arguments(block)
        })),
        _ => None,
    }
}

/// The input of a call as the model wrote it, unless an edit made it another one.
fn arguments(call: &Value) -> String {
    let same = |text: &&str| serde_json::from_str::<Value>(text).is_ok_and(|input| input == call["input"]);
    call["arguments"].as_str().filter(same).map_or_else(|| call["input"].to_string(), str::to_string)
}

/// An event of a reply as events of the Messages format, for [`super::messages::Translate`].
pub fn translate(v: &Value, hand_on: &mut dyn FnMut(&Value)) -> Result<(), Failure> {
    let (reply, at) = (&v["response"], &v["output_index"]);
    let mut piece = |kind: &str, field: &str, text: &Value| {
        hand_on(&json!({"type": "content_block_delta", "index": at, "delta": {"type": kind, field: text}}));
    };
    match v["type"].as_str().unwrap_or_default() {
        "response.output_text.delta" | "response.refusal.delta" => piece("text_delta", "text", &v["delta"]),
        "response.function_call_arguments.delta" => piece("input_json_delta", "partial_json", &v["delta"]),
        "response.reasoning_summary_text.delta" => piece("thinking_delta", "thinking", &v["delta"]),
        "response.reasoning_summary_part.added" if v["summary_index"] != 0 => {
            piece("thinking_delta", "thinking", &"\n\n".into());
        }
        "response.created" => {
            let begun = json!({"id": reply["id"], "model": reply["model"]});
            hand_on(&json!({"type": "message_start", "message": begun}));
        }
        "response.output_item.added" => {
            if let Some(block) = begun(&v["item"]) {
                hand_on(&json!({"type": "content_block_start", "index": at, "content_block": block}));
            }
        }
        "response.output_item.done" if begun(&v["item"]).is_some() => {
            // Only now it is whole.
            if v["item"]["type"] == "reasoning" {
                piece("signature_delta", "signature", &v["item"]["encrypted_content"]);
            }
            hand_on(&json!({"type": "content_block_stop", "index": at}));
        }
        "response.completed" | "response.incomplete" => {
            let end = match reply["incomplete_details"]["reason"].as_str() {
                _ if v["type"] == "response.completed" => json!({"stop_reason": "end_turn"}),
                Some(filter @ "content_filter") => {
                    json!({"stop_reason": "refusal", "stop_details": {"category": filter}})
                }
                _ => json!({"stop_reason": "max_tokens"}),
            };
            hand_on(&json!({"type": "message_delta", "delta": end, "usage": usage(&reply["usage"])}));
            hand_on(&json!({"type": "message_stop"}));
        }
        "response.failed" => {
            hand_on(&json!({"type": "message_delta", "usage": usage(&reply["usage"])}));
            return Err(failure(&reply["error"]));
        }
        "error" => return Err(failure(if v["error"].is_object() { &v["error"] } else { v })),
        _ => {}
    }
    Ok(())
}

/// The block that an item of the reply becomes.
fn begun(item: &Value) -> Option<Value> {
    match item["type"].as_str()? {
        "reasoning" => Some(json!({"type": "thinking", "thinking": "", "signature": "", "id": item["id"]})),
        "message" => Some(json!({"type": "text", "text": "", "phase": item["phase"]})),
        "function_call" => Some(json!({"type": "tool_use", "id": item["call_id"], "name": item["name"], "input": {}})),
        _ => None,
    }
}

/// The counters. Here what was cached is a part of the input.
fn usage(v: &Value) -> Value {
    let (count, details) = (|n: &Value| n.as_u64().unwrap_or(0), &v["input_tokens_details"]);
    let (read, written) = (count(&details["cached_tokens"]), count(&details["cache_write_tokens"]));
    json!({
        "input_tokens": count(&v["input_tokens"]).saturating_sub(read + written),
        "cache_read_input_tokens": read, "cache_creation_input_tokens": written, "output_tokens": v["output_tokens"]
    })
}

/// Why a reply broke off. Only what the service calls a trouble of its own, or of the moment, is worth another attempt.
fn failure(error: &Value) -> Failure {
    let kind = error["type"].as_str().filter(|kind| *kind != "error");
    let code = error["code"].as_str().or(kind).unwrap_or("server_error");
    let passes = matches!(code, "server_error" | "server_is_overloaded" | "rate_limit_exceeded" | "slow_down")
        || code.ends_with("_unavailable");
    let status = if passes { 200 } else { 400 };
    Failure {
        status: if used_up(error) { 429 } else { status },
        retry: passes,
        ..Failure::fatal(error["message"].as_str().unwrap_or(code))
    }
}
