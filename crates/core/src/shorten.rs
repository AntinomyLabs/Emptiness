//! Makes a context shorter that has grown too large. By rule, what can be found again goes: old outputs, long commands and
//! thoughts. Every word that was said stays, and where an output was, the file is named that still has all of it. Or a
//! summary takes the place of all that the model said and did.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::slice::from_ref;

use serde_json::{Value, json};

use crate::message::{ENDED, HARNESS, RAN, Raw, STATUS, effort_in, message, raw, role, size, text_in};

/// In characters. What is shorter stays as it is.
const SHORT: usize = 500;
/// How much of a longer command stays, to see what it was.
const BEGINNING: usize = 300;
/// What a command names that edits the context.
const FILE: &str = "transcript.json";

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

/// The messages without what can be found again, except the last of them, see [`old`]. `files` knows where everything is
/// that a call printed, by its name and its command. With `rounds` old commands go altogether, and only what was said is
/// left of that time.
pub fn shortened(items: &[Raw], recent: usize, rounds: bool, files: impl Fn(&str, &str) -> Vec<PathBuf>) -> Vec<Raw> {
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
                cut(block);
                commands.insert(block["id"].as_str().unwrap_or_default().into(), command);
                !rounds
            }
            "tool_result" => {
                let id = block["tool_use_id"].as_str().unwrap_or_default();
                let files = commands.get(id).map(|command| files(id, command)).unwrap_or_default();
                let text = text_in(&block["content"]);
                shorten_result(block, &text, &files);
                !rounds
            }
            // The output of a command as well, only that no call has asked for it.
            "text" if block["text"].as_str().is_some_and(|text| text.starts_with(ENDED) || text.starts_with(RAN)) => {
                let text = block["text"].as_str().unwrap_or_default();
                if text.chars().count() > SHORT {
                    block["text"] = without_middle(text, &[]).into();
                }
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

/// The round in which the model edited its context. What it wrote there with a long command is in the context now, and
/// would be in it twice. What failed or did not run may not have got there, so that stays.
pub fn without_new_context(round: &[Raw]) -> Vec<Raw> {
    let read = |item: &Raw| -> Value { serde_json::from_str(item.get()).unwrap_or_default() };
    let mut done = HashSet::new();
    for item in round.iter().filter(|item| item.get().contains("\"tool_result\"")) {
        for block in read(item)["content"].as_array().into_iter().flatten() {
            if text_in(&block["content"]).contains("[exit 0, ") {
                done.insert(block["tool_use_id"].as_str().unwrap_or_default().to_string());
            }
        }
    }
    let without = |item: &Raw| {
        if role(item) != "assistant" || !item.get().contains(FILE) {
            return item.clone();
        }
        let mut v = read(item);
        for block in v["content"].as_array_mut().into_iter().flatten() {
            let wrote = block["input"]["command"].as_str().is_some_and(|command| command.contains(FILE));
            if wrote && block["id"].as_str().is_some_and(|id| done.contains(id)) {
                cut(block);
            }
        }
        raw(&v)
    };
    round.iter().map(without).collect()
}

/// Leaves the beginning of a long command. Some providers keep the text of the whole call beside it.
fn cut(call: &mut Value) {
    let command = call["input"]["command"].as_str().unwrap_or_default();
    if command.chars().count() > SHORT {
        call["input"]["command"] = beginning(command).into();
        if let Some(call) = call.as_object_mut() {
            call.remove("arguments");
        }
    }
}

/// Whether a command of the context is this one, of which only the beginning may be left.
pub fn is_same_command(kept: &str, ran: &str) -> bool {
    kept == ran || kept.contains(HARNESS) && kept == beginning(ran)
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

/// What is left of a long output: where all of it is, or how it began, and how it ended.
fn without_middle(text: &str, files: &[PathBuf]) -> String {
    let mut left = beginning(text);
    if !files.is_empty() {
        let names: Vec<String> = files.iter().map(|file| file.display().to_string()).collect();
        left = format!("{HARNESS}the output was taken out, {} bytes: {}", text.len(), names.join(", "));
        // That of others which ended meanwhile is in here too, each after a line that names its file.
        for line in text.lines().filter(|line| line.starts_with(ENDED)) {
            left.extend(['\n'].into_iter().chain(line.chars().take(BEGINNING)));
        }
    }
    // How it ended is in the last line.
    if let Some(end) = text.trim_end().lines().last().filter(|line| line.starts_with('[') && line.len() < SHORT) {
        left += &format!("\n{end}");
    }
    left
}

fn shorten_result(block: &mut Value, text: &str, files: &[PathBuf]) {
    let pictures = block["content"].as_array().is_some_and(|parts| parts.iter().any(|part| part["type"] == "image"));
    let long = text.chars().count() > SHORT;
    if !pictures && !long {
        return;
    }
    let mut left = if long { without_middle(text, files) } else { text.to_string() };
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
        let file = |id: &str, command: &str| match command.starts_with("cat") {
            true => vec![PathBuf::from(format!("/s/outputs/{id}.txt")), PathBuf::from("/s/outputs/other.txt")],
            false => Vec::new(),
        };
        let short = shortened(&items, 5000, false, file);
        assert_eq!(short.len(), items.len());
        assert_eq!(all(&short[9..]), all(&items[9..]), "the last rounds are as they were");
        let text = all(&short);
        assert!(text.contains(&"a wish ".repeat(200)) && text.contains("I see.") && text.contains("go on"));
        assert!(
            text.contains(
                "the output was taken out, 4015 bytes: /s/outputs/a.txt, /s/outputs/other.txt\\n[exit 1, 0.2s]"
            ),
            "{text}"
        );
        assert!(text.contains("cat > notes.md") && text.contains("the rest was taken out: "), "{text}");
        assert!(text.contains("[exit 0, 0.1s]\\n[harness] the image was taken out") && !text.contains("AAAA"));
        assert!(text.contains("\"short\"") && text.matches("Hm.").count() == 2);
        assert_eq!(all(&shortened(&short, 5000, false, file)), all(&short), "a second time changes nothing");
    }

    #[test]
    fn what_the_model_wrote_into_its_context_is_in_it_once() {
        let command = format!("cat > transcript.json <<'E'\n{}\nE", "x".repeat(4000));
        let call = |id: &str| {
            let whole = json!({"command": command}).to_string();
            json!({"type": "tool_use", "id": id, "name": "bash", "input": {"command": command}, "arguments": whole})
        };
        let round = [
            message("assistant", json!([call("a"), call("b"), call("c")])),
            message(
                "user",
                json!([
                    {"type": "tool_result", "tool_use_id": "a", "content": "fine\n[exit 0, 0.1s]"},
                    {"type": "tool_result", "tool_use_id": "b", "content": "[exit 1, 0.1s]"},
                    {"type": "tool_result", "tool_use_id": "c", "content": "[not run: it was not allowed]"},
                ]),
            ),
        ];
        let left = without_new_context(&round);
        let calls: Value = serde_json::from_str(left[0].get()).unwrap();
        let [a, b, c] = [0, 1, 2].map(|n| &calls["content"][n]);
        assert!(a["input"]["command"].as_str().unwrap().len() < SHORT && a.get("arguments").is_none(), "{a}");
        assert!([b, c].iter().all(|call| call["input"]["command"] == command), "it may be nowhere else");
        assert_eq!(left[1].get(), round[1].get());
        // Its output is found all the same.
        let kept = a["input"]["command"].as_str().unwrap();
        assert!(is_same_command(kept, &command) && is_same_command("ls", "ls") && !is_same_command(kept, "ls"));
    }

    #[test]
    fn without_old_rounds_only_words_are_left() {
        let items = conversation();
        let short = shortened(&items, 5000, true, |_, _| Vec::new());
        let text = all(&short);
        let roles: Vec<String> = short.iter().map(|m| role(m)).collect();
        assert_eq!(roles, ["user", "user", "assistant", "user", "assistant", "user", "assistant", "user", "system"]);
        assert!(text.contains("a wish") && text.contains("sandbox: open") && !text.contains("context 1,000"), "{text}");
        assert!(!text.contains("look a.png") && text.contains("seq 1 900"));
    }

    #[test]
    fn what_a_command_printed_between_two_rounds_is_an_output_like_any_other() {
        let text = |text: String| message("user", json!([{"type": "text", "text": text}]));
        let long = "x\n".repeat(400);
        let ended = format!("{ENDED}7 (all of it in /s/7.txt), which has ended: make\n{long}[exit 0, 130.0s]");
        let items = [
            vec![text("a wish".into()), text(ended.clone())],
            vec![text(format!("{RAN}. All it printed is in /s/p.txt:\n$ ls\n{long}[exit 1, 0.1s]"))],
            vec![call("a", "cat b"), result("a", format!("{long}[exit 0, 0.1s]\n\n{ended}").into())],
            conversation(),
        ]
        .concat();
        let short = all(&shortened(&items, 0, false, |id, _| vec![PathBuf::from(format!("/s/{id}.txt"))]));
        assert!(short.contains("a wish") && !short.contains(&"x\\n".repeat(300)), "{short}");
        assert_eq!(
            short.matches("(all of it in /s/7.txt), which has ended: make\\n").count(),
            2,
            "its file is named: {short}"
        );
        assert!(
            short.contains("All it printed is in /s/p.txt:\\n$ ls\\nx") && short.contains("[exit 1, 0.1s]"),
            "{short}"
        );
        assert!(short.contains("bytes: /s/a.txt\\n[harness] output of 7"), "{short}");
        for words in [shortened(&items, 0, true, |_, _| Vec::new()), summarized(&items, 0, "[harness] all fine")] {
            let words = all(&words);
            assert!(words.contains("a wish") && !words.contains("which has ended") && !words.contains(RAN), "{words}");
        }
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
            let short = shortened(&items, 0, rounds, |_, _| Vec::new());
            assert_eq!(all(&short[short.len() - 3..]), all(&items[11..]));
        }
    }

    #[test]
    fn a_call_is_not_parted_from_its_result() {
        let items = conversation();
        for recent in (0..20_000).step_by(97) {
            for rounds in [false, true] {
                let text = all(&shortened(&items, recent, rounds, |_, _| Vec::new()));
                for id in ["a", "b", "c", "d"] {
                    let (call, result) = (format!("\"id\":\"{id}\""), format!("\"tool_use_id\":\"{id}\""));
                    assert_eq!(text.contains(&call), text.contains(&result), "{id} with {recent}: {text}");
                }
            }
        }
    }
}
