//! Where things stand, in a sentence or two, for someone who was away. The model is asked on the side, so nothing of it
//! stays in the context.

use std::io::Stdout;

use emptiness_core::Aside;

use crate::app::App;
use crate::settings;
use crate::ui::Ui;

const REQUEST: &str = "The person has been away and is coming back. Remind them where things stand, in the language they \
                       write in: what they want in the end, how far that is, and the one thing to do next. One or two \
                       plain sentences, 40 words at most, without Markdown. Leave out how things work inside.";

/// Whether it comes by itself.
pub fn is_on() -> bool {
    settings::get("recap").as_deref() != Some("off")
}

pub fn turn(on: bool) {
    settings::set("recap", if on { "on" } else { "off" });
}

/// Asks for one. `wanted` by the person, or because nobody has been there for a while.
pub fn ask(ui: &mut Ui, aside: Aside, wanted: bool) {
    let asked = ui.app.recap_begins(wanted);
    ui.beside(async move {
        let answer = aside.ask(REQUEST.into()).await;
        move |app: &mut App<Stdout>| app.print_recap(&answer, &asked)
    });
}
