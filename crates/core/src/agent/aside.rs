//! A question on the side, and others after it: they are asked with everything the model has before it, and leave nothing
//! there.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::Agent;
use crate::auth::Accounts;
use crate::bash;
use crate::provider::{Delta, Failure, Model, Remedy, Reply, Request, Usage};
use crate::session::name_of;
use crate::transcript::{Raw, from_person, handed_over, read, said};

const ASIDE: &str = "[harness] a question on the side. Answer it from what you know, briefly, and run no command: none \
                     would be run. Others may follow it. What you were doing goes on afterwards, and nothing of this will \
                     be in your context.";

/// Who to ask. It holds no part of the agent, which may be at work.
#[derive(Clone)]
pub struct Aside {
    accounts: Accounts,
    model: Model,
    effort: String,
    prompt: String,
    tool: Value,
    ends: Vec<usize>,
    transcript: PathBuf,
    /// How many messages at its beginning may be another provider's, with what only that one can read.
    foreign: usize,
    /// What a question sends, for a service that does not say it at once.
    sending: Usage,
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
            tool: if anew { bash::spec() } else { told.tool.clone() },
            ends: self.ends.clone(),
            transcript: self.transcript.path().to_path_buf(),
            foreign: if anew { self.transcript.items().len() } else { 0 },
            sending: self.sending(),
            spent: self.spent_aside.clone(),
        }
    }
}

/// Notes what a question has cost, also when nobody waits for the answer any more.
struct Bill<'a> {
    aside: &'a Aside,
    spent: Cell<Option<Usage>>,
}

impl Drop for Bill<'_> {
    fn drop(&mut self) {
        *self.aside.spent.lock().unwrap() += self.aside.cost(&self.spent);
    }
}

impl Aside {
    pub async fn ask(self, question: String) -> Answer {
        self.go_on(Vec::new(), question, |_| {}).await
    }

    /// Asks after earlier questions and their answers. `on` gets the answer piece by piece while it is written.
    pub async fn go_on(self, before: Vec<(String, String)>, question: String, mut on: impl FnMut(&str)) -> Answer {
        let mut first = format!("{ASIDE}\n\n");
        let mut ask = |text: &str| from_person(&(std::mem::take(&mut first) + text), &self.transcript);
        let mut talk: Vec<Raw> = before.iter().flat_map(|(question, answer)| [ask(question), said(answer)]).collect();
        talk.push(ask(&question));
        let mut hear = |delta| {
            if let Delta::Text(piece) = delta {
                on(&piece);
            }
        };
        let bill = Bill { aside: &self, spent: Cell::new(None) };
        let (text, remedy) = match self.request(talk, &bill.spent, &mut hear).await {
            Ok(reply) if reply.text.trim().is_empty() => (Err("There was no answer in words.".into()), None),
            Ok(reply) => (Ok(reply.text), None),
            Err(failure) => (Err(failure.text.clone()), failure.remedy()),
        };
        Answer { question, text, remedy, cost: self.cost(&bill.spent) }
    }

    pub(super) fn cost(&self, spent: &Cell<Option<Usage>>) -> f64 {
        self.model.cost_so_far(spent.get(), self.sending)
    }

    /// Sends the context and `talk` after it.
    pub(super) async fn request(
        &self,
        talk: Vec<Raw>,
        spent: &Cell<Option<Usage>>,
        on: &mut dyn FnMut(Delta),
    ) -> Result<Reply, Failure> {
        // The file is what was sent last, so the cache has nearly all of it.
        let mut items = read(&self.transcript);
        let own = items.split_off(self.foreign.min(items.len()));
        items = handed_over(items);
        items.extend(own);
        items.extend(talk);
        let session = self.transcript.parent().map(name_of).unwrap_or_default();
        let (model, effort, prompt, tool, ends) = (self.model, &self.effort, &self.prompt, &self.tool, &self.ends);
        let request = Request { model, effort, prompt, tool, items: &items, ends, session, thoughts: false, spent };
        let provider = self.accounts.provider(&self.model);
        let auth = self.accounts.auth(&*provider).await?;
        provider.send(&auth, request, on).await
    }
}
