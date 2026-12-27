//! The terminal while the program has it: raw mode, the keys, and when to draw.

use std::io::{self, Stdout, Write};
use std::pin::Pin;
use std::time::Instant;

use crossterm::event::{self, EventStream};
use crossterm::{execute, terminal};
use emptiness_core::{Agent, Answer, Aside, Cancel, Mode, Person, Progress, Question};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::app::{Action, App, Unfolded};
use crate::graphics::Graphics;
use crate::host::Feed;
use crate::screen::Screen;
use crate::theme::{self, Theme};
use crate::{browser, clipboard, recap, settings, window};

/// The terminal in raw mode, and back as it was when this goes away.
pub struct Raw;

impl Raw {
    pub fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        execute!(io::stdout(), event::EnableBracketedPaste, event::EnableFocusChange)?;
        io::stdout().write_all(b"\x1b[22;2t")?; // keeps the title
        window::tell_keys_apart(&mut io::stdout(), true)?;
        io::stdout().flush()?;
        Ok(Self)
    }

    pub fn leave() {
        window::close();
        let _ = window::tell_keys_apart(&mut io::stdout(), false);
        let _ = execute!(io::stdout(), event::DisableBracketedPaste, event::DisableFocusChange);
        // The title as it was, or none where the terminal has not kept it.
        let _ = io::stdout().write_all(b"\x1b]2;\x07\x1b[23;2t\x1b[?25h");
        let _ = terminal::disable_raw_mode();
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        Self::leave();
    }
}

/// What to change on the screen once some work is done.
type News = Box<dyn FnOnce(&mut App<Stdout>)>;

/// An answer on its way to the talk on the side, how it comes about, and what the person has to say to that.
struct Asking {
    answer: Pin<Box<dyn Future<Output = Answer>>>,
    progress: UnboundedReceiver<Progress>,
    questions: UnboundedReceiver<Question>,
}

enum Heard {
    Progress(Progress),
    Question(Question),
    All(Answer),
}

pub struct Ui {
    pub app: App<Stdout>,
    /// The person asked to leave while something was under way.
    pub leaving: bool,
    /// Whom to ask something on the side, also while the agent is at work.
    pub aside: Aside,
    /// What held the commands before `/yolo`.
    pub before_yolo: Mode,
    /// Whether to say where things stand when nobody is there for a while.
    pub recaps: bool,
    asking: Option<Asking>,
    /// Other work beside the conversation.
    beside: FuturesUnordered<Pin<Box<dyn Future<Output = News>>>>,
    /// The title the terminal has now.
    title: String,
    /// `None` while something else has the terminal: two readers would take keys from each other.
    keys: Option<EventStream>,
}

impl Ui {
    pub fn new(agent: &Agent) -> io::Result<Self> {
        let (width, height) = terminal::size().map(|(w, h)| (w as usize, h as usize))?;
        let answer = theme::ask();
        let mut screen = Screen::new(io::stdout(), Theme::detect(&answer), width);
        screen.graphics = Graphics::detect(&answer);
        let mut app = App::new(screen, (width, height), agent);
        app.unfolded = Unfolded::saved();
        if settings::get("mouse").as_deref() == Some("on") {
            app.take_mouse();
        }
        Ok(Self {
            app,
            leaving: false,
            aside: agent.on_the_side(),
            before_yolo: Mode::Workspace,
            recaps: recap::is_on(),
            asking: None,
            beside: FuturesUnordered::new(),
            title: String::new(),
            keys: None,
        })
    }

    /// Waits until the person wants something, or there is `news` for the model. If nobody is there for a while, it says
    /// where things stand.
    pub async fn next_action(&mut self, news: impl Future<Output = String>) -> io::Result<Action> {
        let mut news = std::pin::pin!(news);
        loop {
            let due = self.draw()?;
            let recap = self.app.recap_due().filter(|_| self.recaps);
            tokio::select! {
                event = next(&mut self.keys) => {
                    let Some(event) = event? else { return Ok(Action::Quit) };
                    if let Some(action) = self.handle(event)? {
                        return Ok(action);
                    }
                }
                heard = hear(&mut self.asking) => self.tell(heard),
                Some(news) = self.beside.next() => news(&mut self.app),
                text = &mut news => return Ok(Action::Send(text)),
                _ = sleep_until(recap) => {
                    // The computer may have slept until now.
                    if self.app.recap_due().is_some() {
                        recap::ask(self, self.aside.clone(), false);
                    }
                }
                _ = sleep_until(due) => {}
            }
        }
    }

    /// Keeps the screen and the keys going until `work` is done. The app has to know that something is under way: then it
    /// lets no action through that would be lost here.
    pub async fn drive<T>(&mut self, feed: &mut Feed, cancel: &Cancel, work: impl Future<Output = T>) -> io::Result<T> {
        let mut work = std::pin::pin!(work);
        let done = loop {
            let due = self.draw()?;
            tokio::select! {
                biased;
                event = next(&mut self.keys) => {
                    let Some(event) = event? else {
                        self.leave(cancel);
                        continue;
                    };
                    match self.handle(event)? {
                        Some(Action::Quit) => self.leave(cancel),
                        Some(Action::Command("/btw", question)) => self.ask_beside(self.aside.clone(), &question),
                        _ => {}
                    }
                }
                Some(event) = feed.events.recv() => {
                    self.app.handle_event(event);
                    self.catch_up(feed);
                }
                Some(question) = feed.questions.recv() => {
                    self.app.ask(question);
                    self.open_page();
                }
                heard = hear(&mut self.asking) => self.tell(heard),
                Some(news) = self.beside.next() => news(&mut self.app),
                done = &mut work => break done,
                _ = sleep_until(due) => {}
            }
        };
        self.catch_up(feed);
        Ok(done)
    }

    fn leave(&mut self, cancel: &Cancel) {
        self.leaving = true;
        cancel.cancel();
    }

    /// Does something without anybody having to wait for it. Its result is what to change on the screen then.
    pub fn beside<F: FnOnce(&mut App<Stdout>) + 'static>(&mut self, work: impl Future<Output = F> + 'static) {
        self.beside.push(Box::pin(async { Box::new(work.await) as News }));
    }

    /// Asks something in the talk on the side. An answer that somebody still waited for in another one is given up.
    pub fn ask_beside(&mut self, aside: Aside, question: &str) {
        let before = self.app.ask_beside(question);
        let ((send, progress), (asks, questions)) = (unbounded_channel(), unbounded_channel());
        let answer = aside.go_on(before, question.into(), Person::at(asks), move |heard| drop(send.send(heard)));
        self.asking = Some(Asking { answer: Box::pin(answer), progress, questions });
    }

    fn tell(&mut self, heard: Heard) {
        match heard {
            Heard::Progress(progress) => self.app.hear_beside(progress),
            Heard::Question(question) => self.app.ask_in_side(question),
            Heard::All(answer) => {
                self.asking = None;
                self.app.end_beside(answer);
            }
        }
        self.give_up_beside();
    }

    /// Ends what is under way on the side if nobody waits for it any more.
    fn give_up_beside(&mut self) {
        if !self.app.awaits_beside() {
            self.asking = None;
        }
    }

    fn handle(&mut self, event: event::Event) -> io::Result<Option<Action>> {
        let before = self.app.unfolded;
        let action = self.app.handle_terminal(event)?;
        self.give_up_beside();
        if action.as_ref().is_some_and(|action| !matches!(action, Action::Command("/btw", _))) {
            self.app.show_end();
        }
        if self.app.unfolded != before {
            self.app.unfolded.save();
        }
        if let Some(text) = self.app.marked.take() {
            self.app.say_copied(&text, clipboard::copy(&text));
        }
        self.open_page();
        Ok(action)
    }

    fn open_page(&mut self) {
        if let Some(page) = self.app.page.take()
            && !browser::open(&page)
        {
            self.app.explain(&format!("Open this page in your browser:\n{page}"));
        }
    }

    /// Leaves the terminal to something else until that is done.
    pub fn release<T>(&mut self, work: impl FnOnce() -> T) -> io::Result<T> {
        self.app.step_aside()?;
        self.keys = None;
        self.title.clear();
        Raw::leave();
        let done = work();
        std::mem::forget(Raw::enter()?);
        // It may have another size now.
        let (width, height) = terminal::size()?;
        self.app.handle_terminal(event::Event::Resize(width, height))?;
        Ok(done)
    }

    fn catch_up(&mut self, feed: &mut Feed) {
        while let Ok(event) = feed.events.try_recv() {
            self.app.handle_event(event);
        }
    }

    /// Draws if it is time to. Returns when it is time again.
    fn draw(&mut self) -> io::Result<Option<Instant>> {
        if self.app.next_draw().is_some_and(|due| due <= Instant::now()) {
            self.app.draw()?;
            let title = self.app.title();
            if title != self.title {
                write!(io::stdout(), "\x1b]2;{title}\x07")?;
                io::stdout().flush()?;
                self.title = title;
            }
        }
        Ok(self.app.next_draw())
    }
}

/// The next key, paste or change of size. `None` when the terminal is gone.
async fn next(keys: &mut Option<EventStream>) -> io::Result<Option<event::Event>> {
    keys.get_or_insert_with(EventStream::new).next().await.transpose()
}

/// The next piece of an answer on its way, or all of it once it is there.
async fn hear(asking: &mut Option<Asking>) -> Heard {
    let Some(Asking { answer, progress, questions }) = asking else { return std::future::pending().await };
    tokio::select! {
        biased;
        Some(progress) = progress.recv() => Heard::Progress(progress),
        Some(question) = questions.recv() => Heard::Question(question),
        answer = answer => Heard::All(answer),
    }
}

async fn sleep_until(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due.into()).await,
        None => std::future::pending().await,
    }
}
