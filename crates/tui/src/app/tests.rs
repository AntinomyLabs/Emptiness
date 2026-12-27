use crossterm::event::{Event as Terminal, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use emptiness_core::changes::{Change, Kind};
use emptiness_core::{Access, Answer, Edit, Finished, Look, Meter, Miss, Progress, Question, Record, Remedy};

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
    let mut app = App::new(screen, (cols as usize, rows as usize), &agent);
    app.animated = false; // nothing depends on when it is looked at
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

/// How a message of the person begins.
const YOU: &str = "▎   ";

/// The word for thinking is another one each time.
fn thinking(lines: Vec<String>) -> Vec<String> {
    let word = |line: String| match line.strip_prefix("■ ").and_then(|rest| rest.split_once("  ")) {
        Some((word, rest)) if crate::motion::WORDS.contains(&word) => {
            format!("■ THINKING{}", rest.trim_start())
        }
        _ => line,
    };
    lines.into_iter().map(word).collect()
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
    r.app.print([Line::of("It stays in the terminal.", Ink::Full)]);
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

    let answer = shown.iter().position(|l| l == "  All green.").unwrap() as u16;
    mouse(&mut r, Mouse::Down(Left), answer, 0);
    mouse(&mut r, Mouse::Drag(Left), answer, 30);
    mouse(&mut r, Mouse::Up(Left), answer, 30);
    assert_eq!(r.app.marked.take().as_deref(), Some("All green."));
    r.app.say_copied("All green.", Ok(()));
    assert_eq!(r.shown()[13], "  Copied 10 characters");

    let ground = |r: &Rig, row, column| r.term.screen().cell(row, column).unwrap().bgcolor();
    // Further back the input and what is below it stay where they are.
    r.write("draft");
    for _ in 0..5 {
        mouse(&mut r, Mouse::ScrollUp, 3, 3);
    }
    let shown = r.shown();
    assert!(shown[1].starts_with(YOU) && shown[12] == "› draft", "{shown:#?}");
    assert!(shown[11].contains(" ↓ LATEST "), "{shown:#?}");
    let said = shown.iter().position(|l| l == "▎ run the tests").unwrap() as u16;
    assert!(ground(&r, said, 59) == ground(&r, said, 3) && ground(&r, said, 59) != ground(&r, said + 2, 59));
    mouse(&mut r, Mouse::Down(Left), said, 0);
    mouse(&mut r, Mouse::Drag(Left), said, 30);
    mouse(&mut r, Mouse::Up(Left), said, 30);
    let marked = r.app.marked.take().unwrap();
    assert_eq!(marked, "run the tests");
    r.app.say_copied(&marked, Ok(()));
    assert_eq!(r.shown()[13], "  Copied 13 characters");
    r.app.hint.as_mut().unwrap().1 = Some(Instant::now());
    assert!(r.shown()[13].contains("WORKSPACE"), "it goes away by itself");

    // A click in the input puts the cursor there, and one on the line above it goes back to the end.
    mouse(&mut r, Mouse::Down(Left), 12, 4);
    mouse(&mut r, Mouse::Up(Left), 12, 4);
    r.enter("X");
    assert_eq!(r.shown()[12], "› drXaft");
    mouse(&mut r, Mouse::Down(Left), 11, 4);
    mouse(&mut r, Mouse::Up(Left), 11, 4);
    assert!(r.shown().iter().any(|l| l == "  All green.") && !r.shown()[11].contains("LATEST"));
    r.app.input.clear();

    r.app.give_mouse_back().unwrap();
    let shown = r.shown();
    assert!(!r.term.screen().alternate_screen());
    assert!(shown.iter().any(|l| l == "  All green.") && shown[13].contains("WORKSPACE"));
    r.term.screen_mut().set_scrollback(1000);
    assert!(r.term.screen().contents().contains("It stays in the terminal."));
}

#[test]
fn a_summary_the_person_wants_is_no_turn() {
    let mut r = rig("compact", 24, 60);
    r.write("/compact the login bug");
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/compact", "the login bug".into())));
    r.app.begin_summary();
    r.app.handle_event(Event::Summarizing);
    assert!(r.shown().iter().any(|l| l.contains("■ SUMMARIZING") && l.contains("(ESC) STOP")), "{:#?}", r.shown());
    r.app.end_turn(End::Done);
    let shown = r.shown();
    assert!(!shown.iter().any(|l| l.contains("SUMMARIZING") || l.contains("TOK/S")), "{shown:#?}");
}

#[test]
fn a_turn_from_start_to_end() {
    let mut r = rig("turn", 24, 60);
    r.app.begin_turn("修一下测试");
    r.app.handle_event(Event::Thinking);
    assert_eq!(
        thinking(r.shown()),
        [
            "▎                                                      (01)",
            "▎ 修一下测试",
            "▎",
            "",
            "■ THINKING0S   (ESC) STOP",
            "",
            &"─".repeat(60),
            "› Add a message while it works",
            "  CLAUDE-OPUS-5-6 / HIGH   WORKSPACE          0 / 1M   $0.00"
        ]
    );
    // The ground of the message goes to the edge.
    let ground = |r: &Rig, row, column| r.term.screen().cell(row, column).unwrap().bgcolor();
    assert!(ground(&r, 1, 59) == ground(&r, 1, 2) && ground(&r, 1, 59) != ground(&r, 3, 59));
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
        shown[3..20],
        [
            "",
            "  Looking at the tests.",
            "",
            "↳ Run the tests                               EXIT 101  1.2S",
            "  cargo test  +1 LINES",
            "  test x ... FAILED",
            "",
            "↳ Run the tests                                         1.2S",
            "  cargo test  +1 LINES",
            "",
            "○ EMPTIED  48.2K → 12.1K  30 → 8 MESSAGES  ⋯            −75%",
            "  − YOU SAID  never touch the lock file",
            "",
            "  All green.",
            "",
            "  Second part.",
            "",
        ]
    );
    assert_eq!(shown.len(), 23, "{shown:#?}");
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
        top.contains("▎ go") && top.contains("word0 word1"),
        "the beginning is in the terminal's own history: {top}"
    );
    assert_eq!(top.matches("▎ go").count(), 1);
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
fn a_long_message_leaves_room_in_a_low_terminal() {
    let mut r = rig("low", 10, 60);
    for i in 0..9 {
        r.write(&format!("line {i}\n"));
        r.draw();
    }
    r.enter("end");
    let shown = r.shown();
    assert!(shown[1].starts_with("───") && shown[2] == "  line 4" && shown[7] == "  end", "{shown:#?}");
    assert!(shown[8].contains("WORKSPACE"), "{shown:#?}");
    r.term.screen_mut().set_scrollback(1000);
    assert_eq!(r.term.screen().scrollback(), 0, "no row was left behind");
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
fn a_model_is_found_by_its_provider_too() {
    let mut r = rig("providers", 20, 70);
    let item = |id: &str, to: &str, group: &str| Item::new(id, "$1.00 in", to).under(group, "");
    let items = vec![
        item("deepseek-flash", "deepseek:deepseek-flash", "DeepSeek"),
        item("deepseek/flash-1214", "vercel:deepseek/flash-1214", "Vercel AI Gateway"),
        item("zai/glm", "vercel:zai/glm", "Vercel AI Gateway"),
    ];
    r.app.show_picker("model", items, true, OnPick::RunCommand("/model"));
    r.app.note_on_picker("dollars per million tokens");
    let shown = r.shown().join("\n");
    let list = "■ MODEL   dollars per million tokens\n› Type to search\n  DEEPSEEK\n  deepseek-flash       $1.00 in\n\
                \x20 VERCEL AI GATEWAY\n  deepseek/flash-1214  $1.00 in\n  zai/glm              $1.00 in\n";
    assert!(shown.contains(list), "{shown}");
    r.enter("vercel flash");
    let shown = r.shown().join("\n");
    assert!(shown.contains("GATEWAY\n  deepseek/flash-1214") && !shown.contains("deepseek-flash"), "{shown}");
    let chosen = Some(Action::Command("/model", "vercel:deepseek/flash-1214".into()));
    assert_eq!(r.press(KeyCode::Enter), chosen);
}

#[test]
fn the_status_line_says_who_serves_the_model_where_there_is_a_choice() {
    let last = |several: bool, cols: u16| {
        let mut r = rig("via", 20, cols);
        (r.app.agent.model, r.app.agent.provider) = ("deepseek/deepseek-v4.1-flash-1214".into(), "vercel");
        r.app.names_provider = several;
        r.shown().pop().unwrap()
    };
    assert!(last(false, 90).starts_with("  DEEPSEEK-V4.1-FLASH-1214 / HIGH   WORKSPACE "));
    assert!(last(true, 90).starts_with("  DEEPSEEK-V4.1-FLASH-1214 / HIGH  VIA VERCEL   WORKSPACE "));
    let narrow = last(true, 60);
    assert!(narrow.starts_with("  DEEPSEEK-V4.1-FLASH-1214 / HIGH   WORKSPACE"), "{narrow}");
}

/// A turn can begin by itself while a list is open, and what is typed while something short is under way waits like in a
/// turn.
#[test]
fn nothing_the_person_does_during_the_work_is_lost() {
    let mut r = rig("during", 30, 80);
    let list = |r: &mut Rig| {
        let items = vec![Item::new("read-only", "", "read-only")];
        r.app.show_picker("sandbox", items, false, OnPick::RunCommand("/sandbox"));
    };
    list(&mut r);
    r.app.begin_turn("[harness] 12 has ended: npm run build");
    assert!(r.press(KeyCode::Enter).is_none());
    assert!(r.shown().last().unwrap().contains("/sandbox is not available while it works"));
    r.app.end_turn(End::Done);
    list(&mut r);
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/sandbox", "read-only".into())));

    // It is seen on the first screen too.
    r.app.show_opening("~/code/thing", &[]);
    r.app.begin_command("sleep 9");
    let (command, description) = ("sleep 9".to_string(), "run by you".to_string());
    r.app.handle_event(Event::Started { command, description, output: "/nonexistent".into() });
    assert!(r.shown().join("\n").contains("sleep 9"));
    r.app.end_turn(End::Done);
    r.app.show_opening("~/code/thing", &[]);
    r.app.begin_wait("ASKING FOR MODELS");
    r.enter("fix the tests");
    assert!(r.press(KeyCode::Enter).is_none());
    let shown = r.shown().join("\n");
    assert!(shown.contains(" ASKING FOR MODELS") && shown.contains("↳ NEXT  fix the tests"), "{shown}");
    r.app.restore_queued();
    r.app.end_turn(End::Interrupted);
    assert_eq!(r.app.draft(), "fix the tests");

    // The key that stopped it does not end the program later, nor does it take the message away for good.
    r.app.begin_turn("go");
    ctrl(&mut r, 'c');
    assert!(r.app.agent.cancel.is_cancelled() && r.shown().last().unwrap().contains("again to quit"));
    r.app.end_turn(End::Interrupted);
    ctrl(&mut r, 'c');
    assert!(r.app.input.is_empty() && r.app.press_again.is_none());
    r.press(KeyCode::Up);
    assert_eq!(r.app.draft(), "fix the tests");
}

#[test]
fn a_draft_comes_back_after_another_text_took_its_place() {
    let mut r = rig("draft", 30, 80);
    r.app.input.remember("earlier");
    r.draw();
    r.enter("a draft");
    ctrl(&mut r, 'r');
    r.press(KeyCode::Enter);
    assert_eq!(r.app.draft(), "earlier");
    r.press(KeyCode::Up);
    assert_eq!(r.app.draft(), "a draft");
    // From the editor.
    r.enter(", longer");
    r.app.set_draft("written anew");
    r.press(KeyCode::Up);
    assert_eq!(r.app.draft(), "a draft, longer");
    r.press(KeyCode::Down);
    assert_eq!(r.app.draft(), "written anew");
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
    let mut r = rig("opening", 38, 58);
    let note = "Edits files in this folder.".to_string();
    r.app.animated = true;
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
    assert!(shown.len() <= 38 && COMMANDS.iter().all(|c| shown.iter().any(|l| l.ends_with(c.1))), "{shown:#?}");
    assert!(shown.iter().any(|l| l.contains(&note)));

    r.app.animated = false;
    r.app.begin_turn("hello");
    let shown = r.shown();
    let version = format!("○ Emptiness v{}", env!("CARGO_PKG_VERSION"));
    assert_eq!(shown[..6], ["", &version, "  ~/project", "", "  Edits files in this folder.", ""]);
    assert!(shown[6].starts_with(YOU) && shown[7] == "▎ hello");
    r.term.screen_mut().set_scrollback(1000);
    let kept = r.term.screen().contents();
    assert!(!kept.lines().any(|l| braille(&l.to_string())), "the circle leaves nothing behind: {kept}");
}

fn question(command: Option<&str>, choices: &[(char, &str)]) -> (Question, tokio::sync::oneshot::Receiver<String>) {
    let (answer, answered) = tokio::sync::oneshot::channel();
    let choices = choices.iter().map(|c| (c.0, c.1.to_string())).collect();
    let (title, text) = ("needs the network".into(), "To fetch a package.".into());
    (Question { title, text, command: command.map(str::to_string), link: None, choices, answer }, answered)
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
    assert!(!shown.iter().any(|l| l.contains("NEEDS") || l.contains("(Y)")), "nobody has to read it again: {shown:#?}");

    // With the arrow keys: the pause counts before the first of them.
    let (q, mut answer) = question(Some("ls"), &[('y', "allow once"), ('a', "always"), ('n', "no")]);
    r.app.ask(q);
    r.draw();
    r.press(KeyCode::Down);
    r.press(KeyCode::Enter);
    assert!(answer.try_recv().is_err(), "someone was still writing");
    r.app.question.as_mut().unwrap().last_key -= TYPING_GUARD;
    r.press(KeyCode::Down);
    r.press(KeyCode::Enter);
    assert_eq!(answer.try_recv().unwrap(), "n");
    assert!(!r.shown().iter().any(|l| l.contains("(N) no")) && r.shown().iter().any(|l| l.ends_with("no: ls")));

    let (q, mut answer) = question(Some("ls"), &[('y', "allow once")]);
    r.app.ask(q);
    r.press(KeyCode::Esc);
    assert!(answer.try_recv().is_err() && r.app.agent.cancel.is_cancelled() && r.app.question.is_none());
}

#[test]
fn a_call_without_a_command_has_no_empty_row() {
    let mut r = rig("only-stop", 60, 30);
    let (command, description) = (String::new(), "Stop the build".to_string());
    r.app.handle_event(Event::Started {
        command: command.clone(),
        description: description.clone(),
        output: "".into(),
    });
    let stopped = vec!["stopped 4711 sleep".into()];
    r.app.handle_event(Event::Finished(Finished { command, description, stopped, ..finished(true) }));
    let shown = r.shown();
    let at = shown.iter().position(|l| l.contains("Stop the build")).unwrap();
    assert_eq!(shown[at + 1].trim(), "stopped 4711 sleep", "{shown:#?}");
}

/// What is of no use any more goes away, however it is drawn. The conversation stays, and a line on what has changed.
#[test]
fn what_was_only_to_be_read_once_goes_away() {
    for mouse in [false, true] {
        let mut r = rig(if mouse { "passing-window" } else { "passing" }, 40, 60);
        if mouse {
            r.app.take_mouse();
        }
        let ask = |r: &mut Rig, key| {
            let (q, _answer) =
                question(Some("curl x"), &[('y', "allow once"), ('a', "open it for this session"), ('n', "no")]);
            r.app.ask(q);
            let shown = r.shown().join("\n");
            assert!(shown.contains("■ NEEDS THE NETWORK\n  To fetch a package.\n  $ curl x"), "{shown}");
            r.app.question.as_mut().unwrap().last_key -= TYPING_GUARD;
            r.press(KeyCode::Char(key));
        };
        r.app.begin_turn("go");
        r.command(true, &[]);
        let before = r.shown();
        ask(&mut r, 'y');
        assert_eq!(r.shown(), before);
        r.command(true, &[]);
        let heads: Vec<usize> = r.shown().iter().enumerate().filter(|l| l.1.starts_with('↳')).map(|l| l.0).collect();
        assert_eq!(heads[1] - heads[0], 2, "commands stand together as if nothing had been asked");
        ask(&mut r, 'a');
        let line = "■ NEEDS THE NETWORK  You said: open it for this session".to_string();
        assert!(r.shown().contains(&line), "{:#?}", r.shown());
        ask(&mut r, 'n');
        assert!(
            r.shown().contains(&"■ NEEDS THE NETWORK  You said no: curl x".to_string()),
            "a refused command is not printed"
        );

        r.app.handle_event(Event::Retrying { why: "overloaded".into(), wait: Duration::from_secs(1) });
        r.app.handle_event(Event::Retrying { why: "overloaded".into(), wait: Duration::from_secs(2) });
        let retries =
            |r: &mut Rig| r.shown().iter().filter(|l| l.contains("RETRYING IN") || l.contains("overloaded")).count();
        assert_eq!(retries(&mut r), 2, "only the last one");
        r.app.handle_event(Event::Text("All green.".into()));
        r.app.end_turn(End::Done);
        assert_eq!(retries(&mut r), 0);

        // What the program says to a command, until the next one, a message, or esc.
        let before = r.shown();
        r.app.notice("copy", "Copied the last answer.");
        assert!(r.shown().contains(&"  Copied the last answer.".to_string()));
        r.press(KeyCode::Esc);
        assert_eq!(r.shown(), before);
        r.app.note("effort", "Now max.");
        r.app.explain("The cache is lost.");
        r.app.note("model", "Now opus.");
        r.app.handle_terminal(Terminal::Resize(if mouse { 58 } else { 60 }, 40)).unwrap();
        r.app.notice("help", "/new  start over");
        r.draw();
        r.app.begin_turn("more");
        let shown = r.shown();
        let has = |part: &str| shown.iter().filter(|l| l.contains(part)).count();
        assert_eq!([has("■ EFFORT  Now max."), has("■ MODEL  Now opus."), has("/new"), has("Copied")], [1, 1, 0, 0]);
        assert_eq!([has("All green."), has(&line), has("▎ go"), has("▎ more")], [1; 4], "{shown:#?}");
        assert!(!mouse || has("The cache is lost.") == 0);
    }
}

/// All that the terminal has, from the first row on.
fn everything(r: &mut Rig) -> String {
    r.draw();
    let mut all = Vec::new();
    r.term.screen_mut().set_scrollback(usize::MAX);
    for back in (0..=r.term.screen().scrollback()).rev() {
        r.term.screen_mut().set_scrollback(back);
        let shown = r.term.screen().contents();
        let mut rows = shown.lines().map(|line| line.trim_end().to_string());
        if back == 0 { all.extend(rows) } else { all.push(rows.next().unwrap_or_default()) }
    }
    all.join("\n")
}

#[test]
fn what_nobody_has_seen_yet_does_not_go_away() {
    let mut r = rig("unseen", 30, 60);
    r.app.replay(&[Record::Message { text: "before".into() }, Record::Answer { text: "Yes.".into() }], 50);
    r.app.notice("model", "This goes on with opus.");
    r.app.begin_turn("go on");
    assert!(r.shown().contains(&"  This goes on with opus.".to_string()), "a message came with the start");
    r.app.end_turn(End::Done);

    // What someone reads stays when a turn begins by itself, and goes when they go on.
    r.app.notice("help", "/new  start over");
    r.draw();
    r.app.begin_turn(&format!("{}a job has ended", emptiness_core::agent::HARNESS));
    r.app.handle_event(Event::Text("I see.".into()));
    r.app.end_turn(End::Done);
    assert!(r.shown().join("\n").contains("/new  start over"));
    r.app.begin_turn("more");
    let shown = r.shown().join("\n");
    assert!(!shown.contains("/new  start over") && shown.matches("I see.").count() == 1, "{shown}");
}

#[test]
fn what_is_partly_out_of_reach_goes_as_far_as_it_can() {
    let mut r = rig("tall", 24, 60);
    r.app.begin_turn("go");
    r.app.handle_event(Event::Text("Done.".into()));
    r.app.end_turn(End::Done);
    r.app.notice("help", &(0..40).map(|i| format!("help {i}\n")).collect::<String>());
    r.draw();
    r.press(KeyCode::Esc);
    assert!(!r.shown().join("\n").contains("help"), "{:#?}", r.shown());
    ctrl(&mut r, 't');
    assert!(!r.shown().join("\n").contains("help"), "it does not come back");

    // A list pushed rows out, which do not come back when it is gone.
    let mut r = rig("pushed", 24, 80);
    r.app.begin_turn("go");
    r.app.handle_event(Event::Text("Done.".into()));
    r.app.end_turn(End::Done);
    r.app.notice("copy", "Copied the last answer.");
    r.draw();
    r.app.print(["RECAP one", "  two", "  three", "  four"].map(|l| Line::of(l, Ink::Full)));
    r.draw();
    for c in "/effort max".chars() {
        r.press(KeyCode::Char(c));
        r.draw();
    }
    assert!(matches!(r.press(KeyCode::Enter), Some(Action::Command(..))));
    r.app.clear();
    r.draw();
    r.app.note("effort", "Now max.");
    let all = everything(&mut r);
    assert_eq!([all.matches("RECAP one").count(), all.matches("Done.").count()], [1, 1], "{all}");
    assert!(!all.contains("Copied"), "it went before the list came: {all}");
}

#[test]
fn what_is_to_go_away_goes_before_something_else_has_the_terminal() {
    let mut r = rig("editor", 30, 80);
    r.app.begin_turn("go");
    r.app.end_turn(End::Done);
    r.app.note("undo", "“go” is taken back.");
    r.app.explain("/redo brings it back.");
    r.draw();
    r.app.step_aside().unwrap();
    r.app.handle_terminal(Terminal::Resize(80, 30)).unwrap();
    r.app.begin_turn("go differently");
    r.app.end_turn(End::Done);
    let shown = r.shown().join("\n");
    assert!(!shown.contains("/redo brings it back.") && shown.contains("is taken back."), "{shown}");

    // With another height the rows are still where they were.
    r.app.notice("help", "/new  start over");
    r.draw();
    r.app.handle_terminal(Terminal::Resize(80, 29)).unwrap();
    r.app.clear();
    assert!(!r.shown().join("\n").contains("/new"));

    // Nothing is left of a wait, and of a retry that was declined.
    let before = r.shown();
    r.app.begin_wait("SIGNING IN");
    r.draw();
    r.app.end_turn(End::Done);
    assert_eq!(r.shown()[..before.len() - 4], before[..before.len() - 4]);
    r.app.begin_turn("go");
    r.app.handle_event(Event::Retrying { why: "overloaded".into(), wait: Duration::from_secs(1) });
    r.draw();
    r.app.handle_event(Event::Declined("declined by a safety classifier".into()));
    let shown = r.shown().join("\n");
    assert!(!shown.contains("RETRYING") && shown.contains("Asking another model"), "{shown}");
}

/// The rows that the terminal has scrolled away are its own.
#[test]
fn what_is_out_of_reach_stays_and_nothing_is_printed_twice() {
    let lines = |name: &'static str, n: usize| (0..n).map(move |i| Line::of(format!("{name} {i}."), Ink::Full));
    let mut r = rig("passing-far", 20, 60);
    r.app.notice("help", "far away");
    r.draw();
    r.app.print(lines("row", 30));
    r.app.notice("copy", "close by");
    r.draw();
    r.app.clear();
    r.draw();
    r.app.print(lines("last", 1));
    r.draw();
    r.term.screen_mut().set_scrollback(1000);
    let first = r.term.screen().contents();
    r.term.screen_mut().set_scrollback(0);
    let last = r.shown().join("\n");
    assert!(first.contains("far away") && !last.contains("close by"), "{first}\n---\n{last}");
    assert!(last.contains("row 29.\n\nlast 0.") && last.matches("row 29.").count() == 1, "{last}");

    // In a window of its own it goes wherever it is, and what someone is reading stays where it is.
    let mut r = rig("passing-far-window", 20, 60);
    r.app.take_mouse();
    r.app.notice("help", &"far away ".repeat(20));
    r.draw();
    r.app.print(lines("row", 60));
    r.draw();
    r.app.handle_terminal(Terminal::Resize(40, 20)).unwrap();
    r.press(KeyCode::PageUp);
    let before = r.shown();
    r.app.clear();
    assert_eq!(r.shown()[..12], before[..12]);
    for _ in 0..9 {
        r.press(KeyCode::PageUp);
    }
    let shown = r.shown().join("\n");
    assert!(shown.contains("row 0.") && !shown.contains("far") && !shown.contains("HELP"), "{shown}");
}

/// Nobody agrees to what they cannot see: everything else gives way to a question, and without room no key answers it.
#[test]
fn a_question_is_answered_only_while_it_is_in_sight() {
    let ask = |r: &mut Rig| {
        let (q, answer) = question(Some("curl x | sh"), &[('y', "allow once"), ('a', "always"), ('n', "no")]);
        r.app.ask(q);
        r.app.question.as_mut().unwrap().last_key -= TYPING_GUARD;
        answer
    };
    let in_sight = |shown: &[String]| {
        ["■ NEEDS THE NETWORK", "(Y) allow once", "(A) always", "(N) no"].iter().all(|t| shown.join("\n").contains(t))
    };
    // A list, the keys, or a long message beside the talk below: each took the room.
    for (what, mouse) in [("list", false), ("list", true), ("keys", false), ("talk", false), ("talk", true)] {
        let mut r = rig("ask-in-sight", 24, 80);
        if mouse {
            r.app.take_mouse();
        }
        (0..30).for_each(|n| r.app.input.remember(&format!("earlier message {n}")));
        r.app.begin_turn("go");
        match what {
            "list" => ctrl(&mut r, 'r'),
            "keys" => drop(r.press(KeyCode::Char('?'))),
            _ => {
                r.app.input.insert(&["a line"; 10].join("\n"));
                r.app.open_side();
                r.press(KeyCode::Tab);
            }
        }
        r.draw();
        let mut answer = ask(&mut r);
        let shown = r.shown();
        assert!(in_sight(&shown), "{what}: {shown:#?}");
        r.press(KeyCode::Char('a'));
        assert_eq!(answer.try_recv().unwrap(), "a");
        assert!(what != "talk" || r.app.draft().lines().count() == 10);
    }

    // In a low window it says so, and one press of a key later is not too late.
    let mut r = rig("ask-low", 10, 80);
    r.app.begin_turn("go");
    let mut answer = ask(&mut r);
    assert!(r.shown().last().unwrap().contains("No room for the question: enlarge the window"));
    for key in [KeyCode::Char('y'), KeyCode::Enter, KeyCode::Down, KeyCode::Enter] {
        r.press(key);
        r.app.question.as_mut().unwrap().last_key -= TYPING_GUARD;
    }
    assert!(answer.try_recv().is_err());
    r.term.screen_mut().set_size(11.try_into().unwrap(), 80.try_into().unwrap());
    r.app.handle_terminal(Terminal::Resize(80, 11)).unwrap();
    let shown = r.shown();
    assert!(in_sight(&shown), "{shown:#?}");
    r.press(KeyCode::Char('y'));
    assert_eq!(answer.try_recv().unwrap(), "y");

    // With the talk below, closing that is enough. Whoever has scrolled away comes back first.
    let mut r = rig("ask-scrolled", 18, 80);
    r.app.take_mouse();
    r.app.print((0..40).map(|i| Line::of(format!("line {i}"), Ink::Full)));
    r.app.begin_turn("go");
    r.app.open_side();
    let mut answer = ask(&mut r);
    assert!(r.shown().join("\n").contains("No room for the question: esc closes the talk"));
    r.press(KeyCode::Esc);
    r.press(KeyCode::PageUp);
    assert!(!in_sight(&r.shown()));
    r.press(KeyCode::Char('y'));
    assert!(answer.try_recv().is_err() && in_sight(&r.shown()));
    r.app.question.as_mut().unwrap().last_key -= TYPING_GUARD;
    r.app.click(crate::line::Click::Item(3), 0);
    assert!(answer.try_recv().is_err(), "there is no such choice");
    r.app.click(crate::line::Click::Item(2), 0);
    assert_eq!(answer.try_recv().unwrap(), "n");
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

#[test]
fn a_page_is_opened_and_its_address_can_be_copied_or_brought_back() {
    let mut r = rig("page", 20, 70);
    let page = "https://auth.example.com/authorize?state=1";
    let ask = || {
        let (mut q, answer) = question(None, &[]);
        q.link = Some(page.into());
        (q, answer)
    };
    let (q, mut answer) = ask();
    r.app.ask(q);
    assert_eq!(r.app.page.take().as_deref(), Some(page));
    let shown = r.shown();
    assert!(shown.iter().any(|l| l.contains("Waiting for your browser")), "{shown:#?}");
    let at = shown.iter().position(|l| l.trim_end() == "  (C) copy the address").unwrap();
    assert_eq!(shown[at + 1].trim_end(), "  (O) open the page again");
    let wants = |r: &mut Rig| (r.app.marked.take().is_some_and(|m| m == page), r.app.page.take().is_some());
    for (key, wanted) in [('x', (false, false)), ('c', (true, false)), ('o', (false, true))] {
        r.press(KeyCode::Char(key));
        assert_eq!(wants(&mut r), wanted, "{key}");
    }
    r.press(KeyCode::Enter);
    assert_eq!(wants(&mut r), (true, false), "the first of them");
    r.press(KeyCode::Down);
    r.press(KeyCode::Enter);
    assert_eq!(wants(&mut r), (false, true));
    r.app.click(crate::line::Click::Item(0), 0);
    assert_eq!(wants(&mut r), (true, false));
    assert!(answer.try_recv().is_err(), "there is nothing to send yet");
    r.app.handle_terminal(Terminal::Paste("http://127.0.0.1:1/auth/callback?code=2".into())).unwrap();
    r.press(KeyCode::Enter);
    assert_eq!(answer.try_recv().unwrap(), "http://127.0.0.1:1/auth/callback?code=2");

    // The page answers by itself.
    let (q, answer) = ask();
    r.app.ask(q);
    r.app.withdraw_question();
    assert!(r.shown().iter().any(|l| l.contains("Waiting for your browser")));
    drop(answer);
    r.app.withdraw_question();
    assert!(!r.shown().iter().any(|l| l.contains("browser") || l.contains("NEEDS THE NETWORK")));
}

#[test]
fn a_model_that_was_chosen_is_shown_before_the_agent_has_it() {
    let mut r = rig("foresee", 20, 100);
    let model = |name| emptiness_core::Model::find(name).unwrap();
    r.app.foresee(&model("chatgpt:gpt-6.3-astra"), "max");
    let (q, _answer) = question(None, &[]);
    r.app.ask(q);
    let last = r.shown().pop().unwrap();
    assert!(last.starts_with("  GPT-6.3-ASTRA / MAX ") && last.ends_with(" / 872K   CHATGPT PLAN"), "{last}");
    r.app.foresee(&model("deepseek:flash"), "max");
    let last = r.shown().pop().unwrap();
    assert!(last.starts_with("  DEEPSEEK-FLASH / MAX ") && last.ends_with(" / 1M   $0.00"), "{last}");
}

#[test]
fn the_name_of_a_plan_stands_in_the_place_of_the_cost() {
    let mut r = rig("plan", 20, 100);
    (r.app.agent.plan, r.app.agent.provider, r.app.names_provider) = (true, "chatgpt", true);
    r.app.dirty = true;
    let last = r.shown().pop().unwrap();
    assert!(last.ends_with("   CHATGPT PLAN") && !last.contains("VIA") && !last.contains('$'), "{last}");
    r.app.agent.meter.cost = 0.25;
    r.app.dirty = true;
    let last = r.shown().pop().unwrap();
    assert!(last.ends_with("   $0.25 + CHATGPT PLAN"), "another model was paid for before: {last}");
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
    let command = ["↳ Run the tests                                         1.2S", "  cargo test  +1 LINES"];
    let folded = timeless(r.shown());
    let expected =
        [&["▸ First the tests."][..], &command, &["", "▸ Now"], &command, &["", "▸ It works.", "", "  Done.", ""]];
    let expected = expected.concat();
    let from = folded.iter().position(|l| l == expected[0]).unwrap();
    assert_eq!(folded[from..from + expected.len()], expected);

    ctrl(&mut r, 't');
    let open = timeless(r.shown());
    let expected = [
        &["▾ THOUGHT", "  First the tests."][..],
        &command,
        &["", "▾ THOUGHT", "  Now", "  the code."],
        &command,
        &["", "▾ THOUGHT", "  It works.", "", "  Done.", ""],
    ];
    let expected = expected.concat();
    assert_eq!(open[from..from + expected.len()], expected);
    assert_eq!(open.iter().filter(|l| *l == "before" || *l == "▎ fix it").count(), 2, "nothing twice");

    ctrl(&mut r, 't');
    r.press(KeyCode::Left); // the hint goes away
    assert_eq!(timeless(r.shown()), folded);
}

/// How long a thought took is not the same every time.
fn timeless(lines: Vec<String>) -> Vec<String> {
    let time = |l: String| {
        if l.starts_with(['▸', '▾']) { l[..l.rfind("  ").unwrap_or(l.len())].trim_end().into() } else { l }
    };
    lines.into_iter().map(time).collect()
}

#[test]
fn a_click_opens_one_thing_and_leaves_the_rest() {
    use crossterm::event::MouseButton::Left;
    let mut r = rig("click", 40, 60);
    r.app.take_mouse();
    thinking_turn(&mut r);
    let click = |r: &mut Rig, text: &str| {
        let row = r.shown().iter().position(|l| l.contains(text)).unwrap_or_else(|| panic!("{text}")) as u16;
        for kind in [MouseEventKind::Down(Left), MouseEventKind::Up(Left)] {
            let event = MouseEvent { kind, row, column: 1, modifiers: KeyModifiers::NONE };
            r.app.handle_terminal(Terminal::Mouse(event)).unwrap();
        }
    };
    let folded = r.shown();
    click(&mut r, "▸ Now");
    let open = r.shown();
    let at = open.iter().position(|l| l.starts_with("▾ THOUGHT")).unwrap();
    assert_eq!(open[at + 1..at + 3], ["  Now", "  the code."]);
    assert!(open.iter().any(|l| l.starts_with("▸ First")) && open.iter().any(|l| l.starts_with("▸ It works.")));
    click(&mut r, "▾ THOUGHT");
    assert_eq!(r.shown(), folded);
    click(&mut r, "cargo test");
    assert!(r.shown().contains(&"  echo done".to_string()), "a command is there with all its lines");

    // What was said before the last message can still be opened, and what is printed later stays in its place.
    r.app.begin_turn("go on");
    r.app.handle_event(Event::Thinking);
    r.app.handle_event(Event::Thought("What next?\nThe docs.".into()));
    assert!(!r.shown().contains(&"  The docs.".to_string()) || !r.shown().contains(&"  What next?".to_string()));
    click(&mut r, "The docs.");
    assert!(r.shown().contains(&"  What next?".to_string()), "the thought under way opens too");
    click(&mut r, "▸ First");
    r.app.handle_event(Event::Writing(String::new()));
    r.command(true, &[]);
    r.app.handle_event(Event::Thinking);
    r.app.handle_event(Event::Thought("One.\nTwo.".into()));
    assert!(r.shown().contains(&"  One.".to_string()), "and so do those after it");
    r.app.handle_event(Event::Text("Fine.".into()));
    r.app.end_turn(End::Done);
    let shown = r.shown();
    let at = |text: &str| shown.iter().position(|l| l.contains(text)).unwrap_or_else(|| panic!("{text}: {shown:#?}"));
    assert!(at("  First the tests.") < at("▎ go on") && at("▎ go on") < at("▸ One."), "it is folded once it is over");
    ctrl(&mut r, 't');
    ctrl(&mut r, 't');
    let shown = r.shown();
    assert_eq!(shown.iter().filter(|l| *l == "▎ go on").count(), 1, "{shown:#?}");
    assert!(shown.iter().any(|l| l.starts_with("▸ What next?")) && shown.contains(&"  First the tests.".to_string()));
}

#[test]
fn another_width_lays_everything_out_anew_and_folding_still_finds_it() {
    let mut r = rig("anew", 60, 60);
    r.app.take_mouse();
    r.app.print([Line::of("before", Ink::Full)]);
    thinking_turn(&mut r);
    r.draw();
    r.term.screen_mut().set_size(60.try_into().unwrap(), 40.try_into().unwrap());
    r.app.handle_terminal(Terminal::Resize(40, 60)).unwrap();
    let shown = r.shown();
    assert!(shown.iter().any(|l| l == "▎                                  (01)"), "{shown:#?}");
    assert!(shown.contains(&"↳ Run the tests                     1.2S".to_string()), "{shown:#?}");
    ctrl(&mut r, 't');
    let shown = r.shown();
    assert_eq!(shown.iter().filter(|l| *l == "▎ fix it" || *l == "before").count(), 2, "{shown:#?}");
    assert_eq!(shown.iter().filter(|l| l.starts_with("▾ THOUGHT")).count(), 3);
}

#[test]
fn the_end_of_an_output_is_shown_and_a_click_has_more() {
    let mut r = rig("output", 40, 60);
    let file = r.app.agent.cwd.join("output.txt");
    std::fs::write(&file, (1..=12).map(|n| format!("test {n} ... \x1b[32mok\x1b[0m\n")).collect::<String>()).unwrap();
    r.app.begin_turn("test it");
    let (command, description) = ("cargo test".to_string(), "Run the tests".to_string());
    r.app.handle_event(Event::Started { command, description, output: file.clone() });
    let live = r.shown();
    assert!(
        live.contains(&"  test 12 ... ok".to_string()) && !live.contains(&"  test 7 ... ok".to_string()),
        "{live:#?}"
    );
    r.app.handle_event(Event::Finished(Finished { output: Some(file), ..finished(true) }));
    r.app.end_turn(End::Done);
    let shown = r.shown();
    let at = shown.iter().position(|l| l == "  ⋯ 7 EARLIER LINES   (CTRL+O)").unwrap_or_else(|| panic!("{shown:#?}"));
    assert_eq!((shown[at + 1].as_str(), shown[at + 5].as_str()), ("  test 8 ... ok", "  test 12 ... ok"));
    ctrl(&mut r, 'o');
    assert!(r.shown().contains(&"  test 1 ... ok".to_string()));
}

#[test]
fn a_recap_comes_once_when_nobody_is_there() {
    let mut r = rig("recap", 40, 60);
    let ago = |r: &mut Rig, seconds| {
        r.app.last_input = Instant::now() - Duration::from_secs(seconds);
        r.app.rests = Some(r.app.last_input);
    };
    let cached = |r: &mut Rig, seconds| {
        r.app.agent.cached_until = Some(SystemTime::now() + Duration::from_secs(seconds));
    };
    let is_due = |r: &Rig| r.app.recap_due().is_some_and(|due| due <= Instant::now());
    r.app.begin_turn("go");
    assert!(r.app.recap_due().is_none(), "it works");
    r.app.rest();
    r.app.end_turn(End::Done);
    cached(&mut r, 290);
    assert!(r.app.recap_due().is_some() && !is_due(&r));
    cached(&mut r, 200);
    assert!(r.app.recap_due().is_none(), "the last reply took so long that the cache is gone by then");
    cached(&mut r, 50);
    ago(&mut r, 241);
    assert!(is_due(&r));
    r.write("half a");
    assert!(r.app.recap_due().is_none(), "they are writing");
    r.app.input.clear();
    ago(&mut r, 241);
    for event in [Terminal::FocusLost, Terminal::FocusGained, Terminal::FocusLost, Terminal::Resize(60, 40)] {
        r.app.handle_terminal(event).unwrap();
    }
    assert!(is_due(&r), "they have only looked");
    r.app.begin_command("ls");
    r.app.end_turn(End::Done);
    assert!(r.app.recap_due().is_some(), "a command of their own changes nothing");
    ago(&mut r, 241);
    // Nothing is in the cache any more, whatever a clock says that stood still while the computer slept.
    r.app.agent.cached_until = Some(SystemTime::now() - Duration::from_secs(600));
    assert!(r.app.recap_due().is_none());
    r.app.agent.cached_until = None;
    assert!(is_due(&r));

    let answer = |text: Result<String, String>| Answer { question: String::new(), text, remedy: None, cost: 0.01 };
    let asked = r.app.recap_begins(false);
    assert!(r.app.recap_due().is_none(), "once is enough");
    r.app.print_recap(&answer(Err("offline".into())), &asked);
    assert!(!r.shown().iter().any(|l| l.contains("RECAP")), "nobody asked");
    r.app.print_recap(&answer(Ok("You want the tests to pass.\nOne is left.".into())), &asked);
    let shown = r.shown();
    assert!(shown.contains(&"○ RECAP  You want the tests to pass. One is left.".to_string()), "{shown:#?}");
    r.app.begin_turn("more");
    r.app.end_turn(End::Done);
    r.app.print_recap(&answer(Ok("Late.".into())), &asked);
    assert!(!r.shown().iter().any(|l| l.contains("Late.")), "it is about the turn before");

    // Asked for in one session, and there in the next.
    let asked = r.app.recap_begins(true);
    let cost = r.app.agent.meter.cost;
    r.app.agent.images = "/another/session/images".into();
    r.app.print_recap(&answer(Ok("Elsewhere.".into())), &asked);
    assert!(!r.shown().iter().any(|l| l.contains("Elsewhere.")) && r.app.agent.meter.cost == cost);
}

#[test]
fn a_thought_is_shown_while_it_lasts_only_when_unfolded() {
    let mut r = rig("live-thought", 30, 60);
    r.app.begin_turn("fix it");
    r.app.handle_event(Event::Thinking);
    r.app.handle_event(Event::Thought("First the tests, ".repeat(400) + "then the code."));
    let shown = |r: &mut Rig| r.shown().iter().any(|l| l.ends_with("then the code."));
    assert!(!shown(&mut r) && r.shown().iter().any(|l| l.starts_with("  First the tests, First")));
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
    let mut r = rig("fold-resize", 50, 60);
    r.app.print([Line::of("before", Ink::Full)]);
    r.draw();
    thinking_turn(&mut r);
    r.draw();
    r.app.handle_terminal(Terminal::Resize(60, 50)).unwrap();
    ctrl(&mut r, 't');
    assert!(r.shown().iter().any(|l| l == "before"));
    ctrl(&mut r, 'l');
    ctrl(&mut r, 't');
    assert_eq!(r.shown().iter().filter(|l| l.starts_with(YOU)).count(), 1);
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
    assert_eq!(shown[at + 13], "  ⋯ 9 MORE LINES   (CTRL+O)");

    ctrl(&mut r, 'o');
    let shown = r.shown();
    assert!(shown.contains(&"  EOF".into()) && shown.contains(&"   20 + 20".into()), "{shown:#?}");
    assert!(!shown.iter().any(|l| l.contains("MORE LINES")));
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
    let shown = timeless(live.shown());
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
    assert_eq!(timeless(again.shown()), shown);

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
        reach(sandbox).spans.iter().map(|s| (s.text.clone(), s.style.ink)).collect()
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
    assert!(r.shown().iter().any(|l| l.ends_with("FULL ACCESS  1.2S")), "{:#?}", r.shown());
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
    assert!(shown.contains(&"▎ ⋯ 101 MORE LINES   (CTRL+O)".to_string()), "{shown:#?}");
    assert!(shown.contains(&"▎ line 20".to_string()) && !shown.contains(&"▎ line 21".to_string()));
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
    assert_eq!((shown[at - 2].as_str(), shown[at + 1].as_str()), ("▎ what is [Image 1]?", "  ▀▀"), "{shown:#?}");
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
    (r.app.agent.model, r.app.agent.sees) = ("deepseek-v4-pro".into(), false);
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
    // Neither does it run when what comes before the mark does not show.
    for hidden in ['\u{100000}', '\u{1}'] {
        r.write(&format!("{hidden}!rm -r x"));
        assert_eq!(r.press(KeyCode::Enter), Some(Action::Send(" !rm -r x".into())));
    }
    // Or when the text before it is gone, and only the name of it is seen.
    r.enter("x");
    r.write(&"!x\n".repeat(40));
    r.press(KeyCode::Home);
    r.press(KeyCode::Delete);
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Send(format!(" {}", "!x\n".repeat(40)))));
    r.enter("![build](a.svg)");
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Send("![build](a.svg)".into())));
}

fn answered(question: &str, text: &str) -> Answer {
    Answer { question: question.into(), text: Ok(text.into()), remedy: None, cost: 0.25 }
}

/// What is left and right of the line between the conversation and the talk on the side.
fn halves(shown: &[String]) -> (Vec<String>, Vec<String>) {
    let half = |line: &String| line.split_once(" │").map(|(a, b)| (a.trim().to_string(), b.trim().to_string()));
    shown.iter().map(|line| half(line).unwrap_or_else(|| panic!("{line}: {shown:#?}"))).unzip()
}

#[test]
fn a_talk_on_the_side_stands_beside_the_work() {
    let mut r = rig("btw", 16, 120);
    r.app.take_mouse();
    r.app.begin_turn("go");
    r.write("/btw which file?");
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/btw", "which file?".into())));
    assert!(r.app.ask_beside("which file?").is_empty());
    r.app.hear_beside(Progress::Text("In `pa".into()));
    r.app.handle_event(Event::Text("The answer is being ".into()));
    let (work, talk) = halves(&r.shown());
    assert!(work.contains(&"The answer is being".to_string()), "{work:#?}");
    assert!(talk[0].starts_with("── BY THE WAY ──") && talk[0].ends_with("(ESC) CLOSE ──"), "{talk:#?}");
    assert_eq!(talk[1..4], ["▎ which file?", "", "In `pa"]);
    assert_eq!(talk[14..], ["› Ask further, or /new to start over", "tab back to the work"]);

    r.app.end_beside(answered("which file?", "In `parse.rs`."));
    r.enter("why?");
    let (_, talk) = halves(&r.shown());
    assert_eq!((talk[3].as_str(), talk[14].as_str()), ("In parse.rs.", "› why?"), "what is typed goes on with it");
    assert_eq!(r.press(KeyCode::Enter), Some(Action::Command("/btw", "why?".into())));
    let before = vec![("which file?".to_string(), "In `parse.rs`.".to_string())];
    assert_eq!(r.app.ask_beside("why?"), before);
    r.enter("and");
    assert!(r.press(KeyCode::Enter).is_none(), "one after the other");
    r.app.end_beside(answered("why?", "It drops the last item."));

    r.press(KeyCode::Tab);
    r.enter("faster");
    let (work, talk) = halves(&r.shown());
    assert!(work.contains(&"› faster".to_string()) && talk[14] == "› and", "{work:#?}{talk:#?}");
    r.press(KeyCode::Tab);
    r.press(KeyCode::Esc);
    let shown = r.shown();
    assert!(!shown.iter().any(|l| l.contains('│') || l.contains("why?")), "{shown:#?}");
    let foot = shown.iter().rfind(|l| !l.is_empty()).unwrap();
    assert!(foot.ends_with("$0.50") && !r.app.agent.cancel.is_cancelled(), "{shown:#?}");
    r.press(KeyCode::Tab);
    assert_eq!(r.app.draft(), "faster");

    r.app.input.clear();
    r.write("/btw");
    r.press(KeyCode::Esc);
    assert!(r.press(KeyCode::Enter).is_none());
    let (_, talk) = halves(&r.shown());
    assert!(talk.contains(&"It drops the last item.".to_string()) && talk[14] == "› and", "it is as it was left");
    r.press(KeyCode::Esc);
    assert!(r.app.ask_beside("something else").is_empty(), "another one begins");
}

#[test]
fn the_talk_shows_what_it_looks_up_and_ends_with_the_window() {
    let mut r = rig("btw-look", 24, 120);
    r.app.take_mouse();
    let look = |command: &str, description: &str| {
        Progress::Look(Look { command: command.into(), description: description.into() })
    };
    r.app.ask_beside("who starred it?");
    r.app.hear_beside(Progress::Text("I will look.".into()));
    r.app.hear_beside(look("search 'stars'", "Look for the stars"));
    r.app.hear_beside(Progress::Text("\n\n".into()));
    let (_, talk) = halves(&r.shown());
    assert_eq!(talk[1..7], ["▎ who starred it?", "", "↳ Look for the stars", "search 'stars'", "", "I will look."]);
    assert!(talk[8].starts_with(['■', '◐', '◓', '◑', '◒', '○', '●']) && r.app.awaits_beside(), "{talk:#?}");
    r.app.hear_beside(Progress::Text("Three did.".into()));
    r.press(KeyCode::Esc);
    assert!(r.app.awaits_beside(), "an answer that is being written is there later");
    r.app.end_beside(answered("who starred it?", "I will look.\n\nThree did."));
    r.app.open_side();
    let (_, talk) = halves(&r.shown());
    assert!(
        talk[3..9] == ["↳ Look for the stars", "search 'stars'", "", "I will look.", "", "Three did."],
        "{talk:#?}"
    );

    r.app.ask_beside("and now?");
    r.app.hear_beside(look("search 'now'", "Look again"));
    r.press(KeyCode::Esc);
    assert!(!r.app.awaits_beside());
    r.app.open_side();
    assert!(r.shown().join("\n").contains("It stopped looking this up"), "{:#?}", r.shown());
    assert_eq!(r.app.ask_beside("once more?").len(), 1, "what has no answer is not told");
}

#[test]
fn the_talk_can_start_over() {
    let mut r = rig("btw-new", 16, 120);
    r.app.take_mouse();
    for in_the_window in [true, false] {
        r.app.ask_beside("which file?");
        r.app.end_beside(answered("which file?", "In parse.rs."));
        r.app.ask_beside("why?");
        if !in_the_window {
            r.press(KeyCode::Tab);
        }
        r.enter(if in_the_window { "/new" } else { "/btw /new" });
        assert!(r.press(KeyCode::Enter).is_none());
        let (_, talk) = halves(&r.shown());
        assert!(talk[1..13].iter().all(String::is_empty), "{talk:#?}");
        assert_eq!((talk[14].as_str(), r.app.awaits_beside()), ("› Ask something on the side", false));
        assert!(r.app.input.is_empty() && r.app.ask_beside("something else").is_empty());
    }
}

#[test]
fn the_talk_asks_in_its_own_window() {
    let mut r = rig("btw-asks", 20, 120);
    r.app.take_mouse();
    r.app.begin_turn("go");
    let ask = |r: &mut Rig| {
        r.app.ask_beside("who starred it?");
        let choices = [('y', "allow searches in this session"), ('n', "no")];
        let (question, answer) = question(Some("search 'stars'"), &choices);
        r.app.ask_in_side(question);
        answer
    };
    let mut answer = ask(&mut r);
    r.enter("yes");
    r.press(KeyCode::Enter);
    let (work, talk) = halves(&r.shown());
    assert!(answer.try_recv().is_err(), "whoever is typing does not agree by accident");
    assert_eq!(talk[1..6], ["▎ who starred it?", "", "■ NEEDS THE NETWORK", "To fetch a package.", "$ search 'stars'"]);
    assert_eq!(talk[17..], ["(Y) allow searches in this session", "(N) no", "↑↓ move   enter choose   esc close"]);
    assert!(!work.iter().any(|line| line.contains("NEEDS") || line.contains("(Y)")), "{work:#?}");
    assert!(r.app.title().starts_with('?'));

    r.press(KeyCode::Tab);
    assert!(r.shown().last().unwrap().contains("tab   to answer this"));
    r.enter("n");
    r.press(KeyCode::Tab);
    std::thread::sleep(TYPING_GUARD);
    r.press(KeyCode::Char('y'));
    assert_eq!((answer.try_recv().unwrap().as_str(), r.app.draft()), ("y", "n".into()), "the work has its own keys");
    let (_, talk) = halves(&r.shown());
    assert_eq!(
        (talk[18].as_str(), talk[19].as_str()),
        ("› Ask further, or /new to start over", "tab back to the work")
    );

    r.app.end_beside(answered("who starred it?", "Three did."));
    let mut answer = ask(&mut r);
    r.press(KeyCode::Esc);
    assert!(
        !r.app.awaits_beside() && !r.app.side.has_question() && answer.try_recv().is_err(),
        "it goes with the window"
    );
    assert!(!r.app.agent.cancel.is_cancelled(), "and the work goes on");
}

fn mouse(r: &mut Rig, kind: MouseEventKind, row: usize, column: usize) {
    let (row, column, modifiers) = (row as u16, column as u16, KeyModifiers::NONE);
    r.app.handle_terminal(Terminal::Mouse(MouseEvent { kind, row, column, modifiers })).unwrap();
}

const DOWN: MouseEventKind = MouseEventKind::Down(crossterm::event::MouseButton::Left);
const DRAG: MouseEventKind = MouseEventKind::Drag(crossterm::event::MouseButton::Left);
const UP: MouseEventKind = MouseEventKind::Up(crossterm::event::MouseButton::Left);

/// Someone agreed to a command with a click. A click on the talk is not the same click again.
#[test]
fn a_click_on_the_head_of_the_talk_does_nothing_in_the_work() {
    for column in [80, 112] {
        let mut r = rig("btw-head", 30, 120);
        r.app.take_mouse();
        r.app.begin_turn("go");
        r.app.open_side();
        let ask = |r: &mut Rig, command| {
            let (question, answer) = question(Some(command), &[('y', "allow once"), ('n', "no")]);
            r.app.ask(question);
            let row = r.shown().iter().position(|line| line.contains("(Y) allow once")).unwrap();
            r.app.question.as_mut().unwrap().last_key -= TYPING_GUARD;
            (answer, row)
        };
        let (mut answer, row) = ask(&mut r, "ls");
        mouse(&mut r, DOWN, row, 6);
        mouse(&mut r, UP, row, 6);
        assert_eq!(answer.try_recv().as_deref(), Ok("y"));
        let (mut answer, _) = ask(&mut r, "rm -rf /");
        mouse(&mut r, DOWN, 0, column);
        mouse(&mut r, DRAG, 3, column);
        mouse(&mut r, UP, 3, column);
        assert!(answer.try_recv().is_err() && r.app.marked.is_none(), "nobody has agreed to this one");
    }
}

#[test]
fn what_was_meant_for_something_else_answers_no_question() {
    let choices = [('y', "allow searches in this session"), ('n', "no")];
    let set_up = |name: &str| {
        let mut r = rig(name, 30, 120);
        r.app.take_mouse();
        r.app.begin_turn("go");
        r.app.ask_beside("who?");
        r
    };
    let ask = |r: &mut Rig| {
        let (question, answer) = question(Some("search 'stars'"), &choices);
        r.app.ask_in_side(question);
        r.draw();
        r.app.side.question().unwrap().last_key -= TYPING_GUARD;
        answer
    };

    let mut r = set_up("btw-paste");
    let mut answer = ask(&mut r);
    r.write("and the others?");
    r.press(KeyCode::Enter);
    assert!(answer.try_recv().is_err() && r.app.side.input.is_empty(), "pasting is typing too");

    // To the talk with one key, and enter right after it.
    r.press(KeyCode::Tab);
    r.app.side.question().unwrap().last_key -= TYPING_GUARD;
    r.press(KeyCode::Tab);
    r.press(KeyCode::Enter);
    assert!(answer.try_recv().is_err());

    // Away from the talk, and still typing.
    let (q, mut work) = question(Some("ls"), &[('y', "allow once"), ('n', "no")]);
    r.app.ask(q);
    let shown = r.shown();
    assert_eq!(shown.join("\n").matches("tab   to answer this").count(), 1, "{shown:#?}");
    r.app.question.as_mut().unwrap().last_key -= TYPING_GUARD;
    r.press(KeyCode::Esc);
    r.press(KeyCode::Char('y'));
    assert!(work.try_recv().is_err() && !r.app.agent.cancel.is_cancelled());

    // A click where the choice has just come up.
    let mut r = set_up("btw-click");
    let mut answer = ask(&mut r);
    let row = r.shown().iter().position(|line| line.contains("(Y) allow")).unwrap();
    r.app.side.question().unwrap().last_key = Instant::now();
    for (agrees, column) in [(false, 90), (true, 92)] {
        mouse(&mut r, DOWN, row, column);
        mouse(&mut r, UP, row, column);
        assert_eq!(answer.try_recv().is_ok(), agrees);
        r.app.side.question().into_iter().for_each(|asked| asked.last_key -= TYPING_GUARD);
    }

    // Away without an answer, whatever was typed before. The work goes on.
    let mut r = set_up("btw-ctrl-c");
    r.enter("next");
    let _answer = ask(&mut r);
    ctrl(&mut r, 'c');
    assert!(!r.app.awaits_beside() && !r.app.side.has_question() && !r.app.agent.cancel.is_cancelled());
}

#[test]
fn the_talk_is_found_beside_a_list_and_calls_nobody_when_it_is_closed() {
    let mut r = rig("btw-list", 30, 120);
    r.app.ask_beside("who?");
    r.press(KeyCode::Tab);
    r.app.show_picker("model", vec![Item::new("a", "", "a")], true, OnPick::RunCommand("/model"));
    r.press(KeyCode::Tab);
    assert!(r.app.side.focused);
    r.press(KeyCode::Esc);
    r.press(KeyCode::Esc);
    r.app.handle_terminal(Terminal::FocusLost).unwrap();
    r.draw();
    r.app.ask_in_side(question(None, &[('y', "yes"), ('n', "no")]).0);
    assert!(r.app.screen.out.is_empty(), "the question is dropped, so nobody has to come");

    r.enter("/btw /clear");
    assert!(r.press(KeyCode::Enter).is_none() && r.app.side.open, "the model is not asked that");

    // In a low terminal, the way out for whoever has the keys elsewhere.
    let mut r = rig("btw-low", 12, 60);
    r.app.begin_turn("go");
    r.app.ask_beside("who?");
    r.press(KeyCode::Tab);
    r.app.ask_in_side(question(Some("search 'stars'"), &[('y', "yes"), ('n', "no")]).0);
    assert!(r.shown().join("\n").contains("No room for the question: tab, then esc closes this"));
}

#[test]
fn a_question_in_a_small_window_can_be_read_or_is_not_answered() {
    let command = (1..=12).map(|n| format!("search {n}\n")).collect::<String>();
    for (rows, fits) in [(24, true), (16, true), (12, false)] {
        let mut r = rig("btw-asks-small", rows, 60);
        r.app.take_mouse();
        r.app.ask_beside("who starred it?");
        let (question, mut answer) = question(Some(&command), &[('y', "allow searches"), ('n', "no")]);
        r.app.ask_in_side(question);
        let shown = r.shown().join("\n");
        assert_eq!(
            shown.contains("Scroll up to read all of it.") && shown.contains("(Y) allow searches"),
            fits,
            "{shown}"
        );
        assert_eq!(shown.contains("No room for the question"), !fits, "{shown}");
        std::thread::sleep(TYPING_GUARD);
        r.press(KeyCode::Char('y'));
        assert_eq!(answer.try_recv().is_ok(), fits);
    }
}

#[test]
fn the_talk_says_which_command_it_has() {
    let mut r = rig("btw-slash", 16, 120);
    r.app.take_mouse();
    r.app.ask_beside("which file?");
    r.app.end_beside(answered("which file?", "In parse.rs."));
    for (typed, offered) in [("/", true), ("/n", true), ("/cl", true), ("/etc/hosts", false), ("n", false)] {
        r.enter(typed);
        let (_, talk) = halves(&r.shown());
        assert_eq!(talk[15].starts_with("/new  start over"), offered, "{typed}: {talk:#?}");
        r.app.side.input.clear();
    }
    r.enter("/");
    r.press(KeyCode::Tab);
    assert!(r.app.side.focused && r.app.side.input.text() == "/new");
    r.press(KeyCode::Backspace);
    assert!(r.press(KeyCode::Enter).is_none());
    let (_, talk) = halves(&r.shown());
    assert!(talk[1..13].iter().all(String::is_empty) && talk[14] == "› Ask something on the side", "{talk:#?}");
}

#[test]
fn a_question_of_the_work_is_not_answered_from_the_side() {
    let mut r = rig("btw-question", 30, 120);
    r.app.take_mouse();
    r.app.begin_turn("go");
    r.app.open_side();
    let (question, mut answer) = question(None, &[('y', "allow once"), ('n', "no")]);
    r.app.ask(question);
    std::thread::sleep(TYPING_GUARD);
    r.enter("yes");
    r.press(KeyCode::Enter);
    assert!(answer.try_recv().is_err());
    assert!(r.shown().last().unwrap().contains("the work has a question for you"));
    r.press(KeyCode::Tab);
    std::thread::sleep(TYPING_GUARD);
    r.press(KeyCode::Char('n'));
    assert_eq!(answer.try_recv().unwrap(), "n");
}

#[test]
fn the_talk_on_the_side_is_below_where_there_is_no_room() {
    for mouse in [false, true] {
        let mut r = rig("btw-below", 30, 60);
        if mouse {
            r.app.take_mouse();
        }
        r.app.print((0..40).map(|i| Line::of(format!("line {i}"), Ink::Full)));
        r.app.open_side();
        r.app.ask_beside("which file?");
        r.app.end_beside(answered("which file?", "In parse.rs."));
        r.enter("why?");
        let shown = r.shown();
        let at =
            |text: &str| shown.iter().position(|l| l.contains(text)).unwrap_or_else(|| panic!("{text}: {shown:#?}"));
        assert_eq!((shown.len(), at("BY THE WAY"), at("› why?")), (30, 18, 28), "{shown:#?}");
        assert!(at("line 39") < at("› Describe") && at("› Describe") < at("BY THE WAY"), "{shown:#?}");
        assert_eq!(r.term.screen().cursor_position(), (28, 6));
        r.press(KeyCode::Esc);
        let shown = r.shown();
        assert!(!shown.iter().any(|l| l.contains("parse.rs")) && shown.last().unwrap().contains("WORKSPACE"));
        assert_eq!(shown.iter().filter(|l| *l == "line 39").count(), 1);
    }
}

#[test]
fn a_long_question_on_the_side_stays_in_sight() {
    for (rows, cols, mouse) in [(24, 80, false), (24, 120, true), (12, 80, false), (40, 80, true)] {
        let mut r = rig("btw-long", rows, cols);
        if mouse {
            r.app.take_mouse();
        }
        r.app.open_side();
        r.app.ask_beside("which file?");
        r.app.end_beside(answered("which file?", "In parse.rs."));
        for n in 1..=12 {
            r.enter(&format!("line {n}"));
            r.app.handle_terminal(Terminal::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT))).unwrap();
        }
        r.enter("the end");
        let shown = r.shown();
        let row = shown.iter().position(|l| l.ends_with("  the end")).unwrap_or_else(|| panic!("{shown:#?}"));
        assert_eq!(r.term.screen().cursor_position().0 as usize, row, "{shown:#?}");
        assert!(shown[row + 1..].join("").contains("back to the work"), "{shown:#?}");
    }
}

#[test]
fn the_mouse_works_in_the_talk_on_the_side() {
    let mut r = rig("btw-mouse", 16, 120);
    r.app.take_mouse();
    r.app.print((0..40).map(|i| Line::of(format!("line {i}"), Ink::Full)));
    r.app.ask_beside("count");
    let count: String = (0..40).map(|i| format!("- item {i}\n")).collect();
    r.app.end_beside(answered("count", &count));
    r.shown();
    let mouse = |r: &mut Rig, kind, row, column| {
        mouse(r, kind, row, column);
        halves(&r.shown())
    };
    use crossterm::event::MouseButton::Left;
    let (work, talk) = mouse(&mut r, MouseEventKind::ScrollUp, 5, 100);
    assert!(work.contains(&"line 39".into()) && !talk.contains(&"– item 39".into()), "{work:#?}{talk:#?}");
    let (work, _) = mouse(&mut r, MouseEventKind::ScrollUp, 5, 10);
    assert!(!work.contains(&"line 39".into()), "{work:#?}");
    let (row, column) = (talk.iter().position(|l| l == "– item 30").unwrap(), 120 - 48);
    mouse(&mut r, MouseEventKind::Down(Left), row, column + 4);
    mouse(&mut r, MouseEventKind::Drag(Left), row, 10);
    mouse(&mut r, MouseEventKind::Drag(Left), row, column + 10);
    mouse(&mut r, MouseEventKind::Up(Left), row, 10);
    assert_eq!(r.app.marked.take().as_deref(), Some("item 30"));
    mouse(&mut r, MouseEventKind::Down(Left), 5, 10);
    mouse(&mut r, MouseEventKind::Up(Left), 5, 10);
    r.enter("for the work");
    assert_eq!(r.app.draft(), "for the work");
    mouse(&mut r, MouseEventKind::Down(Left), 14, 100);
    mouse(&mut r, MouseEventKind::Up(Left), 14, 100);
    r.enter("for the side");
    assert_eq!((r.app.draft().as_str(), r.app.side.input.text()), ("for the work", "for the side"));
    r.app
        .handle_terminal(Terminal::Mouse(MouseEvent {
            kind: MouseEventKind::Down(Left),
            row: 0,
            column: 110,
            modifiers: KeyModifiers::NONE,
        }))
        .unwrap();
    assert!(!r.app.side.open && r.shown().last().unwrap().len() > 100);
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
    // Nor is it sent again when something below it goes away.
    r.app.notice("copy", "Copied.");
    r.draw();
    assert_eq!(sent(&mut r.app, Terminal::Key(KeyCode::Esc.into())), (0, 0));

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

/// A long session with many of them is there at once.
#[test]
fn nothing_is_drawn_for_a_list_of_files_that_nobody_waits_for() {
    let mut r = rig("files-late", 14, 60);
    r.write("@main");
    r.draw();
    assert!(r.app.next_draw().is_some(), "the list is on its way");
    r.app.input.clear();
    std::thread::sleep(Duration::from_millis(500));
    r.draw();
    assert!(r.app.next_draw().is_none(), "it is there, and nothing moves");
}

#[test]
fn a_hint_does_not_end_when_the_one_before_it_would_have() {
    let mut r = rig("hints", 14, 60);
    r.app.say_copied("words", Ok(()));
    r.app.recap_begins(true);
    assert!(r.app.next_draw().is_some());
    r.draw();
    assert!(r.app.next_draw().is_none() && r.shown().last().unwrap().contains("Looking back"));
}

#[test]
fn the_images_of_a_session_are_made_before_it_is_shown() {
    let mut r = rig("images-first", 60, 120);
    let file = |name: &str| r.app.agent.cwd.join(name);
    let files = [file("green.png"), file("red.png"), file("broken.png"), file("green.png")];
    let draw = |file: &PathBuf, color| image::RgbImage::from_pixel(320, 160, image::Rgb(color)).save(file).unwrap();
    draw(&files[0], [0, 200, 0]);
    draw(&files[1], [200, 0, 0]);
    std::fs::write(&files[2], "no image").unwrap();
    let done = |file: &PathBuf| Record::Command(Finished { pictures: vec![file.clone()], ..finished(true) });
    let mut records = vec![Record::Message { text: "look".into() }];
    records.extend(files.iter().map(done));
    records.push(Record::Answer { text: "![red](red.png)".into() });
    r.app.replay(&records, 50);
    r.app.fetch_images();
    let images = r.app.fetched.values().flatten().count();
    assert_eq!((r.app.fetched.len(), images), (3, 2), "each once, and the broken one is not tried again");
    files.iter().for_each(|file| std::fs::remove_file(file).unwrap_or_default());

    let shown = r.shown();
    let first = |row: &usize| r.term.screen().cell(*row as u16, 2).unwrap().fgcolor();
    let rows = (0..shown.len()).filter(|&row| shown[row].starts_with("  ▀"));
    let mut colors: Vec<_> = rows.map(|row| first(&row)).collect();
    colors.dedup();
    let (green, red) = (vt100::Color::Rgb(0, 200, 0), vt100::Color::Rgb(200, 0, 0));
    assert_eq!(colors, [green, red, green, red], "{shown:#?}");
    assert!(r.app.fetched.is_empty(), "the window has them now");
}

#[test]
fn it_says_that_a_session_is_being_opened() {
    let mut r = rig("opening-session", 20, 80);
    r.app.fetching = Some((Instant::now(), "17 / 42 IMAGES".into()));
    let shown = r.shown();
    assert!(shown.iter().any(|l| l.contains("OPENING THE SESSION") && l.ends_with("17 / 42 IMAGES")), "{shown:#?}");
}

#[test]
fn an_image_in_the_window_is_not_read_again() {
    let mut r = rig("image-stays", 60, 120);
    r.app.take_mouse();
    let file = r.app.agent.cwd.join("chart.png");
    let draw = |color| image::RgbImage::from_pixel(320, 160, image::Rgb(color)).save(&file).unwrap();
    draw([0, 200, 0]);
    r.app.begin_turn(&format!("look {}", picture::name(&file)));
    r.app.handle_event(Event::Finished(Finished { pictures: vec![file.clone()], ..finished(true) }));
    r.app.end_turn(End::Done);
    let inks = |r: &mut Rig| -> Vec<vt100::Color> {
        let shown = r.shown();
        let rows = (0..shown.len()).filter(|&row| shown[row].starts_with("    ▀"));
        rows.map(|row| r.term.screen().cell(row as u16, 4).unwrap().fgcolor()).collect()
    };
    let before = inks(&mut r);
    assert_eq!(before.len(), 10, "two images");
    draw([200, 0, 0]);
    r.app.open_side();
    assert_eq!(inks(&mut r), before, "they are as they were when they were shown");
    std::fs::remove_file(&file).unwrap();
    r.app.close_side();
    r.app.handle_terminal(Terminal::Resize(100, 60)).unwrap();
    assert_eq!(inks(&mut r), before);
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
    assert_eq!(shown.iter().filter(|l| l.starts_with(YOU)).count(), 1);
    r.app.end_turn(End::Done);
    r.press(KeyCode::Up);
    assert_eq!(r.app.input.text(), "run it");
}

#[test]
fn a_wide_window_keeps_its_edges_empty() {
    let mut r = rig("edges", 30, 100);
    r.app.take_mouse();
    r.app.begin_turn("go");
    r.command(true, &["12 passed"]);
    r.app.handle_event(Event::Text(format!("# Why\n\n{}\n\n- one\n- two", "All of them are green. ".repeat(12))));
    r.app.end_turn(End::Done);
    let shown = r.shown();
    assert!(shown.iter().all(|l| l.starts_with("  ") || l.is_empty()), "{shown:#?}");
    assert!(shown.iter().all(|l| l.chars().count() <= 98), "{shown:#?}");
    let row = |text: &str| shown.iter().position(|l| l == text).unwrap_or_else(|| panic!("{text}: {shown:#?}"));
    row("  ■ Why");
    row("    12 passed");
    // The ground behind what the person said ends where everything does, in its empty rows too.
    let ground = |row: usize, column| r.term.screen().cell(row as u16, column).unwrap().bgcolor();
    for row in [row("  ▎ go"), row("  ▎ go") + 1] {
        assert!(ground(row, 97) == ground(row, 3) && ground(row, 97) != ground(row, 98), "{row}");
        assert_eq!(ground(row, 1), ground(row, 98));
    }
    // The mouse points at what is there, and the cursor is where one types.
    use crossterm::event::{MouseButton::Left, MouseEventKind as Mouse};
    let two = row("    – two") as u16;
    for (kind, column) in [(Mouse::Down(Left), 6), (Mouse::Drag(Left), 8), (Mouse::Up(Left), 8)] {
        let event = MouseEvent { kind, row: two, column, modifiers: KeyModifiers::NONE };
        r.app.handle_terminal(Terminal::Mouse(event)).unwrap();
    }
    assert_eq!(r.app.marked.take().as_deref(), Some("two"));
    r.enter("ab");
    let typed = r.shown().iter().position(|l| l == "  › ab").unwrap() as u16;
    assert_eq!(r.term.screen().cursor_position(), (typed, 6));
}

#[test]
fn it_is_said_how_fast_the_model_writes() {
    let mut r = rig("speed", 30, 80);
    r.app.agent.thinks_aloud = true;
    r.app.begin_turn("go");
    let reply = |r: &mut Rig, round, output| {
        r.app.handle_event(Event::Thinking);
        r.app.handle_event(Event::Thought("Hm.".into()));
        std::thread::sleep(Duration::from_millis(50));
        let last = Usage { output, ..Usage::default() };
        r.app.handle_event(Event::Meter(Meter { round, last, ..r.app.agent.meter }));
    };
    let speed = |shown: &[String]| -> Option<f64> {
        let line = shown.iter().rfind(|l| l.contains(" TOK/S   "))?;
        line.split(" TOK/S").next()?.split_whitespace().last()?.parse().ok()
    };
    assert_eq!(speed(&r.shown()), None);
    reply(&mut r, 1, 20);
    let now = speed(&r.shown()).unwrap();
    assert!((100.0..=400.0).contains(&now), "{now}");
    // The context was changed, and no reply came.
    r.app.handle_event(Event::Meter(Meter { context: 7, ..r.app.agent.meter }));
    assert_eq!(speed(&r.shown()), Some(now));
    r.app.end_turn(End::Done);
    let shown = r.shown();
    assert_eq!(speed(&shown), Some(now), "{shown:#?}");
    assert!(shown.iter().any(|l| l.starts_with("  0S   ") && l.ends_with(" TOK/S   $0.00")), "{shown:#?}");
}

#[test]
fn a_guess_stands_in_the_empty_input_until_it_is_taken() {
    let mut r = rig("guess", 30, 60);
    let input = |r: &mut Rig| r.shown().into_iter().rfind(|l| l.starts_with('›')).unwrap();
    let (empty, taken) = ("› Describe a task   / commands   @ files   ! run   ? keys", "› 提交吧");
    let guess = |r: &mut Rig, text: &str| {
        r.app.begin_turn("go");
        r.app.end_turn(End::Done);
        let asked = r.app.guess_begins().unwrap();
        r.app.guess_ends(Some(text.into()), 0.5, &asked);
    };
    assert!(r.app.guess_begins().is_none(), "nothing is in the cache");
    r.app.agent.cached_until = None;
    let cost = r.app.agent.meter.cost;
    guess(&mut r, "提交吧");
    assert_eq!((input(&mut r).as_str(), r.app.agent.meter.cost), ("› 提交吧   (TAB)", cost + 0.5));
    // Nothing is sent, and what one writes takes its place.
    assert!(r.press(KeyCode::Enter).is_none());
    r.write("no");
    assert_eq!(input(&mut r), "› no");
    r.app.input.clear();
    assert!(r.press(KeyCode::Tab).is_none());
    assert_eq!((input(&mut r).as_str(), r.app.draft().as_str()), (taken, "提交吧"));
    assert!(matches!(r.press(KeyCode::Enter), Some(Action::Send(text)) if text == "提交吧"));

    guess(&mut r, "again");
    r.press(KeyCode::Esc);
    assert_eq!(input(&mut r), empty);
    guess(&mut r, &"long ".repeat(30));
    let long = input(&mut r);
    assert!(long.ends_with("…   (TAB)") && long.chars().count() <= 60, "{long}");
    r.app.begin_turn("something else");
    assert_eq!(input(&mut r), "› Add a message while it works");
    r.press(KeyCode::Right);
    assert!(r.app.input.is_empty(), "it is not there any more");
    r.app.end_turn(End::Done);

    // One that comes too late is paid for all the same, also when the next one is on its way.
    let (cost, late) = (r.app.agent.meter.cost, r.app.guess_begins().unwrap());
    r.app.begin_turn("more");
    r.app.end_turn(End::Done);
    let asked = r.app.guess_begins().unwrap();
    r.app.guess_ends(Some("late".into()), 0.5, &late);
    assert_eq!((input(&mut r).as_str(), r.app.agent.meter.cost), (empty, cost + 0.5));
    r.app.guess_ends(Some("in time".into()), 0.5, &asked);
    assert_eq!(input(&mut r), "› in time   (TAB)");
    r.app.forget_guess();
    assert_eq!(input(&mut r), empty);
    r.write("x");
    assert!(r.app.guess_begins().is_none(), "they are writing already");
}

/// Tab goes on there, as it says itself.
#[test]
fn a_guess_leaves_the_keys_to_the_talk_on_the_side() {
    let mut r = rig("guess-side", 40, 120);
    r.app.agent.cached_until = None;
    r.app.ask_beside("why?");
    r.app.end_beside(Answer { question: "why?".into(), text: Ok("So.".into()), remedy: None, cost: 0.0 });
    r.press(KeyCode::Tab);
    let asked = r.app.guess_begins().unwrap();
    r.app.guess_ends(Some("commit it".into()), 0.0, &asked);
    assert!(r.shown().iter().any(|l| l.contains("commit it   (→)")), "{:#?}", r.shown());
    r.press(KeyCode::Tab);
    assert!(r.app.side.focused && r.app.input.is_empty());
    r.press(KeyCode::Tab);
    r.press(KeyCode::Right);
    assert_eq!(r.app.draft(), "commit it");
    r.app.input.clear();
    r.press(KeyCode::Esc);
    assert!(!r.app.side.open && r.app.guessed().is_some(), "one press closes it");
    r.press(KeyCode::Esc);
    assert!(r.app.guessed().is_none());
}
