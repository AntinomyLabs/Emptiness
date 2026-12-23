//! Makes a context shorter that has grown too large. By rule, what can be found again goes: old outputs, long commands and
//! thoughts. Every word that was said stays, and where an output was, the file is named that still has all of it. Or a
//! summary takes the place of all that the model said and did.

use std::collections::HashMap;
use std::path::PathBuf;
use std::slice::from_ref;

use serde_json::{Value, json};

use crate::agent::{HARNESS, STATUS};
use crate::transcript::{Raw, effort_in, message, raw, role, size, text_in};

/// In characters. What is shorter stays as it is.
const SHORT: usize = 500;
/// How much of a longer command stays, to see what it was.
const BEGINNING: usize = 300;

/// How many messages are old. The others stay as they are: about `recent` characters, and the last round however large
/// it is.
fn old(items: &[Raw], recent: usize) -> usize {
    let last = items.iter().rposition(|m| role(m) == "assistant").unwrap_or(items.len());
    let (mut old, mut room) = (items.len(), recent);
    while old > 0 && (old > last || size(from_ref(&items[old - 1])) <= room) {
        old -= 1;
        room = room.saturating_sub(size(from_ref(&items[old])));
    }
    // A call and its result are not parted.
    while items.get(old).is_some_and(|m| role(m) == "system" || m.get().contains("\"tool_result\"")) {
        old += 1;
    }
    old
}

/// The messages with a summary in the place of the old ones, except what the person said.
pub fn summarized(items: &[Raw], recent: usize, summary: &str) -> Vec<Raw> {
    let old = old(items, recent);
    let mut kept: Vec<Raw> = items[..old].iter().filter_map(of_person).collect();
    kept.push(message("user", json!([{"type": "text", "text": summary}])));
    kept.extend_from_slice(&items[old..]);
    kept
}

/// What the person said in a message, and the pictures they added.
fn of_person(item: &Raw) -> Option<Raw> {
    if role(item) != "user" {
        return None;
    }
    let mut v: Value = serde_json::from_str(item.get()).ok()?;
    let said = |text: &Value| text.as_str().is_some_and(|text| !text.starts_with(HARNESS));
    let Some(blocks) = v["content"].as_array_mut() else { return said(&v["content"]).then(|| item.clone()) };
    let all = blocks.len();
    blocks.retain(|block| block["type"] == "image" || said(&block["text"]));
    match blocks.len() {
        0 => None,
        left if left == all => Some(item.clone()),
        _ => Some(raw(&v)),
    }
}

/// The messages without what can be found again, except the last of them, see [`old`]. `file` knows where everything is
/// that a command printed, by the command and what the model saw of it. With `rounds` old commands go altogether, and
/// only what was said is left of that time.
pub fn shortened(items: &[Raw], recent: usize, rounds: bool, file: impl Fn(&str, &str) -> Option<PathBuf>) -> Vec<Raw> {
    let old = old(items, recent);
    let mut commands: HashMap<String, String> = HashMap::new(); // by the name of the call
    let mut kept = Vec::with_capacity(items.len());
    for item in &items[..old] {
        let mut v: Value = serde_json::from_str(item.get()).unwrap_or_default();
        let Some(blocks) = v["content"].as_array_mut() else {
            // A system message has to follow a result, which may be gone.
            if !rounds || role(item) != "system" {
                kept.push(item.clone());
            } else if effort_in(item).is_none()
                && let Some(text) = v["content"].as_str().and_then(without_status)
            {
                kept.push(message("user", json!([{"type": "text", "text": text}])));
            }
            continue;
        };
        blocks.retain_mut(|block| match block["type"].as_str().unwrap_or_default() {
            "thinking" | "redacted_thinking" => false,
            "tool_use" => {
                let command = block["input"]["command"].as_str().unwrap_or_default().to_string();
                if command.chars().count() > SHORT {
                    block["input"]["command"] = beginning(&command).into();
                }
                commands.insert(block["id"].as_str().unwrap_or_default().into(), command);
                !rounds
            }
            "tool_result" => {
                let command = block["tool_use_id"].as_str().and_then(|id| commands.get(id));
                let text = text_in(&block["content"]);
                shorten_result(block, &text, command.and_then(|command| file(command, &text)));
                !rounds
            }
            "text" if rounds => match block["text"].as_str().filter(|t| t.starts_with(STATUS)) {
                Some(text) => match without_status(text) {
                    Some(text) => {
                        block["text"] = text.into();
                        true
                    }
                    None => false,
                },
                None => true,
            },
            _ => true,
        });
        if !blocks.is_empty() {
            kept.push(raw(&v));
        }
    }
    kept.extend_from_slice(&items[old..]);
    kept
}

/// What the harness said, without how large the context was then.
fn without_status(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().filter(|line| !line.starts_with(STATUS)).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn beginning(text: &str) -> String {
    let some: String = text.chars().take(BEGINNING).collect();
    format!("{some}\n{HARNESS}the rest was taken out: {} bytes", text.len() - some.len())
}

fn shorten_result(block: &mut Value, text: &str, file: Option<PathBuf>) {
    let pictures = block["content"].as_array().is_some_and(|parts| parts.iter().any(|part| part["type"] == "image"));
    let long = text.chars().count() > SHORT;
    if !pictures && !long {
        return;
    }
    // How it ended is in the last line.
    let end = text.trim_end().lines().last().filter(|line| line.starts_with('[') && line.len() < SHORT);
    let mut left = match (long, file) {
        (false, _) => text.to_string(),
        (_, None) => beginning(text),
        (_, Some(file)) => format!("{HARNESS}the output was taken out, {} bytes: {}", text.len(), file.display()),
    };
    if let Some(end) = end.filter(|_| long) {
        left += &format!("\n{end}");
    }
    if pictures {
        left += &format!("\n{HARNESS}the image was taken out");
    }
    block["content"] = left.into();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str, command: &str) -> Raw {
        let input = json!({"command": command, "description": "d"});
        let thought = json!({"type": "thinking", "thinking": "Hm."});
        message("assistant", json!([thought, {"type": "tool_use", "id": id, "name": "bash", "input": input}]))
    }

    fn result(id: &str, content: Value) -> Raw {
        message("user", json!([{"type": "tool_result", "tool_use_id": id, "content": content}]))
    }

    fn conversation() -> Vec<Raw> {
        let long = "x".repeat(4000);
        let picture = json!({"type": "image", "source": {"type": "base64", "data": "AAAA"}});
        vec![
            message("user", json!([{"type": "text", "text": "a wish ".repeat(200)}])),
            call("a", &format!("cat > notes.md <<'E'\n{long}\nE")),
            result("a", format!("{long}\n[exit 1, 0.2s]").into()),
            message("system", "[harness] context 1,000 tokens | 0.1 min\n[harness] sandbox: open".into()),
            message("assistant", json!([{"type": "text", "text": "I see."}])),
            message("user", json!([{"type": "text", "text": "go on"}])),
            call("b", "look a.png"),
            result("b", json!([{"type": "text", "text": "[exit 0, 0.1s]"}, picture])),
            message("system", "[harness] context 2,000 tokens | 0.2 min".into()),
            call("c", "ls"),
            result("c", "short".into()),
            call("d", "seq 1 900"),
            result("d", long.into()),
            message("system", "[harness] context 3,000 tokens | 0.3 min".into()),
        ]
    }

    fn all(items: &[Raw]) -> String {
        items.iter().map(|m| m.get()).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn what_can_be_found_again_goes_and_what_was_said_stays() {
        let items = conversation();
        let file = |command: &str, _: &str| command.starts_with("cat").then(|| PathBuf::from("/s/outputs/r1.txt"));
        let short = shortened(&items, 5000, false, file);
        assert_eq!(short.len(), items.len());
        assert_eq!(all(&short[9..]), all(&items[9..]), "the last rounds are as they were");
        let text = all(&short);
        assert!(text.contains(&"a wish ".repeat(200)) && text.contains("I see.") && text.contains("go on"));
        assert!(text.contains("the output was taken out, 4015 bytes: /s/outputs/r1.txt\\n[exit 1, 0.2s]"), "{text}");
        assert!(text.contains("cat > notes.md") && text.contains("the rest was taken out: "), "{text}");
        assert!(text.contains("[exit 0, 0.1s]\\n[harness] the image was taken out") && !text.contains("AAAA"));
        assert!(text.contains("\"short\"") && text.matches("Hm.").count() == 2);
        assert_eq!(all(&shortened(&short, 5000, false, file)), all(&short), "a second time changes nothing");
    }

    #[test]
    fn without_old_rounds_only_words_are_left() {
        let items = conversation();
        let short = shortened(&items, 5000, true, |_, _| None);
        let text = all(&short);
        let roles: Vec<String> = short.iter().map(|m| role(m)).collect();
        assert_eq!(roles, ["user", "user", "assistant", "user", "assistant", "user", "assistant", "user", "system"]);
        assert!(text.contains("a wish") && text.contains("sandbox: open") && !text.contains("context 1,000"), "{text}");
        assert!(!text.contains("look a.png") && text.contains("seq 1 900"));
    }

    #[test]
    fn a_summary_takes_the_place_of_all_but_the_persons_words_and_the_last_rounds() {
        let mut items = conversation();
        items.insert(5, message("user", json!([{"type": "text", "text": "[harness] an older summary"}])));
        let picture = json!({"type": "image", "source": {"type": "base64", "data": "BBBB"}});
        items.insert(5, message("user", json!([{"type": "text", "text": "see this"}, picture])));
        let short = summarized(&items, 5000, "[harness] the summary");
        let text = all(&short);
        let roles: Vec<String> = short.iter().map(|m| role(m)).collect();
        assert_eq!(roles, ["user", "user", "user", "user", "assistant", "user", "assistant", "user", "system"]);
        assert!(
            text.contains("a wish") && text.contains("see this") && text.contains("BBBB") && text.contains("go on")
        );
        assert!(!text.contains("I see.") && !text.contains("an older summary") && !text.contains("AAAA"), "{text}");
        assert!(short[3].get().contains("[harness] the summary"));
        assert_eq!(all(&short[4..]), all(&items[items.len() - 5..]));
        assert_eq!(short[0].get(), items[0].get(), "to the byte, as the cache has it");
    }

    #[test]
    fn the_last_round_stays_however_large_it_is() {
        let items = conversation();
        for rounds in [false, true] {
            let short = shortened(&items, 0, rounds, |_, _| None);
            assert_eq!(all(&short[short.len() - 3..]), all(&items[11..]));
        }
    }

    #[test]
    fn a_call_is_not_parted_from_its_result() {
        let items = conversation();
        for recent in (0..20_000).step_by(97) {
            for rounds in [false, true] {
                let text = all(&shortened(&items, recent, rounds, |_, _| None));
                for id in ["a", "b", "c", "d"] {
                    let (call, result) = (format!("\"id\":\"{id}\""), format!("\"tool_use_id\":\"{id}\""));
                    assert_eq!(text.contains(&call), text.contains(&result), "{id} with {recent}: {text}");
                }
            }
        }
    }
}
