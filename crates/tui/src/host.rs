//! The agent, and everything it takes to replace it with one for another session.

use std::io;
use std::path::PathBuf;

use emptiness_core::session::home;
use emptiness_core::{Accounts, Agent, Event, Person, Question, Sandbox, Session};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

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
}

/// What comes in from work under way.
pub struct Feed {
    pub events: UnboundedReceiver<Event>,
    pub questions: UnboundedReceiver<Question>,
}

impl Host {
    pub fn new(options: &Options) -> Result<Self, String> {
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        let (sender, events) = unbounded_channel();
        let (asks, questions) = unbounded_channel();
        let session = if options.resume {
            Session::last(&home(), &cwd).ok_or("there is no earlier session in this directory")?
        } else {
            Session::create(&home(), &cwd).map_err(|e| format!("{}: {e}", home().display()))?
        };
        let mut sandbox = Sandbox::new(options.sandbox, &home(), &cwd);
        sandbox.network = options.network;
        for folder in &options.folders {
            sandbox.add(folder)?;
        }
        let accounts = Accounts::new(&home());
        let agent = Agent::new(accounts.clone(), session, options.model, &options.effort, sandbox, sender.clone());
        let mut agent = agent.map_err(|e| e.to_string())?;
        agent.refresh_after = options.keep_cache;
        let person = Person::at(asks);
        if !options.print {
            agent.person = person.clone();
        }
        Ok(Self { accounts, cwd, sender, feed: Feed { events, questions }, person, agent, network: options.network })
    }

    /// A new session with the same settings. What was allowed for the old one is over.
    pub fn new_session(&mut self) -> io::Result<()> {
        self.open_session(Session::create(&home(), &self.cwd)?)
    }

    pub fn open_session(&mut self, session: Session) -> io::Result<()> {
        let old = &self.agent;
        let mut sandbox = old.sandbox.clone();
        sandbox.network = self.network;
        let mut new = Agent::new(self.accounts.clone(), session, old.model, &old.effort, sandbox, self.sender.clone())?;
        (new.refresh_after, new.person) = (old.refresh_after, self.person.clone());
        self.agent = new;
        Ok(())
    }
}
