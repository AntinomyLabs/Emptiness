//! Emptiness: a loop, one bash tool, and a context the model manages itself.
//!
//! An interface makes an [`Agent`] and calls [`Agent::turn`]. What happens comes as an [`Event`], what the person has to
//! decide as a [`Question`], and what happened before as a [`Record`]. Nothing here knows how any of it is shown, or what
//! the person types to get it: a [`Remedy`] says what would help, and the interface says how that is done.

pub mod agent;
pub mod auth;
pub mod bash;
pub mod changes;
pub mod helpers;
pub mod keychain;
pub mod picture;
pub mod programs;
pub mod provider;
pub mod sandbox;
pub mod session;
pub mod variables;

// Of these an interface needs no more than is named below. The tests look into three of them.
mod ask;
mod edit;
mod jobs;
mod journal;
mod look;
#[doc(hidden)]
#[doc(hidden)]
pub mod search;
mod shorten;
#[doc(hidden)]
pub mod transcript;
mod undo;

pub use agent::{Agent, Answer, Aside, End, Event, Inbox, Look, Meter, Progress, Settings};
pub use ask::{Person, Question};
pub use auth::Accounts;
pub use changes::Change;
pub use jobs::Job;
pub use journal::{Finished, Miss, Record};
pub use provider::{EFFORTS, Model, Remedy, models};
pub use sandbox::{Access, Mode, Sandbox, Search};
pub use session::Session;
pub use transcript::Edit;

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
