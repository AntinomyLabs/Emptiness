//! A stand-in for the Messages API to try the program without an account:
//!
//!     cargo run --example mock -- 8123
//!     ANTHROPIC_BASE_URL=http://127.0.0.1:8123 ANTHROPIC_API_KEY=test emptiness
//!
//! or, as DeepSeek, with `DEEPSEEK_BASE_URL` and `DEEPSEEK_API_KEY`.
//!
//! It plays one scripted task, in which the "model" shortens its own context. A message `run COMMAND` runs a command,
//! `net COMMAND` and `full COMMAND` run one that asks for the network or for no sandbox, and `show FILE` is answered with
//! an image.

#[path = "../tests/mock/mod.rs"]
mod mock;

use std::time::Duration;

use mock::{Answer, Mock, bash, say};

const EDIT: &str = r#"python3 - <<'PY'
import json, os
path = os.environ['EMPTINESS_SESSION'] + '/transcript.json'
context = json.load(open(path))
for message in context['messages']:
    for block in message['content'] if isinstance(message['content'], list) else []:
        if block['type'] == 'tool_result' and len(block['content']) > 2000:
            block['content'] = '[20,000 numbers; not needed again]'
json.dump(context, open(path, 'w'))
PY"#;

const ANSWER: &str = "## 做完了\n\n测试全部通过。改动有两处：\n\n- `src/parse.rs`：空输入现在返回 **`None`**，不再 panic\n\
    - `tests/parse.rs`：补了一个 *回归测试*\n\n```rust\npub fn parse(s: &str) -> Option<Item> {\n    let first = s.chars().next()?;\n    \
    Some(Item { first })\n}\n```\n\n| 检查 | 结果 |\n|---|--:|\n| 单元测试 | 42 / 42 |\n| clippy | 0 |\n\n> 中间那段两万行的输出已经从上下文里删掉了。\n";

fn main() {
    let port = std::env::args().nth(1).unwrap_or("0".into());
    let mock = Mock::on(
        &port,
        Box::new(|_, body| {
            let messages = body["messages"].as_array().unwrap();
            let start =
                messages.iter().rposition(|m| m["role"] == "user" && m["content"][0]["type"] == "text").unwrap_or(0);
            let round = messages[start..].iter().filter(|m| m["role"] == "assistant").count();
            let slow = Duration::from_millis(12);
            let signed = !body["model"].as_str().unwrap_or_default().starts_with("deepseek");
            let think = |text| if signed { mock::think(text) } else { mock::thought(text) };
            let said = messages[start]["content"][0]["text"].as_str().unwrap_or_default();
            let said = said.rsplit("</environment>").next().unwrap_or_default();
            let last = messages.last().unwrap()["content"].as_array().unwrap();
            let asked = last.last().and_then(|b| b["text"].as_str()).unwrap_or_default();
            let on_the_side = |m: &serde_json::Value| m["content"].to_string().contains("a question on the side.");
            if messages[messages.len().saturating_sub(9)..].iter().any(on_the_side) {
                let question = asked.lines().last().unwrap_or_default();
                return Answer::Reply(vec![say(&format!("**On the side:** {question}"))], Duration::from_millis(40));
            }
            let blocks = messages[start]["content"].as_array().unwrap();
            let pictures = blocks.iter().filter(|b| b["type"] == "image").count();
            if pictures > 0 {
                return Answer::Reply(vec![say(&format!("I see {pictures}."))], slow);
            }
            if let Some((_, command)) = said.split_once("run ") {
                let step = if round == 0 { bash("r", "", command) } else { say("Done.") };
                return Answer::Reply(vec![step], slow);
            }
            if let Some((_, file)) = said.split_once("show ") {
                return Answer::Reply(
                    vec![say(&format!("Here it is:\n\n![the image]({file})\n\nAnything else?"))],
                    slow,
                );
            }
            for (word, access) in [("net ", "network"), ("full ", "full")] {
                if let Some((_, command)) = said.split_once(word) {
                    let mut call = bash("r", "", command);
                    call["input"]["access"] = access.into();
                    call["input"]["reason"] = "这一步要从网上下载依赖，并写到工作区外面。".into();
                    return Answer::Reply(vec![if round == 0 { call } else { say("Done.") }], slow);
                }
            }
            match round {
                0 => Answer::Reply(
                    vec![think("先看看项目里有什么，再跑一遍测试。"), bash("a", "列出项目文件", "ls -la\npwd")],
                    slow,
                ),
                1 => Answer::Reply(
                    vec![bash(
                        "b",
                        "跑测试",
                        "for i in 1 2 3 4; do echo \"test case_$i ... ok\"; sleep 0.4; done; echo 'test empty_input ... FAILED'; exit 101",
                    )],
                    slow,
                ),
                2 => Answer::Reply(
                    vec![think("空输入会 panic。查一下数据。"), bash("c", "读出全部测试数据", "seq 1 20000")],
                    slow,
                ),
                3 => Answer::Reply(
                    vec![think("这段输出不会再用到，从上下文里拿掉。"), bash("d", "清空用不到的输出", EDIT)],
                    slow,
                ),
                _ => Answer::Reply(vec![say(ANSWER)], slow),
            }
        }),
    );
    println!("{}", mock.url);
    loop {
        std::thread::park();
    }
}
