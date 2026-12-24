//! What a question on the side can find out by itself: with commands that only read, and with searches. They run beside
//! those of the work, and share nothing with them but the files they look at.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

use super::aside::{Look, Progress};
use super::commands::{SAID_NO, SEARCHES, SENT_TO, TO_SEARCH, looks_blocked, result, with_pictures, with_programs};
use super::{Agent, HARNESS};
use crate::ask::Person;
use crate::bash;
use crate::picture;
use crate::programs;
use crate::provider::Call;
use crate::sandbox::{Sandbox, Search};
use crate::search::{self, Searches};

/// How long one of the commands may take, in seconds. A search that is one too many is put again for 30.
const LONGEST: u64 = 45;
/// How often it can look something up for one question.
pub(super) const LOOKS: usize = 8;
/// Where the commands have their files, in the folder of the session. Those of the work cannot write there: with a link in
/// this place they would open another one to these.
const FOLDER: &str = "outputs/side";

const NO_MORE: &str = "[not run: on the side no command gets more access, and none is waited for or stopped]";
const ONLY_READS: &str = "\n[commands only read here. What needs more has to wait for your work]";

#[derive(Clone)]
pub(super) struct Reader {
    sandbox: Sandbox,
    searches: Searches,
    /// The person has allowed searches, in the work or here.
    searching: Arc<AtomicBool>,
    person: Person,
    home: PathBuf,
    cwd: PathBuf,
    dir: PathBuf,
    /// How many commands there were.
    count: usize,
}

impl Agent {
    pub(super) fn reader(&self) -> Reader {
        Reader {
            sandbox: self.sandbox.for_looking(),
            searches: self.searches.clone(),
            searching: self.searching.clone(),
            person: Person::default(),
            home: self.session.home().to_path_buf(),
            cwd: self.session.cwd.clone(),
            dir: self.session.dir.join(FOLDER),
            count: 0,
        }
    }
}

impl Reader {
    /// One for a question of this person, with an empty folder. `None` where no sandbox holds its commands.
    pub fn ready(&self, person: Person) -> Option<Self> {
        let _ = fs::remove_dir_all(&self.dir);
        let is_ready = Sandbox::supported() && fs::create_dir_all(self.dir.join("outputs")).is_ok();
        is_ready.then(|| Self { person, ..self.clone() })
    }

    /// What the model is told about it, before the first question.
    pub fn note(&self) -> String {
        let network = self.sandbox.describe_network();
        let search = if self.sandbox.search == Search::Off { "" } else { " search works here too." };
        let session = self.dir.ancestors().nth(2).unwrap_or(&self.dir).display();
        format!(
            "{HARNESS}a question on the side. You go on with your work at the same time: what you were asked before this, you \
             are doing there, or have done. Do none of it here, not even a part that seems to be missing. Answer only what \
             is asked below, briefly, from what you know. Where that is not enough, look it up first, {LOOKS} times at most: \
             commands run here too, but they only read, whatever they may do otherwise. They write nothing outside $TMPDIR, \
             end after {LONGEST} seconds and get no more access. {network}{search} $EMPTINESS_SESSION is an empty folder \
             here: what your context places in it is in {session}. If you are asked for a change, say that it has to be \
             asked for in the work. Nothing of this will be in your context. Other questions may follow."
        )
    }

    /// Runs the calls in order, and returns what the model reads about them.
    pub async fn run(&mut self, calls: &[Call], on: &mut dyn FnMut(Progress)) -> Value {
        let mut results = Vec::new();
        for call in calls {
            let done = match &call.input {
                Ok(input) => self.look(input, on).await,
                Err(why) => Err(why.clone()),
            };
            let failed = done.is_err();
            results.push(result(call, done.unwrap_or_else(Value::from), failed));
        }
        results.into()
    }

    /// Runs one command, or says why not.
    async fn look(&mut self, input: &bash::Input, on: &mut dyn FnMut(Progress)) -> Result<Value, String> {
        if input.wait.is_some() || !input.stop.is_empty() || input.access.is_some_and(|a| self.sandbox.lacks(a)) {
            return Err(NO_MORE.into());
        }
        self.ask_to_search(&input.command).await?;
        let (command, description) = (input.command.clone(), input.description.clone());
        on(Progress::Look(Look { command, description }));

        self.count += 1;
        let output = self.dir.join("outputs").join(format!("{}.txt", self.count));
        let images = self.dir.join(picture::FOLDER);
        let had = picture::in_folder(&images);
        let path = self.sandbox.path_for(None);
        let line = with_programs(&self.home, &path.to_string_lossy(), &input.command);
        let not_started = |e: io::Error| format!("[not run: bash could not be started: {e}]");
        let mut command = self.sandbox.command(&line, None, &self.dir).map_err(not_started)?;
        command.current_dir(&self.cwd).env("EMPTINESS_SESSION", &self.dir).env("PATH", path);
        let running = bash::run_within(command, input.timeout_s.unwrap_or(LONGEST).min(LONGEST), &output);
        let refused = self.sandbox.no_search(None);
        let mut out = self.searches.during(&self.dir, refused, running).await.map_err(not_started)?;
        if out.failed() && looks_blocked(&out.text) {
            out.text += ONLY_READS;
        }
        let pictures = picture::added(&out.text, &images, &had);
        Ok(with_pictures(out.text, &pictures))
    }

    /// The first search of a session. What it asks for leaves this computer.
    async fn ask_to_search(&mut self, command: &str) -> Result<(), String> {
        if self.sandbox.asks_to_search() && !self.searching.load(Ordering::Relaxed) {
            if !programs::starts(command, search::NAME) {
                return Ok(());
            }
            if self.person.choose(SEARCHES, SENT_TO, Some(command), &TO_SEARCH).await != Some('y') {
                return Err(SAID_NO.into());
            }
            self.searching.store(true, Ordering::Relaxed);
        }
        if self.sandbox.search == Search::Ask {
            self.sandbox.search = Search::On;
        }
        Ok(())
    }
}
