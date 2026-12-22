//! Emptiness: a loop, one bash tool, and a context the model manages itself.

pub mod agent;
pub mod ask;
pub mod auth;
pub mod bash;
pub mod changes;
pub mod edit;
pub mod helpers;
pub mod jobs;
pub mod journal;
pub mod keychain;
pub mod look;
pub mod picture;
pub mod ports;
pub mod programs;
pub mod provider;
pub mod sandbox;
pub mod search;
pub mod session;
pub mod shorten;
pub mod transcript;
pub mod undo;
pub mod variables;

pub use agent::{Agent, Answer, Aside, End, Event, Inbox, Meter};
pub use ask::{Person, Question};
pub use auth::Accounts;
pub use changes::Change;
pub use jobs::Job;
pub use journal::{Finished, Miss, Record};
pub use provider::{EFFORTS, Model, models};
pub use sandbox::{Access, Mode, Sandbox, Search};
pub use session::Session;

use std::sync::Arc;
use tokio::sync::watch;

/// Stops what the agent is doing from outside: the request, or the command that is running.
#[derive(Clone)]
pub struct Cancel(Arc<watch::Sender<bool>>);

impl Default for Cancel {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(false)))
    }
}

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.send_replace(true);
    }

    pub fn reset(&self) {
        self.0.send_replace(false);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }

    pub async fn cancelled(&self) {
        let _ = self.0.subscribe().wait_for(|stopped| *stopped).await;
    }
}
