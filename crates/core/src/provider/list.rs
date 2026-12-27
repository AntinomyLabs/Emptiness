//! The models there are: those this program knows, and those in the lists of the providers.
//!
//! A list says what a model can do, so one that is new can be used on the day it comes out. The lists stay in
//! `models.json`, because the name of a model has to mean something before anybody was asked again.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;
use std::{fs, io};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{EFFORTS, Model, Provider, all, chatgpt, claude, deepseek, openai, server, vercel};

/// How long to wait for a list. The person waits for it too.
pub(super) const PATIENCE: Duration = Duration::from_secs(5);

/// A model in the list of a provider, with what the list says about it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Listed {
    pub id: String,
    pub window: Option<u64>,
    /// The longest reply.
    pub max_tokens: Option<u32>,
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
    pub sees: Option<bool>,
    /// Whether it takes system messages inside the conversation.
    pub system_notes: Option<bool>,
    /// The day it goes out of service.
    pub retires: Option<String>,
    pub prices: Option<Prices>,
}

/// In dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Prices {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

/// What the lists had, newest first as far as they say.
static LISTED: Mutex<Vec<Model>> = Mutex::new(Vec::new());

/// All models. Of each provider those this program knows come first, because the first that fits a short name is taken.
pub fn models() -> Vec<Model> {
    let listed = LISTED.lock().unwrap();
    let mut models: Vec<Model> = server::named().iter().flatten().map(|named| named.model).collect();
    for known in [claude::MODELS.as_slice(), &deepseek::MODELS, &openai::MODELS, &chatgpt::MODELS, &vercel::MODELS] {
        let theirs = || listed.iter().filter(|m| m.provider == known[0].provider);
        models.extend(known.iter().map(|m| theirs().find(|l| l.id == m.id).unwrap_or(m)));
        models.extend(theirs().filter(|l| !known.iter().any(|m| m.id == l.id)));
    }
    models
}

/// Takes the lists from the last time.
pub fn load(home: &Path) {
    let kept = read(home);
    for provider in all() {
        if let Some(list) = kept.get(provider.id()) {
            take(&*provider, list);
        }
    }
}

/// Takes a new list in the place of the one there was, and keeps it for the next start.
pub fn keep(home: &Path, provider: &dyn Provider, list: Vec<Listed>) -> io::Result<()> {
    take(provider, &list);
    let mut kept = read(home);
    kept.insert(provider.id().into(), list);
    let (tmp, to) = (home.join("models.json.tmp"), home.join("models.json"));
    fs::write(&tmp, serde_json::to_vec(&kept)?)?;
    fs::rename(tmp, to)
}

fn read(home: &Path) -> BTreeMap<String, Vec<Listed>> {
    let raw = fs::read(home.join("models.json")).unwrap_or_default();
    serde_json::from_slice(&raw).unwrap_or_default()
}

fn take(provider: &dyn Provider, list: &[Listed]) {
    let known = models();
    let mut listed = LISTED.lock().unwrap();
    listed.retain(|m| m.provider != provider.id());
    for model in list {
        let like = known.iter().find(|m| m.id == model.id && m.provider == provider.id());
        let like = like.copied().unwrap_or_else(|| provider.unknown());
        let efforts: Vec<&'static str> = EFFORTS.into_iter().filter(|e| model.efforts.iter().any(|m| m == e)).collect();
        // Without a choice of efforts it is a model from before they thought for themselves.
        let Some(&most) = efforts.last() else { continue };
        let default = model.default_effort.as_deref().unwrap_or(like.default_effort);
        let same = known.iter().chain(&*listed).find(|m| m.efforts == efforts).map(|m| m.efforts);
        let prices = model.prices.unwrap_or(Prices {
            input: like.input,
            output: like.output,
            cache_read: like.cache_read,
            cache_write: like.cache_write,
        });
        listed.push(Model {
            id: forever(&model.id),
            default_effort: efforts.iter().copied().find(|e| *e == default).unwrap_or(most),
            efforts: same.unwrap_or_else(|| Vec::leak(efforts)),
            window: model.window.unwrap_or(like.window),
            max_tokens: model.max_tokens.map_or(like.max_tokens, |most| most.min(like.max_tokens)),
            sees: model.sees.unwrap_or(like.sees),
            system_notes: model.system_notes.unwrap_or(like.system_notes),
            retires: model.retires.as_deref().map(forever),
            input: prices.input,
            output: prices.output,
            cache_read: prices.cache_read,
            cache_write: prices.cache_write,
            ..like
        });
    }
}

/// A word that lives as long as the program. The same one is not kept twice.
pub(super) fn forever(word: &str) -> &'static str {
    static WORDS: Mutex<BTreeSet<&str>> = Mutex::new(BTreeSet::new());
    let mut words = WORDS.lock().unwrap();
    if let Some(kept) = words.get(word) {
        return kept;
    }
    let kept = String::leak(word.into());
    words.insert(kept);
    kept
}

/// Whether the lists are from another day, or there are none.
pub fn old(home: &Path) -> bool {
    let age = fs::metadata(home.join("models.json")).and_then(|file| file.modified()).map(|then| then.elapsed());
    !matches!(age, Ok(Ok(age)) if age < Duration::from_secs(24 * 3600))
}

/// The words in a list of them.
pub(super) fn words(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|word| word.as_str().map(str::to_string)).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn what_is_listed_is_there_at_the_next_start_too() {
        let home = std::env::temp_dir().join(format!("emptiness-lists-{}", std::process::id()));
        fs::create_dir_all(&home).unwrap();
        let provider = deepseek::DeepSeek::default();
        let new = Listed {
            id: "deepseek-v5-tiny".into(),
            window: Some(2_000_000),
            max_tokens: Some(8000),
            efforts: words(&json!(["none", "low", "max"])),
            default_effort: Some("low".into()),
            system_notes: Some(true),
            retires: Some("2030-01-31".into()),
            ..Listed::default()
        };
        // Other tests look at this one at the same time, so nothing about it is new.
        let efforts = words(&json!(["low", "high", "max"]));
        let flash = Listed { id: "deepseek-flash".into(), efforts, ..Listed::default() };
        keep(&home, &provider, vec![new, flash]).unwrap();
        let check = || {
            let tiny = Model::find("v5-tiny").unwrap();
            assert_eq!((tiny.window, tiny.max_tokens, tiny.has_price()), (2_000_000, 8000, false));
            assert_eq!((tiny.efforts, tiny.effort("max"), tiny.effort("high")), (&["low", "max"][..], "max", "low"));
            assert_eq!((tiny.default_effort, tiny.retires, tiny.system_notes), ("low", Some("2030-01-31"), true));
            let flash = Model::find("flash").unwrap();
            assert_eq!(Some(&flash), deepseek::MODELS.first(), "what the list does not say stays");
            assert_eq!(models().iter().filter(|m| m.id == "deepseek-flash").count(), 1);
            Model::find("v5-tiny").unwrap().id.as_ptr()
        };
        assert!(old(&home.join("elsewhere")) && !old(&home));
        let first = check();
        load(&home);
        assert_eq!(check(), first, "its name is not kept twice");
        take(&provider, &[]);
        assert!(Model::find("v5-tiny").is_none());
        fs::remove_dir_all(home).unwrap();
    }
}
