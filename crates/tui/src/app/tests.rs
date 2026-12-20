use crossterm::event::{Event as Terminal, KeyCode, KeyEvent, KeyModifiers};
use emptiness_core::changes::{Change, Kind};
use emptiness_core::{Access, Finished, Miss, Question, Record};

use super::question::TYPING_GUARD;
use super::*;
use crate::commands::COMMANDS;
use crate::menu::Item;
use crate::theme::Theme;
use emptiness_core::provider::Usage;
use emptiness_core::transcript::Edit;
use emptiness_core::{Accounts, Mode, Model, Sandbox, Session};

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
            "  CLAUDE-OPUS-5-5 / HIGH   WORKSPACE          0 / 1M   $0.00"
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
    r.press(KeyCode::Backspace);
    (0..3).for_each(|_| drop(r.press(KeyCode::Backspace)));
    r.press(KeyCode::Esc);
    assert!(r.app.cancel.is_cancelled());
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

    r.app.show_picker("resume", items(), true, OnPick::RunCommand("/resume"));
    r.write("nothing like it");
    assert!(r.shown().contains(&"  Nothing found".to_string()));
    assert!(r.press(KeyCode::Enter).is_none() && r.app.picker.is_none());
}

#[test]
fn files_are_found_by_a_part_of_their_name() {
    let mut r = rig("files", 20, 60);
    let dir = r.app.cwd.join("look");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    for f in ["src/main.rs", "src/my notes.md"] {
        std::fs::write(dir.join(f), "").unwrap();
    }
    r.app.cwd = dir;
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
    let dir = r.app.cwd.join("look");
    std::fs::create_dir_all(dir.join("one/two")).unwrap();
    r.app.cwd = dir;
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
    assert!(r.app.input.text() == "also thsi" && r.app.inbox.lock().unwrap().is_empty());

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
        last: Usage { input: 1_000, cache_read: 460_000, cache_write: 39_000, output: 100 },
        refreshes: 0,
        refresh_cost: 0.0,
    }));
    let mut frames = 0;
    while r.app.next_draw().is_some() {
        r.draw();
        frames += 1;
    }
    assert!((3..40).contains(&frames), "{frames}");
    assert!(r.shown().last().unwrap().ends_with("500K / 1M   CACHE 92%   $1.00"));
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
    assert!(answer.try_recv().is_err() && r.app.cancel.is_cancelled() && r.app.question.is_none());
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
        thinking_dropped: 0,
        removed: vec!["output: a long one".into()],
    };
    live.app.begin_turn("go on");
    live.command(false, &["it failed"]);
    live.app.handle_event(Event::Edited { edit: edit.clone(), by_person: false });
    let miss = Miss { tokens: 99_323, cost: 0.0146, why: "nothing was sent for 39 min".into() };
    live.app.handle_event(Event::Missed(miss.clone()));
    live.app.end_turn(End::Stopped("no balance".into()));
    let shown = live.shown();
    let at = shown.iter().position(|l| l == "○ CACHE MISSED  99.3K TOKENS PAID IN FULL AGAIN, $0.015").unwrap();
    assert_eq!(shown[at + 1], "  nothing was sent for 39 min");

    let message = |text: &str| Record::Message { text: text.into() };
    let thought = |text: &str| Record::Thought { text: text.into(), seconds: 0.1 };
    let round = || Record::Round { round: 1, usage: Usage::default(), cost: 0.0, model: String::new() };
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
        Record::Stopped { why: "no balance".into() },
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
    (r.app.model, r.app.meter.context, r.app.meter.cost) = ("deepseek-flash".into(), 120_200, 0.1);
    r.app.meter.last = Usage { input: 5, cache_read: 95, ..Usage::default() };
    let dir = std::env::temp_dir();
    let mut sandbox = Sandbox::new(Mode::Workspace, &dir, &dir);
    let mut last = |sandbox: &Sandbox| {
        r.app.handle_event(Event::Allowed(sandbox.clone()));
        r.shown().pop().unwrap()
    };
    sandbox.network = true;
    assert_eq!(last(&sandbox), "  DEEPSEEK-FLA…   WORKSPACE + NETWORK  120.2K   CACHE 95%   $0.10");
    sandbox.outside.push("/Applications/Google Chrome".into());
    assert_eq!(last(&sandbox), "  WORKSPACE + NETWORK + GOOGLE CHROME  120.2K   CACHE 95%   $0.10");
    sandbox.mode = Mode::Yolo;
    assert_eq!(last(&sandbox), "  DEEPSEEK-FLASH / HIGH    YOLO   120.2K / 1M   CACHE 95%   $0.10");
}
