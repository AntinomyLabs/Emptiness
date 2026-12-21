//! The person's own editor and pager.

use std::io;
use std::path::Path;
use std::process::Command;

use emptiness_core::{Agent, programs};

/// A script for the shell, which finds no program that a command could have put there.
fn shell(agent: &Agent, script: &str, path: &Path) -> Command {
    let mut command = programs::start("/bin/sh");
    command.env("PATH", agent.sandbox.path()).args(["-c", script, "sh"]).arg(path);
    command
}

pub fn edit(agent: &Agent, path: &Path) -> io::Result<()> {
    let editor = ["VISUAL", "EDITOR"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()));
    let editor = editor.unwrap_or("vi".into());
    // The variable may hold options, so the shell reads it; the path is passed beside it.
    shell(agent, &format!("{editor} \"$1\""), path).status().map(drop)
}

/// Shows a text that can be longer than any window, from its end.
pub fn page(agent: &Agent, text: &[u8]) -> io::Result<()> {
    let path = agent.transcript().path().with_file_name(".state").join("history.txt");
    std::fs::write(&path, text)?;
    // ctrl+c is a key like any other there, and not a signal, which would end this program too.
    let mut command = shell(agent, "stty -isig; ${PAGER:-less} \"$1\"; stty isig", &path);
    for (name, value) in [("LESS", "-R +G"), ("LESSCHARSET", "utf-8")] {
        if std::env::var_os(name).is_none() {
            command.env(name, value);
        }
    }
    let shown = command.status();
    let _ = std::fs::remove_file(&path);
    shown.map(drop)
}

/// A message written in the editor. It goes back into the input, to be read once more before it is sent.
pub fn compose(agent: &Agent, draft: &str) -> io::Result<String> {
    let path = agent.transcript().path().with_file_name(".state").join("message.md");
    std::fs::write(&path, draft)?;
    let text = edit(agent, &path).and_then(|()| std::fs::read_to_string(&path));
    let _ = std::fs::remove_file(&path);
    text.map(|t| t.trim_end().to_string())
}
