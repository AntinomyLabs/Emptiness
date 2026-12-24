//! What happened in a session, in order: one JSON object per line, only ever added to.
//!
//! The context cannot tell. It belongs to the model, which takes out what it no longer needs. The journal lies where
//! commands cannot write, and the model is not told about it.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::changes::Change;
use crate::message::{Raw, from_harness, role, text_in, without_environment};
use crate::picture;
use crate::provider::{Remedy, Thinking, Usage};
use crate::sandbox::Access;
use crate::transcript::Edit;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Record {
    /// A turn begins, with this context: a file in the repository of [`crate::undo`], if it could be kept.
    Began {
        context: Option<String>,
        /// The tool as the model knows it, when the session is new.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<Value>,
    },
    /// What the person said.
    Message {
        text: String,
    },
    /// What the harness told the model, such as how the last round went.
    Note {
        text: String,
    },
    Thought {
        text: String,
        seconds: f64,
    },
    /// What the model said between commands.
    Update {
        text: String,
    },
    Answer {
        text: String,
    },
    Command(Finished),
    Edited {
        edit: Edit,
        by_person: bool,
    },
    EditRefused {
        why: String,
    },
    /// A request was answered.
    Round {
        round: u64,
        usage: Usage,
        cost: f64,
        /// The one that answered, by the server's account.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        model: String,
        /// Who ran the model, where the server passes requests on and says so.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        served_by: String,
        /// The server's name for the reply.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
    },
    /// The model was asked for a summary of its context and answered, which is no round of the work. If the summary is of
    /// use, it is in the edit that follows.
    Summary {
        usage: Usage,
        cost: f64,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        model: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        served_by: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        id: String,
    },
    /// A request failed and is sent again after this many seconds.
    Retried {
        why: String,
        wait: f64,
    },
    /// The cache did not have what the request before had sent.
    Missed(Miss),
    Interrupted,
    Stopped {
        why: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remedy: Option<Remedy>,
    },
    /// A turn changed files of the project.
    Changed(Files),
    /// The turn may have changed files that could not be kept.
    Unkept {
        why: String,
    },
    /// The turn is over, and what it did to files is written down.
    Ended,
    /// The person took a turn back, or brought it again. The context is the one it left.
    Undone {
        files: Vec<PathBuf>,
        #[serde(default)]
        context: Option<String>,
    },
    Redone {
        files: Vec<PathBuf>,
    },
}

/// The files of the project around a turn, as trees in the repository of [`crate::undo`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Files {
    pub before: String,
    pub after: String,
    /// When the turn began, in seconds since 1970.
    pub since: u64,
    /// Those that it changed and that were too large to be kept.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub large: Vec<PathBuf>,
    /// Those that only the person could read before it, and that are gone or open now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed: Vec<PathBuf>,
}

/// What was sent before and had to be paid in full once more.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Miss {
    pub tokens: u64,
    /// In dollars, beyond what reading it from the cache would have cost.
    pub cost: f64,
    pub why: String,
}

/// A command that is over.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Finished {
    /// The call it belongs to, by the name the model gave it. Empty when the person ran it, and in older journals.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub call: String,
    pub command: String,
    pub description: String,
    /// How it ended, such as `exit 0`. Empty when that is not known.
    pub result: String,
    pub ok: bool,
    pub seconds: f64,
    /// What it was allowed beyond the sandbox.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access: Option<Access>,
    /// The end of its output, when it failed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub last: Vec<String>,
    /// In the files it names.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<Change>,
    /// The file with everything it printed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<PathBuf>,
    /// What the model looked at with it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<PathBuf>,
    /// What became of the jobs it was to end before it ran.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stopped: Vec<String>,
}

pub struct Journal {
    file: PathBuf,
}

impl Journal {
    /// A session from before there were journals gets one from what is left in its context, where its thinking is of
    /// this kind.
    pub fn open(trace: &Path, items: &[Raw], thinking: Thinking) -> io::Result<Self> {
        let journal = Self { file: trace.join("journal.jsonl") };
        if !journal.file.exists() {
            from_context(items, thinking).iter().try_for_each(|record| journal.add(record))?;
        } else if fs::read(&journal.file)?.last().is_some_and(|b| *b != b'\n') {
            // A line that a crash cut off must not take the next one with it.
            File::options().append(true).open(&journal.file)?.write_all(b"\n")?;
        }
        Ok(journal)
    }

    pub fn add(&self, record: &Record) -> io::Result<()> {
        let mut line = serde_json::to_value(record)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        line["at"] = now.into();
        File::options().create(true).append(true).open(&self.file)?.write_all(format!("{line}\n").as_bytes())
    }

    /// Everything that can be read. A line that was cut off by a crash is left out.
    pub fn read(&self) -> Vec<Record> {
        let text = fs::read(&self.file).unwrap_or_default();
        text.split(|b| *b == b'\n').filter_map(|line| serde_json::from_slice(line).ok()).collect()
    }
}

/// The thoughts and the words of one reply. Without `thoughts`, thinking blocks hold what is meant for the person.
pub fn of_reply(message: &Raw, thoughts: bool, seconds: f64) -> Vec<Record> {
    let v: Value = serde_json::from_str(message.get()).unwrap_or_default();
    let record = |block: &Value| {
        let text = |field: &str| block[field].as_str().filter(|t| !t.trim().is_empty()).map(str::to_string);
        match block["type"].as_str()? {
            "thinking" => Some(match text("thinking")? {
                text if thoughts => Record::Thought { text, seconds },
                text => Record::Update { text },
            }),
            "text" if block["phase"] == "commentary" => Some(Record::Update { text: text("text")? }),
            "text" => Some(Record::Answer { text: text("text")? }),
            _ => None,
        }
    };
    v["content"].as_array().into_iter().flatten().filter_map(record).collect()
}

fn from_context(items: &[Raw], thinking: Thinking) -> Vec<Record> {
    let values: Vec<Value> = items.iter().map(|m| serde_json::from_str(m.get()).unwrap_or_default()).collect();
    let blocks = |v: &Value| v["content"].as_array().cloned().unwrap_or_default();
    let mut records = Vec::new();
    for (i, (item, v)) in items.iter().zip(&values).enumerate() {
        if role(item) == "assistant" {
            records.extend(of_reply(item, thinking != Thinking::Signed, 0.0));
            let results = values.get(i + 1).map(blocks).unwrap_or_default();
            for call in blocks(v).iter().filter(|b| b["type"] == "tool_use") {
                let result = results.iter().find(|r| r["tool_use_id"] == call["id"]);
                let text = result.map(|r| text_in(&r["content"])).unwrap_or_default();
                records.push(Record::Command(command_from(&call["input"], &text)));
            }
        } else if role(item) == "user" {
            let blocks = blocks(v);
            let text = text_in(&v["content"]);
            let text = without_environment(&text).trim();
            // An image the text does not name is something the model put there to look at.
            let by_person = !blocks.is_empty()
                && from_harness(text).is_none()
                && (!picture::named_in(text).is_empty() || blocks.iter().all(|b| b["type"] == "text"));
            if by_person && !text.is_empty() {
                records.push(Record::Message { text: text.into() });
            }
        }
    }
    records
}

fn command_from(input: &Value, output: &str) -> Finished {
    let field = |name: &str| input[name].as_str().unwrap_or_default().to_string();
    let mut done = Finished { command: field("command"), description: field("description"), ..Finished::default() };
    // The output says it, as `[exit 0, 1.2s]`.
    let end = output.rsplit('[').next().and_then(|e| e.trim_end().strip_suffix("s]")).and_then(|e| e.split_once(", "));
    if let Some((result, seconds)) = end.filter(|(result, _)| result.starts_with("exit ")) {
        (done.ok, done.result, done.seconds) = (result == "exit 0", result.into(), seconds.parse().unwrap_or_default());
    }
    done
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::changes::Kind;
    use crate::message::message;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("emptiness-journal-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn what_is_written_can_be_read_again() {
        let dir = dir("read");
        let change = Change { path: "a.rs".into(), kind: Kind::Created, patch: "@@ -0,0 +1 @@\n+x\n".into() };
        let records = [
            Record::Message { text: "two\nlines".into() },
            Record::Command(Finished { command: "ls".into(), changes: vec![change], ..Finished::default() }),
            Record::Round {
                round: 1,
                usage: Usage::default(),
                cost: 0.1,
                model: "m-1".into(),
                served_by: String::new(),
                id: "r-1".into(),
            },
            Record::Interrupted,
        ];
        let journal = Journal::open(&dir, &[], Thinking::Plain).unwrap();
        records.iter().for_each(|r| journal.add(r).unwrap());
        // A crash in the middle of a line, and a kind a later version may add.
        let mut file = File::options().append(true).open(dir.join("journal.jsonl")).unwrap();
        file.write_all(b"{\"kind\": \"unheard of\"}\n{\"kind\": \"mess").unwrap();
        let again = Journal::open(&dir, &[], Thinking::Plain).unwrap();
        assert_eq!(again.read(), records);
        again.add(&Record::Interrupted).unwrap();
        assert_eq!(again.read().len(), records.len() + 1, "what was cut off takes nothing along");
    }

    #[test]
    fn files_of_a_turn_are_read_as_they_were_always_written() {
        let line = r#"{"after":"b","at":1,"before":"a","closed":["k"],"kind":"changed","since":7}"#;
        let files = Files { before: "a".into(), after: "b".into(), since: 7, closed: vec!["k".into()], large: vec![] };
        assert_eq!(serde_json::from_str::<Record>(line).unwrap(), Record::Changed(files.clone()));
        let written = serde_json::to_value(Record::Changed(files)).unwrap();
        assert_eq!(written, json!({"kind": "changed", "before": "a", "after": "b", "since": 7, "closed": ["k"]}));
    }

    #[test]
    fn an_older_session_gets_a_journal_from_its_context() {
        let call = |id: &str| json!({"type": "tool_use", "id": id, "name": "bash", "input": {"command": "ls"}});
        let items = [
            message("user", json!([{"type": "text", "text": "<environment>\n</environment>\n\nfix it"}])),
            message("assistant", json!([{"type": "thinking", "thinking": "Hm.", "signature": "s"}, call("a")])),
            message("user", json!([{"type": "tool_result", "tool_use_id": "a", "content": "x\n[exit 1, 2.5s]"}])),
            message("user", json!([{"type": "text", "text": "[harness] round 1"}])),
            message("user", json!([{"type": "text", "text": "the page"}, {"type": "image"}])),
            message("assistant", json!([{"type": "text", "text": "Done."}])),
        ];
        let command = Finished { command: "ls".into(), result: "exit 1".into(), seconds: 2.5, ..Finished::default() };
        let expected = [
            Record::Message { text: "fix it".into() },
            Record::Thought { text: "Hm.".into(), seconds: 0.0 },
            Record::Command(command),
            Record::Answer { text: "Done.".into() },
        ];
        assert_eq!(Journal::open(&dir("old"), &items, Thinking::Plain).unwrap().read(), expected);
    }
}
