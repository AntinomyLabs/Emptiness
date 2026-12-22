//! The agent, and everything it takes to replace it with one for another session.

use std::io;
use std::path::{Path, PathBuf};

use emptiness_core::session::{Past, home};
use emptiness_core::{Accounts, Agent, Event, Person, Question, Sandbox, Search, Session, helpers};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::format::{ago, tilde};
use crate::options::Options;

/// Everything a session needs, to open this one and the ones after `/new`.
pub struct Host {
    pub accounts: Accounts,
    pub cwd: PathBuf,
    sender: UnboundedSender<Event>,
    pub feed: Feed,
    pub person: Person,
    pub agent: Agent,
    network: bool,
    search: Search,
}

/// What comes in from work under way.
pub struct Feed {
    pub events: UnboundedReceiver<Event>,
    pub questions: UnboundedReceiver<Question>,
}

impl Host {
    pub fn new(options: &Options) -> Result<Self, String> {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        let path = std::env::var_os("PATH").unwrap_or_default();
        if !std::env::split_paths(&path).any(|folder| folder.join("bash").is_file()) {
            return Err("commands are run with bash, which is not installed here".into());
        }
        let (sender, events) = unbounded_channel();
        let (asks, questions) = unbounded_channel();
        let session = if options.resume {
            Session::last(&home(), &cwd).ok_or_else(|| no_session(&Session::all(&home()), &cwd))?
        } else {
            Session::create(&home(), &cwd).map_err(|e| format!("{}: {e}", home().display()))?
        };
        helpers::install(&home()).map_err(|e| format!("{}: {e}", home().display()))?;
        let mut sandbox = Sandbox::new(options.sandbox, &home(), &cwd);
        (sandbox.network, sandbox.search) = (options.network, options.search);
        for folder in &options.folders {
            sandbox.add(folder)?;
        }
        let accounts = Accounts::new(&home());
        let agent = Agent::new(accounts.clone(), session, options.model, &options.effort, sandbox, sender.clone());
        let mut agent = agent.map_err(|e| e.to_string())?;
        agent.refresh_after = options.keep_cache;
        agent.context_limit = options.context_limit;
        agent.budget = options.budget.map(|dollars| agent.meter().cost + dollars);
        if let Some(limit) = options.time_limit {
            agent.limit_time(limit);
        }
        let person = Person::at(asks);
        if !options.print {
            agent.person = person.clone();
        }
        let (feed, network, search) = (Feed { events, questions }, options.network, options.search);
        Ok(Self { accounts, cwd, sender, feed, person, agent, network, search })
    }

    /// A new session with the same settings. What was allowed for the old one is over.
    pub fn new_session(&mut self) -> io::Result<()> {
        self.open_session(Session::create(&home(), &self.cwd)?)
    }

    pub fn open_session(&mut self, session: Session) -> io::Result<()> {
        let old = &self.agent;
        let mut sandbox = old.sandbox.clone();
        (sandbox.network, sandbox.search) = (self.network, self.search);
        sandbox.outside.clear();
        let mut new = Agent::new(self.accounts.clone(), session, old.model, &old.effort, sandbox, self.sender.clone())?;
        (new.refresh_after, new.person) = (old.refresh_after, self.person.clone());
        new.take_jobs(&mut self.agent);
        self.agent = new;
        Ok(())
    }
}

/// Says that there is no session to go back to in `cwd`, and where there are some.
pub fn no_session(all: &[Past], cwd: &Path) -> String {
    let mut text = format!("no earlier session in {}", tilde(cwd));
    let mut folders: Vec<&Past> = Vec::new();
    for past in all.iter().filter(|p| p.session.cwd.is_dir()) {
        if folders.iter().all(|f| f.session.cwd != past.session.cwd) {
            folders.push(past);
        }
    }
    if !folders.is_empty() {
        text += "\nThese folders have some; start emptiness there to go on:";
    }
    for past in folders.iter().take(5) {
        text += &format!("\n  {}   {}", tilde(&past.session.cwd), ago(past.used));
    }
    text
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    #[test]
    fn where_the_other_sessions_are() {
        let past = |cwd: &str| {
            let session = Session { dir: PathBuf::new(), trace: PathBuf::new(), cwd: cwd.into() };
            Past { session, title: String::new(), used: SystemTime::now() }
        };
        let all = [past("/usr"), past("/not/there/any/more"), past("/bin"), past("/usr")];
        let expected = "no earlier session in /tmp\nThese folders have some; start emptiness there to go on:\n  \
                        /usr   just now\n  /bin   just now";
        assert_eq!(no_session(&all, Path::new("/tmp")), expected);
        assert_eq!(no_session(&[], Path::new("/tmp")), "no earlier session in /tmp");
    }
}
