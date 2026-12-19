//! What was chosen in the program and holds for the next start too, in `settings.json`.

use emptiness_core::session::home;
use serde_json::{Map, Value};

fn load() -> Map<String, Value> {
    let raw = std::fs::read(home().join("settings.json")).unwrap_or_default();
    serde_json::from_slice(&raw).unwrap_or_default()
}

pub fn get(name: &str) -> Option<String> {
    load().get(name)?.as_str().map(str::to_string)
}

/// Going without is better than a model that cannot be switched.
pub fn set(name: &str, value: &str) {
    let mut all = load();
    all.insert(name.into(), value.into());
    let (tmp, to) = (home().join("settings.json.tmp"), home().join("settings.json"));
    let _ = std::fs::write(&tmp, format!("{:#}\n", Value::from(all))).and_then(|()| std::fs::rename(tmp, to));
}
