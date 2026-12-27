//! What the interface knows of the agent beside its events. It is read here and nowhere else in the interface.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::time::SystemTime;

use emptiness_core::provider::Thinking;
use emptiness_core::{Agent, Cancel, Inbox, Job, Meter, Mode, Model, Sandbox};

use super::App;
use crate::format::program_name;
use crate::line::{Ink, Line, Style};

pub struct Standing {
    pub model: String,
    /// Who serves it.
    pub provider: &'static str,
    /// Whether it can look at pictures.
    pub sees: bool,
    /// Whether a subscription pays for it.
    pub plan: bool,
    pub effort: String,
    /// Whether all it thinks can be seen, and not only what sums it up.
    pub thinks_aloud: bool,
    pub meter: Meter,
    /// See [`Agent::cached_until`].
    pub cached_until: Option<SystemTime>,
    /// What commands may do.
    pub reach: Line,
    /// What commands have left running.
    pub jobs: Vec<Job>,
    pub cwd: PathBuf,
    /// Where the pictures of this session are kept.
    pub images: PathBuf,
    /// Where its programs are looked for, and the one that lists files.
    pub path: OsString,
    pub git: PathBuf,
    pub inbox: Inbox,
    pub cancel: Cancel,
}

impl Standing {
    pub fn of(agent: &Agent) -> Self {
        Self {
            model: agent.model.id.to_string(),
            provider: agent.model.provider,
            sees: agent.model.sees,
            plan: agent.model.plan,
            effort: agent.model.effort(&agent.effort).to_string(),
            thinks_aloud: agent.model.thinking == Thinking::Plain,
            meter: agent.meter(),
            cached_until: agent.cached_until(),
            reach: reach(&agent.sandbox),
            jobs: agent.jobs_seen().to_vec(),
            cwd: agent.cwd().to_path_buf(),
            images: agent.session.images(),
            path: agent.sandbox.path(),
            git: agent.sandbox.program("git"),
            inbox: agent.inbox.clone(),
            cancel: agent.cancel.clone(),
        }
    }

    /// Shows another model, which the agent does not have yet.
    fn foresee(&mut self, model: &Model, effort: &str) {
        self.model = model.id.to_string();
        (self.provider, self.sees, self.plan) = (model.provider, model.sees, model.plan);
        self.effort = model.effort(effort).to_string();
        self.thinks_aloud = model.thinking == Thinking::Plain;
        self.meter.window = model.window;
    }
}

impl<W: Write> App<W> {
    /// The person has chosen this model, and something is still to be done before the agent gets it. Until
    /// [`sync`](App::sync) the screen shows what they chose.
    pub fn foresee(&mut self, model: &Model, effort: &str) {
        self.agent.foresee(model, effort);
        self.dirty = true;
    }
}

/// What commands may do, for the person to see at any time: the further they reach, the louder.
pub fn reach(sandbox: &Sandbox) -> Line {
    let name = sandbox.mode.name().to_uppercase();
    if sandbox.mode == Mode::Yolo {
        let loud = Style { ink: Ink::Danger, bold: true, invert: true, ..Style::default() };
        return Line::of(format!(" {name} "), loud);
    }
    let mut reach = Line::of(name, if sandbox.mode == Mode::ReadOnly { Ink::Dim } else { Ink::Mute });
    if sandbox.network {
        reach = reach.with(" + NETWORK", Ink::Caution);
    }
    for program in &sandbox.outside {
        reach = reach.with(format!(" + {}", program_name(program).to_uppercase()), Ink::Caution);
    }
    reach
}
