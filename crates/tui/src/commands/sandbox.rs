//! What commands may do, and where.

use std::path::{Path, PathBuf};

use emptiness_core::Mode;
use emptiness_core::sandbox::projects;

use crate::app::OnPick;
use crate::format::{program_name, tilde};
use crate::host::Host;
use crate::line::Ink;
use crate::menu::Item;
use crate::options::pick_mode;
use crate::ui::Ui;
use crate::{files, settings};

/// Shows the folders commands may write in, adds one or takes one back.
pub(super) fn change_workspace(ui: &mut Ui, host: &mut Host, rest: &str) {
    let (what, dir) = rest.split_once(' ').unwrap_or((rest, ""));
    let dir = dir.trim();
    let path = files::expand(dir, &host.cwd);
    let later = if host.agent.sandbox.mode == Mode::ReadOnly { ", after /sandbox workspace" } else { "" };
    let said = match what {
        "add" if dir.is_empty() => return ui.app.set_draft("/workspace add ~/"),
        "add" => host.agent.sandbox.add(&path).map(|d| format!("Commands can write in {}{later}.", tilde(&d))),
        "remove" if !dir.is_empty() => {
            host.agent.sandbox.remove(&path).map(|d| format!("Commands can no longer write in {}.", tilde(&d)))
        }
        "" => {
            let folders = host.agent.sandbox.workspace();
            let project = folders.first().filter(|d| host.cwd.starts_with(d) || canonical(&host.cwd).starts_with(d));
            let mut items: Vec<Item> = folders
                .iter()
                .map(|d| {
                    let name = tilde(d);
                    if Some(d) == project {
                        return Item::new(name, "this project", "");
                    }
                    let value = format!("remove {}", d.display());
                    Item::new(name, "added; enter removes it", value)
                })
                .collect();
            items.push(Item::new("Add a folder", "for as long as the program runs", "add"));
            return ui.app.show_picker("workspace", items, false, OnPick::RunCommand("/workspace"));
        }
        _ => Err("/workspace add DIR\n/workspace remove DIR".into()),
    };
    match said {
        Ok(said) => ui.app.note("workspace", &said),
        Err(why) => ui.app.notice("workspace", &why),
    }
}

/// Lets the person choose what holds the commands, or changes it.
pub(super) fn change_sandbox(ui: &mut Ui, host: &mut Host, rest: &str) {
    let before = describe_sandbox(host);
    let words: Vec<&str> = rest.split_whitespace().collect();
    let changed: String = match words.as_slice() {
        [] => return ui.app.show_picker("sandbox", list_limits(host), false, OnPick::RunCommand("/sandbox")),
        ["network", on @ ("on" | "off")] => {
            host.agent.sandbox.network = *on == "on";
            if *on == "on" { "Commands can use the network." } else { "Asks before commands use the network." }.into()
        }
        ["search", on @ ("on" | "off")] => {
            host.agent.let_search(*on == "on");
            host.search = host.agent.sandbox.search;
            settings::set("search", if *on == "on" { "on" } else { "ask" });
            match *on {
                "on" => "The model can search the web, through parallel.ai.",
                _ if host.agent.sandbox.asks_to_search() => "Asks from now on before the model searches the web.",
                _ => "Asks before the model searches the web, but only once the network is closed.",
            }
            .into()
        }
        ["programs", "in"] => {
            host.agent.sandbox.outside.clear();
            "Every program runs in the sandbox again.".into()
        }
        [name] if Mode::find(name).is_some() => match pick_mode(Some(name)) {
            Ok(mode) => {
                let before = std::mem::replace(&mut host.agent.sandbox.mode, mode);
                if before != Mode::Yolo {
                    ui.before_yolo = before;
                }
                describe_limits(host)
            }
            Err(why) => return ui.app.notice("sandbox", &why),
        },
        _ => {
            return ui.app.notice(
                "sandbox",
                "/sandbox read-only, workspace or yolo\n/sandbox network on or off\n/sandbox search on or off",
            );
        }
    };
    ui.app.sync(&host.agent);
    match describe_sandbox(host) {
        now if now == before => ui.app.notice("sandbox", &now),
        _ => ui.app.note("sandbox", &changed),
    }
}

/// What holds the commands, and what can be opened or closed in it.
fn list_limits(host: &Host) -> Vec<Item> {
    let (mode, network) = (host.agent.sandbox.mode, host.agent.sandbox.network);
    let item = |(name, m): (&str, Mode)| {
        let note = match m {
            Mode::Workspace => "changes files in the workspace, asks about the rest",
            Mode::ReadOnly => "reads files, changes nothing",
            Mode::Yolo => "no sandbox and no questions: commands can do anything you can",
        };
        let item = Item::new(name, note, name).current(m == mode);
        if m == Mode::Yolo { item.ink(Ink::Danger) } else { item }
    };
    let mut items: Vec<Item> = Mode::ALL.into_iter().map(item).collect();
    if mode != Mode::Yolo {
        items.push(if network {
            Item::new("network off", "ask before commands go online", "network off")
        } else {
            Item::new("network on", "let commands go online without asking", "network on").ink(Ink::Caution)
        });
        items.push(if host.agent.may_search() {
            Item::new("search off", "ask before the model searches the web", "search off")
        } else {
            Item::new("search on", "let the model search the web without asking", "search on")
        });
        let names: Vec<String> = host.agent.sandbox.outside.iter().map(|p| program_name(p)).collect();
        if !names.is_empty() {
            let note = format!("{} runs in the sandbox again", names.join(", "));
            items.push(Item::new("programs in", note, "programs in"));
        }
    }
    items
}

/// What commands may do, in a sentence or two for the person.
pub(super) fn describe_sandbox(host: &Host) -> String {
    let mut limits = describe_limits(host);
    if host.agent.may_search() && host.agent.sandbox.mode != Mode::Yolo {
        limits += " Searches the web through parallel.ai.";
    }
    let outside: Vec<String> = host.agent.sandbox.outside.iter().map(|p| program_name(p)).collect();
    if host.agent.sandbox.mode == Mode::Yolo || outside.is_empty() {
        return limits;
    }
    format!("{limits} {} runs outside the sandbox.", outside.join(", "))
}

fn describe_limits(host: &Host) -> String {
    let sandbox = &host.agent.sandbox;
    let here = canonical(&host.cwd);
    let folders = sandbox.workspace();
    let network = if sandbox.network { "The network is open." } else { "Asks before using the network" };
    match (sandbox.mode, folders.as_slice()) {
        (Mode::Yolo, _) => {
            "YOLO: there is no sandbox, and nothing is asked. Commands can do anything you can. /yolo ends it.".into()
        }
        (Mode::ReadOnly, _) if sandbox.network => "Reads files and changes nothing. The network is open.".into(),
        (Mode::ReadOnly, _) => "Reads files and changes nothing. /sandbox workspace allows edits.".into(),
        (Mode::Workspace, []) => {
            "This is your home directory, so nothing in it can be changed. Start in a project folder, or open one with \
             /workspace add DIR."
                .into()
        }
        (Mode::Workspace, all) => {
            let names: Vec<String> =
                all.iter().map(|d| if *d == here { "this folder".into() } else { tilde(d) }).collect();
            let ask =
                if sandbox.network { "Asks before changing anything else." } else { "or changing anything else." };
            format!("Edits files in {}. {network} {ask}", names.join(", "))
        }
    }
}

/// In a folder full of projects the limits are wider than someone may expect.
pub(super) fn describe_projects(host: &Host) -> Option<String> {
    let count = if host.cwd.join(".git").exists() { 0 } else { projects(&host.cwd).len() };
    (count > 1 && host.agent.sandbox.mode != Mode::ReadOnly).then(|| {
        format!(
            "This folder holds {count} repositories, and commands may change all of them. /undo covers only those a \
             command names. To keep to one project, start in its folder."
        )
    })
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
