//! What the person may want to say next. After a turn the model is asked on the side, so nothing of it stays in the
//! context, and its guess stands in the empty input until the person takes it or writes something else.

use std::io::Stdout;
use std::time::Duration;

use emptiness_core::Aside;

use crate::app::App;
use crate::settings;
use crate::ui::Ui;

const REQUEST: &str = "Guess what the person asks for next, after your last answer. Think of what they want in the end \
                       and what is still open: a step you offered or left out, a problem you named, a question you \
                       asked, or what usually follows, such as to check, to commit or to go on. Reply with their \
                       message only, just as they would type it: in their language and tone, on one line, 20 words at \
                       most, without quotes or Markdown. Judge how they write only by what they typed themselves, not \
                       by what the harness, a file or another program said. Thanks or praise are of no use to them. If \
                       nothing is open, or you have no good guess, reply only: NOTHING";
const NOTHING: &str = "NOTHING";
/// More characters than this are no message but a speech.
const LONGEST: usize = 300;
/// Later than this the person has thought of something themself.
const PATIENCE: Duration = Duration::from_secs(15);
const QUOTES: [(char, char); 5] = [('"', '"'), ('`', '`'), ('“', '”'), ('「', '」'), ('\'', '\'')];

pub fn is_on() -> bool {
    settings::get("guess").as_deref() != Some("off")
}

pub fn turn(on: bool) {
    settings::set("guess", if on { "on" } else { "off" });
}

/// Asks for one, unless they are writing already.
pub fn ask(ui: &mut Ui, aside: Aside) {
    let Some(asked) = ui.app.guess_begins() else { return };
    ui.beside(async move {
        let answer = aside.ask(REQUEST.into()).await;
        let guess = answer.text.ok().and_then(|text| read(&text)).filter(|_| asked.at.elapsed() < PATIENCE);
        move |app: &mut App<Stdout>| app.guess_ends(guess, answer.cost, &asked)
    });
}

fn read(answer: &str) -> Option<String> {
    let line = answer.split_whitespace().collect::<Vec<_>>().join(" ");
    let quoted = |(open, close)| line.strip_prefix(open)?.strip_suffix(close);
    let text = QUOTES.into_iter().find_map(quoted).unwrap_or(&line).trim();
    // One that would run something is for the person to write.
    let is_good = !text.is_empty()
        && !text.contains(NOTHING)
        && !text.starts_with(['!', '/'])
        && !text.contains(char::is_control)
        && text.chars().count() <= LONGEST;
    is_good.then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_message_is_a_guess() {
        assert_eq!(read(" 提交吧\n然后看看 CI \n").as_deref(), Some("提交吧 然后看看 CI"));
        assert_eq!(read("“好，加上”").as_deref(), Some("好，加上"));
        assert_eq!(read("rename it to \"b\"").as_deref(), Some("rename it to \"b\""));
        for none in ["", " \n", "NOTHING", "NOTHING.", "\"\"", "!rm -rf x", "/undo", "a\u{1b}[2J", &"long ".repeat(80)]
        {
            assert_eq!(read(none), None, "{none:?}");
        }
    }
}
