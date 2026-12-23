//! A question on the side: it is asked with everything the model has before it, and leaves nothing there.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::Agent;
use crate::auth::Accounts;
use crate::provider::{Failure, Model, Remedy, Reply, Request};
use crate::session::name_of;
use crate::transcript::{from_person, handed_over, read};

const ASIDE: &str = "[harness] a question on the side. Answer it from what you know, briefly, and run no command: none \
                     would be run. What you were doing goes on afterwards, and nothing of this will be in your context.";

/// Who to ask. It holds no part of the agent, which may be at work.
#[derive(Clone)]
pub struct Aside {
    accounts: Accounts,
    model: Model,
    effort: String,
    prompt: String,
    ends: Vec<usize>,
    transcript: PathBuf,
    /// How many messages at its beginning may be another provider's, with what only that one can read.
    foreign: usize,
    /// What such questions cost, until the agent adds it to the rest.
    pub(super) spent: Arc<Mutex<f64>>,
}

/// An answer, or why there is none, and what it cost.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub question: String,
    pub text: Result<String, String>,
    pub remedy: Option<Remedy>,
    pub cost: f64,
}

impl Agent {
    /// Whom to ask something without adding it to the context.
    pub fn on_the_side(&self) -> Aside {
        let told = &self.meta.told;
        // The next turn begins anew with this provider, and so does this.
        let anew = told.provider != self.model.provider;
        let effort = if anew { self.model.effort(&self.effort) } else { self.first_effort() };
        Aside {
            accounts: self.accounts.clone(),
            model: Model { max_tokens: self.longest_reply(), ..self.model },
            effort: effort.to_string(),
            prompt: if anew { self.instructions().into() } else { told.prompt.clone() },
            ends: self.ends.clone(),
            transcript: self.transcript.path().to_path_buf(),
            foreign: if anew { self.transcript.items().len() } else { 0 },
            spent: self.spent_aside.clone(),
        }
    }
}

impl Aside {
    pub async fn ask(self, question: String) -> Answer {
        let (text, remedy, cost) = match self.request(&format!("{ASIDE}\n\n{question}")).await {
            Ok(reply) => {
                let empty = reply.text.trim().is_empty();
                let text = if empty { Err("There was no answer in words.".into()) } else { Ok(reply.text) };
                (text, None, self.model.cost(&reply.usage))
            }
            Err(failure) => (Err(failure.text.clone()), failure.remedy(), 0.0),
        };
        *self.spent.lock().unwrap() += cost;
        Answer { question, text, remedy, cost }
    }

    /// Sends the context and `text` after it.
    pub(super) async fn request(&self, text: &str) -> Result<Reply, Failure> {
        // The file is what was sent last, so the cache has nearly all of it.
        let mut items = read(&self.transcript);
        let own = items.split_off(self.foreign.min(items.len()));
        items = handed_over(items);
        items.extend(own);
        items.push(from_person(text, &self.transcript));
        let session = self.transcript.parent().map(name_of).unwrap_or_default();
        let (model, effort, prompt, ends) = (self.model, &self.effort, &self.prompt, &self.ends);
        let request = Request { model, effort, prompt, items: &items, ends, session, thoughts: false };
        let provider = self.accounts.provider(&self.model);
        let auth = self.accounts.auth(&*provider).await?;
        provider.send(&auth, request, &mut |_| {}).await
    }
}
