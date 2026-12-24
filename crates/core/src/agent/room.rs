//! How large the context may get. The model hears it in time and decides itself what it still needs. If it goes on all
//! the same, old outputs are taken out for it, and shortly before the window is full it writes a summary to go on with,
//! so that the work does not end there.

use std::io;

use super::{Agent, By, grouped};
use crate::journal::Record;
use crate::shorten::is_same_command;

/// In tokens, for a window of a million. Twice as much would fit, but by then a context is mostly what was needed once,
/// and all of it is paid for in every round. The model is asked at half of this, before OpenAI takes twice as much for
/// each token, which begins at 272,000.
const LIMIT: u64 = 512_000;
const LARGE_WINDOW: u64 = 1_000_000;

impl Agent {
    /// From here on old outputs go. In a smaller window it is as much of it as in a large one.
    fn limit(&self) -> u64 {
        let usual = LIMIT * self.model.window.min(LARGE_WINDOW) / LARGE_WINDOW;
        self.settings.context_limit.unwrap_or(usual).min(self.last_limit()).max(1)
    }

    /// From here on a summary takes the place of the rest. What is left of the window is for the summary, for replies and
    /// for what comes before the next look.
    fn last_limit(&self) -> u64 {
        self.model.window / 10 * 9
    }

    /// Asks the model whether all of its context is still useful, once it is half as large as it may get, and again
    /// whenever it has grown by a quarter of that.
    pub(super) fn note_size(&mut self) {
        let (context, limit) = (self.meta.told.context, self.limit());
        self.asked_at = self.asked_at.min(context);
        if context < limit / 2 {
            (self.asked_at, self.full_at) = (0, 0);
        } else if self.asked_at == 0 || context >= self.asked_at + limit / 4 {
            self.asked_at = context;
            self.note(&format!(
                "your context has grown to {} tokens. Is all of it still useful? When this step of the work is done, \
                 shorten transcript.json by one large edit to what you will still need. At {} tokens old outputs, long \
                 commands and thoughts are taken out by rule.",
                grouped(context),
                grouped(limit)
            ));
        }
    }

    /// After a pause nothing is in the cache any more, so the next request pays for all of the context, whatever becomes of
    /// it. That is the time to take old outputs out of a large one.
    pub(super) fn tidy_after_pause(&mut self) -> io::Result<()> {
        if self.meta.told.context >= self.limit() / 2 {
            self.shorten(false)?;
        }
        Ok(())
    }

    /// Shortens the context once it is as large as it may get. If little could go, not again before it has grown.
    pub(super) async fn make_room(&mut self) -> io::Result<()> {
        let (context, limit) = (self.meta.told.context, self.limit());
        if context < limit.max(self.full_at) {
            return Ok(());
        }
        let full = context >= self.last_limit();
        if full && self.summarize(limit / 4, None).await?.is_ok() {
            self.full_at = self.meta.told.context + limit / 4;
        } else if !self.cancel.is_cancelled() {
            self.shorten(full)?;
        }
        Ok(())
    }

    /// Takes what can be found again out of the context, and with `rounds` old commands altogether if that is too
    /// little. Says whether there was anything.
    pub(super) fn shorten(&mut self, rounds: bool) -> io::Result<bool> {
        let (context, limit) = (self.meta.told.context.max(1), self.limit());
        let records = self.journal.read();
        // One call can have two: that of its command, and that of another which it waited for first. The command is
        // compared as well, as not every server gives each call a name of its own.
        let files = |call: &str, command: &str| {
            let ran = records.iter().filter_map(|record| match record {
                Record::Command(ran) if ran.call == call && !call.is_empty() => Some(ran),
                _ => None,
            });
            let ran = ran.filter(|ran| is_same_command(command, &ran.command) || ran.command.starts_with("wait "));
            ran.filter_map(|ran| ran.output.clone()).collect()
        };
        let gone = self.transcript.shorten((limit as f64 / context as f64).min(1.0), rounds, files)?;
        if let Some(gone) = gone {
            self.adopt_edit(By::Rule(gone))?;
        }
        let next = self.meta.told.context + limit / 4;
        self.full_at = if rounds { next } else { next.min(self.last_limit()) };
        Ok(gone.is_some())
    }
}
