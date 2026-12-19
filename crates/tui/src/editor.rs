//! The person's own editor and pager.

use std::io;
use std::path::Path;

use emptiness_core::Agent;

pub fn edit(path: &Path) -> io::Result<()> {
    let editor = ["VISUAL", "EDITOR"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()));
    let editor = editor.unwrap_or("vi".into());
    // The variable may hold options, so the shell reads it; the path is passed beside it.
    std::process::Command::new("sh").args(["-c", &format!("{editor} \"$1\""), "sh"]).arg(path).status().map(drop)
}

/// Shows a text that can be longer than any window, from its end.
pub fn page(agent: &Agent, text: &[u8]) -> io::Result<()> {
    let path = agent.transcript().path().with_file_name(".state").join("history.txt");
    std::fs::write(&path, text)?;
    // ctrl+c is a key like any other there, and not a signal, which would end this program too.
    let script = "stty -isig; ${PAGER:-less} \"$1\"; stty isig";
    let mut command = std::process::Command::new("sh");
    for (name, value) in [("LESS", "-R +G"), ("LESSCHARSET", "utf-8")] {
        if std::env::var_os(name).is_none() {
            command.env(name, value);
        }
    }
    let shown = command.args(["-c", script, "sh"]).arg(&path).status();
    let _ = std::fs::remove_file(&path);
    shown.map(drop)
}

/// A message written in the editor. It goes back into the input, to be read once more before it is sent.
pub fn compose(agent: &Agent, draft: &str) -> io::Result<String> {
    let path = agent.transcript().path().with_file_name(".state").join("message.md");
    std::fs::write(&path, draft)?;
    let text = edit(&path).and_then(|()| std::fs::read_to_string(&path));
    let _ = std::fs::remove_file(&path);
    text.map(|t| t.trim_end().to_string())
}
