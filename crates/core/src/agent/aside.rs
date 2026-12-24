//! A question on the side, and others after it: they are asked with everything the model has before it, and leave nothing
//! there. For an answer to the person it can look something up.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use super::Agent;
use super::commands::result;
use super::reader::{LOOKS, Reader};
use crate::ask::Person;
use crate::auth::Accounts;
use crate::bash;
use crate::message::{Raw, from_person, handed_over, message, role, said};
use crate::provider::{Delta, Failure, LONG_LULL, Model, Remedy, Reply, Request, Stop, Usage};
use crate::session::name_of;
use crate::transcript::read;

const ASIDE: &str = "[harness] a question on the side. Answer it from what you know, briefly, and run no command: none \
                     would be run. Others may follow it. What you were doing goes on afterwards, and nothing of this will \
                     be in your context.";

/// What a command gets that nobody runs. Models try one all the same, and say nothing beside it.
const NOT_RUN: &str = "[harness] not run: there are no more commands for this question. Answer it in words now, from what \
                       you know, or say what would have to be looked up.";
/// How much is told of a command that is running, in characters.
const LONGEST_COMMAND: usize = 1000;
/// How many replies without an answer it takes to give up.
const TRIES: usize = 3;

/// What the work is at. It is not in the context before it is done.
#[derive(Debug, Default)]
pub(super) enum Doing {
    #[default]
    Nothing,
    /// The model thinks about its next step.
    Next,
    Running(String),
}

impl Doing {
    /// Said between something that the work has not answered yet and a question on the side. The two would be one message
    /// otherwise, and the model would begin with the first.
    fn said(&self) -> Raw {
        let now = match self {
            Self::Nothing => "That is for my work.".into(),
            Self::Next => "I am at it in my work, and think about the next step.".into(),
            Self::Running(command) => {
                let shown: String = command.chars().take(LONGEST_COMMAND).collect();
                format!("I am at it in my work. This command is running there now:\n{shown}\n")
            }
        };
        said(&format!("{now} Here I leave it alone."))
    }
}

/// How an answer comes about.
#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    /// A piece of it.
    Text(String),
    /// It looks something up.
    Look(Look),
}

/// A command that looks something up, and what for.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub command: String,
    pub description: String,
}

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
    reader: Reader,
    doing: Arc<Mutex<Doing>>,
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
            reader: self.reader(),
            doing: self.doing.clone(),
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
        self.answer(Vec::new(), question, None, &mut |_| {}).await
    }

    /// Asks after earlier questions and their answers. The model can look something up for it, and `person` decides about
    /// the first search of a session. `on` hears how the answer comes about.
    pub async fn go_on(
        self,
        before: Vec<(String, String)>,
        question: String,
        person: Person,
        mut on: impl FnMut(Progress),
    ) -> Answer {
        self.answer(before, question, self.reader.ready(person), &mut on).await
    }

    async fn answer(
        &self,
        before: Vec<(String, String)>,
        question: String,
        mut reader: Option<Reader>,
        on: &mut dyn FnMut(Progress),
    ) -> Answer {
        let mut first = reader.as_ref().map_or(ASIDE.into(), Reader::note) + "\n\n";
        let mut ask = |text: &str| from_person(&(std::mem::take(&mut first) + text), &self.transcript);
        // Read once: thoughts are only taken back behind what they were thought about, and the work goes on meanwhile.
        let mut items = self.context();
        if items.last().is_some_and(|last| role(last) != "assistant") {
            items.push(self.doing.lock().unwrap().said());
        }
        items.extend(before.iter().flat_map(|(question, answer)| [ask(question), said(answer)]));
        items.push(ask(&question));

        let (mut words, mut cost, mut failed) = (Vec::new(), 0.0, None);
        let (mut looks, mut tries) = (0, 0);
        while tries < TRIES {
            let mut hear = |delta| {
                if let Delta::Text(piece) = delta {
                    on(Progress::Text(piece));
                }
            };
            let (reply, more) = self.paid(&items, &mut hear).await;
            cost += more;
            let reply = match reply {
                Ok(reply) => reply,
                Err(failure) => {
                    failed = Some(failure);
                    break;
                }
            };
            words.extend(Some(reply.text.trim().to_string()).filter(|text| !text.is_empty()));
            let Some(tried) = reply.message.filter(|_| !reply.calls.is_empty()) else {
                if words.is_empty() && reply.stop == Stop::Done {
                    tries += 1; // thoughts alone are no answer
                    continue;
                }
                break;
            };
            let results = match &mut reader {
                Some(reader) if looks < LOOKS => {
                    looks += 1;
                    reader.run(&reply.calls, on).await
                }
                _ => {
                    tries += 1;
                    reply.calls.iter().map(|call| result(call, NOT_RUN.into(), true)).collect()
                }
            };
            on(Progress::Text("\n\n".into()));
            items.extend([tried, message("user", results)]);
        }
        let (text, remedy) = match failed {
            Some(failure) => (Err(failure.text.clone()), failure.remedy()),
            None if words.is_empty() => (Err("There was no answer in words.".into()), None),
            None => (Ok(words.join("\n\n")), None),
        };
        Answer { question, text, remedy, cost }
    }

    /// The next reply, and what it cost.
    async fn paid(&self, items: &[Raw], on: &mut dyn FnMut(Delta)) -> (Result<Reply, Failure>, f64) {
        let bill = Bill { aside: self, spent: Cell::new(None) };
        // The person can close it, and a server of their own may have to end the work first.
        let reply = self.request(items, LONG_LULL, &bill.spent, on).await;
        (reply, self.cost(&bill.spent))
    }

    pub(super) fn cost(&self, spent: &Cell<Option<Usage>>) -> f64 {
        self.model.cost_so_far(spent.get(), self.sending)
    }

    /// What the model has before it. The file is what was sent last, so the cache has nearly all of it.
    pub(super) fn context(&self) -> Vec<Raw> {
        let mut items = read(&self.transcript);
        let own = items.split_off(self.foreign.min(items.len()));
        items = handed_over(items);
        items.extend(own);
        items
    }

    pub(super) async fn request(
        &self,
        items: &[Raw],
        lull: Duration,
        spent: &Cell<Option<Usage>>,
        on: &mut dyn FnMut(Delta),
    ) -> Result<Reply, Failure> {
        let session = self.transcript.parent().map(name_of).unwrap_or_default();
        let (model, effort, prompt, tool, ends) = (self.model, &self.effort, &self.prompt, &self.tool, &self.ends);
        let thoughts = false;
        let request = Request { model, effort, prompt, tool, items, ends, session, thoughts, spent, lull };
        let provider = self.accounts.provider(&self.model);
        let auth = self.accounts.auth(&*provider).await?;
        provider.send(&auth, request, on).await
    }
}
