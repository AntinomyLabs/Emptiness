//! How fast the model writes: the tokens of its replies, by the time from the first piece of each to its end.

use std::time::Duration;

use crate::line::{Ink, Line};

/// In tokens a second. No model is faster: what seems to be was written before its first piece came.
const FASTEST: f64 = 3000.0;

/// Of the replies in a turn, and of the last one.
#[derive(Default)]
pub(super) struct Speed {
    all: (u64, Duration),
    last: (u64, Duration),
}

impl Speed {
    /// A reply is over. `written` is the time since its first piece, if that says how long it was written, and `whole`
    /// the time since it was asked for.
    pub(super) fn count(&mut self, tokens: u64, written: Option<Duration>, whole: Duration) {
        let is_possible = |time: &Duration| tokens as f64 <= time.as_secs_f64() * FASTEST;
        let time = written.filter(is_possible).or(Some(whole).filter(is_possible));
        if let Some(time) = time.filter(|_| tokens > 0) {
            self.last = (tokens, time);
            self.all = (self.all.0 + tokens, self.all.1 + time);
        }
    }

    pub(super) fn of_last(&self) -> Option<Line> {
        shown(self.last)
    }

    pub(super) fn of_all(&self) -> Option<Line> {
        shown(self.all)
    }
}

fn shown((tokens, time): (u64, Duration)) -> Option<Line> {
    (tokens > 0).then(|| Line::of(format!("{:.0} TOK/S", tokens as f64 / time.as_secs_f64()), Ink::Dim))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_measured_while_the_model_writes() {
        let text = |line: Option<Line>| line.map(|line| line.text()).unwrap_or_default();
        let seconds = Duration::from_secs;
        let mut speed = Speed::default();
        assert_eq!((text(speed.of_last()), text(speed.of_all())), (String::new(), String::new()));
        speed.count(600, Some(seconds(3)), seconds(5));
        speed.count(100, Some(seconds(1)), seconds(9));
        assert_eq!((text(speed.of_last()), text(speed.of_all())), ("100 TOK/S".into(), "175 TOK/S".into()));
        // Thoughts that are not shown, or a reply that came all at once: only the whole time says something.
        speed.count(900, None, seconds(10));
        assert_eq!(text(speed.of_last()), "90 TOK/S");
        speed.count(900, Some(Duration::from_millis(1)), seconds(9));
        assert_eq!(text(speed.of_last()), "100 TOK/S");
        // Events that were heard late say nothing at all.
        speed.count(900, Some(Duration::ZERO), Duration::ZERO);
        speed.count(0, Some(seconds(1)), seconds(1));
        assert_eq!((text(speed.of_last()), text(speed.of_all())), ("100 TOK/S".into(), "109 TOK/S".into()));
    }
}
