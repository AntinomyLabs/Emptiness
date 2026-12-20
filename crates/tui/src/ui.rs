//! The terminal while the program has it: raw mode, the keys, and when to draw.

use std::io::{self, Stdout, Write};
use std::pin::Pin;
use std::time::Instant;

use crossterm::event::{self, EventStream};
use crossterm::{execute, terminal};
use emptiness_core::{Agent, Answer, Aside, Cancel};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;

use crate::app::{Action, App, Unfolded};
use crate::graphics::Graphics;
use crate::host::Feed;
use crate::screen::Screen;
use crate::theme::{self, Theme};
use crate::{clipboard, settings, window};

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

pub struct Ui {
    pub app: App<Stdout>,
    /// The person asked to leave while something was under way.
    pub leaving: bool,
    /// Whom to ask something on the side while the agent is at work, and the answers on their way.
    pub aside: Option<Aside>,
    asides: FuturesUnordered<Pin<Box<dyn Future<Output = Answer>>>>,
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
            aside: None,
            asides: FuturesUnordered::new(),
            beside: FuturesUnordered::new(),
            title: String::new(),
            keys: None,
        })
    }

    /// Waits until the person wants something, or there is `news` for the model.
    pub async fn next_action(&mut self, news: impl Future<Output = String>) -> io::Result<Action> {
        let mut news = std::pin::pin!(news);
        loop {
            let due = self.draw()?;
            tokio::select! {
                event = next(&mut self.keys) => {
                    let Some(event) = event? else { return Ok(Action::Quit) };
                    if let Some(action) = self.handle(event)? {
                        return Ok(action);
                    }
                }
                Some(answer) = self.asides.next() => self.app.answer_aside(answer),
                Some(news) = self.beside.next() => news(&mut self.app),
                text = &mut news => return Ok(Action::Send(text)),
                _ = sleep_until(due) => {}
            }
        }
    }

    /// Keeps the screen and the keys going until `work` is done.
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
                        Some(Action::Command("/btw", question)) => {
                            let aside = self.aside.clone();
                            aside.into_iter().for_each(|aside| self.ask_aside(aside, &question));
                        }
                        _ => {}
                    }
                }
                Some(event) = feed.events.recv() => {
                    self.app.handle_event(event);
                    self.catch_up(feed);
                }
                Some(question) = feed.questions.recv() => self.app.ask(question),
                Some(answer) = self.asides.next() => self.app.answer_aside(answer),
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

    /// Asks something on the side. The answer is shown when it is there, whatever goes on until then.
    pub fn ask_aside(&mut self, aside: Aside, question: &str) {
        self.app.asked.push(question.into());
        self.asides.push(Box::pin(aside.ask(question.into())));
    }

    fn handle(&mut self, event: event::Event) -> io::Result<Option<Action>> {
        let before = self.app.unfolded;
        let action = self.app.handle_terminal(event)?;
        if self.app.unfolded != before {
            self.app.unfolded.save();
        }
        if let Some(text) = self.app.marked.take() {
            self.app.say_copied(&text, clipboard::copy(&text));
        }
        Ok(action)
    }

    /// Leaves the terminal to something else until that is done.
    pub fn release<T>(&mut self, work: impl FnOnce() -> T) -> io::Result<T> {
        self.app.screen.clear()?;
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

async fn sleep_until(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due.into()).await,
        None => std::future::pending().await,
    }
}
