//! The context as a file the model can edit.
//!
//! `transcript.json` always holds exactly the messages of the next request. The model rewrites it with bash; after
//! every command [`Transcript::adopt_edit`] notices the change and takes the model's version. Messages stay the raw
//! JSON text they arrived as: it is compact, keeps fields this program does not know, and keeps the prompt cache warm.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::message::{
    IMAGE_TOKENS, Part, Raw, SAID, TOKEN_CHARS, block_ids, check, effort_in, effort_message, from_person, handed_over,
    has_input, message, parts, raw, role, same, size, weigh, without_thinking,
};
use crate::provider::Thinking;
use crate::shorten::{shortened, summarized, without_new_context};

type Sha = [u8; 32];

/// An edit that takes out more than this many blocks is not described in full.
const MAX_REMOVED: usize = 50;

pub struct Transcript {
    path: PathBuf,
    good: PathBuf,
    /// The round under way, for as long as it is not in the file.
    round: PathBuf,
    removed: PathBuf,
    items: Vec<Raw>,
    /// How many of `items` are in the file. Later ones belong to the round under way.
    saved_len: usize,
    saved_sha: Sha,
    /// An edited context that the API has not accepted yet.
    pending: bool,
    /// The person's messages since the last accepted context, so that a rollback cannot lose them.
    since_good: Vec<Raw>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Edit {
    pub messages_before: usize,
    pub messages_after: usize,
    pub tokens_before: usize,
    pub tokens_after: usize,
    /// The first message that is another one now.
    #[serde(default)]
    pub first_changed: usize,
    /// Those from there on. They are not in the cache any more.
    #[serde(default)]
    pub tokens_resent: usize,
    /// The harness did it, because the context had grown too large.
    #[serde(default)]
    pub forced: bool,
    /// What the model wrote then, which takes the place of the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Thinking blocks that the edit made invalid and that were taken out.
    pub thinking_dropped: usize,
    /// What is gone or was rewritten, each in a few words.
    #[serde(default)]
    pub removed: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub enum Adopted {
    Unchanged,
    Edited(Edit),
    /// The file could not be used. The context in memory stays.
    Ignored(String),
}

impl Edit {
    /// What the person said and the edit took out.
    pub fn said(&self) -> impl Iterator<Item = &str> {
        self.removed.iter().filter_map(|part| part.strip_prefix(SAID)?.strip_prefix(": "))
    }
}

impl Transcript {
    /// `dir` is the session's directory. `trace` is outside it: it records what an edit removed, where the model does
    /// not come across it again.
    pub fn open(dir: &Path, trace: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir.join(".state"))?;
        fs::create_dir_all(trace)?;
        let mut t = Self {
            path: dir.join("transcript.json"),
            good: dir.join(".state/last_good.json"),
            round: dir.join(".state/round.json"),
            removed: trace.join("removed.jsonl"),
            items: Vec::new(),
            saved_len: 0,
            saved_sha: [0; 32],
            pending: false,
            since_good: Vec::new(),
        };
        if t.path.exists() {
            t.items = match read_file(&t.path).map_err(|e| e.to_string()).and_then(|raw| parse(&raw)) {
                Ok(items) => {
                    // Not the accepted context: an edit that was still waiting for its first request.
                    let good = fs::read(&t.good).ok().and_then(|good| parse(&good).ok());
                    let equal =
                        |good: Vec<Raw>| good.len() == items.len() && good.iter().zip(&items).all(|(a, b)| same(a, b));
                    t.pending = good.is_some_and(|good| !equal(good));
                    items
                }
                Err(_) => parse(&fs::read(&t.good)?).map_err(io::Error::other)?,
            };
            t.take_round();
            t.close_open_calls(
                "[harness] no result: the program ended during this round. This command may have run as a whole, in \
                 part or not at all, or may still be running. Look before you repeat it.",
            );
            t.save()?;
        }
        Ok(t)
    }

    /// Keeps the round under way in a file of its own: its commands are about to change things.
    pub fn save_round(&self) -> io::Result<()> {
        fs::write(&self.round, serde_json::to_vec(&self.items[self.saved_len..])?)
    }

    /// Adds the round that was under way when the program ended, unless it got into the file after all.
    fn take_round(&mut self) {
        let round = fs::read(&self.round).ok().and_then(|raw| parse(&raw).ok()).unwrap_or_default();
        let calls =
            |items: &[Raw]| -> HashSet<String> { items.iter().flat_map(|m| block_ids(m, "tool_use", "id")).collect() };
        if calls(&round).is_disjoint(&calls(&self.items)) {
            self.items.extend(round);
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn items(&self) -> &[Raw] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn edit_pending(&self) -> bool {
        self.pending
    }

    pub fn push(&mut self, item: Raw) {
        self.items.push(item);
    }

    /// What the person says, with the pictures that are named in it.
    pub fn push_user(&mut self, text: &str) {
        let item = from_person(text, &self.path);
        self.since_good.push(item.clone());
        self.items.push(item);
    }

    /// From the next message of the person on, the model puts this much effort into its replies.
    pub fn push_effort(&mut self, effort: &str) {
        let item = effort_message(effort);
        self.since_good.push(item.clone());
        self.items.push(item);
    }

    /// Puts the effort back that an edit took out. It counts from the next input of the person on, or for the replies
    /// to the one it follows: so it goes after the last, unless that is before `first`, where nothing may change.
    pub fn restore_effort(&mut self, effort: &str, first: usize) {
        let at = self.items.iter().rposition(has_input).map_or(0, |i| i + 1);
        let at = if at >= first { at } else { self.items.len() };
        self.items.insert(at, effort_message(effort));
        if at < self.saved_len {
            self.saved_len += 1;
        }
    }

    /// The effort that was asked for last inside the conversation.
    pub fn effort(&self) -> Option<String> {
        self.items.iter().rev().find_map(|m| effort_in(m))
    }

    /// Something the harness says. Where the model takes system messages inside a conversation it is one, which must
    /// follow a user message; anywhere else it is user text.
    pub fn push_note(&mut self, text: &str, system_notes: bool) {
        let last = self.items.last().map(|m| role(m));
        match last.as_deref() {
            Some("system") if system_notes => {
                let mut v: Value = serde_json::from_str(self.items.last().unwrap().get()).unwrap_or_default();
                if let Some(old) = v["content"].as_str() {
                    v["content"] = format!("{old}\n{text}").into();
                    *self.items.last_mut().unwrap() = raw(&v);
                    return;
                }
                self.items.push(message("user", json!([{"type": "text", "text": text}])));
            }
            Some("user") if system_notes => self.items.push(message("system", text.into())),
            _ => self.items.push(message("user", json!([{"type": "text", "text": text}]))),
        }
    }

    /// Gives every call that has no result one, so that the next request is valid.
    pub fn close_open_calls(&mut self, text: &str) {
        let Some(last) = self.items.iter().rposition(|m| role(m) == "assistant") else { return };
        let calls = block_ids(&self.items[last], "tool_use", "id");
        let done: Vec<String> =
            self.items[last + 1..].iter().flat_map(|m| block_ids(m, "tool_result", "tool_use_id")).collect();
        let missing: Vec<Value> = calls
            .iter()
            .filter(|id| !done.contains(id))
            .map(|id| json!({"type": "tool_result", "tool_use_id": id, "content": text, "is_error": true}))
            .collect();
        if !missing.is_empty() {
            self.items.insert(last + 1, message("user", Value::Array(missing)));
        }
    }

    /// Writes the file, one message per line, through a temporary file so that a crash leaves a whole one.
    pub fn save(&mut self) -> io::Result<()> {
        self.saved_sha = self.write(&self.items, &self.path)?;
        let _ = fs::remove_file(&self.round);
        self.saved_len = self.items.len();
        if !self.pending {
            self.mark_good()?;
        }
        Ok(())
    }

    /// The API accepted the request: what is in the file now is a context to fall back on.
    pub fn accepted(&mut self) -> io::Result<()> {
        if std::mem::take(&mut self.pending) {
            self.mark_good()?;
        }
        Ok(())
    }

    /// Not a copy of the file: a command could have put a link in its place meanwhile, to what it cannot read itself.
    fn mark_good(&mut self) -> io::Result<()> {
        self.write(&self.items[..self.saved_len], &self.good)?;
        self.since_good.clear();
        Ok(())
    }

    /// Writes a file of messages, and returns its hash.
    fn write(&self, items: &[Raw], to: &Path) -> io::Result<[u8; 32]> {
        // Beside the file a command could have left a link of that name, leading out of the sandbox.
        let tmp = self.good.with_file_name("transcript.json.tmp");
        let mut out = Hashing { file: BufWriter::new(File::create(&tmp)?), sha: Sha256::new() };
        out.write_all(b"{\"messages\": [")?;
        for (i, item) in items.iter().enumerate() {
            out.write_all(if i == 0 { b"\n" } else { b",\n" })?;
            out.write_all(item.get().as_bytes())?;
        }
        out.write_all(b"\n]}\n")?;
        out.flush()?;
        // A command can have made a folder of that name, which nothing else could take the place of.
        if fs::symlink_metadata(to).is_ok_and(|there| there.is_dir()) {
            fs::remove_dir_all(to)?;
        }
        fs::rename(&tmp, to)?;
        Ok(out.sha.finalize().into())
    }

    /// Goes on with other messages. `pending` when the API has not accepted them yet: should it refuse them, the ones
    /// there are now come back.
    pub fn replace(&mut self, items: Vec<Raw>, pending: bool) -> io::Result<()> {
        self.since_good.retain(|said| items.iter().any(|m| m.get() == said.get()));
        (self.items, self.pending) = (items, pending);
        self.save()
    }

    /// Goes back to the last accepted context, keeping what the person has said since. Returns the one it leaves, if
    /// there is anything to undo.
    pub fn rollback(&mut self) -> io::Result<Option<Vec<Raw>>> {
        if !self.pending || !self.good.exists() {
            return Ok(None);
        }
        let mut good = parse(&fs::read(&self.good)?).map_err(io::Error::other)?;
        good.append(&mut self.since_good);
        self.pending = false;
        Ok(Some(std::mem::replace(&mut self.items, good)))
    }

    /// About how many tokens the messages are.
    pub fn tokens(&self) -> usize {
        size(&self.items) / TOKEN_CHARS
    }

    /// Takes the file if someone changed it since it was written. The round under way is not in the file yet; it is
    /// kept after the edited messages. Messages that were only added at the end come after it: everything before them
    /// stays as it was sent, and with that in the cache, and an image follows the command that added it. `tokens` is the
    /// size of the context as last measured, the last reply included, and `beside` the characters in it that are no
    /// messages. `by_model` says that the round under way made the edit.
    pub fn adopt_edit(
        &mut self,
        tokens: usize,
        beside: usize,
        thinking: Thinking,
        by_model: bool,
    ) -> io::Result<Adopted> {
        let sha = match hash_file(&self.path) {
            Ok(sha) => sha,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Adopted::Unchanged),
            Err(e) => {
                self.saved_sha = self.write(&self.items[..self.saved_len], &self.path)?;
                return Ok(Adopted::Ignored(format!("transcript.json cannot be read: {e}")));
            }
        };
        if sha == self.saved_sha {
            return Ok(Adopted::Unchanged);
        }
        self.saved_sha = sha; // a file that cannot be used is reported once
        let mut items = match read_file(&self.path).map_err(|e| e.to_string()).and_then(|raw| parse(&raw)) {
            Ok(items) => items,
            Err(why) => return Ok(Adopted::Ignored(why)),
        };
        let tail = &self.items[self.saved_len..];
        if let Err(why) = check(&items, tail) {
            return Ok(Adopted::Ignored(why));
        }

        // Unchanged messages keep their exact bytes, however the editor formatted them.
        let old = &self.items[..self.saved_len];
        let mut first = 0;
        while first < old.len() && first < items.len() && same(&old[first], &items[first]) {
            items[first] = old[first].clone();
            first += 1;
        }
        if first == old.len() && first == items.len() {
            return Ok(Adopted::Unchanged);
        }
        let before = old.len();
        let (old_text, old_images) = weigh(old);
        let (replied, _) = weigh(tail.iter().filter(|m| role(m) == "assistant"));
        let measured = beside + old_text + replied;
        let (tail_text, tail_images) = weigh(tail);
        let removed = self.record(&old[first..], &items[first..])?;

        let after = items.len();
        self.pending = true;
        let added = &items[first..];
        let only_added = first == old.len()
            && !tail.is_empty()
            && added.iter().all(|m| role(m) == "user")
            && check(&self.items, added).is_ok();
        let thinking_dropped = if only_added {
            self.items.extend(items.drain(first..));
            self.save()?; // the order in the file is another one now
            0
        } else {
            self.saved_len = after;
            items.extend(if by_model { without_new_context(tail) } else { tail.to_vec() });
            self.items = items;
            match thinking {
                Thinking::Signed | Thinking::Sealed => self.strip_thinking(first),
                Thinking::Plain => 0,
            }
        };

        let text_tokens = tokens.saturating_sub(old_images * IMAGE_TOKENS);
        let worth = |text: usize, images: usize| {
            (text_tokens as f64 * text as f64 / measured.max(1) as f64).round() as usize + images * IMAGE_TOKENS
        };
        let (new_text, new_images) = weigh(&self.items);
        let (resent_text, resent_images) = if only_added { (0, 0) } else { weigh(&self.items[first..self.saved_len]) };
        Ok(Adopted::Edited(Edit {
            messages_before: before,
            messages_after: after,
            first_changed: first,
            tokens_before: worth(beside + old_text + tail_text, old_images + tail_images),
            tokens_after: worth(beside + new_text, new_images),
            tokens_resent: worth(resent_text, resent_images),
            forced: false,
            summary: None,
            thinking_dropped,
            removed,
        }))
    }

    /// Puts the context into its file without what can be found again, where [`Self::adopt_edit`] takes it. A quarter of
    /// `share`, the part of it that may stay, are the last messages as they are. With `rounds` old commands go
    /// altogether if it is still more than half of that. Says what went, if anything could.
    pub fn shorten(
        &mut self,
        share: f64,
        rounds: bool,
        files: impl Fn(&str, &str) -> Vec<PathBuf>,
    ) -> io::Result<Option<&'static str>> {
        let saved = &self.items[..self.saved_len];
        let all = size(saved) as f64;
        let recent = (all * share / 4.0) as usize;
        let (mut items, mut gone) =
            (shortened(saved, recent, false, &files), "old outputs, long commands and thoughts");
        if rounds && size(&items) as f64 > all * share / 2.0 {
            items = shortened(saved, recent, true, &files);
            gone = "old commands and their outputs, which are still in $EMPTINESS_SESSION/outputs,";
        }
        if size(&items) >= size(saved) {
            return Ok(None);
        }
        self.write(&items, &self.path)?;
        Ok(Some(gone))
    }

    /// Puts a summary into the file in the place of what the model said and did, except the last `share` of it. Says
    /// whether that is shorter.
    pub fn summarize(&mut self, share: f64, summary: &str) -> io::Result<bool> {
        let saved = &self.items[..self.saved_len];
        let items = summarized(saved, (size(saved) as f64 * share) as usize, summary);
        let shorter = size(&items) < size(saved);
        if shorter {
            self.write(&items, &self.path)?;
        }
        Ok(shorter)
    }

    /// Whether anything would go for a summary, if the last `share` stays.
    pub fn has_old(&self, share: f64) -> bool {
        let saved = &self.items[..self.saved_len];
        size(&summarized(saved, (size(saved) as f64 * share) as usize, "")) < size(saved)
    }

    /// Takes the thinking blocks out of every message from `first` on.
    ///
    /// Claude and OpenAI tie a thinking block to the conversation before it. After an edit the later ones no longer verify, and
    /// as long as one of them is sent the API also drops every block that follows, the new and valid ones included.
    pub fn strip_thinking(&mut self, first: usize) -> usize {
        let mut dropped = 0;
        let mut index = 0;
        let (saved, mut emptied) = (self.saved_len, 0);
        self.items.retain_mut(|item| {
            index += 1;
            if index <= first || !item.get().contains("thinking") || role(item) != "assistant" {
                return true;
            }
            let (count, left) = without_thinking(item);
            dropped += count;
            emptied += usize::from(!left && index <= saved);
            left
        });
        self.saved_len -= emptied;
        dropped
    }

    /// Prepares the conversation for another provider.
    pub fn hand_over(&mut self) {
        self.items = handed_over(std::mem::take(&mut self.items));
        self.saved_len = self.saved_len.min(self.items.len());
    }

    /// Keeps what an edit removed, and says what it was.
    fn record(&self, old: &[Raw], new: &[Raw]) -> io::Result<Vec<String>> {
        // The same in whatever order the fields are: an editor may have sorted them.
        let content = |m: &Raw| {
            let mut v: Value = serde_json::from_str(m.get()).unwrap_or_default();
            v.sort_all_objects();
            v.to_string()
        };
        let kept: HashSet<String> = new.iter().map(content).collect();
        let gone: Vec<&Raw> = old.iter().filter(|m| !kept.contains(&content(m))).collect();
        if gone.is_empty() {
            return Ok(Vec::new());
        }
        let mut described: Vec<Part> = gone.iter().flat_map(|m| parts(m)).filter(|p| p.kind != "thinking").collect();
        // What the person said matters most.
        described.sort_by_key(|p| p.kind != SAID);
        let described = described.iter().take(MAX_REMOVED).map(|p| format!("{}: {}", p.kind, p.text)).collect();
        let mut file = fs::OpenOptions::new().create(true).append(true).open(&self.removed)?;
        serde_json::to_writer(&mut file, &gone)?;
        file.write_all(b"\n")?;
        Ok(described)
    }
}

/// The messages in a file as they are now. None when it cannot be read.
pub fn read(path: &Path) -> Vec<Raw> {
    read_file(path).ok().and_then(|bytes| parse(&bytes).ok()).unwrap_or_default()
}

/// Opens what a command may have changed. It can have put a pipe or a device in its place, which would never end.
fn open_file(path: &Path) -> io::Result<File> {
    let file = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(path)?;
    if file.metadata()?.is_file() { Ok(file) } else { Err(io::Error::other("it is not a file")) }
}

fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open_file(path)?.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn parse(bytes: &[u8]) -> Result<Vec<Raw>, String> {
    #[derive(serde::Deserialize)]
    struct Wrapped {
        messages: Vec<Raw>,
    }
    let list = bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'[');
    let items = if list {
        serde_json::from_slice::<Vec<Raw>>(bytes)
    } else {
        serde_json::from_slice::<Wrapped>(bytes).map(|w| w.messages)
    };
    items.map_err(|e| format!("not {{\"messages\": [...]}}: {e}"))
}

fn hash_file(path: &Path) -> io::Result<Sha> {
    let mut file = open_file(path)?;
    let mut sha = Sha256::new();
    let mut buf = [0; 16 * 1024];
    loop {
        match file.read(&mut buf)? {
            0 => return Ok(sha.finalize().into()),
            n => sha.update(&buf[..n]),
        }
    }
}

struct Hashing {
    file: BufWriter<File>,
    sha: Sha256,
}

impl Write for Hashing {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write_all(buf)?;
        self.sha.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("emptiness-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn open(name: &str) -> Transcript {
        let d = dir(name);
        Transcript::open(&d.join("s"), &d.join("trace")).unwrap()
    }

    fn assistant(id: &str) -> Raw {
        message(
            "assistant",
            json!([{"type": "thinking", "thinking": "", "signature": "s"},
                   {"type": "tool_use", "id": id, "name": "bash", "input": {"command": "ls"}}]),
        )
    }

    fn result(id: &str, text: &str) -> Raw {
        message("user", json!([{"type": "tool_result", "tool_use_id": id, "content": text}]))
    }

    /// Two finished rounds in the file and a third one, the edit itself, under way.
    fn three_rounds(name: &str) -> Transcript {
        let mut t = open(name);
        t.push_user("task");
        for id in ["a", "b"] {
            t.push(assistant(id));
            t.push(result(id, &"output ".repeat(400)));
        }
        t.save().unwrap();
        t.push(assistant("c"));
        t.push(result("c", "edited"));
        t
    }

    #[test]
    fn fields_in_another_order_are_no_change() {
        let mut t = three_rounds("order");
        t.push_user("Keep the API.");
        t.save().unwrap();
        // As an editor writes it that sorts them.
        let mut v: Value = serde_json::from_slice(&fs::read(&t.path).unwrap()).unwrap();
        v["messages"][2]["content"][0]["content"] = "short".into();
        v.sort_all_objects();
        fs::write(&t.path, v.to_string()).unwrap();
        let Adopted::Edited(edit) = t.adopt_edit(100, 0, Thinking::Signed, false).unwrap() else { panic!() };
        assert_eq!((edit.first_changed, edit.removed.len()), (2, 1), "{:?}", edit.removed);
    }

    #[test]
    fn an_early_edit_of_a_long_context_is_quick() {
        let mut t = open("quick");
        t.push_user("task");
        for i in 0..400 {
            t.push(assistant(&i.to_string()));
            t.push(result(&i.to_string(), &format!("{i} {}", "line of output\n".repeat(200))));
        }
        t.save().unwrap();
        edit(&t, |m| m[2]["content"][0]["content"] = "short".into());
        let started = std::time::Instant::now();
        let Adopted::Edited(edit) = t.adopt_edit(100_000, 0, Thinking::Plain, false).unwrap() else { panic!() };
        assert_eq!((edit.first_changed, edit.removed.len()), (2, 1));
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
    }

    fn edit(t: &Transcript, f: impl FnOnce(&mut Vec<Value>)) {
        let mut v: Value = serde_json::from_slice(&fs::read(t.path()).unwrap()).unwrap();
        f(v["messages"].as_array_mut().unwrap());
        fs::write(t.path(), serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    }

    #[test]
    fn an_edit_is_taken_and_the_round_under_way_is_kept() {
        let mut t = three_rounds("edit");
        let first = t.items()[1].get().to_string();
        edit(&t, |m| m[4]["content"][0]["content"] = "shorter".into());
        let Adopted::Edited(e) = t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap() else { panic!() };
        assert_eq!((e.messages_before, e.messages_after), (5, 5));
        assert!(e.tokens_after > 400 && e.tokens_after < 600, "{e:?}");
        assert_eq!(t.items().len(), 7);
        assert_eq!(t.items()[1].get(), first, "an unchanged message keeps its bytes");
        assert!(t.items()[4].get().contains("shorter"));
        assert!(t.items()[6].get().contains("edited"));
    }

    #[test]
    fn the_size_after_an_edit_counts_what_no_edit_changes() {
        // Three rounds are measured, and the output of a fourth is new. That and the prompt are all that is left.
        for (beside, after) in [(0, 400..600), (10_000, 700..850)] {
            let mut t = three_rounds("size");
            t.save().unwrap();
            t.push(assistant("d"));
            t.push(result("d", &"output ".repeat(400)));
            edit(&t, |m| m.truncate(1));
            let Adopted::Edited(e) = t.adopt_edit(1000, beside, Thinking::Signed, false).unwrap() else { panic!() };
            assert!(after.contains(&e.tokens_after), "{e:?}");
            assert_eq!(e.tokens_resent, 0, "the task is where it was");
            assert!(e.tokens_before > 1100, "the output is in both, or the edit would seem to have added it: {e:?}");
        }
    }

    /// An edit by rule can come after one of the model that was refused, and then these are its only notes.
    #[test]
    fn a_command_is_only_cut_when_the_model_made_the_edit() {
        let write = format!("cat > $EMPTINESS_SESSION/transcript.json <<'E'\n{}\nE", "a note ".repeat(200));
        for by_model in [true, false] {
            let mut t = three_rounds("notes");
            t.save().unwrap();
            let call = json!([{"type": "tool_use", "id": "d", "name": "bash", "input": {"command": write}}]);
            t.push(message("assistant", call));
            t.push(result("d", "[exit 0, 0.1s]"));
            edit(&t, |m| m.truncate(1));
            assert!(matches!(t.adopt_edit(1000, 0, Thinking::Signed, by_model).unwrap(), Adopted::Edited(_)));
            assert_eq!(t.items()[1].get().contains(&"a note ".repeat(200)), !by_model);
        }
    }

    #[test]
    fn what_is_only_added_follows_the_round_under_way() {
        let mut t = three_rounds("added");
        let sent: Vec<String> = t.items().iter().map(|m| m.get().to_string()).collect();
        edit(&t, |m| m.push(json!({"role": "user", "content": [{"type": "text", "text": "an image"}]})));
        let Adopted::Edited(e) = t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap() else { panic!() };
        assert_eq!((e.messages_before, e.messages_after, e.thinking_dropped), (5, 6, 0));
        let now: Vec<String> = t.items().iter().map(|m| m.get().to_string()).collect();
        assert_eq!(now[..7], sent, "everything that was sent stays in its place");
        assert!(now[7].contains("an image"));
        assert_eq!(t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap(), Adopted::Unchanged);
        // Still an edit that the API may refuse.
        assert!(t.edit_pending() && t.rollback().unwrap().is_some());
        assert!(!t.items().iter().any(|m| m.get().contains("an image")));
    }

    #[test]
    fn only_thinking_after_the_edit_is_stripped() {
        let mut t = three_rounds("thinking");
        edit(&t, |m| m[2]["content"][0]["content"] = "shorter".into());
        let Adopted::Edited(e) = t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap() else { panic!() };
        assert_eq!(e.thinking_dropped, 2);
        assert!(t.items()[1].get().contains("signature"), "before the edit: still valid");
        assert!(!t.items()[3].get().contains("signature"));
        assert!(!t.items()[5].get().contains("signature"), "the round under way saw the old context");
    }

    #[test]
    fn thoughts_in_plain_text_survive_an_edit() {
        let mut t = three_rounds("plain");
        let thinking = |t: &Transcript| t.items().iter().filter(|m| m.get().contains("\"thinking\"")).count();
        let before = thinking(&t);
        edit(&t, |m| m[0]["content"][0]["text"] = "shorter".into());
        let Adopted::Edited(e) = t.adopt_edit(1000, 0, Thinking::Plain, false).unwrap() else { panic!() };
        assert_eq!((e.thinking_dropped, thinking(&t)), (0, before));
    }

    #[test]
    fn reformatting_alone_is_not_an_edit() {
        let mut t = three_rounds("format");
        edit(&t, |_| {});
        assert_eq!(t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap(), Adopted::Unchanged);
        assert!(!t.edit_pending());
    }

    #[test]
    fn a_broken_file_or_an_orphaned_result_is_refused_once() {
        let mut t = three_rounds("broken");
        fs::write(t.path(), "not json").unwrap();
        assert!(matches!(t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap(), Adopted::Ignored(_)));
        assert_eq!(t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap(), Adopted::Unchanged);
        t.save().unwrap();
        edit(&t, |m| drop(m.remove(1)));
        let Adopted::Ignored(why) = t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap() else { panic!() };
        assert!(why.contains("tool_result for a"), "{why}");
        assert_eq!(t.items().len(), 7);
    }

    #[test]
    fn what_is_no_file_is_refused_without_waiting_for_it() {
        for (name, program, how) in
            [("pipe", "mkfifo", vec![]), ("folder", "mkdir", vec![]), ("device", "ln", vec!["-s", "/dev/zero"])]
        {
            let put = |t: &Transcript| {
                fs::remove_file(t.path()).unwrap();
                assert!(std::process::Command::new(program).args(&how).arg(t.path()).status().unwrap().success());
            };
            let mut t = three_rounds(name);
            put(&t);
            let Adopted::Ignored(why) = t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap() else { panic!() };
            assert!(why.contains("it is not a file"), "{why}");
            assert_eq!(
                t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap(),
                Adopted::Unchanged,
                "it is refused once"
            );
            put(&t);
            assert!(read(t.path()).is_empty());
            let (dir, trace) = (t.path().parent().unwrap(), t.removed.parent().unwrap());
            assert_eq!(Transcript::open(dir, trace).unwrap().items().len(), 5, "the last good one is still there");
            assert!(fs::symlink_metadata(t.path()).unwrap().is_file());
        }
    }

    #[test]
    fn two_edits_in_one_round_keep_the_round() {
        let mut t = three_rounds("twice");
        edit(&t, |m| m.truncate(3));
        assert!(matches!(t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap(), Adopted::Edited(_)));
        edit(&t, |m| m.truncate(1));
        assert!(matches!(t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap(), Adopted::Edited(_)));
        assert_eq!(t.items().len(), 3);
        assert!(t.items()[2].get().contains("edited"));
    }

    #[test]
    fn a_rollback_keeps_what_the_person_said() {
        let mut t = three_rounds("rollback");
        edit(&t, |m| m.truncate(1));
        t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap();
        t.push_user("one more thing");
        t.save().unwrap();
        assert!(t.rollback().unwrap().is_some());
        assert_eq!(t.items().len(), 6);
        assert!(t.items()[5].get().contains("one more thing"));
        assert!(t.rollback().unwrap().is_none());
    }

    #[test]
    fn an_accepted_edit_becomes_the_one_to_fall_back_on() {
        let mut t = three_rounds("accepted");
        edit(&t, |m| m.truncate(1));
        t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap();
        t.save().unwrap();
        t.accepted().unwrap();
        edit(&t, |m| m.truncate(1));
        t.adopt_edit(100, 0, Thinking::Signed, false).unwrap();
        assert!(t.rollback().unwrap().is_some());
        assert_eq!(t.items().len(), 3);
    }

    #[test]
    fn an_edit_that_was_not_accepted_before_a_restart_can_still_be_undone() {
        let d = dir("restart");
        let mut t = Transcript::open(&d.join("s"), &d.join("trace")).unwrap();
        t.push_user("task");
        t.push(assistant("a"));
        t.push(result("a", "long"));
        t.save().unwrap();
        edit(&t, |m| m.truncate(1));
        t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap();
        t.save().unwrap();
        let mut t = Transcript::open(&d.join("s"), &d.join("trace")).unwrap();
        assert_eq!(t.items().len(), 1);
        assert!(t.rollback().unwrap().is_some());
        assert_eq!(t.items().len(), 3);
        t.save().unwrap();
        assert!(!Transcript::open(&d.join("s"), &d.join("trace")).unwrap().edit_pending());
    }

    #[test]
    fn what_an_edit_removed_is_recorded_outside_the_session() {
        let mut t = three_rounds("removed");
        edit(&t, |m| m.truncate(3));
        let Adopted::Edited(e) = t.adopt_edit(1000, 0, Thinking::Signed, false).unwrap() else { panic!() };
        assert_eq!((e.removed.len(), e.removed[0].as_str()), (2, "command: ls"));
        assert!(e.removed[1].starts_with("output: output output") && e.removed[1].len() < 250);
        let log = fs::read_to_string(&t.removed).unwrap();
        assert!(log.contains("\"b\"") && !log.contains("\"a\""));
    }

    #[test]
    fn a_session_that_stopped_mid_call_opens_valid() {
        let d = dir("crash");
        let mut t = Transcript::open(&d.join("s"), &d.join("trace")).unwrap();
        t.push_user("task");
        t.push(assistant("a"));
        t.save().unwrap();
        let t = Transcript::open(&d.join("s"), &d.join("trace")).unwrap();
        assert!(check(t.items(), &[]).is_ok());
        assert!(t.items()[2].get().contains("no result"));
    }
}
