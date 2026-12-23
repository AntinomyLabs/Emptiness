use crossterm::event::{Event as Terminal, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use emptiness_core::changes::{Change, Kind};
use emptiness_core::{Access, Edit, Finished, Meter, Miss, Question, Record, Remedy};

use super::question::TYPING_GUARD;
use super::*;
use crate::commands::COMMANDS;
use crate::graphics::Graphics;
use crate::menu::Item;
use crate::theme::Theme;
use emptiness_core::provider::Usage;
use emptiness_core::{Accounts, Mode, Model, Sandbox, Session, picture};

struct Rig {
    app: App<Vec<u8>>,
    term: vt100::Parser,
}

fn rig(name: &str, rows: u16, cols: u16) -> Rig {
    let dir = std::env::temp_dir().join(format!("emptiness-app-{name}-{}", std::process::id()));
    let session = Session::create(&dir, &dir).unwrap();
    let events = tokio::sync::mpsc::unbounded_channel().0;
    let sandbox = Sandbox::new(Mode::Workspace, &dir, &dir);
    let accounts = Accounts::with(&dir, emptiness_core::provider::all());
    let agent = Agent::new(accounts, session, Model::find("opus").unwrap(), "high", sandbox, events).unwrap();
    let screen = Screen::new(Vec::new(), Theme::dark(), cols as usize);
    let app = App::new(screen, (cols as usize, rows as usize), &agent);
    Rig { app, term: vt100::Parser::new(rows.try_into().unwrap(), cols.try_into().unwrap(), 1000) }
}

impl Rig {
    fn draw(&mut self) -> usize {
        self.app.draw().unwrap();
        let bytes = std::mem::take(&mut self.app.screen.out);
        self.term.process(&bytes);
        bytes.len()
    }
    fn shown(&mut self) -> Vec<String> {
        self.draw();
        self.term.screen().contents().lines().map(|l| l.trim_end().to_string()).collect()
    }
    fn press(&mut self, code: KeyCode) -> Option<Action> {
        self.app.handle_terminal(Terminal::Key(code.into())).unwrap()
    }
    /// Key by key. `write` pastes it.
    fn enter(&mut self, text: &str) {
        text.chars().for_each(|c| drop(self.press(KeyCode::Char(c))));
    }
    fn write(&mut self, text: &str) {
        self.app.handle_terminal(Terminal::Paste(text.into())).unwrap();
    }
    fn command(&mut self, ok: bool, last: &[&str]) {
        let (command, description) = ("cargo test\necho done".to_string(), "Run the tests".to_string());
        self.app.handle_event(Event::Started { command, description, output: "/nonexistent".into() });
        let last = last.iter().map(|l| l.to_string()).collect();
        self.app.handle_event(Event::Finished(Finished { last, ..finished(ok) }));
    }
}

fn finished(ok: bool) -> Finished {
    Finished {
        command: "cargo test\necho done".into(),
        description: "Run the tests".into(),
        result: if ok { "exit 0" } else { "exit 101" }.into(),
        ok,
        seconds: 1.234,
        ..Finished::default()
    }
}

#[test]
fn the_mouse_scrolls_marks_and_clicks() {
    use crossterm::event::{MouseButton::Left, MouseEvent, MouseEventKind as Mouse};
    let mut r = rig("mouse", 14, 60);
    r.app.notice("before", "It stays in the terminal.");
    r.draw();
    r.app.screen.clear().unwrap();
    r.app.take_mouse();
    r.app.begin_turn("run the tests");
    for _ in 0..4 {
        r.command(true, &["12 passed"]);
    }
    r.app.handle_event(Event::Text("All green.".into()));
    r.app.end_turn(End::Done);
    let shown = r.shown();
    assert!(r.term.screen().alternate_screen());
    assert!(shown[13].contains("WORKSPACE") && !shown.join("\n").contains("YOU"));
    let mouse = |r: &mut Rig, kind, row, column| {
        let event = MouseEvent { kind, row, column, modifiers: KeyModifiers::NONE };
        r.app.handle_terminal(Terminal::Mouse(event)).unwrap();
    };

    let answer = shown.iter().position(|l| l == "All green.").unwrap() as u16;
    mouse(&mut r, Mouse::Down(Left), answer, 0);
    mouse(&mut r, Mouse::Drag(Left), answer, 30);
    mouse(&mut r, Mouse::Up(Left), answer, 30);
    assert_eq!(r.app.marked.take().as_deref(), Some("All green."));
    r.app.say_copied("All green.", Ok(()));
    assert_eq!(r.shown()[13], "  Copied 10 characters");

    for _ in 0..5 {
        mouse(&mut r, Mouse::ScrollUp, 3, 3);
    }
    assert!(r.shown().iter().any(|l| l.starts_with("■ YOU")));
    let command = r.shown().iter().position(|l| l.contains("cargo test")).unwrap() as u16;
    mouse(&mut r, Mouse::Down(Left), command, 5);
    mouse(&mut r, Mouse::Up(Left), command, 5);
    assert!(!r.app.unfolded.commands, "that line names no key");
    r.write("x");
    r.press(KeyCode::Backspace);
    assert!(r.shown()[12].starts_with("› Describe"), "a key goes back to the input");

    r.app.give_mouse_back().unwrap();
    let shown = r.shown();
    assert!(!r.term.screen().alternate_screen());
    assert!(shown.iter().any(|l| l == "All green.") && shown[13].contains("WORKSPACE"));
    r.term.screen_mut().set_scrollback(1000);
    assert!(r.term.screen().contents().contains("It stays in the terminal."));
}

#[test]
fn a_turn_from_start_to_end() {
    let mut r = rig("turn", 24, 60);
    r.app.begin_turn("修一下测试");
    r.app.handle_event(Event::Thinking);
    assert_eq!(
        r.shown(),
        [
            &"─".repeat(60),
            "■ YOU                                                   (01)",
            "  修一下测试",
            "",
            "■ THINKING                                    0S   (ESC) STOP",
            "",
            &"─".repeat(60),
            "› Add a message while it works",
            "  CLAUDE-OPUS-5-6 / HIGH   WORKSPACE          0 / 1M   $0.00"
        ]
        .map(|s| s.replace("                                    0S", "                                   0S"))
    );
    r.app.handle_event(Event::Update("Looking at the tests.".into()));
    r.command(false, &["test x ... FAILED"]);
    r.command(true, &[]);
    let edit = Edit {
        first_changed: 2,
        messages_before: 30,
        messages_after: 8,
        tokens_before: 48_200,
        tokens_after: 12_100,
        tokens_resent: 0,
        forced: false,
        summary: None,
        thinking_dropped: 2,
        removed: vec!["message: never touch the lock file".into(), "output: 1 2 3".into()],
    };
    r.app.handle_event(Event::Edited { edit, by_person: false });
    r.app.handle_event(Event::Text("All **green**.\n\nSecond".into()));
    r.app.handle_event(Event::Text(" part.".into()));
    r.app.end_turn(End::Done);
    let shown = r.shown();
    assert_eq!(
        shown[3..19],
        [
            "",
            "Looking at the tests.",
            "",
            "↳ Run the tests                               EXIT 101  1.2S",
            "  cargo test  +1 LINES",
            "  test x ... FAILED",
            "↳ Run the tests                                 EXIT 0  1.2S",
            "  cargo test  +1 LINES",
            "",
            "○ EMPTIED  48.2K → 12.1K  30 → 8 MESSAGES               −75%",
            "  − YOU SAID  never touch the lock file",
            "",
            "All green.",
            "",
            "Second part.",
            "",
        ]
    );
    assert_eq!(shown.len(), 22, "{shown:#?}");
}

#[test]
fn a_long_answer_never_outgrows_the_screen() {
    let mut r = rig("long", 10, 40);
    r.app.begin_turn("go");
    for i in 0..200 {
        r.app.handle_event(Event::Text(format!("word{i} ")));
        r.draw();
        let last = r.term.screen().contents().lines().last().unwrap_or_default().to_string();
        assert!(last.contains("CLAUDE-OPUS"), "{last}");
    }
    r.app.end_turn(End::Done);
    r.draw();
    r.term.screen_mut().set_scrollback(1000);
    let top = r.term.screen().contents();
    assert!(
        top.contains("■ YOU") && top.contains("word0 word1"),
        "the beginning is in the terminal's own history: {top}"
    );
    assert_eq!(top.matches("■ YOU").count(), 1);
}

#[test]
fn typing_while_it_works_waits_and_stopping_gives_it_back() {
    let mut r = rig("queue", 20, 60);
    r.app.begin_turn("go");
    r.write("also this");
    assert_eq!(r.press(KeyCode::Enter), None);
    assert!(r.shown().iter().any(|l| l.starts_with("↳ NEXT  also this")));
    r.write("/new");
    assert_eq!(r.press(KeyCode::Enter), None);
    assert!(r.shown().last().unwrap().contains("/new is not available"));
    r.app.end_turn(End::Done);
    assert!(!r.shown().join("\n").contains("not available"));
    r.app.begin_turn("go on");
    r.press(KeyCode::Backspace);
    (0..3).for_each(|_| drop(r.press(KeyCode::Backspace)));
    r.press(KeyCode::Esc);
    assert!(r.app.agent.cancel.is_cancelled());
    r.app.restore_queued();
    r.app.end_turn(End::Interrupted);
    assert!(r.shown().contains(&"› also this".to_string()));
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Send("also this".into())));
}

#[test]
fn commands_and_paths() {
    let mut r = rig("commands", 20, 60);
    let mut enter = |text: &str| {
        r.app.input.set(text);
        r.press(KeyCode::Enter)
    };
    assert_eq!(enter("/model sonnet"), Some(Action::Command("/model", "sonnet".into())));
    assert_eq!(enter("/q"), Some(Action::Quit));
    assert_eq!(enter("/nope"), None);
    assert_eq!(enter("/etc/hosts"), Some(Action::Send("/etc/hosts".into())));
    assert_eq!(enter("/tmp is full"), Some(Action::Send("/tmp is full".into())));
}

#[test]
fn commands_are_chosen_with_the_arrow_keys() {
    let mut r = rig("menu", 30, 70);
    r.write("/");
    let shown = r.shown();
    assert_eq!(shown.last().unwrap(), "  ↑↓ move   enter run   tab complete   esc close");
    assert!(r.press(KeyCode::Down).is_none() && r.press(KeyCode::Down).is_none());
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/model", "".into())));
    assert!(r.app.input.is_empty());

    // Narrowed down, the first one is chosen again; a part in the middle will do.
    r.write("/");
    r.press(KeyCode::Up);
    r.write("out");
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/logout", "".into())));
    r.write("/cont");
    r.press(KeyCode::Tab);
    assert_eq!(r.app.input.text(), "/context ");
    r.write("edit");
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/context", "edit".into())));
    r.write("/ex");
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Quit), "/exit is what others call it");

    // Closed, it stays closed until the text changes.
    r.write("/m");
    r.press(KeyCode::Esc);
    assert!(!r.shown().join("").contains("enter run") && r.app.input.text() == "/m");
    r.write("o");
    assert!(r.shown().join("").contains("enter run"));
}

#[test]
fn a_long_menu_scrolls_on_a_small_screen() {
    let mut r = rig("small", 12, 40);
    r.write("/");
    for _ in 1..COMMANDS.len() {
        r.press(KeyCode::Down);
        assert!(r.shown().len() <= 12);
    }
    assert!(r.shown().iter().any(|l| l.contains("/quit")) && !r.shown().iter().any(|l| l.contains("/new ")));
}

#[test]
fn going_through_the_history_does_not_stop_at_a_command() {
    let mut r = rig("past", 20, 60);
    for text in ["first", "/new is not enough", "/tmp"] {
        r.app.input.keep(text);
    }
    r.app.input.keep("/model");
    r.write("draft");
    r.draw();
    (0..4).for_each(|_| drop(r.press(KeyCode::Up)));
    assert_eq!(r.app.input.text(), "first");
    (0..4).for_each(|_| drop(r.press(KeyCode::Down)));
    assert_eq!(r.app.input.text(), "draft");

    // The same messages as a list to search in.
    let search = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
    r.app.handle_terminal(Terminal::Key(search)).unwrap();
    r.write("ENOUGH");
    let shown = r.shown();
    assert!(shown.contains(&"■ EARLIER MESSAGES".to_string()) && shown.contains(&"› ENOUGH".to_string()));
    r.press(KeyCode::Enter);
    assert_eq!(r.app.input.text(), "/new is not enough");
}

#[test]
fn a_list_is_put_up_and_chosen_from() {
    let mut r = rig("pick", 20, 60);
    let items = || vec![Item::new("low", "quick", "low"), Item::new("high", "", "high").current(true)];
    r.app.show_picker("effort", items(), false, OnPick::RunCommand("/effort"));
    let shown = r.shown();
    assert!(shown.contains(&"■ EFFORT".to_string()) && shown.contains(&"  high •".to_string()), "{shown:#?}");
    r.press(KeyCode::Down);
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/effort", "low".into())), "it goes around");
    r.app.show_picker("effort", items(), false, OnPick::RunCommand("/effort"));
    assert_eq!(r.press(KeyCode::Char('2')), Some(Action::Command("/effort", "high".into())));
    r.app.show_picker("effort", items(), false, OnPick::RunCommand("/effort"));
    assert!(r.press(KeyCode::Esc).is_none() && r.app.picker.is_none());
    assert!(r.shown().join("").contains("Describe a task"));

    // The same list with more in it, while somebody is choosing.
    r.app.show_picker("model", items(), true, OnPick::RunCommand("/model"));
    r.write("l");
    let more = || vec![Item::new("flash", "new", "flash"), Item::new("low", "quicker", "low"), Item::new("x", "", "x")];
    assert!(!r.app.renew_picker("login", more()) && r.app.renew_picker("model", more()));
    let shown = r.shown();
    assert!(shown.iter().any(|l| l.contains("quicker")) && !shown.contains(&"  x".to_string()), "{shown:#?}");
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/model", "low".into())), "the choice stays");
    assert!(!r.app.renew_picker("model", more()), "it is closed");

    r.app.show_picker("resume", items(), true, OnPick::RunCommand("/resume"));
    r.write("nothing like it");
    assert!(r.shown().contains(&"  Nothing found".to_string()));
    assert!(r.press(KeyCode::Enter).is_none() && r.app.picker.is_none());
}

#[test]
fn files_are_found_by_a_part_of_their_name() {
    let mut r = rig("files", 20, 60);
    let dir = r.app.agent.cwd.join("look");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    for f in ["src/main.rs", "src/my notes.md"] {
        std::fs::write(dir.join(f), "").unwrap();
    }
    r.app.agent.cwd = dir;
    r.write("look at @main");
    r.draw();
    while r.app.files.busy() {
        assert!(r.app.next_draw().is_some());
        std::thread::sleep(Duration::from_millis(5));
        r.draw();
    }
    assert!(r.shown().contains(&"  src/main.rs".to_string()), "{:#?}", r.shown());
    r.press(KeyCode::Enter);
    r.write("and @notes");
    r.press(KeyCode::Tab);
    assert_eq!(r.app.input.text(), "look at src/main.rs and \"src/my notes.md\" ");
    assert!(r.press(KeyCode::Enter).is_some(), "no list is in the way of sending");
}

#[test]
fn a_folder_is_found_on_the_way_to_it() {
    let mut r = rig("folder", 20, 60);
    let dir = r.app.agent.cwd.join("look");
    std::fs::create_dir_all(dir.join("one/two")).unwrap();
    r.app.agent.cwd = dir;
    r.write("/workspace add o");
    r.press(KeyCode::Enter);
    assert_eq!(r.app.input.text(), "/workspace add one/");
    assert!(r.shown().iter().any(|l| l.contains("add this folder")));
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/workspace", "add one/".into())));
}

#[test]
fn keys_people_are_used_to() {
    let mut r = rig("habits", 24, 70);
    let ctrl = |c| Terminal::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
    // The first press only clears the input, and nothing is lost.
    r.write("a long message");
    assert!(r.app.handle_terminal(ctrl('c')).unwrap().is_none() && r.app.input.is_empty());
    assert!(r.app.handle_terminal(ctrl('c')).unwrap().is_none());
    assert_eq!(r.app.handle_terminal(ctrl('c')).unwrap(), Some(Action::Quit));
    r.press(KeyCode::Up);
    assert_eq!(r.app.input.text(), "a long message");
    r.press(KeyCode::Esc);
    assert!(r.shown().last().unwrap().contains("esc again") && !r.app.input.is_empty());
    r.press(KeyCode::Esc);
    assert!(r.app.input.is_empty());

    r.press(KeyCode::Char('?'));
    assert!(r.shown().iter().any(|l| l.contains("search earlier messages")) && r.app.input.is_empty());
    r.press(KeyCode::Char('w'));
    assert!(!r.shown().join("").contains("search earlier") && r.app.input.text() == "w");
    r.write("hat?");
    assert_eq!(r.app.input.text(), "what?");
    r.app.input.clear();

    // What waits can be taken back and changed.
    r.app.begin_turn("go");
    r.write("also thsi");
    r.press(KeyCode::Enter);
    assert!(r.shown().iter().any(|l| l.starts_with("↳ NEXT  also thsi") && l.ends_with("(↑) EDIT")));
    r.press(KeyCode::Up);
    assert!(r.app.input.text() == "also thsi" && r.app.agent.inbox.is_empty());

    // Nobody is called who is here.
    r.draw();
    r.app.end_turn(End::Done);
    assert!(!r.app.screen.out.contains(&7));
    r.app.handle_terminal(Terminal::FocusLost).unwrap();
    r.app.begin_turn("go");
    r.app.end_turn(End::Done);
    assert!(r.app.screen.out.contains(&7));
}

#[test]
fn an_idle_screen_is_not_drawn() {
    let mut r = rig("idle", 20, 70);
    r.draw();
    assert!(r.app.next_draw().is_none());
    r.app.handle_event(Event::Meter(Meter {
        round: 1,
        context: 500_000,
        window: 1_000_000,
        cost: 1.0,
        usage: Usage::default(),
        last: Usage { input: 1_000, cache_read: 462_300, cache_write: 36_700, output: 100 },
        refreshes: 0,
        refresh_cost: 0.0,
    }));
    let mut frames = 0;
    while r.app.next_draw().is_some() {
        r.draw();
        frames += 1;
    }
    assert!((3..40).contains(&frames), "{frames}");
    assert!(r.shown().last().unwrap().ends_with("500K / 1M   CACHE 92.4%   $1.00"));
}

#[test]
fn the_first_screen_moves_until_something_is_said() {
    let mut r = rig("opening", 34, 58);
    let note = "Edits files in this folder.".to_string();
    r.app.show_opening("~/project", std::slice::from_ref(&note));
    let shown = r.shown();
    let braille = |l: &String| l.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c));
    assert!(shown.iter().filter(|l| braille(l)).count() > 8, "{shown:#?}");
    assert!(r.app.next_draw().is_some());
    r.app.handle_terminal(Terminal::FocusLost).unwrap();
    r.draw();
    assert!(r.app.next_draw().is_none(), "nobody is looking");
    r.app.handle_terminal(Terminal::FocusGained).unwrap();

    r.write("/");
    let shown = r.shown();
    assert!(shown.len() <= 34 && COMMANDS.iter().all(|c| shown.iter().any(|l| l.ends_with(c.1))), "{shown:#?}");
    assert!(shown.iter().any(|l| l.contains(&note)));

    r.app.begin_turn("hello");
    let shown = r.shown();
    let version = format!("○ Emptiness v{}", env!("CARGO_PKG_VERSION"));
    assert_eq!(shown[..7], ["", &version, "  ~/project", "", "  Edits files in this folder.", "", &"─".repeat(58)]);
    r.term.screen_mut().set_scrollback(1000);
    let kept = r.term.screen().contents();
    assert!(!kept.lines().any(|l| braille(&l.to_string())), "the circle leaves nothing behind: {kept}");
}

fn question(command: Option<&str>, choices: &[(char, &str)]) -> (Question, tokio::sync::oneshot::Receiver<String>) {
    let (answer, answered) = tokio::sync::oneshot::channel();
    let choices = choices.iter().map(|c| (c.0, c.1.to_string())).collect();
    let (title, text) = ("needs the network".into(), "To fetch a package.".into());
    (Question { title, text, command: command.map(str::to_string), choices, answer }, answered)
}

/// Whoever answers sees what is asked and why, however long the command is and whatever else is on the screen.
#[test]
fn the_title_stands_beside_the_choices_when_the_command_fills_the_screen() {
    for (rows, draft) in [(24, ""), (24, "a\nmessage\nof\nfour lines"), (12, "")] {
        for lines in 1..40 {
            let mut r = rig("ask-long", rows, 60);
            r.app.begin_turn("go");
            r.app.input.paste(draft);
            let command = (1..=lines).map(|n| format!("echo {n}")).collect::<Vec<_>>().join("\n");
            let (q, _answer) = question(Some(&command), &[('y', "allow once"), ('a', "always"), ('n', "no")]);
            r.app.ask(q);
            let shown = r.shown();
            let all = format!("{rows} rows, {lines} lines:\n{}", shown.join("\n"));
            let row = |part: &str| shown.iter().position(|l| l.contains(part));
            let (title, why, choice) = (row("■ NEEDS THE NETWORK"), row("To fetch a package."), row("(Y) allow once"));
            assert!(title.is_some() && title < why && why < choice && row("(N) no").is_some(), "{all}");
            // Once is enough, as long as all of it is in sight. A low window has no room for the hint.
            assert!(row("Scroll up").is_none() || row("$ echo 1").is_none(), "{all}");
            assert!(row("Scroll up").is_some() || row("$ echo 1").is_some() || rows == 12, "{all}");
            assert_eq!(shown.iter().filter(|l| l.contains("■ NEEDS")).count(), 1, "{all}");
        }
    }
}

#[test]
fn a_question_shows_the_whole_command_and_is_not_answered_by_accident() {
    let mut r = rig("ask", 24, 40);
    r.app.begin_turn("go");
    r.write("half a thou");
    let long = format!("echo {}; \u{202e}rm -rf x\nsecond line", "word ".repeat(12));
    let (q, mut answer) = question(Some(&long), &[('y', "allow once"), ('n', "no")]);
    r.app.ask(q);
    let shown = r.shown().join("\n");
    for part in [
        "■ NEEDS THE NETWORK",
        "To fetch a package.",
        "$ echo word",
        "\\u{202e}rm -rf x",
        "second line",
        "(Y) allow once",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    // Still typing when it came up.
    r.press(KeyCode::Char('y'));
    r.press(KeyCode::Char('y'));
    r.write("y");
    assert!(answer.try_recv().is_err() && r.app.question.is_some());
    r.app.question.as_mut().unwrap().last_key -= TYPING_GUARD;
    r.write("a pasted message");
    r.press(KeyCode::Enter);
    assert!(answer.try_recv().is_err(), "pasting is typing too");
    r.app.question.as_mut().unwrap().last_key -= TYPING_GUARD;
    r.press(KeyCode::Char('x'));
    assert!(answer.try_recv().is_err());
    r.app.question.as_mut().unwrap().last_key -= TYPING_GUARD;
    r.press(KeyCode::Char('Y'));
    assert_eq!(answer.try_recv().unwrap(), "y");
    let shown = r.shown();
    assert!(shown.iter().any(|l| l.contains("half a thou")), "what was being written is still there");
    assert!(shown.contains(&"  (Y) allow once".to_string()), "the answer stays in the record");

    // With the arrow keys: the pause counts before the first of them.
    let (q, mut answer) = question(Some("ls"), &[('y', "allow once"), ('a', "always"), ('n', "no")]);
    r.app.ask(q);
    r.press(KeyCode::Down);
    r.press(KeyCode::Enter);
    assert!(answer.try_recv().is_err(), "someone was still writing");
    r.app.question.as_mut().unwrap().last_key -= TYPING_GUARD;
    r.press(KeyCode::Down);
    r.press(KeyCode::Enter);
    assert_eq!(answer.try_recv().unwrap(), "n");
    assert!(r.shown().contains(&"  (N) no".to_string()));

    let (q, mut answer) = question(Some("ls"), &[('y', "allow once")]);
    r.app.ask(q);
    r.press(KeyCode::Esc);
    assert!(answer.try_recv().is_err() && r.app.agent.cancel.is_cancelled() && r.app.question.is_none());
}

#[test]
fn a_secret_is_never_on_the_screen_or_in_the_history() {
    let mut r = rig("secret", 20, 50);
    let (q, mut answer) = question(None, &[]);
    r.app.ask(q);
    assert!(r.shown().iter().any(|l| l.contains("Paste it here")));
    r.write("sk-tes\n");
    r.press(KeyCode::Char('t'));
    let shown = r.shown();
    assert!(shown.contains(&"› •••••••".to_string()) && !shown.join("").contains("sk-"), "{shown:#?}");
    r.press(KeyCode::Enter);
    assert_eq!(answer.try_recv().unwrap(), "sk-test");
    r.press(KeyCode::Up);
    assert!(r.app.input.is_empty());
}

/// A turn with a thought before each of two commands and one before the answer.
fn thinking_turn(r: &mut Rig) {
    r.app.begin_turn("fix it");
    for thought in ["First the tests.", "Now\nthe code."] {
        r.app.handle_event(Event::Thinking);
        r.app.handle_event(Event::Thought(thought.into()));
        r.app.handle_event(Event::Writing(String::new()));
        r.command(true, &[]);
    }
    r.app.handle_event(Event::Thinking);
    r.app.handle_event(Event::Thought("It works.".into()));
    r.app.handle_event(Event::Text("Done.".into()));
    r.app.end_turn(End::Done);
}

fn ctrl(r: &mut Rig, key: char) {
    r.app.handle_terminal(Terminal::Key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL))).unwrap();
}

#[test]
fn thoughts_are_folded_and_open_in_their_place() {
    let mut r = rig("thoughts", 40, 60);
    r.app.print([Line::of("before", Ink::Full)]);
    r.draw();
    thinking_turn(&mut r);
    let command = ["↳ Run the tests                                 EXIT 0  1.2S", "  cargo test  +1 LINES"];
    let folded = r.shown();
    let marker = &format!("○ THOUGHT{}(CTRL+T) SHOW", " ".repeat(38));
    let expected = [&["", command[0], command[1], command[0], command[1], "", marker, "", "Done.", ""][..]].concat();
    assert_eq!(folded[5..15], expected);

    ctrl(&mut r, 't');
    let open = r.shown();
    let thought = |text: &'static [&str]| [&["○ THOUGHT"][..], text].concat();
    let expected = [
        vec![""],
        thought(&["  First the tests.", ""]),
        command.to_vec(),
        vec![""],
        thought(&["  Now", "  the code.", ""]),
        command.to_vec(),
        vec![""],
        thought(&["  It works.", "", "Done.", ""]),
    ];
    assert_eq!(open[5..5 + expected.concat().len()], expected.concat());
    assert_eq!(open.iter().filter(|l| *l == "before" || l.starts_with("■ YOU")).count(), 2, "nothing twice");

    ctrl(&mut r, 't');
    r.press(KeyCode::Left); // the hint goes away
    assert_eq!(r.shown(), folded);
}

#[test]
fn a_thought_is_shown_while_it_lasts_only_when_unfolded() {
    let mut r = rig("live-thought", 30, 60);
    r.app.begin_turn("fix it");
    r.app.handle_event(Event::Thinking);
    r.app.handle_event(Event::Thought("First the tests, ".repeat(400) + "then the code."));
    let shown = |r: &mut Rig| r.shown().iter().any(|l| l.ends_with("then the code."));
    assert!(!shown(&mut r) && r.shown().iter().any(|l| l.starts_with("■ THINKING   (CTRL+T) SHOW")));
    ctrl(&mut r, 't');
    assert!(shown(&mut r));
    // A reply that failed leaves nothing of its thoughts.
    r.app.handle_event(Event::Retrying { why: "overloaded".into(), wait: Duration::from_secs(1) });
    assert!(!shown(&mut r));
    r.app.handle_event(Event::Declined("declined; another answers".into()));
    let shown = r.shown();
    let at = shown.iter().position(|l| l == "↳ Asking another model").unwrap();
    assert_eq!(shown[at + 1].trim(), "declined; another answers");
}

#[test]
fn folding_after_the_window_changed_takes_nothing_else_away() {
    let mut r = rig("fold-resize", 40, 60);
    r.app.print([Line::of("before", Ink::Full)]);
    r.draw();
    thinking_turn(&mut r);
    r.draw();
    r.app.handle_terminal(Terminal::Resize(60, 40)).unwrap();
    ctrl(&mut r, 't');
    assert!(r.shown().iter().any(|l| l == "before"));
    ctrl(&mut r, 'l');
    ctrl(&mut r, 't');
    assert_eq!(r.shown().iter().filter(|l| l.starts_with("■ YOU")).count(), 1);
}

#[test]
fn a_command_is_shown_while_it_is_written_and_then_what_it_changed() {
    let mut r = rig("writing", 60, 60);
    r.app.begin_turn("write it");
    r.app.handle_event(Event::Thinking);
    r.app.handle_event(Event::Writing(String::new()));
    let text: String = (1..=20).map(|i| format!("{i}\n")).collect();
    let command = format!("cat > n.txt <<'EOF'\n{text}EOF");
    let json = serde_json::json!({"command": command, "description": "Write it"}).to_string();
    let half = json.find("\\n12").unwrap() + 4;
    r.app.handle_event(Event::Writing(json[..half].into()));
    let shown = r.shown();
    let at = shown.iter().position(|l| l.starts_with("■ WRITING A COMMAND")).unwrap();
    assert_eq!(shown[at + 1..at + 9], ["5", "6", "7", "8", "9", "10", "11", "12"].map(|n| format!("  {n}")));

    let (description, output) = ("Write it".to_string(), "/nonexistent".into());
    r.app.handle_event(Event::Started { command: command.clone(), description, output });
    let patch = format!("@@ -0,0 +1,20 @@\n{}", text.lines().map(|l| format!("+{l}\n")).collect::<String>());
    let changes = vec![Change { path: "n.txt".into(), kind: Kind::Created, patch }];
    r.app.handle_event(Event::Finished(Finished { command, changes, ..finished(true) }));
    r.app.end_turn(End::Done);
    let shown = r.shown();
    let at = shown.iter().position(|l| l.starts_with("  cat > n.txt")).unwrap();
    assert_eq!(shown[at..at + 3], ["  cat > n.txt <<'EOF'  +21 LINES", "  n.txt  NEW  +20", "    1 + 1"]);
    assert_eq!(shown[at + 13], "  +9 LINES                                     (CTRL+O) SHOW");

    ctrl(&mut r, 'o');
    let shown = r.shown();
    assert!(shown.contains(&"  EOF".into()) && shown.contains(&"   20 + 20".into()), "{shown:#?}");
    assert!(!shown.iter().any(|l| l.contains("LINES")));
}

#[test]
fn a_session_that_is_taken_up_again_looks_as_it_did() {
    let mut live = rig("live", 60, 60);
    thinking_turn(&mut live);
    let edit = Edit {
        first_changed: 2,
        messages_before: 4,
        messages_after: 2,
        tokens_before: 9000,
        tokens_after: 1000,
        tokens_resent: 0,
        forced: true,
        summary: Some("Fix it, then run the tests.".into()),
        thinking_dropped: 0,
        removed: vec!["output: a long one".into()],
    };
    live.app.begin_turn("go on");
    live.command(false, &["it failed"]);
    live.app.handle_event(Event::Edited { edit: edit.clone(), by_person: false });
    let miss = Miss { tokens: 99_323, cost: 0.0146, why: "nothing was sent for 39 min".into() };
    live.app.handle_event(Event::Missed(miss.clone()));
    live.app.end_turn(End::Stopped { why: "no balance".into(), remedy: Some(Remedy::SignIn) });
    let shown = live.shown();
    let at = shown.iter().position(|l| l == "○ CACHE MISSED  99.3K TOKENS PAID IN FULL AGAIN, $0.015").unwrap();
    assert_eq!(shown[at + 1], "  nothing was sent for 39 min");
    assert!(shown.iter().any(|l| l.starts_with("○ SUMMARIZED  9K → 1K")), "{shown:#?}");

    let message = |text: &str| Record::Message { text: text.into() };
    let thought = |text: &str| Record::Thought { text: text.into(), seconds: 0.1 };
    let round = || Record::Round {
        round: 1,
        usage: Usage::default(),
        cost: 0.0,
        model: String::new(),
        served_by: String::new(),
        id: String::new(),
    };
    let records = [
        message("fix it"),
        thought("First the tests."),
        round(),
        Record::Command(finished(true)),
        thought("Now\nthe code."),
        round(),
        Record::Command(finished(true)),
        thought("It works."),
        Record::Answer { text: "Done.".into() },
        message("go on"),
        Record::Command(Finished { last: vec!["it failed".into()], ..finished(false) }),
        Record::Edited { edit, by_person: false },
        Record::Missed(miss),
        Record::Stopped { why: "no balance".into(), remedy: Some(Remedy::SignIn) },
    ];
    let mut again = rig("again", 60, 60);
    again.app.replay(&records, 50);
    assert_eq!(again.shown(), live.shown());

    let mut last = rig("last", 60, 60);
    last.app.replay(&records, 1);
    let shown = last.shown();
    assert_eq!(shown[0], "○ 1 EARLIER MESSAGES   /history");
    assert!(shown.iter().any(|l| l.ends_with("(02)")) && !shown.iter().any(|l| l.ends_with("(01)")));

    // In the pager nothing is left out.
    let mut pager = rig("pager", 60, 60);
    pager.app.unfolded = Unfolded { thoughts: true, commands: true };
    pager.app.replay(&records, usize::MAX);
    let text = String::from_utf8(pager.app.into_text()).unwrap();
    for part in ["the code.", "echo", "a long one", "round 1", "no balance"] {
        assert!(text.contains(part), "{part}");
    }
}

#[test]
fn the_further_commands_reach_the_louder_it_is_said() {
    let dir = std::env::temp_dir();
    let mut sandbox = Sandbox::new(Mode::Workspace, &dir, &dir);
    let said = |sandbox: &Sandbox| -> Vec<(String, Ink)> {
        reach(sandbox).0.iter().map(|s| (s.text.clone(), s.style.ink)).collect()
    };
    assert_eq!(said(&sandbox), [("WORKSPACE".into(), Ink::Mute)]);
    sandbox.outside.push("/Applications/Some App.app/Some App".into());
    (sandbox.mode, sandbox.network) = (Mode::ReadOnly, true);
    assert_eq!(said(&sandbox), [("READ-ONLY".into(), Ink::Dim), (" + NETWORK + SOME APP".into(), Ink::Caution)]);
    sandbox.mode = Mode::Yolo;
    assert_eq!(said(&sandbox), [(" YOLO ".into(), Ink::Danger)]);

    // It is there while a turn is under way, and changes with an answer.
    let mut r = rig("reach", 30, 90);
    r.app.begin_turn("go");
    assert!(r.shown().last().unwrap().contains("WORKSPACE"));
    r.app.handle_event(Event::Allowed(sandbox));
    assert!(r.shown().last().unwrap().contains(" YOLO "));
}

#[test]
fn a_command_that_was_allowed_more_says_so() {
    let mut r = rig("allowed", 30, 90);
    r.app.begin_turn("go");
    r.app.handle_event(Event::Finished(Finished { access: Some(Access::Full), ..finished(true) }));
    assert!(r.shown().iter().any(|l| l.ends_with("FULL ACCESS  EXIT 0  1.2S")), "{:#?}", r.shown());
}

#[test]
fn what_commands_may_do_is_not_cut_off_in_a_narrow_window() {
    let mut r = rig("narrow", 30, 65);
    (r.app.agent.model, r.app.agent.meter.context, r.app.agent.meter.cost) = ("deepseek-flash".into(), 120_200, 0.1);
    r.app.agent.meter.last = Usage { input: 5, cache_read: 95, ..Usage::default() };
    let dir = std::env::temp_dir();
    let mut sandbox = Sandbox::new(Mode::Workspace, &dir, &dir);
    let mut last = |sandbox: &Sandbox| {
        r.app.handle_event(Event::Allowed(sandbox.clone()));
        r.shown().pop().unwrap()
    };
    sandbox.network = true;
    assert_eq!(last(&sandbox), "  DEEPSEEK-F…   WORKSPACE + NETWORK  120.2K   CACHE 95.0%   $0.10");
    sandbox.outside.push("/Applications/Google Chrome".into());
    assert_eq!(last(&sandbox), "  WORKSPACE + NETWORK + GOOGLE CHROME         CACHE 95.0%   $0.10");
    sandbox.mode = Mode::Yolo;
    assert_eq!(last(&sandbox), "  DEEPSEEK-FLASH / HIGH    YOLO      120.2K   CACHE 95.0%   $0.10");
}

#[test]
fn a_long_paste_is_folded_and_sent_whole() {
    let mut r = rig("fold", 30, 60);
    let long: String = (1..=120).map(|n| format!("line {n}\n")).collect();
    r.write("look: ");
    r.write(&long);
    r.write("why?");
    assert!(r.shown().contains(&"› look: [Pasted 120 lines]why?".to_string()), "{:#?}", r.shown());
    // It is one character for the keys.
    (0..5).for_each(|_| drop(r.press(KeyCode::Left)));
    r.press(KeyCode::Delete);
    assert!(r.shown().contains(&"› look: why?".to_string()));
    r.write(&long);
    let whole = format!("look: {long}why?");
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Send(whole.clone())));

    r.app.begin_turn(&whole);
    let shown = r.shown();
    assert!(shown.iter().any(|l| l.contains("+101 LINES") && l.contains("(CTRL+O) SHOW")), "{shown:#?}");
    assert!(shown.contains(&"  line 20".to_string()) && !shown.contains(&"  line 21".to_string()));
    r.write(&"x".repeat(1500));
    assert!(r.shown().contains(&"› [Pasted 1500 characters]".to_string()));
    r.app.input.clear();
    r.write("two\nlines");
    assert_eq!(r.app.input.text(), "two\nlines", "a short one stays to be read");
}

#[test]
fn a_picture_that_is_dropped_goes_with_the_message() {
    let mut r = rig("drop", 30, 60);
    let file = r.app.agent.cwd.join("my shot.png");
    let draw = || image::RgbImage::from_pixel(30, 20, image::Rgb([200, 0, 0])).save(&file).unwrap();
    draw();
    r.write("what is ");
    r.write(&format!("{} ", file.display().to_string().replace(' ', "\\ ")));
    r.write("?");
    assert!(r.shown().contains(&"› what is [Image 1]?".to_string()), "{:#?}", r.shown());
    let kept = r.app.agent.images.join("1.png");
    let said = format!("what is [image {}]?", kept.display());
    assert!(kept.is_file() && r.app.draft() == said);
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Send(said.clone())));
    r.app.begin_turn(&said);
    let shown = r.shown();
    let at = shown.iter().position(|l| l.starts_with("  [Image 1]  ")).unwrap_or_else(|| panic!("{shown:#?}"));
    assert_eq!((shown[at - 1].as_str(), shown[at + 1].as_str()), ("  what is [Image 1]?", "  ▀▀"), "{shown:#?}");
    // Back from the history it is one character again.
    r.press(KeyCode::Up);
    r.press(KeyCode::Backspace);
    r.press(KeyCode::Backspace);
    assert_eq!(r.app.draft(), "what is ");

    // Not every file with such a name is one, and not every model can see.
    std::fs::write(&file, "text").unwrap();
    r.write(&format!("'{}'", file.display()));
    assert!(r.shown().last().unwrap().contains("no PNG"));
    assert_eq!(r.app.draft(), format!("what is '{}'", file.display()), "its path may still be of use");
    r.app.input.clear();
    r.enter("!open ");
    draw();
    r.write(&format!("'{}'", file.display()));
    assert_eq!(r.app.draft(), format!("!open '{}'", file.display()), "a command needs the path");
    r.app.input.clear();
    r.app.agent.model = "deepseek-v4-pro".into();
    r.write(&format!("'{}'", file.display()));
    assert!(r.shown().last().unwrap().contains("cannot see images"), "{:#?}", r.shown());
}

#[test]
fn a_text_is_put_aside_and_comes_back() {
    let mut r = rig("aside", 30, 60);
    let ctrl = |c| Terminal::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
    r.write("half a thought");
    r.app.handle_terminal(ctrl('s')).unwrap();
    assert!(r.app.input.is_empty() && r.shown().last().unwrap().contains("Put aside"));
    r.write("first this");
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Send("first this".into())));
    assert_eq!(r.app.draft(), "half a thought");
    r.app.handle_terminal(ctrl('s')).unwrap();
    assert!(r.app.input.is_empty());
    r.app.handle_terminal(ctrl('s')).unwrap();
    assert_eq!(r.app.draft(), "half a thought");
}

#[test]
fn the_person_runs_a_command_themself() {
    let mut r = rig("run", 30, 60);
    r.enter("! cargo test");
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Run("cargo test".into())));
    r.app.begin_command("cargo test");
    r.command(true, &["41 passed"]);
    r.app.end_turn(End::Done);
    assert!(r.shown().contains(&"  41 passed".to_string()));
    r.press(KeyCode::Up);
    assert_eq!(r.app.draft(), "!cargo test");
    r.app.begin_turn("go");
    assert!(r.press(KeyCode::Enter).is_none() && r.shown().last().unwrap().contains("when it is done"));
    r.app.input.clear();
    r.write("!");
    assert!(r.press(KeyCode::Enter).is_none() && r.app.agent.inbox.waiting().len() == 1, "only a message");
    r.app.agent.inbox.take_all();
    r.app.end_turn(End::Done);

    // What was pasted is to be read, not run, also when it comes back from the history.
    for text in ["!function(e){}", &"!x\n".repeat(40)] {
        r.write(text);
        let sent = Some(Action::Send(format!(" {text}")));
        assert_eq!(r.press(KeyCode::Enter), sent);
        r.press(KeyCode::Up);
        assert_eq!(r.press(KeyCode::Enter), sent);
    }
    r.enter("![build](a.svg)");
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Send("![build](a.svg)".into())));
}

#[test]
fn something_is_asked_on_the_side_while_it_works() {
    let mut r = rig("btw", 30, 60);
    r.app.begin_turn("go");
    r.write("/btw");
    r.press(KeyCode::Esc);
    assert!(r.press(KeyCode::Enter).is_none() && r.app.draft() == "/btw ");
    r.write("which file?");
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/btw", "which file?".into())));
    r.app.asked.push("which file?".into());
    r.app.handle_event(Event::Text("The answer is being ".into()));
    assert!(r.shown().contains(&"↳ ASKING  which file?".to_string()), "{:#?}", r.shown());
    r.app.answer_aside(Answer {
        question: "which file?".into(),
        text: Ok("In `parse.rs`.".into()),
        remedy: None,
        cost: 0.25,
    });
    r.app.handle_event(Event::Text("written.".into()));
    r.app.end_turn(End::Done);
    let shown = r.shown();
    let at = |text: &str| shown.iter().position(|l| l.contains(text)).unwrap_or_else(|| panic!("{text}: {shown:#?}"));
    assert!(at("The answer is being written.") < at("○ BY THE WAY  which file?"), "it waits for the text");
    assert!(at("○ BY THE WAY") < at("In parse.rs."));
    assert!(!shown.join("").contains("ASKING") && shown.last().unwrap().contains("$0.25"));
}

#[test]
fn the_title_says_whether_the_person_is_needed() {
    let mut r = rig("title", 30, 60);
    let folder = r.app.agent.cwd.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(r.app.title(), format!("○ {folder}"));
    r.app.begin_turn("go");
    assert_eq!(r.app.title(), format!("● {folder}"));
    r.app.end_turn(End::Done);
    assert_eq!(r.app.title(), format!("○ {folder}"));
}

#[test]
fn images_are_shown_where_they_belong() {
    let mut r = rig("images", 40, 60);
    let file = r.app.agent.cwd.join("my chart.png");
    image::RgbImage::from_pixel(320, 160, image::Rgb([0, 200, 0])).save(&file).unwrap();
    // One the model looks at.
    r.app.begin_turn("draw it");
    r.app.handle_event(Event::Finished(Finished { pictures: vec![file.clone()], ..finished(true) }));
    let points = "  ".to_string() + &"▀".repeat(20);
    let count = |shown: &[String]| shown.iter().filter(|l| **l == points).count();
    let shown = r.shown();
    assert_eq!(count(&shown), 5, "{shown:#?}");
    // One it shows. Until the line is complete there is only its text.
    r.app.handle_event(Event::Text("Here:\n\n![the chart](my%20chart.png)".into()));
    assert_eq!(count(&r.shown()), 5);
    r.app.handle_event(Event::Text("\n\nand ![nothing](https://example.com/a.png), ![gone](gone.png)".into()));
    r.app.end_turn(End::Done);
    let shown = r.shown();
    assert_eq!(count(&shown), 10, "{shown:#?}");
    let at = |text: &str| shown.iter().position(|l| l.contains(text)).unwrap_or_else(|| panic!("{text}: {shown:#?}"));
    assert!(at("the chart (my%20chart.png)") < at("and nothing (https://example.com/a.png), gone (gone.png)"));

    // Where the terminal can show it, it goes over the points, and everything else stays where it was.
    let before = r.shown();
    for graphics in [Graphics::Inline, Graphics::Kitty] {
        r.app.screen.graphics = Some(graphics);
        r.app.handle_terminal(Terminal::Key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL))).unwrap();
        r.app.hint = None;
        assert_eq!(r.shown(), before, "{graphics:?}");
    }
    // Printed again, it is not there twice.
    let key = |c| Terminal::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
    let sent = |app: &mut App<Vec<u8>>, key: Terminal| {
        app.handle_terminal(key).unwrap();
        app.draw().unwrap();
        let out = String::from_utf8(std::mem::take(&mut app.screen.out)).unwrap();
        (out.matches("a=T,").count(), out.matches("a=d,").count())
    };
    assert_eq!(sent(&mut r.app, key('o')), (2, 2));

    // In the window of the mouse it moves with the text, and is in points when only a part is in sight.
    r.app.take_mouse();
    r.app.begin_turn(&format!("look {}", picture::name(&file)));
    r.app.end_turn(End::Done);
    let wheel = |kind| Terminal::Mouse(MouseEvent { kind, column: 1, row: 1, modifiers: KeyModifiers::NONE });
    assert_eq!(sent(&mut r.app, key('e')), (1, 0));
    assert_eq!(sent(&mut r.app, key('e')), (0, 0));
    r.app.print((0..60).map(|n| Line::of(format!("{n}"), Ink::Full)));
    assert_eq!(sent(&mut r.app, key('e')), (0, 1), "it is out of sight");
    for _ in 0..40 {
        r.app.handle_terminal(wheel(MouseEventKind::ScrollUp)).unwrap();
    }
    assert_eq!(sent(&mut r.app, wheel(MouseEventKind::ScrollUp)), (1, 0));
    assert_eq!(sent(&mut r.app, wheel(MouseEventKind::ScrollDown)), (1, 1));
}

#[test]
fn a_command_that_has_ended_does_not_speak_for_the_person() {
    let mut r = rig("news", 60, 60);
    r.app.begin_turn("run it");
    r.app.end_turn(End::Done);
    r.app.begin_turn("[harness] 4711 has ended: make all");
    let shown = r.shown();
    let at = shown.iter().position(|l| l == "■ A COMMAND IS OVER").unwrap();
    assert_eq!(shown[at + 1], "  4711 has ended: make all");
    assert_eq!(shown.iter().filter(|l| l.starts_with("■ YOU")).count(), 1);
    r.app.end_turn(End::Done);
    r.press(KeyCode::Up);
    assert_eq!(r.app.input.text(), "run it");
}
