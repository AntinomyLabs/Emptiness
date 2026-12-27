//! Questions to the person, from wherever one comes up: a command that needs more than the sandbox gives, a sign-in.
//! Who puts them, and how, is the interface's business.

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

#[derive(Debug)]
pub struct Question {
    pub title: String,
    pub text: String,
    /// A command the question is about. It has to be shown whole.
    pub command: Option<String>,
    /// A page to open in the person's browser. It is answered there, or with a line of text as if there were no choices.
    pub link: Option<String>,
    /// A key and what it stands for. Without any, the answer is a line of text that must not be shown.
    pub choices: Vec<(char, String)>,
    /// Dropping it counts as no answer.
    pub answer: oneshot::Sender<String>,
}

/// Someone who can be asked, or nobody.
#[derive(Debug, Clone, Default)]
pub struct Person(Option<UnboundedSender<Question>>);

impl Person {
    pub fn at(questions: UnboundedSender<Question>) -> Self {
        Self(Some(questions))
    }

    pub fn is_there(&self) -> bool {
        self.0.is_some()
    }

    pub async fn choose(
        &self,
        title: &str,
        text: &str,
        command: Option<&str>,
        choices: &[(char, &str)],
    ) -> Option<char> {
        let choices = choices.iter().map(|c| (c.0, c.1.to_string())).collect();
        self.ask(title, text, command, None, choices).await?.chars().next()
    }

    pub async fn secret(&self, title: &str, text: &str) -> Option<String> {
        let line = self.ask(title, text, None, None, Vec::new()).await?;
        Some(line.trim().to_string()).filter(|l| !l.is_empty())
    }

    /// Sends the person to a page. Returns what they bring back from there. Usually the page answers itself, and then
    /// whoever asked stops waiting for this.
    pub async fn open(&self, title: &str, text: &str, link: &str) -> Option<String> {
        self.ask(title, text, None, Some(link), Vec::new()).await
    }

    async fn ask(
        &self,
        title: &str,
        text: &str,
        command: Option<&str>,
        link: Option<&str>,
        choices: Vec<(char, String)>,
    ) -> Option<String> {
        let (answer, answered) = oneshot::channel();
        let (title, text) = (title.to_string(), text.to_string());
        let (command, link) = (command.map(str::to_string), link.map(str::to_string));
        self.0.as_ref()?.send(Question { title, text, command, link, choices, answer }).ok()?;
        answered.await.ok()
    }
}
