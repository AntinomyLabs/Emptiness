//! The agent, made from the options, and what comes in from it.

use std::io;
use std::path::{Path, PathBuf};

use emptiness_core::provider::Model;
use emptiness_core::session::{Past, home};
use emptiness_core::{Accounts, Agent, Event, Person, Question, Sandbox, Search, Session, helpers};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::format::{ago, tilde};
use crate::options::Options;

/// Everything a session needs.
pub struct Host {
    pub accounts: Accounts,
    pub cwd: PathBuf,
    pub feed: Feed,
    pub person: Person,
    pub agent: Agent,
    /// The model that new sessions get. One that was taken up may go on with its own.
    pub usual: Model,
    /// Whether that was named for this start. Then the session that is taken up at the start gets it too.
    pub names_model: bool,
    /// Whether the model may search the web in a new session.
    pub search: Search,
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
        let agent = Agent::new(accounts.clone(), session, options.model, &options.effort, sandbox, sender);
        let mut agent = agent.map_err(|e| e.to_string())?;
        agent.settings.refresh_after = options.keep_cache;
        agent.settings.context_limit = options.context_limit;
        agent.settings.budget = options.budget.map(|dollars| agent.meter().cost + dollars);
        if let Some(limit) = options.time_limit {
            agent.limit_time(limit);
        }
        let person = Person::at(asks);
        if !options.print {
            agent.person = person.clone();
        }
        let names_model = options.names_model && (options.resume || options.choose);
        let (usual, search) = (options.model, options.search);
        Ok(Self { accounts, cwd, feed: Feed { events, questions }, person, agent, usual, search, names_model })
    }

    /// A new session with the same settings. What was allowed for the old one is over.
    pub fn new_session(&mut self) -> io::Result<()> {
        self.open_session(Session::create(&home(), &self.cwd)?)
    }

    pub fn open_session(&mut self, session: Session) -> io::Result<()> {
        self.agent = self.agent.for_session(session)?;
        self.agent.model = self.usual;
        self.agent.sandbox.search = self.search;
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
