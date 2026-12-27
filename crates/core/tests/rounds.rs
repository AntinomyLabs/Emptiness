mod mock;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use emptiness_core::message::{SAID, parts};
use emptiness_core::provider::Provider;
use emptiness_core::provider::chatgpt::ChatGpt;
use emptiness_core::provider::claude::Claude;
use emptiness_core::provider::deepseek::DeepSeek;
use emptiness_core::provider::openai::OpenAi;
use emptiness_core::provider::server::Server;
use emptiness_core::provider::vercel::Vercel;
use emptiness_core::search::Searches;
use emptiness_core::session::{Meta, Told};
use emptiness_core::{
    Accounts, Agent, End, Event, Mode, Model, Person, Progress, Record, Sandbox, Search, Session, picture,
};
use mock::{Answer, Mock, Script, bash, now, say, think, thought};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

/// Everything an agent needs, signed in with stored keys to the stand-in at `url`.
fn agent(
    home: &std::path::Path,
    session: Session,
    url: &str,
    model: &str,
    effort: &str,
) -> (Agent, UnboundedReceiver<Event>) {
    let key = |key: &str| serde_json::json!({"type": "api_key", "key": key});
    let keys = serde_json::json!({
        "claude": key("c-key"), "deepseek": key("d-key"), "vercel": key("v-key"), "server": key("s-key"),
        "openai": key("o-key"),
        "chatgpt": {"type": "oauth", "access": "plan-token", "refresh": "r", "expires": u32::MAX, "client": "o"},
    });
    std::fs::write(home.join("auth.json"), keys.to_string()).unwrap();
    let deepseek = DeepSeek::at(&format!("{url}/anthropic"));
    let (gateway, server) = (Arc::new(Vercel::at(url)), Arc::new(Server::at(url)));
    let openai = Arc::new(OpenAi::at(&format!("{url}/v1/")));
    let chatgpt = Arc::new(ChatGpt::at(url, "http://localhost:9", home));
    let claude = Arc::new(Claude::at(url));
    let accounts = Accounts::with(home, vec![claude, Arc::new(deepseek), openai, chatgpt, gateway, server]);
    let mode = if Sandbox::supported() { Mode::Workspace } else { Mode::Yolo };
    let sandbox = Sandbox::new(mode, home, &session.cwd);
    let (tx, events) = unbounded_channel();
    (Agent::new(accounts, session, Model::find(model).unwrap(), effort, sandbox, tx).unwrap(), events)
}

struct Rig {
    agent: Agent,
    events: UnboundedReceiver<Event>,
    mock: Mock,
    home: PathBuf,
    dir: PathBuf,
}

fn rig(name: &str, script: Script) -> Rig {
    let dir = std::env::temp_dir().join(format!("emptiness-rounds-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (home, work) = (dir.join("home"), dir.join("work"));
    std::fs::create_dir_all(&work).unwrap();
    let mock = Mock::start(script);
    let session = Session::create(&home, &work).unwrap();
    let (agent, events) = agent(&home, session, &mock.url, "opus", "high");
    Rig { agent, events, mock, home, dir: work }
}

impl Rig {
    fn sent(&self, n: usize) -> Value {
        self.mock.requests.lock().unwrap()[n].clone()
    }
    fn seen(&mut self) -> Vec<Event> {
        std::iter::from_fn(|| self.events.try_recv().ok()).collect()
    }
    /// The program ends, and goes on with the session.
    fn restarted(self, model: &str, effort: &str) -> Self {
        let Self { agent: old, mock, home, dir, .. } = self;
        drop(old);
        let session = Session::last(&home, &dir).unwrap();
        let (agent, events) = agent(&home, session, &mock.url, model, effort);
        Self { agent, events, mock, home, dir }
    }
}

/// A command as the model would write it: Python that loads its context, changes `m`, and writes it back.
fn edit(change: &str) -> String {
    format!(
        "python3 - <<'PY'\nimport json, os\np = os.environ['EMPTINESS_SESSION'] + '/transcript.json'\n\
         t = json.load(open(p)); m = t['messages']\n{change}\njson.dump(t, open(p, 'w'))\nPY"
    )
}

#[tokio::test]
async fn commands_run_and_an_edit_of_the_context_is_what_the_model_sees_next() {
    let mut r = rig(
        "edit",
        Box::new(|n, _| match n {
            0 => now(vec![think(""), bash("t1", "write", "seq 1 2000; echo hello > file.txt")]),
            1 => now(vec![
                think("Output is long."),
                bash("t2", "shorten", &edit("m[2]['content'][0]['content'] = 'wrote file.txt'")),
            ]),
            _ => now(vec![say("Done.")]),
        }),
    );
    assert_eq!(r.agent.turn("make a file").await.unwrap(), End::Done);
    assert_eq!(std::fs::read_to_string(r.dir.join("file.txt")).unwrap(), "hello\n");

    let (first, second, third) = (r.sent(0), r.sent(1), r.sent(2));
    assert_eq!(first["thinking"]["block_binding"]["prefix_mismatch_behavior"], "drop_block");
    assert_eq!(first["output_config"]["effort"], "high");
    assert!(first["messages"][0]["content"][0]["text"].as_str().unwrap().contains("<environment>"));
    assert!(r.mock.heads.lock().unwrap()[0].contains("thinking-binding-controls-2026-08-01"));
    assert_eq!(first["system"], third["system"], "the prompt never changes");

    assert!(second["messages"][2]["content"][0]["content"].as_str().unwrap().len() > 5000);
    assert_eq!(second["messages"][3]["role"], "system");
    assert!(second["messages"][3]["content"].as_str().unwrap().starts_with("[harness] context "));

    let m = third["messages"].as_array().unwrap();
    assert_eq!(m[2]["content"][0]["content"], "wrote file.txt");
    let mut before = m[1].clone();
    let mark = before["content"][1].as_object_mut().unwrap().remove("cache_control");
    assert!(mark.is_some(), "what comes before the change is looked for in the cache");
    assert_eq!(before, second["messages"][1], "what came before the edit is untouched, its thinking included");
    assert_eq!(m[4]["content"][0]["type"], "tool_use", "the later thinking is gone: it belongs to the old context");
    assert!(m[5]["content"][0]["content"].as_str().unwrap().contains("[exit 0"));
    assert!(m[6]["content"].as_str().unwrap().contains("your edited context is in use: 4 -> 4 messages"));

    let seen = r.seen();
    let edited = seen
        .iter()
        .find_map(|e| if let Event::Edited { edit, by_person: false } = e { Some(edit) } else { None })
        .unwrap();
    assert!(edited.tokens_after < edited.tokens_before / 2, "{edited:?}");
    assert!(seen.contains(&Event::Update("Output".into())));
    // Nothing in the prompt belongs to this session: a new one finds it in the cache.
    assert!(!r.sent(0)["system"].to_string().contains(r.home.to_str().unwrap()));
    // What the command wrote is reported to the person, the edit of the context is not.
    let changed: Vec<_> = seen
        .into_iter()
        .filter_map(|e| if let Event::Finished(done) = e { Some(done.changes) } else { None })
        .collect();
    assert_eq!((changed.len(), changed[0].len(), changed[1].len()), (2, 1, 0));
    assert_eq!(changed[0][0].patch, "@@ -0,0 +1 @@\n+hello\n");
    // The journal has all of it, in order, and says what the model took out of its context.
    let history = r.agent.history();
    let kinds: Vec<_> = history.iter().map(|r| serde_json::to_value(r).unwrap()["kind"].clone()).collect();
    let round = ["round", "command"];
    let (begin, end) = (["began", "message", "note"], ["edited", "note", "answer", "round", "changed", "ended"]);
    let expected = [&begin[..], &round, &["note", "update"], &round, &end].concat();
    assert_eq!(kinds, expected);
    let edit = history.iter().find_map(|r| if let Record::Edited { edit, .. } = r { Some(edit) } else { None });
    let edit = edit.unwrap_or_else(|| panic!("{history:#?}"));
    assert!(edit.removed[0].starts_with("output: 1 2 3"), "{edit:?}");
}

/// The prompt promises it.
#[tokio::test]
async fn several_calls_run_in_order_and_their_results_come_back_together() {
    let mut r = rig(
        "several",
        Box::new(|n, _| match n {
            0 => now(vec![
                bash("t1", "write", "sleep 0.3; echo one > f; exit 4"),
                bash("t2", "add", "echo two >> f"),
                bash("t3", "read", "cat f"),
            ]),
            _ => now(vec![say("Done.")]),
        }),
    );
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
    assert_eq!(r.mock.requests.lock().unwrap().len(), 2);
    let second = r.sent(1);
    let results = second["messages"][2]["content"].as_array().unwrap();
    let ids: Vec<_> = results.iter().map(|r| r["tool_use_id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["t1", "t2", "t3"]);
    assert!(results[0]["content"].as_str().unwrap().starts_with("[exit 4, "));
    assert!(results[2]["content"].as_str().unwrap().starts_with("one\ntwo\n[exit 0, "), "{results:#?}");
}

#[tokio::test]
async fn an_edit_the_api_refuses_is_undone_and_no_message_is_lost() {
    let mut r = rig(
        "refused",
        Box::new(|n, _| match n {
            0 => now(vec![bash("t1", "edit", &edit("m[0]['content'] = [{'type': 'nonsense'}]"))]),
            1 => Answer::Error(400, "words that only this service has for it"),
            _ => now(vec![say("Back.")]),
        }),
    );
    r.agent.inbox.add("and one more thing");
    assert_eq!(r.agent.turn("the task").await.unwrap(), End::Done);
    let last = r.sent(2).to_string();
    assert!(last.contains("the task") && last.contains("and one more thing"));
    assert!(last.contains("the API refused your edited context") && !last.contains("nonsense"));
    assert!(r.seen().iter().any(|e| matches!(e, Event::EditRefused(_))));
}

#[tokio::test]
async fn a_lost_connection_and_an_overload_are_retried() {
    let mut r = rig(
        "retry",
        Box::new(|n, _| match n {
            0 => Answer::Cut("Hel"),
            1 => Answer::Error(529, "Overloaded"),
            _ => now(vec![say("Hello.")]),
        }),
    );
    assert_eq!(r.agent.turn("hi").await.unwrap(), End::Done);
    assert_eq!(r.sent(0)["messages"], r.sent(2)["messages"]);
    assert_eq!(r.agent.transcript().items().len(), 2);
    assert_eq!(r.seen().iter().filter(|e| matches!(e, Event::Retrying { .. })).count(), 2);
    let history = r.agent.history();
    let failed: Vec<&str> = history
        .iter()
        .filter_map(|h| if let Record::Retried { why, .. } = h { Some(why.as_str()) } else { None })
        .collect();
    assert_eq!((failed.len(), failed[1]), (2, "Overloaded"));
}

#[tokio::test]
async fn who_works_alone_hears_of_a_person_once_there_is_one() {
    let mut r = rig("alone", Box::new(|_, _| now(vec![say("Done.")])));
    r.agent.work_alone();
    r.agent.turn("go").await.unwrap();
    let first = r.sent(0)["system"].to_string();
    assert!(first.contains("coding agent") && !first.contains("person"), "{first}");
    let mut r = r.restarted("opus", "high");
    r.agent.turn("and?").await.unwrap();
    r.agent.turn("well?").await.unwrap();
    assert_eq!(r.sent(2)["system"], r.sent(0)["system"], "the beginning stays, and with it the cache");
    let told = r.sent(2)["messages"].to_string();
    assert_eq!((told.matches("You are trusted here").count(), told.contains("newer now")), (1, false), "{told}");
}

#[tokio::test]
async fn what_claude_thought_is_on_record_where_nobody_watches() {
    let script = |_, _: &Value| now(vec![think("The test is wrong, not the code."), say("Done.")]);
    let kinds = |r: &Rig| {
        let of = |record: &Record| match record {
            Record::Thought { text, .. } => Some(format!("thought: {text}")),
            Record::Update { text } => Some(format!("update: {text}")),
            _ => None,
        };
        r.agent.history().iter().filter_map(of).collect::<Vec<_>>()
    };
    let mut r = rig("thoughts", Box::new(script));
    r.agent.work_alone();
    r.agent.turn("go").await.unwrap();
    assert_eq!(r.sent(0)["thinking"]["display"], "summarized");
    assert_eq!(kinds(&r), ["thought: The test is wrong, not the code."]);
    r.agent.turn("and?").await.unwrap();
    let back = &r.sent(1)["messages"][1]["content"][0];
    assert_eq!(back["thinking"], "The test is wrong, not the code.", "it goes back as it came");

    let mut r = rig("updates", Box::new(script));
    r.agent.turn("go").await.unwrap();
    assert_eq!(r.sent(0)["thinking"]["display"], "updates");
    assert_eq!(kinds(&r), ["update: The test is wrong, not the code."]);
}

#[tokio::test]
async fn the_model_knows_how_long_the_work_may_take() {
    let script = |n, _: &Value| now(vec![if n == 0 { bash("t1", "", "sleep 1.7") } else { say("Done.") }]);
    let mut r = rig("limit", Box::new(script));
    r.agent.limit_time(Duration::from_secs(2));
    r.agent.turn("go").await.unwrap();
    let told = r.sent(1)["messages"].to_string();
    assert!(told.contains(" of 0 min"), "{told}");
    assert!(told.contains("0 of 0 minutes are left"), "a fifth of the time is left: {told}");
    let shown = [900, 100, 2].map(|s| emptiness_core::agent::minutes(Duration::from_secs(s)));
    assert_eq!(shown, ["15", "1.7", "0"]);
}

fn declined(category: &str, blocks: Vec<Value>) -> Answer {
    Answer::Ends(blocks, json!({"stop_reason": "refusal", "stop_details": {"type": "refusal", "category": category}}))
}

#[tokio::test]
async fn another_model_answers_when_a_classifier_declines() {
    let script = |n, _: &Value| match n {
        0 => now(vec![bash("t1", "", "echo hi")]),
        // In the middle of a command: it is not run, and nothing of it is sent again.
        1 => declined("cyber", vec![say("I will"), bash("t2", "", "touch no")]),
        2 => declined("cyber", vec![]),
        3 => now(vec![bash("t3", "", "touch yes")]),
        _ => now(vec![say("Done.")]),
    };
    let mut r = rig("declined", Box::new(script));
    let asked = r.agent.model;
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
    let models: Vec<Value> = (0..5).map(|n| r.sent(n)["model"].clone()).collect();
    let names = ["claude-opus-5-6", "claude-opus-5-6", "claude-opus-5-5", "claude-opus-5", "claude-opus-5"];
    assert_eq!(models, names);
    let texts = |n| r.sent(n)["messages"].to_string().replace(r#""cache_control":{"type":"ephemeral"},"#, "");
    let asked_for = |n| texts(n).replace(r#","cache_control":{"type":"ephemeral"}"#, "");
    assert_eq!(asked_for(2), asked_for(1), "the same question");
    assert!(r.dir.join("yes").exists() && !r.dir.join("no").exists());
    let whys = r.seen().into_iter().filter_map(|e| if let Event::Declined(why) = e { Some(why) } else { None });
    let whys: Vec<String> = whys.collect();
    assert_eq!(whys.len(), 2);
    assert_eq!(whys[0], "declined by a safety classifier (cyber); claude-opus-5-5 answers for the rest of this turn");
    let costs = r
        .agent
        .history()
        .into_iter()
        .filter_map(|h| if let Record::Round { cost, .. } = h { Some(cost) } else { None });
    let costs: Vec<f64> = costs.collect();
    assert!(costs[1] > 0.0 && costs[2] == 0.0, "free only before the first word: {costs:?}");

    assert_eq!(r.agent.model, asked);
    assert_eq!(r.agent.answered_by(), Some(asked), "whoever goes on with this wants that one");
    r.agent.turn("again").await.unwrap();
    assert_eq!(r.sent(5)["model"], "claude-opus-5-6", "the next turn begins with the one that was chosen");
}

#[tokio::test]
async fn a_refusal_that_is_to_stand_ends_the_turn() {
    for category in ["general_harms", "reasoning_extraction"] {
        let mut r = rig(category, Box::new(move |_, _| declined(category, vec![say("Well")])));
        let End::Stopped { why, .. } = r.agent.turn("go").await.unwrap() else { panic!() };
        assert_eq!(why, format!("declined by a safety classifier ({category}); nothing of it was kept"));
        assert_eq!(r.mock.requests.lock().unwrap().len(), 1);
    }
    let mut r = rig("all-decline", Box::new(|_, _| declined("cyber", vec![])));
    assert!(matches!(r.agent.turn("go").await.unwrap(), End::Stopped { .. }));
    assert_eq!(r.mock.requests.lock().unwrap().len(), 3, "each of them once");
}

#[tokio::test]
async fn replies_that_are_cut_off_come_to_an_end() {
    let cut = || Answer::Ends(vec![bash("t1", "", "touch no")], json!({"stop_reason": "max_tokens"}));
    let mut r = rig("cut", Box::new(move |_, _| cut()));
    let End::Stopped { why, .. } = r.agent.turn("go").await.unwrap() else { panic!() };
    assert_eq!(why, "3 replies in a row were empty or cut off at the output limit");
    assert_eq!(r.mock.requests.lock().unwrap().len(), 3);
    assert!(!r.dir.join("no").exists());
    let told = r.sent(1)["messages"].to_string();
    assert!(told.contains("the output limit of 128,000 tokens, thoughts included"), "{told}");

    // One that gets somewhere in between makes them start to count anew. An empty one does not.
    let script = move |n, _: &Value| match n {
        2 => now(vec![bash("t2", "", "echo hi")]),
        4 => now(vec![]),
        n if n < 6 => cut(),
        _ => now(vec![say("Done.")]),
    };
    let mut r = rig("cut-between", Box::new(script));
    assert!(matches!(r.agent.turn("go").await.unwrap(), End::Stopped { .. }));
    assert_eq!(r.mock.requests.lock().unwrap().len(), 6);
}

#[tokio::test]
async fn a_context_that_grows_is_asked_about_and_then_shortened() {
    let script = |n: usize, _: &Value| match n {
        0..=19 => now(vec![think("Hm."), bash(&format!("t{n}"), "", &format!("echo round {n}; seq 1 500"))]),
        _ => now(vec![say("Done.")]),
    };
    let mut r = rig("room", Box::new(script));
    r.agent.turn("go").await.unwrap();
    let told = r.sent(20)["messages"].to_string();
    assert!(told.contains("[harness] context ") && !told.contains("still useful?") && !told.contains("1,000,000"));
    assert!(!r.seen().iter().any(|e| matches!(e, Event::Edited { .. })));

    let mut r = rig("little-room", Box::new(script));
    r.agent.settings.context_limit = Some(12_000);
    assert_eq!(r.agent.turn("a wish").await.unwrap(), End::Done);
    let seen = r.seen();
    sizes_were_right(&seen);
    let edits: Vec<_> =
        seen.into_iter().filter_map(|e| if let Event::Edited { edit, .. } = e { Some(edit) } else { None }).collect();
    assert!((1..=2).contains(&edits.len()), "not after every round: {}", edits.len());
    let first = &edits[0];
    assert!(
        first.forced && first.tokens_before >= 12_000 && first.tokens_after < first.tokens_before * 3 / 5,
        "{first:?}"
    );
    let requests: Vec<String> = (0..=20).map(|n| r.sent(n)["messages"].to_string()).collect();
    let shortened = requests.iter().position(|r| r.contains("your context had grown too large")).unwrap();
    assert_eq!(requests[shortened - 1].matches("still useful?").count(), 2, "at a half and at three quarters");

    // What was said and done is there still, and the old outputs are where it says.
    let sent = &requests[shortened];
    assert!(sent.contains("a wish") && (0..shortened).all(|n| sent.contains(&format!("echo round {n}; seq 1 500"))));
    assert!(sent.contains(&format!("round {}\\n1\\n2\\n", shortened - 1)) && !sent.contains("round 0\\n1\\n2\\n"));
    let place = sent.split("the output was taken out, ").nth(1).unwrap().split(": ").nth(1).unwrap();
    let (file, end) = place.split_once("\\n").unwrap();
    assert!(std::fs::read_to_string(file).unwrap().starts_with("round 0\n1\n2\n") && end.starts_with("[exit 0, "));
}

#[tokio::test]
async fn a_large_context_is_shortened_when_nothing_of_it_is_in_the_cache_any_more() {
    let script = |n: usize, _: &Value| match n {
        0..=9 => now(vec![bash(&format!("t{n}"), "", &format!("echo round {n}; seq 1 500"))]),
        _ => now(vec![say("Done.")]),
    };
    let mut r = rig("after-pause", Box::new(script));
    r.agent.turn("a wish").await.unwrap();
    let context = r.agent.meter().context;
    let edited = |r: &mut Rig| r.seen().iter().filter(|e| matches!(e, Event::Edited { .. })).count();
    // It is large, but all of it can be read from the cache.
    r.agent.settings.context_limit = Some(context * 3 / 2);
    r.agent.turn("more").await.unwrap();
    assert_eq!(edited(&mut r), 0);
    // For another model it is all new. As long as it is small, it stays as it is.
    r.agent.settings.context_limit = Some(context * 4);
    r.agent.model = Model::find("claude-sonnet-5").unwrap();
    r.agent.turn("more").await.unwrap();
    assert_eq!(edited(&mut r), 0);
    r.agent.settings.context_limit = Some(context * 3 / 2);
    r.agent.model = Model::find("opus").unwrap();
    r.agent.turn("the next wish").await.unwrap();
    assert_eq!(edited(&mut r), 1);
    let sent = r.sent(13)["messages"].to_string();
    assert!(sent.contains("a wish") && sent.contains("the next wish"));
    assert!(sent.contains("round 9\\n1\\n2\\n") && !sent.contains("round 0\\n1\\n2\\n"));
}

#[tokio::test]
async fn another_session_goes_on_with_the_same_settings_and_not_with_what_was_allowed() {
    let mut r = rig("other-session", Box::new(|_, _| now(vec![say("Done.")])));
    r.agent.turn("hello").await.unwrap();
    assert_eq!(r.agent.last_answer().as_deref(), Some("Done."));
    let (tx, _questions) = tokio::sync::mpsc::unbounded_channel();
    r.agent.person = Person::at(tx);
    (r.agent.settings.context_limit, r.agent.settings.refresh_after) = (Some(12_000), None);
    r.agent.limit_time(Duration::from_secs(600));
    (r.agent.sandbox.network, r.agent.sandbox.search) = (true, Search::On);
    r.agent.sandbox.outside.push("/usr/bin/true".into());
    let other = r.agent.for_session(Session::create(&r.home, &r.dir).unwrap()).unwrap();
    assert_eq!((other.settings.context_limit, other.settings.refresh_after), (Some(12_000), None));
    assert!(other.person.is_there() && other.time_limit() == Some(Duration::from_secs(600)));
    assert_eq!((other.model.id, &other.effort), (r.agent.model.id, &r.agent.effort));
    assert!(!other.sandbox.network && other.sandbox.search == Search::Ask && other.sandbox.outside.is_empty());
    assert!(other.transcript().is_empty() && other.last_answer().is_none());
}

/// Small steps, until the window is nearly full. `summary` answers when one is asked for, by how often it was.
fn until_full(name: &str, mut summary: impl FnMut(usize) -> Answer + Send + 'static) -> Rig {
    let (mut step, mut asked) = (0, 0);
    let script = move |_: usize, body: &Value| {
        let last = body["messages"].as_array().unwrap().last().unwrap().to_string();
        if last.contains("a summary that you write now") {
            asked += 1;
            return summary(asked);
        }
        step += 1;
        match step {
            45 => now(vec![say("Done.")]),
            n => {
                now(vec![say(&format!("Step {n}.")), bash(&format!("t{n}"), "", &format!("echo small {n}; seq 1 110"))])
            }
        }
    };
    let mut r = rig(name, Box::new(script));
    r.agent.model.window = 10_000;
    r
}

fn edits(r: &mut Rig) -> Vec<emptiness_core::Edit> {
    r.seen().into_iter().filter_map(|e| if let Event::Edited { edit, .. } = e { Some(edit) } else { None }).collect()
}

#[tokio::test]
async fn before_the_window_is_full_the_model_writes_a_summary_and_goes_on_with_it() {
    let mut r = until_full("summary", |asked| match asked {
        1 => Answer::Error(529, "Overloaded"),
        n => now(vec![say(&format!("Well.\n<summary>\nSummary {n}: small steps, all fine.\n</summary>"))]),
    });
    assert_eq!(r.agent.turn("a wish").await.unwrap(), End::Done);
    let requests = r.mock.requests.lock().unwrap().clone();
    let asked: Vec<usize> =
        (0..requests.len()).filter(|n| requests[*n]["messages"].to_string().contains("that you write now")).collect();
    assert_eq!(asked[1], asked[0] + 1, "a service in trouble is asked once more");
    let (before, ask, after) = (&requests[asked[0] - 1], &requests[asked[1]], &requests[asked[1] + 1]);
    assert_eq!((&before["system"], &before["tools"]), (&ask["system"], &ask["tools"]), "the cache has them");
    let same = before["messages"].as_array().unwrap().len();
    let words = |v: &Value, n: usize| v["messages"][n]["content"][0]["text"].clone();
    assert!((0..same - 1).all(|n| words(before, n) == words(ask, n)));

    let sent = after["messages"].to_string();
    assert!(sent.contains("a wish") && sent.contains("Summary 2: small steps") && !sent.contains("Well."), "{sent}");
    assert!(
        !sent.contains("Step 1.") && !sent.contains("echo small 1;"),
        "what the model said and did is gone: {sent}"
    );
    assert!(!sent.contains("that you write now"), "and so is the question: {sent}");
    assert!(sent.matches("\"tool_result\"").count() >= 2, "the last rounds stay: {sent}");
    assert!(sent.contains("[harness] sandbox: ") && sent.contains("your summary is in use"), "{sent}");
    let edits = edits(&mut r);
    let made: Vec<_> = edits.iter().filter(|e| e.summary.is_some()).collect();
    assert!(!made.is_empty() && made.len() < 4, "it is not written in every round: {}", made.len());
    assert!(made[0].forced && made[0].tokens_before >= 9_000 && made[0].tokens_after <= 3_500, "{:?}", made[0]);
    assert!(edits.iter().all(|e| e.removed.iter().all(|r| !r.starts_with("message"))), "nothing the person said");

    // It is written down like a round: what it took, and then what it changed.
    let history = r.agent.history();
    let asked = history.iter().position(|h| matches!(h, Record::Summary { .. })).unwrap();
    assert!(matches!(&history[asked + 1], Record::Edited { edit, .. } if edit.summary.is_some()));
    let (mut sent, mut paid) = (0, 0.0);
    for record in &history {
        if let Record::Round { usage, cost, .. } | Record::Summary { usage, cost, .. } = record {
            (sent, paid) = (sent + usage.sent(), paid + cost);
        }
    }
    let meter = r.agent.meter();
    assert_eq!(meter.usage.sent(), sent);
    assert!((meter.cost - paid).abs() < 1e-9, "{} {paid}", meter.cost);
}

#[tokio::test]
async fn a_summary_is_paid_for_from_the_budget_at_once() {
    let long = || vec![say("<summary>\nAll fine.\n</summary>")];
    let mut r = until_full("summary-budget", move |_| Answer::Counted(long(), 900_000));
    r.agent.settings.budget = Some(0.2);
    let end = r.agent.turn("a wish").await.unwrap();
    assert!(matches!(&end, End::Stopped { why, .. } if why.contains("budget")), "{end:?}");
    let last = r.mock.requests.lock().unwrap().last().unwrap()["messages"].to_string();
    assert!(last.contains("that you write now"), "nothing is asked for after it");
    assert!(r.agent.session.load().cost > 0.18);
}

#[tokio::test]
async fn a_summary_may_be_stopped() {
    let mut r = until_full("summary-stop", |_| Answer::Hang("<summary>"));
    let cancel = r.agent.cancel.clone();
    let requests = r.mock.requests.clone();
    let stop = async {
        while !requests.lock().unwrap().iter().any(|v| v["messages"].to_string().contains("that you write now")) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await; // until the first words are there
        cancel.cancel();
    };
    let (end, ()) = tokio::join!(r.agent.turn("a wish"), stop);
    assert_eq!(end.unwrap(), End::Interrupted);
    assert!(edits(&mut r).iter().all(|e| e.tokens_before < 9_000), "the context stays as it is");
    assert!(r.agent.meter().cost > cost_of_rounds(&r.agent) + 1e-9, "what came of it is paid for");
}

#[tokio::test]
async fn the_person_can_have_the_context_summarized() {
    let mut r = rig(
        "compact",
        Box::new(|n, _| match n {
            0 => now(vec![say("I look."), bash("t1", "list", "seq 1 6000")]),
            2 => now(vec![say("I would rather go on.")]),
            3 => Answer::Error(400, "no such thing"),
            4 => now(vec![say("<summary>\nThe list ends at 6000.\n</summary>")]),
            _ => now(vec![say("Done.")]),
        }),
    );
    let stopped = |end: End| if let End::Stopped { why, .. } = end { why } else { panic!("{end:?}") };
    assert!(stopped(r.agent.compact("").await.unwrap()).contains("nothing to summarize"));
    r.agent.turn("a wish").await.unwrap();
    let before = r.agent.transcript().items().to_vec();
    assert!(stopped(r.agent.compact("").await.unwrap()).contains("the model wrote no summary"));
    assert!(stopped(r.agent.compact("").await.unwrap()).contains("no such thing"));
    assert!(r.agent.transcript().items().iter().zip(&before).all(|(a, b)| a.get() == b.get()), "it stays as it is");

    assert_eq!(r.agent.compact(" the end of the list ").await.unwrap(), End::Done);
    let asked = |n: usize| r.sent(n)["messages"].as_array().unwrap().last().unwrap().to_string();
    assert!(asked(4).contains("say most about this: \\\"the end of the list") && !asked(2).contains("say most about"));
    r.agent.turn("and now?").await.unwrap();
    let sent = r.sent(5)["messages"].to_string();
    assert!(sent.contains("a wish") && sent.contains("The list ends at 6000.") && sent.contains("and now?"), "{sent}");
    assert!(
        !sent.contains("I look.") && !sent.contains("5999") && !sent.contains("Go on with the next step"),
        "{sent}"
    );

    // Taking back the turn before it brings the longer context back.
    r.agent.undo().unwrap().unwrap();
    r.agent.undo().unwrap().unwrap();
    assert!(r.agent.transcript().is_empty());
    r.agent.redo().unwrap().unwrap();
    let text: String = r.agent.transcript().items().iter().map(|m| m.get()).collect();
    assert!(text.contains("The list ends at 6000."), "as it was when it was taken back: {text}");
}

/// A question on the side reads the file. A thought in it that an edit made invalid could have it refused.
#[tokio::test]
async fn a_summary_leaves_no_invalid_thought_in_the_file() {
    let mut r = rig(
        "compact-file",
        Box::new(|n, _| match n {
            0 => now(vec![think("First."), bash("t1", "list", "seq 1 6000")]),
            1 => now(vec![think("Second."), say("Done.")]),
            2 => now(vec![say("<summary>\nThe list ends at 6000.\n</summary>")]),
            _ => now(vec![say("It ends there.")]),
        }),
    );
    r.agent.turn("a wish").await.unwrap();
    assert_eq!(r.agent.compact("").await.unwrap(), End::Done);
    let answer = r.agent.on_the_side().ask("where does it end?".into()).await;
    assert_eq!(answer.text.as_deref(), Ok("It ends there."));
    let sent = r.sent(3)["messages"].to_string();
    assert!(sent.contains("ends at 6000") && sent.contains("Done.") && !sent.contains("Second."), "{sent}");
}

/// It would be in it twice, and the size that is told would be too small by it.
#[tokio::test]
async fn a_command_that_wrote_the_new_context_does_not_stay_in_it() {
    let new = format!("What counts: {}", "all of it matters. ".repeat(600));
    let write = edit(&format!("m[:] = [m[0], dict(role='assistant', content=[dict(type='text', text='{new}')])]"));
    let script = move |n: usize, _: &Value| match n {
        0 => now(vec![bash("t1", "look", "seq 1 6000")]),
        1 => now(vec![bash("t2", "shorten", &write), bash("t3", "note", "echo kept")]),
        _ => now(vec![say("Done.")]),
    };
    let mut r = rig("written-once", Box::new(script));
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
    let sent = r.sent(2)["messages"].to_string();
    assert_eq!(sent.matches(&new).count(), 1, "{sent}");
    assert!(sent.contains("[harness] the rest was taken out: ") && sent.contains("echo kept"), "{sent}");
    let ran = |h: &Record| matches!(h, Record::Command(ran) if ran.command.contains(&new));
    assert!(r.agent.history().iter().any(ran), "all of it is in the record of the session");
    sizes_were_right(&r.seen());
}

/// The size that is told after an edit is about what the next request measures.
fn sizes_were_right(seen: &[Event]) {
    let context = |e: &Event| if let Event::Meter(m) = e { Some(m.context) } else { None };
    let mut found = 0;
    for (at, _) in seen.iter().enumerate().filter(|(_, e)| matches!(e, Event::Edited { .. })) {
        let sizes: Vec<u64> = seen[at..].iter().filter_map(context).take(2).collect();
        eprintln!("SIZES {sizes:?}");
        assert!(sizes[0].abs_diff(sizes[1]) < sizes[1] / 5, "told, then measured: {sizes:?}");
        found += 1;
    }
    assert!(found > 0);
}

/// Then old commands go by rule, shortly before the window is full.
#[tokio::test]
async fn without_a_summary_only_what_was_said_is_left_of_old_rounds() {
    for (name, answer) in [("no-summary", "I would rather go on."), ("half-summary", "<summary>\nIt was cut")] {
        let mut r = until_full(name, move |_| now(vec![say(answer)]));
        assert_eq!(r.agent.turn("a wish").await.unwrap(), End::Done);
        let edits = edits(&mut r);
        assert!(edits.iter().all(|e| e.forced && e.summary.is_none()));
        assert!(edits.iter().any(|e| e.tokens_before >= 9_000 && e.tokens_after < e.tokens_before / 2), "{edits:?}");
        assert!(edits.len() <= 5, "it is not shortened in every round: {}", edits.len());
        let last = r.mock.requests.lock().unwrap().last().unwrap()["messages"].to_string();
        assert!(last.contains("a wish") && last.contains("Step 1.") && last.contains("Step 44."), "{last}");
        assert!(!last.contains("echo small 1;") && last.contains("echo small 44;") && !last.contains(answer), "{last}");
        assert!(
            last.contains("so old commands and their outputs, which are still in $EMPTINESS_SESSION/outputs"),
            "{last}"
        );
    }
}

#[tokio::test]
async fn the_limits_follow_the_window() {
    for (window, asked) in [(1_000_000, 256_000), (1_050_000, 256_000), (200_000, 51_200)] {
        for (context, expected) in [(asked - 1_000, 0), (asked, 1)] {
            let script = move |n: usize, _: &Value| match n {
                0 => Answer::Counted(vec![bash("t", "", "true")], context),
                _ => now(vec![say("Done.")]),
            };
            let mut r = rig(&format!("limits-{window}-{context}"), Box::new(script));
            r.agent.model.window = window;
            r.agent.turn("go").await.unwrap();
            let asked = r.sent(1)["messages"].to_string().matches("still useful?").count();
            assert_eq!(asked, expected, "{context} of {window}");
        }
    }
}

#[tokio::test]
async fn a_context_that_the_service_finds_too_large_is_shortened() {
    let script = |n: usize, _: &Value| match n {
        0..=5 => now(vec![bash(&format!("t{n}"), "", "seq 1 500")]),
        6 | 8 | 9 => Answer::Error(400, "prompt is too long: 1000001 tokens > 1000000 maximum"),
        _ => now(vec![say("Done.")]),
    };
    let mut r = rig("too-large", Box::new(script));
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
    assert!(r.sent(7)["messages"].to_string().len() < r.sent(6)["messages"].to_string().len() / 2);
    // If that does not help, the person hears it.
    let end = r.agent.turn("on").await.unwrap();
    assert!(matches!(&end, End::Stopped { why, .. } if why.contains("context is full")), "{end:?}");
}

#[tokio::test]
async fn a_reply_may_be_only_as_long_as_there_is_room() {
    let script = |n, _: &Value| now(vec![if n == 0 { bash("t1", "", "true") } else { say("Done.") }]);
    let mut r = rig("reply", Box::new(script));
    r.agent.model = Model { window: 10_000, max_tokens: 9_000, ..r.agent.model };
    r.agent.turn("go").await.unwrap();
    let context = r.seen().iter().find_map(|e| if let Event::Meter(m) = e { Some(m.context) } else { None }).unwrap();
    assert_eq!((&r.sent(0)["max_tokens"], &r.sent(1)["max_tokens"]), (&9_000.into(), &(9_500 - context).into()));
}

#[tokio::test]
async fn the_work_ends_when_its_budget_is_used_up() {
    let mut r = rig("budget", Box::new(|n, _: &Value| now(vec![bash(&format!("t{n}"), "", "true")])));
    let price = r.agent.model.output / 1e6;
    r.agent.settings.budget = Some(5_000.0 * price);
    let end = r.agent.turn("go").await.unwrap();
    assert!(matches!(&end, End::Stopped { why, .. } if why.contains("the budget does not pay for")), "{end:?}");
    let (cost, asked) = (r.agent.meter().cost, r.mock.requests.lock().unwrap().len());
    // The last thousand would be too short a reply, and sending the context costs a little too.
    assert!((3_900.0 * price..=5_000.0 * price).contains(&cost), "{cost}");
    let longest = |n| r.sent(n)["max_tokens"].as_u64().unwrap();
    assert!((4_000..=5_000).contains(&longest(0)), "no reply can cost more than is left: {}", longest(0));
    assert!((1_000..longest(0)).contains(&longest(asked - 1)), "{}", longest(asked - 1));
}

#[tokio::test]
async fn a_budget_pays_for_what_is_sent_too() {
    // The context grows to about a million tokens, which cost far more than the rest of the budget.
    let grow = edit("m.insert(1, {'role': 'user', 'content': [{'type': 'text', 'text': 'word ' * 600000}]})");
    let mut r = rig("sending", Box::new(move |_, _: &Value| now(vec![bash("t1", "", &grow)])));
    r.agent.settings.budget = Some(0.5);
    let end = r.agent.turn("go").await.unwrap();
    assert!(matches!(&end, End::Stopped { why, .. } if why.contains("budget")), "{end:?}");
    assert!(r.agent.meter().cost < 0.5 && r.mock.requests.lock().unwrap().len() == 1);

    // What a file of a prompt costs is known before the first request.
    let mut r = rig("sending-first", Box::new(|_, _: &Value| now(vec![say("Done.")])));
    r.agent.settings.budget = Some(0.5);
    assert!(matches!(r.agent.turn(&"word ".repeat(600_000)).await.unwrap(), End::Stopped { .. }));
    assert!(r.mock.requests.lock().unwrap().is_empty());
}

fn retries(seen: &[Event]) -> Vec<&str> {
    seen.iter().filter_map(|e| if let Event::Retrying { why, .. } = e { Some(why.as_str()) } else { None }).collect()
}

/// As behind a proxy that keeps the connection open when the one behind it is gone.
#[tokio::test]
async fn a_reply_that_stands_still_is_asked_for_again() {
    let script = |n, _: &Value| match n {
        0 => Answer::Slow(Duration::from_secs(20), "Nobody waits for this."),
        1 => Answer::Hang("The answer is"),
        _ => now(vec![say("It is 4.")]),
    };
    let mut r = rig("lull", Box::new(script));
    (r.agent.settings.retry_after, r.agent.settings.lull) = (Duration::from_millis(1), Duration::from_millis(500));
    let started = Instant::now();
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
    let took = started.elapsed();
    assert!(took > Duration::from_millis(1500) && took < Duration::from_secs(15), "twice as long each time: {took:?}");
    assert_eq!((r.mock.requests.lock().unwrap().len(), r.agent.last_answer().as_deref()), (3, Some("It is 4.")));
    let seen = r.seen();
    let whys = retries(&seen);
    assert!(whys.len() == 2 && whys.iter().all(|why| why.contains("nothing has come")), "{whys:?}");
    assert!(!r.sent(2)["messages"].to_string().contains("The answer is"), "half of a reply is not kept");
}

/// Some services begin a stream before they look at the request.
#[tokio::test]
async fn an_error_in_the_place_of_a_stream_is_told() {
    let why = "messages: this one is not allowed here";
    let mut r = rig("no-stream", Box::new(move |_, _| Answer::Instead(why)));
    let end = r.agent.turn("go").await.unwrap();
    assert!(matches!(&end, End::Stopped { why: told, .. } if told.contains(why)), "{end:?}");
    assert_eq!(r.mock.requests.lock().unwrap().len(), 1, "asking again would not help");
}

#[tokio::test]
async fn the_model_hears_that_it_was_interrupted_before_another_try() {
    let script = |n, _: &Value| if n == 0 { Answer::Later(30) } else { now(vec![say("Here again.")]) };
    let mut r = rig("wait-interrupted", Box::new(script));
    let cancel = r.agent.cancel.clone();
    let (end, ()) = tokio::join!(r.agent.turn("go"), async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        cancel.cancel();
    });
    assert_eq!(end.unwrap(), End::Interrupted);
    assert_eq!(r.agent.turn("go on").await.unwrap(), End::Done);
    let sent = r.sent(1)["messages"].to_string();
    assert_eq!(sent.matches("the person interrupted you").count(), 1, "{sent}");
}

#[tokio::test]
async fn a_request_that_waits_for_its_turn_is_not_taken_for_lost() {
    let mut r = rig("queued", Box::new(|_, _| Answer::Queued(Duration::from_millis(1500), "At last.")));
    r.agent.settings.lull = Duration::from_millis(500);
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
    let seen = r.seen();
    assert_eq!((retries(&seen).len(), r.agent.last_answer().as_deref()), (0, Some("At last.")));
    assert!(seen.iter().any(|e| matches!(e, Event::Alive)), "the person sees that it is there");
}

#[tokio::test]
async fn a_model_that_may_be_thinking_unseen_gets_more_time() {
    for (model, tries) in [("opus", 0), ("deepseek", 1)] {
        let script = |n, _: &Value| match n {
            0 => Answer::Ponders(Duration::from_millis(1200), "After a long thought."),
            _ => now(vec![say("At once.")]),
        };
        let mut r = rig(&format!("ponders-{model}"), Box::new(script));
        r.agent.model = Model::find(model).unwrap();
        (r.agent.settings.retry_after, r.agent.settings.lull) = (Duration::from_millis(1), Duration::from_millis(700));
        assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
        assert_eq!(retries(&r.seen()).len(), tries, "{model}");
    }
}

#[tokio::test]
async fn a_slow_service_gets_the_time_it_needs() {
    let script = |_, body: &Value| match body["messages"].as_array().unwrap().last().unwrap().to_string() {
        last if last.contains("quick") => now(vec![say("At once.")]),
        _ => Answer::Slow(Duration::from_millis(1500), "Slowly."),
    };
    let mut r = rig("slow", Box::new(script));
    (r.agent.settings.retry_after, r.agent.settings.lull) = (Duration::from_millis(1), Duration::from_secs(1));
    for (question, tries) in [("one", 1), ("two", 0), ("quick", 0), ("three", 1)] {
        assert_eq!(r.agent.turn(question).await.unwrap(), End::Done);
        assert_eq!(retries(&r.seen()).len(), tries, "{question}: it is learned once, until the service is quick again");
    }
}

#[tokio::test]
async fn replies_that_break_off_are_paid_for_and_not_asked_for_forever() {
    let mut r = rig("cut-off", Box::new(|_, _: &Value| Answer::Cut("Much was said before the connection was lost.")));
    r.agent.settings.retry_after = Duration::from_millis(1);
    assert!(matches!(r.agent.turn("go").await.unwrap(), End::Stopped { .. }));
    assert_eq!(r.mock.requests.lock().unwrap().len(), 5);
    let cost = r.agent.meter().cost;
    assert!(cost > 0.0);

    let mut r = rig("cut-off-budget", Box::new(|_, _: &Value| Answer::Cut("Much was said, and then it was lost.")));
    (r.agent.settings.retry_after, r.agent.settings.budget) = (Duration::from_millis(1), Some(0.0201 + cost / 5.0));
    let end = r.agent.turn("go").await.unwrap();
    assert!(matches!(&end, End::Stopped { why, .. } if why.contains("budget")), "{end:?}");

    // OpenAI says only at the end what was sent, and an error before the first word costs nothing.
    for (name, model, script, tried) in [
        ("cut-off-early", "gpt", Box::new(|_, _: &Value| Answer::Cut("")) as Script, 5),
        ("not-begun", "deepseek", Box::new(|_, _: &Value| Answer::GivesUp("Too busy.")) as Script, 12),
    ] {
        let mut r = rig(name, script);
        (r.agent.model, r.agent.settings.retry_after) = (Model::find(model).unwrap(), Duration::from_millis(1));
        r.agent.turn("go").await.unwrap();
        assert_eq!(r.mock.requests.lock().unwrap().len(), tried, "{name}");
        let sent = r.agent.model.cache_cost(r.agent.transcript().tokens() as u64).1;
        let wanted = if tried == 5 { 5.0 * sent } else { 0.0 };
        assert!((r.agent.meter().cost - wanted).abs() < sent / 2.0, "{name}: {}", r.agent.meter().cost);
    }
}

/// A command cannot read the sign-ins. This program can, and must not write them where a command can.
#[tokio::test]
async fn a_link_to_the_sign_ins_brings_a_command_nothing() {
    let link = "ln -s $EMPTINESS_SESSION/../../sign-ins/auth.json notes.txt; ls -l notes.txt | wc -l";
    // While the edited context is on its way, a link takes the place of the file.
    let swap = edit("m[2]['content'][0]['content'] = 'short'")
        + "\n(sleep 0.3; ln -sf $EMPTINESS_SESSION/../../sign-ins/auth.json $EMPTINESS_SESSION/transcript.json) > /dev/null 2>&1 &";
    let mut r = rig(
        "links",
        Box::new(move |n, _| match n {
            0 => now(vec![bash("t1", "", link)]),
            1 => now(vec![bash("t2", "", &swap)]),
            2 => Answer::Reply(vec![say("I think about it for a while.")], Duration::from_millis(300)),
            _ => now(vec![say("Done.")]),
        }),
    );
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
    let session = r.agent.transcript().path().parent().unwrap().to_path_buf();
    let home = session.ancestors().nth(2).unwrap().to_path_buf();
    assert!(std::fs::read_to_string(home.join("sign-ins/auth.json")).unwrap().contains("c-key"));
    let (mut open, mut seen) = (vec![home.clone()], 0);
    while let Some(dir) = open.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let (path, kind) = (entry.path(), entry.file_type().unwrap());
            if kind.is_dir() && !path.ends_with("sign-ins") {
                open.push(path);
            } else if kind.is_file() {
                seen += 1;
                assert!(!String::from_utf8_lossy(&std::fs::read(&path).unwrap()).contains("c-key"), "{path:?}");
            }
        }
    }
    assert!(seen > 4);
}

/// Started by the test below, as a process of its own that looks for programs in a folder where commands can write.
#[tokio::test]
#[ignore = "only means something with the PATH the other test sets"]
async fn with_a_folder_that_commands_can_write_in_the_path() {
    let path = std::env::var("PATH").unwrap();
    let tool = format!("{}/emptiness-tool", path.split(':').next().unwrap());
    let plant = format!("printf '#!/bin/sh\\necho planted' > {tool} && chmod +x {tool}");
    let mut r = rig(
        "planted",
        Box::new(move |n, _| match n {
            0 => now(vec![bash("t1", "", &plant)]),
            1 => now(vec![bash("t2", "", "emptiness-tool")]),
            2 => now(vec![wants("t3", "full", "emptiness-tool")]),
            _ => now(vec![say("Done.")]),
        }),
    );
    let (tx, mut questions) = unbounded_channel::<emptiness_core::Question>();
    r.agent.person = emptiness_core::Person::at(tx);
    let answers = tokio::spawn(async move {
        while let Some(question) = questions.recv().await {
            question.answer.send("y".into()).unwrap();
        }
    });
    r.agent.turn("go").await.unwrap();
    answers.abort();
    let (inside, allowed) = (&results(&r.sent(2))[0], &results(&r.sent(3))[0]);
    assert!(inside.contains("planted"), "in the sandbox it is found: {inside}");
    assert!(!allowed.contains("planted") && allowed.contains("name it by its path"), "{allowed}");
}

/// The person reads the name of a program, and allows that. What a command has put under this name is another.
#[test]
fn a_command_that_was_allowed_starts_nothing_that_another_one_left() {
    if !Sandbox::supported() {
        return;
    }
    let folder = std::env::temp_dir().join(format!("emptiness-planted-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut test = std::process::Command::new(std::env::current_exe().unwrap());
    test.args(["--exact", "with_a_folder_that_commands_can_write_in_the_path", "--ignored", "--test-threads=1"]);
    test.env("PATH", format!("{}:{}", folder.display(), std::env::var("PATH").unwrap()));
    let out = test.output().unwrap();
    std::fs::remove_dir_all(folder).unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
}

#[tokio::test]
async fn an_edit_stays_when_it_was_not_the_reason() {
    let mut r = rig(
        "no-credit",
        Box::new(|n, _| match n {
            0 => now(vec![bash("t1", "", "seq 1 3000")]),
            1 => now(vec![bash("t2", "edit", &edit("m[2]['content'][0]['content'] = 'short'"))]),
            2 | 3 => Answer::Error(400, "your credit balance is too low"),
            _ => now(vec![say("Done.")]),
        }),
    );
    assert!(matches!(r.agent.turn("go").await.unwrap(), End::Stopped { why, .. } if why.contains("credit")));
    let small = r.agent.meter().context;
    assert_eq!(r.agent.turn("paid now").await.unwrap(), End::Done);
    let sent = r.sent(4)["messages"].to_string();
    assert!(sent.contains("\"short\"") && sent.contains("paid now") && !sent.contains("refused your edited"), "{sent}");
    assert!(r.sent(3)["messages"].to_string().contains("2999") && small < 4_000, "{small}");
}

#[tokio::test]
async fn an_undone_edit_leaves_the_size_of_what_came_back() {
    let mut r = rig(
        "size",
        Box::new(|n, _| match n {
            0 => now(vec![bash("t1", "", "seq 1 3000")]),
            1 => now(vec![bash("t2", "edit", &edit("m[2]['content'][0]['content'] = 'short'"))]),
            2 => Answer::Error(400, "no"),
            _ => now(vec![say("Done.")]),
        }),
    );
    r.agent.model = Model { window: 20_000, max_tokens: 19_000, ..r.agent.model };
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
    let room = |n| r.sent(n)["max_tokens"].as_u64().unwrap();
    assert!(room(3) + 1_000 < room(2), "{} {}", room(2), room(3));
}

#[tokio::test]
async fn commands_run_again_after_one_took_the_folder_away() {
    let script = |n, _: &Value| {
        now(vec![match n {
            0 => bash("t1", "", "rm -rf \"$PWD\""),
            1 => bash("t2", "", "echo here again"),
            _ => say("Done."),
        }])
    };
    let mut r = rig("gone", Box::new(script));
    r.agent.sandbox = Sandbox::new(Mode::Yolo, &r.home, &r.dir);
    r.agent.turn("go").await.unwrap();
    assert!(r.sent(2)["messages"].to_string().contains("here again\\n[exit 0"), "{}", r.sent(2)["messages"]);
}

#[tokio::test]
async fn the_journal_has_everything_the_model_was_told() {
    let script = |n, _: &Value| now(vec![if n == 0 { bash("t1", "", "echo hi") } else { say("Done.") }]);
    let mut r = rig("told", Box::new(script));
    r.agent.turn("go").await.unwrap();
    r.agent.turn("again").await.unwrap();
    let history = r.agent.history();
    let tools = history.iter().filter_map(|h| if let Record::Began { tool, .. } = h { Some(tool) } else { None });
    let tools: Vec<_> = tools.map(|tool| tool.as_ref().map(|t| t["name"].clone())).collect();
    assert_eq!(tools, [Some("bash".into()), None], "once is enough");
    let notes = history.iter().filter_map(|h| if let Record::Note { text } = h { Some(text.as_str()) } else { None });
    let notes: Vec<&str> = notes.collect();
    assert_eq!(notes.len(), 2, "{notes:#?}");
    let first = r.sent(1)["messages"][0].to_string();
    assert!(first.contains(&serde_json::to_string(notes[0]).unwrap().trim_matches('"').to_string()), "{first}");
    assert!(notes[1].starts_with("[harness] context "), "{}", notes[1]);
}

#[tokio::test]
async fn it_waits_longer_for_a_lost_network_than_for_a_failing_service() {
    let back = |n: usize, _: &Value| if n < 12 { Answer::Away } else { now(vec![say("Hello.")]) };
    let mut r = rig("network", Box::new(back));
    r.agent.settings.retry_after = Duration::from_millis(1);
    assert_eq!(r.agent.turn("hi").await.unwrap(), End::Done);

    let failing = |n: usize, _: &Value| if n < 4 { Answer::Away } else { Answer::Error(529, "Overloaded") };
    for (name, script, tried) in [
        ("failing", Box::new(failing) as Script, 4 + 12),
        ("away", Box::new(|_, _: &Value| Answer::Away) as Script, 30),
    ] {
        let mut r = rig(name, script);
        r.agent.settings.retry_after = Duration::from_millis(1);
        assert!(matches!(r.agent.turn("hi").await.unwrap(), End::Stopped { .. }));
        assert_eq!(r.mock.requests.lock().unwrap().len(), tried, "{name}");
    }
}

#[tokio::test]
async fn an_error_that_cannot_pass_ends_the_turn_and_says_why() {
    let mut r = rig("error", Box::new(|_, _| Answer::Error(400, "Your credit \u{1b}\u{7}balance is too low")));
    let End::Stopped { why, .. } = r.agent.turn("hi").await.unwrap() else { panic!() };
    assert_eq!(why, "HTTP 400: Your credit balance is too low", "without what controls a terminal");

    let mut r = rig("later", Box::new(|_, _| Answer::Later(86_400)));
    let End::Stopped { why, .. } = r.agent.turn("hi").await.unwrap() else { panic!() };
    assert!(why.starts_with("HTTP 429") && why.ends_with("It can go on in 24 hours, says the service."), "{why}");
}

#[tokio::test]
async fn interrupting_a_reply_keeps_what_was_read() {
    let mut r =
        rig("stop-reply", Box::new(|n, _| if n == 0 { Answer::Hang("The answer is") } else { now(vec![say("ok")]) }));
    let cancel = r.agent.cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        cancel.cancel();
    });
    assert_eq!(r.agent.turn("question").await.unwrap(), End::Interrupted);
    assert!(r.agent.session.load().cost > 0.0, "it is paid for as far as it came");
    r.agent.turn("go on").await.unwrap();
    let m = r.sent(1)["messages"].clone();
    assert_eq!(m[1]["content"][0]["text"], "The answer is");
    assert_eq!((m[2]["role"].as_str(), m[3]["role"].as_str()), (Some("user"), Some("system")));
    assert!(m[3]["content"].as_str().unwrap().contains("interrupted you"));
}

#[tokio::test]
async fn interrupting_a_command_answers_every_call() {
    let mut r = rig(
        "stop-command",
        Box::new(|n, _| match n {
            0 => now(vec![bash("t1", "wait", "sleep 20"), bash("t2", "never", "touch never")]),
            _ => now(vec![say("ok")]),
        }),
    );
    let cancel = r.agent.cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(600)).await;
        cancel.cancel();
    });
    let started = Instant::now();
    assert_eq!(r.agent.turn("wait").await.unwrap(), End::Interrupted);
    assert!(started.elapsed() < Duration::from_secs(5));
    r.agent.turn("go on").await.unwrap();
    let results = r.sent(1)["messages"][2]["content"].clone();
    assert_eq!(results.as_array().unwrap().len(), 2);
    assert!(results[1]["content"].as_str().unwrap().contains("not run"));
    assert!(!r.dir.join("never").exists());
}

#[tokio::test]
async fn a_session_goes_on_after_a_restart() {
    let mut r = rig("resume", Box::new(|_, _| now(vec![say("one")])));
    r.agent.turn("first").await.unwrap();
    let mut r = r.restarted("sonnet", "high");
    let agent = &mut r.agent;
    assert_eq!(agent.meter().round, 1);
    agent.turn("second").await.unwrap();
    let second = r.sent(1);
    assert_eq!(second["messages"].as_array().unwrap().len(), 3);
    assert_eq!(second["model"], "claude-sonnet-5-6");
    assert!(!second["messages"][2].to_string().contains("<environment>"));
}

#[tokio::test]
async fn a_round_that_a_crash_cut_off_is_known_afterwards() {
    let mut r = rig(
        "crash",
        Box::new(|n, _| match n {
            0 => now(vec![say("I will wait."), bash("t1", "", "echo hi"), bash("t2", "", "sleep 3")]),
            1 => now(vec![bash("t3", "", "echo later")]),
            _ => now(vec![say("ok")]),
        }),
    );
    let cut_off = tokio::time::timeout(Duration::from_millis(1500), r.agent.turn("go")).await;
    assert!(cut_off.is_err());
    let (cost, file) = (r.agent.meter().cost, r.agent.transcript().path().with_file_name("outputs/r0001_1.txt"));
    let mut r = r.restarted("opus", "high");
    assert!(r.agent.session.load().told.prompt.starts_with("You are"));
    assert!(cost > 0.0 && r.agent.meter().cost == cost, "what it had cost is known too");
    r.agent.turn("what happened?").await.unwrap();
    assert_eq!(std::fs::read_to_string(file).unwrap(), "hi\n", "the next round has another number");
    let sent = r.sent(2)["messages"].to_string();
    assert!(sent.contains("sleep 3") && sent.matches("the program ended during this round").count() == 2, "{sent}");
    let r = r.restarted("opus", "high");
    let items: String = r.agent.transcript().items().iter().map(|m| m.get()).collect();
    assert_eq!(items.matches("I will wait.").count(), 1, "it is added once");
}

#[tokio::test]
async fn a_session_belongs_to_one_program() {
    let mut r = rig("two", Box::new(|_, _| now(vec![say("ok")])));
    r.agent.turn("go").await.unwrap();
    let session = Session::last(&r.home, &r.dir).unwrap();
    assert!(session.lock().unwrap_err().to_string().contains("open in another window"));
    drop(r.agent);
    assert!(session.lock().is_ok());
}

#[tokio::test]
async fn an_edit_by_the_person_during_the_last_reply_is_not_overwritten() {
    let mut r = rig(
        "person",
        Box::new(|_, _| Answer::Reply(vec![say("a reply that takes a while to write")], Duration::from_millis(60))),
    );
    let path = r.agent.transcript().path().to_path_buf();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let text = std::fs::read_to_string(&path).unwrap().replace("the question", "another question");
        std::fs::write(&path, text).unwrap();
    });
    assert_eq!(r.agent.turn("the question").await.unwrap(), End::Done);
    assert!(r.seen().iter().any(|e| matches!(e, Event::Edited { by_person: true, .. })));
    r.agent.turn("next").await.unwrap();
    let sent = r.sent(1).to_string();
    assert!(sent.contains("another question") && sent.contains("takes a while"), "{sent}");
}

#[tokio::test]
async fn the_hit_rate_rises_with_every_round_and_falls_after_an_edit() {
    let change = edit("m[2]['content'][0]['content'] = 'gone'");
    let mut r = rig(
        "cache",
        Box::new(move |n, _| match n {
            // Each output is cut to its ends where it is long: two make one larger round.
            0 => now(vec![bash("t1", "list", "seq 1 2000"), bash("t1b", "list on", "seq 2001 4000")]),
            1 => now(vec![bash("t2", "look", "echo ok")]),
            2 => now(vec![bash("t3", "shorten", &change)]),
            _ => now(vec![say("Done.")]),
        }),
    );
    assert_eq!(r.agent.meter().usage.hit_rate(), None);
    r.agent.turn("go").await.unwrap();
    let rates: Vec<f64> =
        r.seen().iter().filter_map(|e| if let Event::Meter(m) = e { m.last.hit_rate() } else { None }).collect();
    let [first, second, third, edited, last] = rates[..] else { panic!("{rates:?}") };
    assert!(first == 0.0 && second < 30.0 && third > 90.0, "{rates:?}");
    assert!(edited == third && last < third, "the edit changed what comes after it: {rates:?}");
    let all = r.agent.meter().usage;
    assert!(all.hit_rate().unwrap() > 30.0 && all.hit_rate().unwrap() < 90.0, "{all:?}");
}

/// The sessions of an older version go on with what that one said at the beginning, and hear what is new at the end.
#[tokio::test]
async fn an_edit_far_back_leaves_what_is_before_it_in_the_cache() {
    let change = edit(
        "k = [j for j, x in enumerate(m) if x['role'] == 'user' and x['content'][0]['type'] == 'tool_result'][12]\n\
         m[k]['content'][0]['content'] = 'short'",
    );
    let mut r = rig(
        "far",
        Box::new(move |n, _| match n {
            0..24 => now(vec![think(""), bash(&format!("t{n}"), "", &format!("yes 'line {n}' | head -c 12000"))]),
            24 => now(vec![think(""), bash("e", "", &change)]),
            _ => now(vec![say("Done.")]),
        }),
    );
    r.agent.turn("go").await.unwrap();
    let last = r.agent.meter().last;
    assert!((45.0..60.0).contains(&last.hit_rate().unwrap()), "half of it comes before the change: {last:?}");
}

#[tokio::test]
async fn a_note_never_follows_an_answer() {
    // The message between them goes, and the note that came with it stays.
    let change =
        edit("del m[[k for k, x in enumerate(m) if x['content'][0] == {'type': 'text', 'text': 'second'}][0]]");
    let mut r = rig("note", Box::new(move |n, _| now(vec![if n == 1 { bash("t1", "", &change) } else { say("ok") }])));
    r.agent.turn("first").await.unwrap();
    r.agent.note("something happened");
    r.agent.turn("second").await.unwrap();
    let sent = r.sent(2)["messages"].as_array().unwrap().clone();
    let roles: Vec<&str> = sent.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert!(!roles.windows(2).any(|w| w == ["assistant", "system"]), "the API refuses that: {roles:?}");
    assert!(sent[2].to_string().contains("something happened"), "{sent:?}");
}

#[tokio::test]
async fn a_newer_program_leaves_the_cache_as_it_is() {
    let words = |v: &Value| v["tools"][0]["description"].as_str().unwrap().to_string();
    let r = rig("newer", Box::new(|n, _| now(vec![if n == 0 { bash("t1", "", "seq 1 6000") } else { say("ok") }])));
    let old = Session::create(&r.home, &r.dir).unwrap();
    let said = || "Old words.".to_string();
    let tool = serde_json::json!({"name": "bash", "description": "An old tool.", "input_schema": {"type": "object"}});
    let (provider, tool_heard) = ("claude".into(), tool.clone());
    let told = Told { provider, prompt: said(), instructions: said(), tool, tool_heard, ..Told::default() };
    old.save(&Meta { told, ..old.load() }).unwrap();
    let (mut before, _events) = agent(&r.home, old.clone(), &r.mock.url, "opus", "high");
    before.turn("one").await.unwrap();
    drop(before);

    let (mut after, mut events) = agent(&r.home, old, &r.mock.url, "opus", "high");
    after.turn("two").await.unwrap();
    after.turn("three").await.unwrap();
    assert!(r.sent(2)["system"].to_string().contains("Old words.") && r.sent(3)["system"] == r.sent(0)["system"]);
    let told = |n: usize| r.sent(n)["messages"].to_string().matches("this program is newer now").count();
    assert_eq!((told(1), told(2), told(3)), (0, 1, 1), "once, and at the end");
    assert_eq!((0..4).map(|n| words(&r.sent(n))).collect::<Vec<_>>(), ["An old tool."; 4]);
    assert!(r.sent(3)["messages"].to_string().contains("Run a command with bash -lc"), "but the model hears of it");
    assert!(after.meter().last.hit_rate().unwrap() > 80.0, "{:?}", after.meter());
    assert!(!std::iter::from_fn(|| events.try_recv().ok()).any(|e| matches!(e, Event::Missed(_))));

    // With another provider nothing is lost by beginning anew.
    after.model = Model::find("deepseek").unwrap();
    after.turn("four").await.unwrap();
    assert!(!r.sent(4)["system"].to_string().contains("Old words.") && words(&r.sent(4)).starts_with("Run a command"));
}

#[tokio::test]
async fn an_edit_that_costs_the_cache_is_accounted_for() {
    let change = edit("m[2]['content'][0]['content'] = 'gone'");
    let mut r = rig(
        "missed",
        Box::new(move |n, _| match n {
            0 => now(vec![bash("t1", "list", "seq 1 500")]),
            1 => now(vec![bash("t2", "list more", "seq 1 2000"), bash("t2b", "and more", "seq 2001 4000")]),
            2 => now(vec![bash("t3", "look", "echo ok")]),
            3 => now(vec![bash("t4", "shorten", &change)]),
            _ => now(vec![say("Done.")]),
        }),
    );
    r.agent.turn("go").await.unwrap();
    let missed: Vec<_> =
        r.seen().into_iter().filter_map(|e| if let Event::Missed(m) = e { Some(m) } else { None }).collect();
    let [miss] = &missed[..] else { panic!("{missed:?}") };
    assert!(miss.tokens > 4_000 && miss.cost > 0.0 && miss.why == "the context was edited", "{miss:?}");
    assert!(r.agent.history().contains(&Record::Missed(miss.clone())));
    let told = r.sent(4)["messages"].to_string();
    assert!(told.contains("are paid in full once more; what you removed makes up for that after "), "{told}");
}

#[tokio::test]
async fn an_image_the_api_cannot_read_is_taken_back_out() {
    let image = "m.append({'role': 'user', 'content': [{'type': 'image', 'source': {'type': 'base64', 'media_type': 'image/png', 'data': 'AAAA'}}]})";
    let change = edit(image);
    let mut r = rig(
        "image",
        Box::new(move |n, _| match n {
            0 => now(vec![bash("t0", "first", "true")]),
            1 => now(vec![bash("t1", "look at it", &change)]),
            2 => Answer::Error(400, "Could not process image"),
            _ => now(vec![say("It is broken.")]),
        }),
    );
    assert_eq!(r.agent.turn("look").await.unwrap(), End::Done);
    assert!(
        r.sent(2).to_string().contains("image/png") && !r.sent(3)["messages"].to_string().contains("\"media_type\"")
    );
}

#[tokio::test]
async fn the_effort_can_change_and_the_cache_stays() {
    let script = |n, _: &Value| now(vec![if n == 0 { bash("t1", "", "seq 1 6000") } else { say("ok") }]);
    let mut r = rig("effort", Box::new(script));
    for (text, effort) in [("one", "high"), ("two", "low"), ("three", "low"), ("four", "max")] {
        r.agent.effort = effort.into();
        r.agent.turn(text).await.unwrap();
    }
    assert!((0..5).all(|n| r.sent(n)["output_config"]["effort"] == "high"), "the beginning stays as it was");
    let last = r.sent(4)["messages"].as_array().unwrap().clone();
    let changes: Vec<_> = (0..last.len()).filter(|i| last[*i].get("output_config").is_some()).collect();
    let efforts: Vec<_> = changes.iter().map(|i| last[*i]["output_config"]["effort"].clone()).collect();
    assert_eq!(efforts, ["low", "max"]);
    for (change, text) in changes.iter().zip(["two", "four"]) {
        assert_eq!((&last[*change]["role"], &last[*change]["content"]), (&"system".into(), &serde_json::json!([])));
        assert!(last[change + 1]["content"].to_string().contains(text), "it goes before the message: {last:?}");
    }
    assert!(r.agent.meter().last.hit_rate().unwrap() > 95.0, "{:?}", r.agent.meter());
    assert!(!r.seen().iter().any(|e| matches!(e, Event::Missed(_))));

    // These take it only at the beginning.
    for (n, model) in [(5, "claude-sonnet-5"), (6, "deepseek")] {
        r.agent.model = Model::find(model).unwrap();
        r.agent.turn("next").await.unwrap();
        assert_eq!(r.sent(n)["output_config"]["effort"], "max");
        assert!(!r.sent(n)["messages"].to_string().contains("output_config"));
    }
    r.agent.model = Model::find("opus").unwrap();
    r.agent.turn("last").await.unwrap();
    assert_eq!(r.sent(7)["output_config"]["effort"], "max", "with another provider it begins anew");
}

/// One turn with a command that takes `seconds`, and a refresh due after so many milliseconds.
async fn long_command(name: &str, seconds: f32, refresh_after: u64, answer: Option<(u16, u64)>) -> Rig {
    let mut r = rig(
        name,
        Box::new(move |n, _| match n {
            0 => now(vec![bash("t0", "first", "seq 1 3000")]),
            1 => now(vec![think(""), bash("t1", "wait", &format!("sleep {seconds}; echo over"))]),
            _ => now(vec![say("Done.")]),
        }),
    );
    r.agent.settings.refresh_after = Some(Duration::from_millis(refresh_after));
    *r.mock.refresh_answer.lock().unwrap() = answer;
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
    r
}

/// The refreshes while the long command ran. On a busy computer the quick one before it can take long enough for its own.
fn refreshes_of_the_long_command(r: &Rig) -> Vec<Value> {
    let asked = r.sent(1)["messages"].clone();
    r.mock.refreshes.lock().unwrap().iter().filter(|body| body["messages"] == asked).cloned().collect()
}

#[tokio::test]
async fn a_long_command_keeps_the_cache_alive() {
    let r = long_command("refresh", 1.65, 300, None).await;
    let refreshes = refreshes_of_the_long_command(&r);
    // On a busy computer it runs a little longer than that.
    assert!((3..10).contains(&refreshes.len()), "{}", refreshes.len());
    let mut again = r.sent(1);
    again["max_tokens"] = 0.into();
    again["stream"] = false.into();
    assert_eq!(refreshes[0], again, "the same request, for no output");
    assert_eq!(refreshes[0], refreshes[2]);

    let m = r.agent.meter();
    assert_eq!((m.refreshes, m.round), (r.mock.refreshes.lock().unwrap().len() as u64, 3));
    assert!(m.refresh_cost > 0.0 && m.refresh_cost < m.cost);
    let all: u64 =
        [&r.sent(0), &r.sent(1), &r.sent(2)].iter().map(|b| b["messages"].to_string().len() as u64 / 4).sum();
    assert!(m.usage.sent() < all * 2, "refreshes do not count towards the hit rate: {:?}", m.usage);
    assert!(r.sent(2)["messages"].to_string().contains("over"));
}

#[tokio::test]
async fn a_refresh_that_finds_no_cache_is_the_last() {
    let r = long_command("refresh-miss", 1.5, 300, Some((200, 500))).await;
    assert_eq!(refreshes_of_the_long_command(&r).len(), 1);
    let all = r.mock.refreshes.lock().unwrap().len() as u64;
    assert_eq!(r.agent.meter().refreshes, all, "it was paid for all the same");
    assert!(r.agent.settings.refresh_after.is_some());
}

#[tokio::test]
async fn a_service_that_refuses_refreshes_is_not_asked_again() {
    let mut r = long_command("refresh-refused", 1.0, 300, Some((400, 0))).await;
    assert_eq!(r.mock.refreshes.lock().unwrap().len(), 1);
    assert!(r.agent.settings.refresh_after.is_none() && r.agent.meter().refreshes == 0);
    assert!(!r.seen().iter().any(|e| matches!(e, Event::Retrying { .. })));
}

#[tokio::test]
async fn a_short_command_and_a_stopped_one_refresh_nothing() {
    let r = long_command("refresh-short", 0.05, 5_000, None).await;
    assert!(r.mock.refreshes.lock().unwrap().is_empty());
}

/// Runs one turn with these calls in a row, and answers every question with `key`.
#[cfg(target_os = "macos")]
async fn asked(name: &str, calls: Vec<Value>, key: &'static str) -> (Rig, Vec<String>) {
    let mut calls = calls.into_iter();
    let mut r = rig(name, Box::new(move |_, _| now(vec![calls.next().unwrap_or_else(|| say("Done."))])));
    let (tx, mut questions) = unbounded_channel::<emptiness_core::Question>();
    r.agent.person = Person::at(tx);
    let mut seen = Vec::new();
    {
        let mut turn = std::pin::pin!(r.agent.turn("go"));
        loop {
            tokio::select! {
                end = &mut turn => break assert_eq!(end.unwrap(), End::Done),
                Some(q) = questions.recv() => {
                    seen.push(format!("{}: {} `{}`", q.title, q.text, q.command.unwrap()));
                    q.answer.send(key.into()).unwrap();
                }
            }
        }
    }
    (r, seen)
}

fn wants(id: &str, access: &str, command: &str) -> Value {
    let mut call = bash(id, "", command);
    call["input"]["access"] = access.into();
    call["input"]["reason"] = "it has to".into();
    call
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_command_leaves_the_sandbox_only_when_the_person_agrees() {
    // A place that is in no workspace, and not among the temporary files.
    let outside = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("outside-{}", std::process::id()));
    let touch = format!("touch {}", outside.display());
    let calls = || vec![bash("t1", "", &touch), wants("t2", "full", &touch), wants("t3", "full", &touch)];

    let (r, seen) = asked("ask-no", calls(), "n").await;
    assert_eq!(seen, vec![format!("needs to leave the sandbox: it has to `{touch}`"); 2]);
    assert!(!outside.exists());
    let last = r.sent(3).to_string();
    assert!(last.contains("the sandbox may have stopped this") && last.contains("the person said no"));

    let (_, seen) = asked("ask-yes", calls(), "a").await;
    assert_eq!(seen.len(), 1, "always means that the same command is not asked about again");
    assert!(outside.exists());
    std::fs::remove_file(&outside).unwrap();

    // Nobody there to ask.
    let mut commands = calls().into_iter();
    let mut r = rig("ask-nobody", Box::new(move |_, _| now(vec![commands.next().unwrap_or_else(|| say("Done."))])));
    r.agent.turn("go").await.unwrap();
    assert!(r.sent(2).to_string().contains("nobody to ask") && !outside.exists());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn in_read_only_mode_no_command_is_allowed_for_good() {
    let out = |id| wants(id, "full", "echo out");
    let (mut r, seen) = asked("ask-read-only", vec![out("t1"), out("t2"), say("ok"), out("t3")], "a").await;
    assert_eq!(seen.len(), 1);
    r.agent.sandbox.mode = Mode::ReadOnly;
    let (tx, mut questions) = unbounded_channel::<emptiness_core::Question>();
    r.agent.person = Person::at(tx);
    let keys = tokio::spawn(async move { questions.recv().await.map(|q| q.choices.iter().map(|c| c.0).collect()) });
    r.agent.turn("again").await.unwrap();
    r.agent.person = Person::default();
    assert_eq!(keys.await.unwrap(), Some(vec!['y', 'n']), "it is asked about, and once is all there is");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_program_that_was_let_out_takes_nothing_else_with_it() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("let-out-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("an app")).unwrap();
    let program = dir.join("an app/Toucher");
    let file = |name: &str| dir.join(name);
    std::fs::write(file("t.c"), "#include <stdio.h>\nint main(int n, char **a) { return !fopen(a[1], \"w\"); }")
        .unwrap();
    assert!(std::process::Command::new("cc").arg(file("t.c")).arg("-o").arg(&program).status().unwrap().success());
    let both = format!("T='{}'; \"$T\" {}; touch {}", program.display(), file("a").display(), file("b").display());
    let alone = format!("'{}' {}", program.display(), file("c").display());
    let calls = vec![wants("t1", "full", &both), wants("t2", "full", &alone), bash("t3", "", &alone)];
    let (r, seen) = asked("let-out", calls, "p").await;
    assert_eq!(seen.len(), 1, "the program is out for the session: {seen:?}");
    assert!(file("a").exists() && file("c").exists());
    assert!(!file("b").exists(), "what else is in the command stays in the sandbox");
    let told = r.sent(1)["messages"].to_string();
    assert!(
        told.contains("only the programs that were let out") && told.contains("runs outside the sandbox"),
        "{told}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn the_network_opens_for_the_session_and_the_model_is_told() {
    // No server is needed to send this, and only connections to servers on this computer are open without the network.
    let reach = r#"python3 -c 'import socket; socket.socket(2, 2).sendto(b"x", ("127.0.0.1", 9))' && echo reached"#;
    let calls = vec![bash("t1", "", reach), wants("t2", "network", reach), bash("t3", "", reach)];
    let (r, seen) = asked("ask-network", calls, "a").await;
    assert_eq!(seen.len(), 1);
    let result = |n: usize| {
        let m = r.sent(n)["messages"].as_array().unwrap().clone();
        m.iter().rev().find(|m| m["content"][0]["type"] == "tool_result").unwrap()["content"][0]["content"].to_string()
    };
    assert!(!result(1).contains("reached") && result(2).contains("reached") && result(3).contains("reached"));
    assert!(r.sent(0).to_string().contains("No network"));
    assert!(r.sent(2).to_string().contains("The network is open."));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn stopping_at_a_question_ends_the_turn() {
    let mut r = rig("ask-stop", Box::new(|_, _| now(vec![wants("t1", "full", "touch x"), bash("t2", "", "touch y")])));
    let (tx, mut questions) = unbounded_channel();
    r.agent.person = Person::at(tx);
    let cancel = r.agent.cancel.clone();
    let (end, _question) = tokio::join!(r.agent.turn("go"), async {
        let question = questions.recv().await;
        cancel.cancel();
        question
    });
    assert_eq!(end.unwrap(), End::Interrupted);
    assert!(!r.dir.join("x").exists() && !r.dir.join("y").exists());
}

#[tokio::test]
async fn deepseek_gets_a_request_of_its_own_and_its_thoughts_back() {
    let mut r = rig(
        "deepseek",
        Box::new(|n, _| match n {
            0 => now(vec![thought("First the long one."), bash("t1", "count", "seq 1 2000")]),
            1 => now(vec![
                thought("Too long."),
                bash("t2", "shorten", &edit("m[2]['content'][0]['content'] = '1..2000'")),
            ]),
            2 => Answer::GivesUp("Request timed out"),
            _ => now(vec![say("Done.")]),
        }),
    );
    (r.agent.model, r.agent.effort) = (Model::find("deepseek").unwrap(), "medium".into());
    assert_eq!(r.agent.turn("count").await.unwrap(), End::Done);

    let head = r.mock.heads.lock().unwrap()[0].to_lowercase();
    assert!(head.starts_with("post /anthropic/v1/messages "), "{head}");
    assert!(head.contains("d-key") && !head.contains("c-key") && !head.contains("anthropic-beta"));

    let last = r.sent(3);
    assert_eq!((&last["model"], &last["thinking"]["type"]), (&"deepseek-flash".into(), &"enabled".into()));
    assert_eq!(last["output_config"]["effort"], "high", "it knows no medium");
    assert!(!last.to_string().contains("cache_control"));
    let m = last["messages"].as_array().unwrap();
    assert_eq!(m[2]["content"][0]["content"], "1..2000");
    assert_eq!(m[3]["content"][0], thought("Too long."), "kept after the edit before it");
    assert!(m[2]["content"][1]["text"].as_str().unwrap().starts_with("[harness] context "), "a note is user text");

    let seen = r.seen();
    assert!(seen.contains(&Event::Thought("First ".into())));
    let why = seen.iter().find_map(|e| if let Event::Retrying { why, .. } = e { Some(why.as_str()) } else { None });
    assert_eq!(why, Some("Request timed out"));
}

#[tokio::test]
async fn a_command_that_ended_itself_by_its_own_pattern_hears_why() {
    let command = "pkill -f no_program_but_this_command; echo went on";
    let script = move |n, _: &Value| now(vec![if n == 0 { bash("t1", "", command) } else { say("Done.") }]);
    let mut r = rig("pattern", Box::new(script));
    r.agent.turn("go").await.unwrap();
    let result = &results(&r.sent(1))[0];
    // Only there does pkill also find the shell that started it.
    let itself = cfg!(target_os = "linux");
    assert_eq!((result.contains("the shell that runs it"), result.contains("went on")), (itself, !itself), "{result}");
}

#[tokio::test]
async fn the_gateway_gets_the_same_conversation_with_its_own_key() {
    let script =
        |n, _: &Value| now(vec![thought("Hm."), if n == 0 { bash("t1", "", "echo hi") } else { say("Done.") }]);
    let mut r = rig("gateway", Box::new(script));
    (r.agent.model, r.agent.effort) = (Model::find("1017").unwrap(), "max".into());
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
    let head = r.mock.heads.lock().unwrap()[0].to_lowercase();
    assert!(head.starts_with("post /v1/messages ") && head.contains("v-key") && !head.contains("d-key"), "{head}");
    let session = format!("x-session-affinity: {}", r.agent.session.name());
    assert!(head.contains(&session), "it keeps the conversation where its cache is: {head}");
    let last = r.sent(1);
    assert_eq!(
        (&last["model"], &last["thinking"]["type"]),
        (&"deepseek/deepseek-v4.1-flash-1017".into(), &"adaptive".into())
    );
    assert_eq!(last["output_config"]["effort"], "max");
    assert_eq!(last["messages"][1]["content"][0], thought("Hm."), "its thoughts go back");
    assert!(last["messages"].as_array().unwrap().iter().all(|m| m["role"] != "system"));
}

#[tokio::test]
async fn a_server_of_ones_own_gets_what_it_was_said_to_take() {
    let script = |n, _: &Value| now(vec![if n == 0 { bash("t1", "", "echo hi") } else { say("Done.") }]);
    let mut r = rig("server", Box::new(script));
    let like = Server::at("").unknown();
    r.agent.model = Model { id: "zai-org/GLM-5.3-Flash", window: 100_000, max_tokens: 5000, ..like };
    r.agent.effort = "low".into();
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
    let head = r.mock.heads.lock().unwrap()[0].to_lowercase();
    assert!(head.starts_with("post /v1/messages "), "{head}");
    assert!(head.contains("x-api-key: s-key") && head.contains("authorization: bearer s-key"), "{head}");
    let last = r.sent(1);
    assert_eq!((&last["model"], &last["max_tokens"]), (&"zai-org/GLM-5.3-Flash".into(), &5000.into()));
    assert_eq!(last["output_config"]["effort"], "low");
    assert_eq!(r.agent.meter().window, 100_000);
}

/// What the model says between commands, as OpenAI marks it.
fn aside(text: &str) -> Value {
    json!({"type": "text", "text": text, "phase": "commentary"})
}

#[tokio::test]
async fn openai_gets_the_conversation_in_its_own_format() {
    // Not as this program would write it: that has to go back as it came.
    let written = r#"{ "command":"echo h\u0069", "description":"greet" }"#;
    let mut call = bash("call_1", "greet", "echo hi");
    call["arguments"] = written.into();
    let script = move |n, _: &Value| match n {
        0 => now(vec![think("Easy."), aside("I greet."), call.clone()]),
        1 => now(vec![think("Now shorter."), bash("call_2", "shorten", &edit("m[2]['content'][0]['content'] = 'hi'"))]),
        _ => now(vec![say("Done.")]),
    };
    let mut r = rig("openai", Box::new(script));
    r.agent.model = Model::find("gpt").unwrap();
    r.agent.turn("greet me").await.unwrap();

    let head = r.mock.heads.lock().unwrap()[0].to_lowercase();
    assert!(head.starts_with("post /v1/responses ") && head.contains("authorization: bearer o-key"), "{head}");
    let first = r.sent(0);
    assert_eq!((&first["model"], &first["store"]), (&"gpt-6.2-sol".into(), &false.into()));
    assert_eq!(first["reasoning"], json!({"effort": "high", "context": "all_turns", "summary": "auto"}));
    assert_eq!((&first["tools"][0]["type"], &first["tools"][0]["strict"]), (&"function".into(), &false.into()));
    assert_eq!(first["tools"][0]["parameters"]["type"], "object");
    let input = first["input"].as_array().unwrap();
    assert_eq!((input.len(), &input[0]["role"], &input[1]["role"]), (2, &"developer".into(), &"user".into()));
    assert!(input[1]["content"][0]["text"].as_str().unwrap().ends_with("greet me"));

    let second = r.sent(1)["input"].as_array().unwrap().clone();
    let summary = json!([{"type": "summary_text", "text": "Easy."}]);
    let sealed = json!({"type": "reasoning", "id": "rs_0", "summary": summary, "encrypted_content": "c2lnbmF0dXJl"});
    assert_eq!(second[2], sealed);
    assert_eq!(second[3], json!({"role": "assistant", "content": "I greet.", "phase": "commentary"}));
    let call = json!({"type": "function_call", "call_id": "call_1", "name": "bash", "arguments": written});
    assert_eq!(second[4], call, "word for word");
    assert_eq!((&second[5]["type"], &second[5]["call_id"]), (&"function_call_output".into(), &"call_1".into()));
    assert!(second[5]["output"][0]["text"].as_str().unwrap().starts_with("hi\n"));
    assert_eq!(second[6]["role"], "developer", "a note is no word of the person");
    let marked = |input: &[Value]| -> Vec<usize> {
        (0..input.len()).filter(|i| input[*i].to_string().contains("prompt_cache_breakpoint")).collect()
    };
    assert_eq!(marked(&second), [1], "where the request before this one ended");

    let third = r.sent(2)["input"].as_array().unwrap().clone();
    assert_eq!(third[..5], second[..5], "what came before the edit is untouched, its thought included");
    assert_eq!(third[5]["output"], json!([{"type": "input_text", "text": "hi"}]));
    assert_eq!(third[7]["type"], "function_call", "the thought after the edit is gone");
    assert_eq!(marked(&third), [1], "what comes before the change is looked for in the cache");
    let m = r.agent.meter();
    assert_eq!((m.last.input, m.last.cache_read, m.last.cache_write, m.last.output), (3, 90, 7, 50));

    let seen = r.seen();
    assert!(seen.contains(&Event::Thought("Easy.".into())) && seen.contains(&Event::Update("I gree".into())));
    assert!(r.agent.history().contains(&Record::Update { text: "I greet.".into() }));

    r.agent.effort = "low".into();
    r.agent.turn("again").await.unwrap();
    let fourth = r.sent(3);
    assert_eq!(fourth["reasoning"]["effort"], "high", "at the beginning it stays, and so does the cache");
    let input = fourth["input"].as_array().unwrap();
    let change = json!({"type": "configuration_update", "reasoning": {"effort": "low"}});
    let at = input.iter().position(|item| *item == change).unwrap();
    assert!(input[at + 1]["content"].to_string().contains("again"), "before what the person says next");

    r.agent.model = Model::find("opus").unwrap();
    r.agent.turn("and now you").await.unwrap();
    let there = r.sent(4)["messages"].to_string();
    assert!(there.contains("I greet.") && there.contains("call_1"));
    let own = ["phase", "arguments", "signature", "output_config"];
    assert!(own.iter().all(|field| !there.contains(&format!("\"{field}\""))), "{there}");
}

#[tokio::test]
async fn openai_says_what_waiting_does_not_help() {
    let spent = r#"{"error": {"message": "You have no credits left.", "type": "insufficient_quota", "code": "credit_balance_exhausted"}}"#;
    let unverified = r#"{"error": {"message": "Your organization must be verified to generate reasoning summaries.", "type": "invalid_request_error"}}"#;
    let broken = |code: &str, why: &str| {
        Answer::Ends(vec![think("Hm.")], json!({"status": "failed", "error": {"code": code, "message": why}}))
    };
    let cut = json!({"status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"}});
    let filtered = json!({"status": "incomplete", "incomplete_details": {"reason": "content_filter"}});
    let script = move |n, _: &Value| match n {
        0 => Answer::Error(429, spent),
        1 => Answer::Error(400, unverified),
        2 => broken("server_error", "Try again."),
        3 => Answer::Ends(vec![think("Long."), bash("call_1", "", "touch never")], cut.clone()),
        4 => now(vec![say("Short.")]),
        // Once more without its old thoughts, which does not help here.
        5 | 6 => broken("context_length_exceeded", "Your input exceeds the context window of this model."),
        // And once more with them: the shorter context was not accepted yet.
        7 | 8 => broken("cyber_policy", "This looks dangerous."),
        _ => Answer::Ends(vec![say("Well")], filtered.clone()),
    };
    let mut r = rig("openai-errors", Box::new(script));
    (r.agent.model, r.agent.settings.retry_after) = (Model::find("luna").unwrap(), Duration::from_millis(1));
    let mut ends = Vec::new();
    for _ in 0..5 {
        ends.push(match r.agent.turn("go").await.unwrap() {
            End::Stopped { why, .. } => why,
            end => format!("{end:?}"),
        });
    }
    assert_eq!(ends[0], "HTTP 429: You have no credits left.");
    assert_eq!(ends[1], "Done");
    assert!(ends[2].contains("context is full"), "{}", ends[2]);
    assert_eq!(ends[3], "HTTP 400: This looks dangerous.");
    assert!(ends[4].contains("content_filter"), "{}", ends[4]);
    assert_eq!(r.mock.requests.lock().unwrap().len(), 10, "only a trouble of the service is tried again");
    assert_eq!(r.sent(1)["reasoning"]["summary"], "auto");
    assert!((2..10).all(|n| r.sent(n)["reasoning"].get("summary").is_none()), "and it is not asked for again");
    assert!(!r.dir.join("never").exists());
    let after_cut = r.sent(4)["input"].to_string();
    assert!(after_cut.contains("not run: the reply ended in the middle of this call"));
}

#[tokio::test]
async fn a_chatgpt_plan_gets_only_what_it_takes() {
    let limit = r#"{"error": {"message": "You have reached your limit.", "code": "subscription_sharing_usage_limit_exceeded"}}"#;
    let busy =
        json!({"status": "failed", "error": {"code": "subscription_sharing_usage_unavailable", "message": "Not now."}});
    let script = move |n, _: &Value| match n {
        0 => now(vec![think("Easy."), bash("call_1", "greet", "echo hi")]),
        1 => Answer::Ends(vec![think("Hm.")], busy.clone()),
        2 => now(vec![say("Done.")]),
        3 => now(vec![say("Again.")]),
        4 => Answer::Error(429, limit),
        _ => Answer::Error(403, r#"{"detail": "Not in this country."}"#),
    };
    let mut r = rig("plan", Box::new(script));
    r.agent.model = Model::find("chatgpt:sol").unwrap();
    r.agent.settings.retry_after = Duration::from_millis(1);
    assert_eq!(r.agent.turn("greet me").await.unwrap(), End::Done, "a trouble of the moment is tried again");
    let head = r.mock.heads.lock().unwrap()[0].to_lowercase();
    assert!(head.starts_with("post /v1/responses ") && head.contains("authorization: bearer plan-token"), "{head}");
    let (first, second) = (r.sent(0), r.sent(1));
    assert!(head.contains(&format!("session-id: {}", first["prompt_cache_key"].as_str().unwrap())), "{head}");
    let mut fields: Vec<_> = first.as_object().unwrap().keys().map(String::as_str).collect();
    fields.sort_unstable();
    assert_eq!(fields, ["include", "input", "model", "prompt_cache_key", "reasoning", "store", "stream"]);
    let tool = &first["input"][0];
    assert_eq!((&tool["type"], &tool["tools"][0]["name"]), (&"additional_tools".into(), &"bash".into()));
    assert_eq!(first["input"][1]["role"], "developer");
    let sent = first["input"].as_array().unwrap();
    assert_eq!(second["input"].as_array().unwrap()[..sent.len()], sent[..], "so that the cache has it");
    assert!(!second.to_string().contains("prompt_cache_breakpoint"));

    r.agent.effort = "low".into();
    r.agent.turn("again").await.unwrap();
    let third = r.sent(3);
    assert!(third["reasoning"]["effort"] == "low" && !third.to_string().contains("configuration_update"));
    assert_eq!(r.agent.meter().cost, 0.0);

    let mut why = Vec::new();
    for _ in 0..2 {
        let End::Stopped { why: this, .. } = r.agent.turn("go").await.unwrap() else { panic!("it goes on") };
        why.push(this);
    }
    assert!(why[0].contains("reached your limit.\nWhat is left of your plan: https://chatgpt.com/"), "{why:?}");
    assert!(why[1].contains("Not in this country."), "{why:?}");
    assert_eq!(r.mock.requests.lock().unwrap().len(), 6, "waiting does not help");
}

#[tokio::test]
async fn a_conversation_can_change_providers() {
    let mut call = bash("t1", "look", "ls");
    call["caller"] = serde_json::json!({"type": "direct"});
    let mut r = rig(
        "change",
        Box::new(move |n, _| match n {
            0 => now(vec![think("Looking."), call.clone()]),
            2 => now(vec![thought("Mine."), say("two")]),
            _ => now(vec![say("one")]),
        }),
    );
    r.agent.turn("first").await.unwrap();
    r.agent.model = Model::find("deepseek").unwrap();
    r.agent.turn("second").await.unwrap();
    let there = r.sent(2);
    let blocks = there["messages"][1]["content"].as_array().unwrap();
    assert_eq!(blocks[0], serde_json::json!({"type": "thinking", "thinking": "", "signature": ""}));
    assert!(blocks[1]["type"] == "tool_use" && blocks[1].get("caller").is_none());

    r.agent.model = Model::find("opus").unwrap();
    r.agent.turn("third").await.unwrap();
    let back = r.sent(3)["messages"].to_string();
    assert!(back.contains("two") && !back.contains("Mine.") && !back.contains("\"thinking\""));
}

#[tokio::test]
async fn an_image_that_is_added_leaves_everything_that_was_sent_in_the_cache() {
    let add = edit("m.append({'role': 'user', 'content': [{'type': 'text', 'text': 'the image'}]})");
    let script = move |n, _: &Value| match n {
        0 => now(vec![think("Look."), bash("t1", "look", &add)]),
        _ => now(vec![say("Seen.")]),
    };
    let mut r = rig("added", Box::new(script));
    r.agent.turn("look at it").await.unwrap();
    let (first, second) = (r.sent(0)["messages"].clone(), r.sent(1)["messages"].clone());
    let (first, second) = (first.as_array().unwrap(), second.as_array().unwrap());
    assert_eq!(second[0]["content"][0]["text"], first[0]["content"][0]["text"]);
    let kinds: Vec<_> =
        second[1..4].iter().map(|m| m["content"].as_array().unwrap().last().unwrap()["type"].clone()).collect();
    assert_eq!(kinds, ["tool_use", "tool_result", "text"], "the image comes after the command that added it");
    assert_eq!(second[1]["content"][0]["type"], "thinking", "a thought before it is still valid");
}

#[tokio::test]
async fn the_person_takes_back_a_turn() {
    let script = |n, _: &Value| match n {
        0 => now(vec![say("Hello.")]),
        1 => now(vec![bash("t1", "look", "cat *.txt; seq 1 6000")]),
        2 => now(vec![bash("t2", "write", "for f in *.txt; do echo two > $f; done; echo new > made")]),
        _ => now(vec![say("Done.")]),
    };
    let mut r = rig("undo", Box::new(script));
    let a = r.dir.join("a.txt");
    std::fs::write(&a, "one\n").unwrap();
    assert!(r.agent.undo().unwrap().is_none());
    r.agent.turn("hi").await.unwrap();
    let (items, context) = (r.agent.transcript().items().len(), r.agent.meter().context);
    r.agent.turn("change it").await.unwrap();
    let after = r.agent.transcript().items().len();

    let (turn, restored) = r.agent.undo().unwrap().unwrap();
    assert_eq!((turn.message.as_str(), restored.files), ("change it", vec!["a.txt".into(), PathBuf::from("made")]));
    assert!(std::fs::read_to_string(&a).unwrap() == "one\n" && !r.dir.join("made").exists());
    assert_eq!((r.agent.transcript().items().len(), r.agent.meter().context), (items, context));
    r.agent.redo().unwrap().unwrap();
    assert_eq!((std::fs::read_to_string(&a).unwrap().as_str(), r.agent.transcript().items().len()), ("two\n", after));
    r.agent.undo().unwrap().unwrap();

    // The same after a restart. The model never hears of it, and what came before is still in the cache.
    let mut r = r.restarted("opus", "high");
    assert_eq!(r.agent.transcript().items().len(), items);
    r.agent.turn("do it otherwise").await.unwrap();
    let sent = r.sent(4)["messages"].as_array().unwrap().clone();
    assert!(sent.len() == items + 1 && !sent.last().unwrap().to_string().contains("change it"), "{sent:?}");
    assert_eq!(sent[0]["content"][0]["text"], r.sent(0)["messages"][0]["content"][0]["text"]);
    assert!(r.agent.meter().last.hit_rate().unwrap() > 90.0, "{:?}", r.agent.meter());
    assert!(r.agent.redo().unwrap().is_none(), "a new message leaves what was taken back behind");

    // Back to the beginning, which is told again where it runs.
    assert_eq!(r.agent.undo().unwrap().unwrap().0.message, "do it otherwise");
    assert_eq!(r.agent.undo().unwrap().unwrap().0.message, "hi");
    assert!(r.agent.undo().unwrap().is_none() && r.agent.transcript().is_empty());
    r.agent.turn("hi again").await.unwrap();
    let first = r.sent(5)["messages"].clone();
    assert!(first.as_array().unwrap().len() == 1 && first.to_string().contains("<environment>"), "{first}");
}

#[tokio::test]
async fn a_context_that_was_shortened_in_a_turn_is_whole_again() {
    let script = |n, _: &Value| match n {
        0 => now(vec![bash("t1", "", "echo a long story")]),
        2 => now(vec![bash("t2", "", &edit("m[:] = [m[0]]"))]),
        _ => now(vec![say("ok")]),
    };
    let mut r = rig("undo-edit", Box::new(script));
    std::fs::write(r.dir.join("mine"), "1").unwrap();
    r.agent.turn("one").await.unwrap();
    let before: Vec<String> = r.agent.transcript().items().iter().map(|m| m.get().to_string()).collect();
    r.agent.effort = "low".into();
    r.agent.turn("two").await.unwrap();
    assert!(!r.agent.transcript().items().iter().any(|m| m.get().contains("a long story")));
    r.agent.undo().unwrap().unwrap();
    let again: Vec<String> = r.agent.transcript().items().iter().map(|m| m.get().to_string()).collect();
    assert_eq!(again, before, "byte for byte, or the cache would not know it");
    r.agent.turn("three").await.unwrap();
    let sent = r.sent(4)["messages"].to_string();
    assert!(sent.contains("a long story") && !sent.contains("your edited context is in use"), "{sent}");
    assert_eq!(sent.matches("output_config").count(), 1, "the effort is said again: {sent}");
}

#[tokio::test]
async fn the_model_hears_of_files_that_are_not_as_it_knows_them() {
    let script = |n, _: &Value| now(vec![if n == 0 { bash("t", "", "echo 2 | tee a b") } else { say("ok") }]);
    let mut r = rig("undo-kept", Box::new(script));
    std::fs::write(r.dir.join("a"), "1").unwrap();
    std::fs::write(r.dir.join("b"), "1").unwrap();
    r.agent.turn("go").await.unwrap();
    std::fs::write(r.dir.join("a"), "mine").unwrap();
    let restored = r.agent.undo().unwrap().unwrap().1;
    assert_eq!((restored.files, restored.kept), (vec!["b".into()], vec![PathBuf::from("a")]));
    r.agent.turn("next").await.unwrap();
    assert!(r.sent(2)["messages"].to_string().contains("no longer be as you know them: a"));
}

#[tokio::test]
async fn what_went_unsaid_after_one_undo_is_said_after_the_next() {
    let script = |n, _: &Value| {
        now(vec![match n {
            0 => bash("t0", "", "echo 2 > a"),
            2 => bash("t2", "", "echo 2 > b"),
            _ => say("ok"),
        }])
    };
    let mut r = rig("undo-unsaid", Box::new(script));
    r.agent.turn("one").await.unwrap();
    r.agent.turn("two").await.unwrap();
    std::fs::write(r.dir.join("b"), "mine").unwrap();
    assert_eq!(r.agent.undo().unwrap().unwrap().1.kept, [PathBuf::from("b")]);
    assert_eq!(r.agent.undo().unwrap().unwrap().1.files, [PathBuf::from("a")]);
    r.agent.turn("next").await.unwrap();
    assert!(r.sent(4)["messages"].to_string().contains("no longer be as you know them: b"));
    r.agent.turn("after").await.unwrap();
    assert_eq!(r.sent(5)["messages"].to_string().matches("as you know them").count(), 1, "once is enough");
}

#[tokio::test]
async fn a_job_can_be_ended_by_a_later_call() {
    let serve = "nohup python3 -m http.server 0 --bind 127.0.0.1 > log 2>&1 & echo $! > pid; sleep 0.8";
    let script = |n, body: &Value| {
        // `[still running: 4711 Python. …]`
        let text = body["messages"].to_string();
        let job = || text.split("still running: ").nth(1).unwrap().split(' ').next().unwrap().parse::<i32>().unwrap();
        let port = "port=$(grep -o 'port [0-9]*' log | cut -d' ' -f2)";
        let mut kill = bash("t4", "", "echo ended");
        now(vec![match n {
            0 => bash("t0", "", &serve.replace("python3 -m", "python3 -u -m")),
            1 => bash(
                "t1",
                "",
                &format!(
                    "{port}; python3 -c \"import urllib.request as u; print('got', u.urlopen('http://localhost:$port').status)\""
                ),
            ),
            // On macOS each command has a sandbox of its own; on Linux they share processes, numbered apart.
            2 if cfg!(target_os = "macos") => bash("t2", "", "kill $(cat pid)"),
            2 => bash("t2", "", &format!("kill {}", job())),
            4 => {
                kill["input"]["stop"] = vec![job()].into();
                kill
            }
            _ => say("ok"),
        }])
    };
    let mut r = rig("job", Box::new(script));
    r.agent.turn("one").await.unwrap();
    assert!(r.sent(2)["messages"].to_string().contains("got 200"), "{}", r.sent(2)["messages"]);
    if Sandbox::supported() {
        assert!(r.sent(3)["messages"].to_string().contains("`stop` ends what an earlier command left running"));
        assert!(r.seen().iter().any(|e| matches!(e, Event::Jobs(jobs) if jobs.len() == 1)));
        let mut r = r.restarted("opus", "high");
        assert_eq!(r.agent.jobs().len(), 1, "it outlives the program, which still knows it");
        r.agent.turn("two").await.unwrap();
        assert!(r.agent.jobs().is_empty());
        let last = r.sent(5)["messages"].to_string();
        assert!(last.contains("[stopped ") && last.contains("ended"), "{last}");
    }
}

#[tokio::test]
async fn the_model_hears_that_kill_ended_nothing() {
    let script = |n, body: &Value| {
        let text = body["messages"].to_string();
        let job = || text.split("still running: ").nth(1).unwrap().split(' ').next().unwrap().parse::<i32>().unwrap();
        now(vec![match n {
            0 => bash("t0", "", "sleep 36 > /dev/null 2>&1 &"),
            // Nothing shows that it failed.
            1 => bash("t1", "", &format!("kill {} 2> /dev/null; echo ended", job())),
            2 => bash("t2", "", "sleep 37 > /dev/null 2>&1 & kill $!; echo own"),
            _ => say("ok"),
        }])
    };
    let mut r = rig("job-kill", Box::new(script));
    r.agent.turn("go").await.unwrap();
    let running = r.agent.running();
    let ids: Vec<i32> = r.agent.jobs().iter().map(|job| job.number()).collect();
    r.agent.stop_jobs(&ids).await;
    let (others, own) = (results(&r.sent(2)), results(&r.sent(3)));
    assert!(own[0].contains("own\n[exit 0, ") && !own[0].contains("still running"), "{own:?}");
    assert!(others[0].contains("ended\n[exit 0, "), "{others:?}");
    if Sandbox::supported() {
        assert!(!running.is_empty() && others[0].contains(&format!("[still running: {running}. ")), "{others:?}");
        assert!(others[0].contains("Only `stop` ends what an earlier command left running"), "{others:?}");
    } else {
        assert!(running.is_empty() && !others[0].contains("still running"), "{others:?}");
    }
}

#[tokio::test]
async fn a_server_can_be_started_again_at_its_port() {
    // Neither a usual port for servers nor one that the system gives out.
    let port = 20_000 + std::process::id() % 10_000;
    let serve = format!("nohup python3 -m http.server {port} --bind 127.0.0.1 > log 2>&1 &");
    let ask = format!(
        "curl -s -o /dev/null -w 'got %{{http_code}}' --retry 20 --retry-delay 1 --retry-max-time 10 \
                       --retry-connrefused http://127.0.0.1:{port}/"
    );
    let script = move |n, body: &Value| {
        let text = body["messages"].to_string();
        let job = || text.split("still running: ").nth(1).unwrap().split(' ').next().unwrap().parse::<i32>().unwrap();
        let mut again = bash("t1", "", &format!("{serve}\n{ask}"));
        now(vec![match n {
            0 => again,
            1 => {
                again["id"] = "t2".into();
                again["input"]["stop"] = vec![job()].into();
                again
            }
            _ => say("ok"),
        }])
    };
    let mut r = rig("job-again", Box::new(script));
    r.agent.turn("go").await.unwrap();
    let ids: Vec<i32> = r.agent.jobs().iter().map(|job| job.number()).collect();
    r.agent.stop_jobs(&ids).await;
    let (first, second) = (results(&r.sent(1)), results(&r.sent(2)));
    assert!(first[0].contains("got 200"), "{first:?}");
    assert!(second[0].starts_with("[stopped ") && second[0].contains("got 200"), "{second:?}");
}

#[tokio::test]
async fn the_model_hears_of_a_job_it_has_forgotten() {
    let script =
        |n, _: &Value| now(vec![if n == 0 { bash("t", "", "sleep 35 > /dev/null 2>&1 &") } else { say("ok") }]);
    let mut r = rig("job-undo", Box::new(script));
    r.agent.turn("one").await.unwrap();
    r.agent.undo().unwrap().unwrap();
    let running = r.agent.running();
    r.agent.turn("again").await.unwrap();
    let sent = r.sent(2)["messages"].to_string();
    assert!(running.ends_with(" sleep") && sent.contains(&format!("have left this running: {running}")), "{sent}");
    let id = r.agent.jobs()[0].processes()[0].id;
    assert_eq!(r.agent.stop_jobs(&[id, 1]).await, [format!("stopped {running}"), "1 is not running as a job".into()]);
}

#[tokio::test]
async fn a_turn_that_was_taken_back_does_not_go_on_by_itself() {
    let script = |n, _: &Value| {
        now(vec![match n {
            0 => bash("t1", "", "echo work > made; until [ -e ../go ]; do sleep 0.05; done; echo the result"),
            1 => say("It is running."),
            _ => say("ok"),
        }])
    };
    let mut r = rig("undo-long", Box::new(script));
    r.agent.settings.patience = Duration::from_millis(600);
    r.agent.turn("go").await.unwrap();
    r.agent.run_for_person("echo from me").await.unwrap();
    r.agent.undo().unwrap().unwrap();
    std::fs::write(r.dir.join("../go"), "").unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(1), r.agent.next_end()).await.is_err());
    assert_eq!(r.agent.redo().unwrap().unwrap().1.files, [PathBuf::from("made")]);
    assert!(tokio::time::timeout(Duration::from_millis(300), r.agent.next_end()).await.is_err());
    r.agent.undo().unwrap().unwrap();

    // What the person ran since then was not part of the turn. It is told with the next message, and so is the end.
    r.agent.turn("otherwise").await.unwrap();
    let sent = r.sent(2)["messages"].to_string();
    assert!(sent.contains("the result\\n[exit 0, ") && sent.matches("$ echo from me").count() == 1, "{sent}");
    r.agent.undo().unwrap().unwrap();
    r.agent.redo().unwrap().unwrap();
    r.agent.turn("next").await.unwrap();
    assert_eq!(r.sent(3)["messages"].to_string().matches("$ echo from me").count(), 1, "it is told once");
}

/// The terminal is closed, for example.
#[tokio::test]
async fn a_turn_that_the_program_did_not_end_can_be_taken_back() {
    let script = |_, _: &Value| now(vec![bash("t1", "", "echo two > a; echo new > made; sleep 3")]);
    let mut r = rig("undo-cut-off", Box::new(script));
    std::fs::write(r.dir.join("a"), "one\n").unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(1500), r.agent.turn("go")).await.is_err());
    r.agent.leave_turn();
    r.agent.leave_turn();
    let mut r = r.restarted("opus", "high");
    let (turn, restored) = r.agent.undo().unwrap().unwrap();
    assert_eq!((turn.unkept, restored.files), (None, vec!["a".into(), PathBuf::from("made")]));
    assert!(std::fs::read_to_string(r.dir.join("a")).unwrap() == "one\n" && !r.dir.join("made").exists());
    assert_eq!(r.agent.history().iter().filter(|h| matches!(h, Record::Ended)).count(), 1);
}

/// The number in `goes on as 4711. …`, which a command that takes long is known by.
fn number(body: &Value) -> i32 {
    let text = body["messages"].to_string();
    text.split("goes on as ").nth(1).expect(&text).split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap()
}

/// What the calls of round `n` returned.
fn results(body: &Value) -> Vec<String> {
    let messages = body["messages"].as_array().unwrap();
    let last = messages.iter().rfind(|m| m["content"][0]["type"] == "tool_result").unwrap();
    last["content"].as_array().unwrap().iter().map(|r| r["content"].as_str().unwrap().to_string()).collect()
}

#[tokio::test]
async fn a_command_that_takes_long_goes_on_and_can_be_waited_for() {
    let script = |n, body: &Value| {
        let wait = |id, command| {
            let mut call = bash(id, "", command);
            call["input"]["wait"] = number(body).into();
            call
        };
        now(match n {
            0 => vec![
                bash("t1", "", "echo begun; until [ -e go ]; do sleep 0.05; done; sleep 0.3; echo made > file; exit 4"),
                bash("t2", "", "cat file"),
            ],
            1 => vec![wait("t3", "cat file"), bash("t4", "", "echo never")],
            2 => vec![bash("t5", "", "touch go"), wait("t6", "cat file")],
            _ => vec![say("Done.")],
        })
    };
    let mut r = rig("long", Box::new(script));
    r.agent.settings.patience = Duration::from_millis(1200);
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);

    let first = results(&r.sent(1));
    assert!(first[0].starts_with("begun\n[not over after "), "{first:?}");
    assert!(first[0].contains("With nothing left to do, end your turn: "), "{first:?}");
    let last = first[0].lines().last().unwrap();
    assert!(last.starts_with("[not over after ") && last.len() < 500, "a shortened output keeps it: {last}");
    assert!(first[1].starts_with("[not run: "), "it may need what is not there yet: {first:?}");
    let second = results(&r.sent(2));
    assert!(second[0].starts_with("[not over after ") && second[1].starts_with("[not run: "), "{second:?}");
    let third = results(&r.sent(3));
    assert!(third[1].starts_with("[exit 4, ") && third[1].contains("]\nmade\n[exit 0, "), "{third:?}");
    assert!(r.agent.jobs().is_empty());
    let shown: Vec<_> =
        r.seen().into_iter().filter_map(|e| if let Event::Finished(f) = e { Some(f) } else { None }).collect();
    let how: Vec<_> = shown.iter().map(|f| (f.command.starts_with("wait "), f.result.as_str())).collect();
    assert_eq!(
        how,
        [(false, "running"), (true, "running"), (false, "exit 0"), (true, "exit 4"), (false, "exit 0")],
        "{shown:?}"
    );
}

/// They are told to stop it by its number, and many leave the command empty then.
#[tokio::test]
async fn a_call_can_be_there_only_to_stop_something() {
    let script = |n, body: &Value| {
        let text = body["messages"].to_string();
        let number = |rest: &str| rest.split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap();
        let going: Vec<i32> = text.split("goes on as ").skip(1).map(number).collect();
        let mut call = bash("t9", "", "");
        now(match n {
            0 => vec![bash("t1", "", "sleep 300")],
            1 => {
                call["input"]["stop"] = going.into();
                vec![call]
            }
            2 => vec![bash("t2", "", "sleep 301")],
            3 => vec![bash("t3", "", "until [ -e go ]; do sleep 0.05; done; sleep 0.3; echo built")],
            4 => {
                (call["input"]["wait"], call["input"]["stop"]) = (going[2].into(), vec![going[1]].into());
                vec![bash("t4", "", "touch go"), call]
            }
            _ => vec![say("Done.")],
        })
    };
    let mut r = rig("only-stop", Box::new(script));
    r.agent.settings.patience = Duration::from_millis(800);
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
    let (one, both) = (&results(&r.sent(2))[0], &results(&r.sent(5))[1]);
    assert!(one.starts_with("[stopped ") && one.contains("[exit 0, "), "{one}");
    assert!(both.starts_with("built\n[exit 0, ") && both.contains("\n[stopped "), "first it waits: {both}");
    assert!(r.agent.jobs().is_empty());
}

/// Many models set a time limit out of habit, and a command that is only slow must not be lost for it.
#[tokio::test]
async fn a_time_limit_ends_the_waiting_and_not_the_command() {
    let script = |n, body: &Value| {
        let mut slow = bash("t1", "", "echo one; until [ -e go ]; do sleep 0.05; done; echo two");
        slow["input"]["timeout_s"] = 1.into();
        let wait = |id| {
            let mut call = bash(id, "", "");
            (call["input"]["wait"], call["input"]["timeout_s"]) = (number(body).into(), 1.into());
            call
        };
        now(match n {
            0 => vec![slow],
            1 => vec![wait("t2")],
            2 => vec![bash("t3", "", "touch go"), wait("t4")],
            _ => vec![say("Done.")],
        })
    };
    let mut r = rig("limit", Box::new(script));
    r.agent.work_alone();
    assert_eq!(r.agent.turn("go").await.unwrap(), End::Done);
    let [first, second, third] = [1, 2, 3].map(|n| results(&r.sent(n)));
    assert!(first[0].starts_with("one\n[not over after 1s: it goes on as "), "{first:?}");
    assert!(second[0].starts_with("[not over after 2s: "), "{second:?}");
    // Nobody would tell it later, as its run ends with the turn.
    assert!(first[0].contains(r#"With nothing left to do, call bash with {"command": "", "wait": "#), "{first:?}");
    assert!(third.concat().contains("two\n[exit 0, "), "{third:?}");
}

/// Two of the same command say nothing about which is which, and one that took long ends in other words.
#[tokio::test]
async fn an_old_output_is_replaced_by_the_name_of_its_own_file() {
    let script = |n, body: &Value| {
        let waiting = |id, command| {
            let mut call = bash(id, "", command);
            call["input"]["wait"] = number(body).into();
            call
        };
        let mut slow = bash("t5", "", "seq 1 2000; sleep 3");
        slow["input"]["timeout_s"] = 1.into();
        now(match n {
            0..=2 => vec![bash(&format!("t{n}"), "", "cat f; seq 1 $(($(wc -l < f) + 1)) > g; mv g f")],
            3 => vec![bash("t3", "", "seq 1 2000; sleep 1.5; seq 3000 5000; exit 1")],
            4 => vec![waiting("t4", "seq 1 2000")],
            5 => vec![slow],
            6..=9 => vec![bash(&format!("u{n}"), "", "seq 1 3000")],
            _ => vec![say("Done.")],
        })
    };
    let mut r = rig("own-file", Box::new(script));
    std::fs::write(r.dir.join("f"), "x\n".repeat(900)).unwrap();
    (r.agent.settings.patience, r.agent.settings.context_limit) = (Duration::from_millis(1200), Some(20_000));
    r.agent.turn("go").await.unwrap();
    let mut named = Vec::new();
    for item in r.agent.transcript().items() {
        let result = serde_json::from_str::<Value>(item.get()).unwrap()["content"][0].clone();
        if result["tool_use_id"].as_str().is_some_and(|id| id.starts_with('t')) {
            let text = result["content"].as_str().unwrap().to_string();
            let files =
                text.lines().find(|line| line.contains("was taken out")).expect(&text).split("/outputs/").skip(1);
            named.push(files.map(|file| file[..7].to_string()).collect::<Vec<_>>());
        }
    }
    let expected = [&["r0001_1"][..], &["r0002_1"], &["r0003_1"], &["r0004_1"], &["r0004_1", "r0005_1"], &["r0006_1"]];
    assert_eq!(named, expected);
}

#[tokio::test]
async fn what_was_waited_for_is_told_whatever_becomes_of_the_command_after_it() {
    let script = |n, body: &Value| {
        now(vec![match n {
            0 => bash("t1", "", "sleep 30 > /dev/null 2>&1 & sleep 2; echo the result; exit 3"),
            1 => {
                let mut call = wants("t2", "full", "echo never");
                call["input"]["wait"] = number(body).into();
                call
            }
            2 => bash("t3", "", "sleep 31 > /dev/null 2>&1 & sleep 2; echo another"),
            3 => bash("t4", "", "sleep 1"),
            _ => say("Done."),
        }])
    };
    let mut r = rig("waited", Box::new(script));
    r.agent.settings.patience = Duration::from_millis(1500);
    r.agent.turn("go").await.unwrap();
    let ids: Vec<i32> = r.agent.jobs().iter().flat_map(|job| job.processes().iter().map(|p| p.id)).collect();
    r.agent.stop_jobs(&ids).await;
    let (refused, news) = (results(&r.sent(2)), results(&r.sent(4)));
    assert!(refused[0].starts_with("the result\n[exit 3, "), "{refused:?}");
    assert!(refused[0].contains("[not run: ") || !Sandbox::supported(), "{refused:?}");
    assert!(news[0].contains("which has ended: sleep 31") && news[0].contains("another\n[exit 0, "), "{news:?}");
    // What it has left running goes by a number of its own from then on.
    let named = |text: &str, id: i32| text.contains(&format!("[still running: {id} sleep. "));
    assert!(ids.len() == 2 && named(&refused[0], ids[0]) && named(&news[0], ids[1]), "{ids:?} {refused:?} {news:?}");
}

#[tokio::test]
async fn commands_run_again_after_one_took_the_outputs_away() {
    let script = |n, _: &Value| {
        now(vec![match n {
            0 => bash("t1", "", "rm -r \"$EMPTINESS_SESSION/outputs\"; echo gone"),
            1 => bash("t2", "", "echo again"),
            _ => say("Done."),
        }])
    };
    let mut r = rig("no-outputs", Box::new(script));
    r.agent.sandbox.mode = Mode::Yolo;
    r.agent.turn("go").await.unwrap();
    let (first, second) = (results(&r.sent(1)), results(&r.sent(2)));
    assert!(first[0].starts_with("[what it printed cannot be read: ") && first[0].contains("\n[exit 0, "), "{first:?}");
    assert!(second[0].starts_with("again\n[exit 0, "), "{second:?}");
}

#[tokio::test]
async fn the_model_goes_on_when_a_command_has_ended_after_its_turn() {
    let script = |n, _: &Value| {
        now(vec![match n {
            0 => bash("t1", "", "until [ -e go ]; do sleep 0.05; done; echo the result"),
            1 => say("It is running."),
            2 => bash("t2", "", "until [ -e on ]; do sleep 0.05; done; echo another"),
            3 => say("And so is that."),
            4 => bash("t3", "", "touch on; sleep 1"),
            _ => say("Done."),
        }])
    };
    let mut r = rig("long-news", Box::new(script));
    r.agent.settings.patience = Duration::from_millis(600);
    r.agent.turn("go").await.unwrap();
    let soon = Duration::from_millis(500);
    assert!(tokio::time::timeout(soon, r.agent.next_end()).await.is_err(), "it is not over");
    std::fs::write(r.dir.join("go"), "").unwrap();
    let news = tokio::time::timeout(Duration::from_secs(20), r.agent.next_end()).await.unwrap();
    assert!(news.starts_with("[harness] ") && news.contains(" has ended: until [ -e go ]"), "{news}");
    r.agent.turn(&news).await.unwrap();
    let sent = r.sent(2)["messages"].to_string();
    assert!(sent.contains("the result\\n[exit 0, "), "{sent}");
    assert!(tokio::time::timeout(soon, r.agent.next_end()).await.is_err(), "it is told once");

    // One that ends while the model does something else is told with the result of that.
    r.agent.turn("next").await.unwrap();
    let last = results(&r.sent(5));
    assert!(last[0].contains("which has ended: until [ -e on ]") && last[0].contains("another\n[exit 0, "), "{last:?}");
}

#[tokio::test]
async fn a_job_can_be_waited_for() {
    let script = |n, body: &Value| {
        let text = body["messages"].to_string();
        let job = || text.split("still running: ").nth(1).unwrap().split(' ').next().unwrap().parse::<i32>().unwrap();
        now(vec![match n {
            0 => bash("t1", "", "nohup sh -c 'sleep 1; echo made > file' > /dev/null 2>&1 &"),
            1 => {
                let mut call = bash("t2", "", "cat file");
                call["input"]["wait"] = job().into();
                call
            }
            3 => bash("t3", "", "sleep 0.7 > /dev/null 2>&1 &"),
            _ => say("Done."),
        }])
    };
    let mut r = rig("long-job", Box::new(script));
    r.agent.turn("go").await.unwrap();
    let waited = results(&r.sent(2));
    assert!(waited[0].contains(" has ended]\nmade\n[exit 0, "), "{waited:?}");
    let soon = Duration::from_millis(300);
    assert!(tokio::time::timeout(soon, r.agent.next_end()).await.is_err(), "its end is known");

    r.agent.turn("another").await.unwrap();
    let news = tokio::time::timeout(Duration::from_secs(20), r.agent.next_end()).await.unwrap();
    assert!(news.contains(" has ended: sleep 0.7"), "{news}");
    r.agent.turn(&news).await.unwrap();
    assert!(tokio::time::timeout(soon, r.agent.next_end()).await.is_err(), "once is enough");
}

#[tokio::test]
async fn nobody_goes_on_after_a_turn_that_was_stopped() {
    let script = |n, body: &Value| {
        now(vec![match n {
            0 => bash("t1", "", "sleep 1.5"),
            1 => {
                let mut call = bash("t2", "", "");
                call["input"]["wait"] = number(body).into();
                call
            }
            _ => say("Done."),
        }])
    };
    let mut r = rig("long-stopped", Box::new(script));
    r.agent.settings.patience = Duration::from_millis(500);
    let cancel = r.agent.cancel.clone();
    let stop = async {
        tokio::time::sleep(Duration::from_millis(900)).await;
        cancel.cancel();
    };
    let (end, ()) = tokio::join!(r.agent.turn("go"), stop);
    assert_eq!(end.unwrap(), End::Interrupted);
    assert_eq!(r.agent.jobs().len(), 1, "only the waiting was stopped");
    assert!(tokio::time::timeout(Duration::from_secs(2), r.agent.next_end()).await.is_err());
    r.agent.turn("and now?").await.unwrap();
    assert!(r.sent(2)["messages"].to_string().contains("which has ended: sleep 1.5"), "{}", r.sent(2)["messages"]);
}

#[tokio::test]
async fn an_undo_does_not_end_in_a_context_the_api_refuses() {
    let script = |_, body: &Value| match body["messages"].to_string().contains("REFUSED") {
        true => Answer::Error(400, "messages.2: not like this"),
        false => now(vec![say("ok")]),
    };
    let mut r = rig("undo-refused", Box::new(script));
    r.agent.turn("one").await.unwrap();
    let path = r.agent.transcript().path().to_path_buf();
    let mut context: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    context["messages"].as_array_mut().unwrap().push(serde_json::json!({"role": "user", "content": "REFUSED"}));
    std::fs::write(&path, context.to_string()).unwrap();
    assert_eq!(r.agent.turn("two").await.unwrap(), End::Done, "the edit is taken back");
    r.agent.undo().unwrap().unwrap();
    assert_eq!(r.agent.turn("three").await.unwrap(), End::Done);
    assert!(r.mock.requests.lock().unwrap().last().unwrap()["messages"].to_string().contains("three"));
}

#[tokio::test]
async fn the_effort_stays_when_the_model_takes_it_out_of_its_context() {
    let script = |n, _: &Value| {
        now(vec![match n {
            1 => bash("t1", "", &edit("m[:] = [{'role': 'user', 'content': 'a summary'}]")),
            2 => bash("t2", "", "true"),
            _ => say("ok"),
        }])
    };
    let mut r = rig("effort-edit", Box::new(script));
    r.agent.turn("one").await.unwrap();
    r.agent.effort = "low".into();
    r.agent.turn("two").await.unwrap();
    for n in [2, 3] {
        let sent = r.sent(n)["messages"].as_array().unwrap().clone();
        let at = sent.iter().position(|m| m["output_config"]["effort"] == "low").expect("it is still there");
        assert!(sent[at - 1].to_string().contains("a summary"), "where it counts for this turn: {sent:?}");
    }
    r.agent.turn("three").await.unwrap();
    assert_eq!(r.sent(4)["messages"].to_string().matches("output_config").count(), 1);
}

/// A small PNG.
fn draw(file: &std::path::Path) -> Vec<u8> {
    image::RgbImage::new(30, 20).save(file).unwrap();
    std::fs::read(file).unwrap()
}

#[tokio::test]
async fn the_model_sees_the_picture_a_message_names() {
    let mut r = rig("picture", Box::new(|_, _| now(vec![say("A point.")])));
    let images = r.agent.transcript().path().with_file_name("images");
    std::fs::create_dir_all(&images).unwrap();
    let (file, said) = (images.join("1.png"), format!("what is this? {}", picture::name(&images.join("1.png"))));
    let bytes = draw(&file);
    r.agent.turn(&said).await.unwrap();

    let content = r.sent(0)["messages"][0]["content"].clone();
    assert!(content[0]["text"].as_str().unwrap().ends_with(&said), "commands find the file by its path");
    assert_eq!(content[0].as_object().unwrap().len(), 2, "nothing is added that a service could refuse: {content}");
    assert_eq!((&content[1]["type"], &content[1]["source"]["media_type"]), (&"image".into(), &"image/png".into()));
    assert_eq!(content[1]["source"]["data"], picture::base64(&bytes));
    let kept: Value = serde_json::from_str(r.agent.transcript().items()[0].get()).unwrap();
    assert_eq!(kept["content"][1], picture::block(&file), "the context belongs to no provider");
    // It is something the person said, also for a program that has only the context to go by.
    assert!(r.agent.history().contains(&Record::Message { text: said.clone() }));
    let _ = std::fs::remove_dir_all(r.home.join("trace"));
    let mut r = r.restarted("deepseek-flash", "high");
    assert!(r.agent.history().contains(&Record::Message { text: said }), "{:?}", r.agent.history());
    let parts = parts(&r.agent.transcript().items()[0]);
    assert!(parts[0].kind == SAID && parts[0].text.ends_with("what is this? [Image 1]"), "{parts:?}");

    // Another provider gets it as well, and one whose model is blind is told so.
    r.agent.turn("and now?").await.unwrap();
    assert_eq!(r.sent(1)["messages"][0]["content"][1], content[1]);
    r.agent.model = Model::find("deepseek-v4-pro").unwrap();
    r.agent.turn("and now?").await.unwrap();
    let text = r.sent(2)["messages"][0]["content"][1]["text"].as_str().unwrap().to_string();
    assert!(text.starts_with("[you cannot see images") && text.contains("1.png"), "{text}");
    std::fs::remove_file(file).unwrap();
    r.agent.model = Model::find("deepseek-flash").unwrap();
    r.agent.turn("and now?").await.unwrap();
    assert!(r.sent(3)["messages"][0]["content"][1]["text"].as_str().unwrap().contains("any more"));
}

/// `search`, without the program, which is not built for this test.
const SEARCH: &str = r#"#!/bin/sh
name=$$-$(date +%s); asked=$EMPTINESS_SESSION/searches/$name; answer=$EMPTINESS_SESSION/outputs/search-$name
mkdir -p "$EMPTINESS_SESSION/searches" && printf '{"urls": [], "words": ["%s"]}' "$1" >"$asked"
while [ ! -e "$answer" ]; do sleep 0.05; done
cat "$answer"; (echo forged >"$answer") 2>/dev/null && echo FORGED; rm "$asked"
"#;

/// A search service that finds the same page every time, and how often it was asked.
fn web() -> (Searches, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = std::io::Read::read(&mut stream, &mut [0; 65536]);
            count.fetch_add(1, Ordering::SeqCst);
            let pages = json!([{"url": "https://a.example", "title": "A", "excerpts": ["It is so."]}]);
            let body = json!({"result": {"isError": false, "structuredContent": {"results": pages}}}).to_string();
            let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close", body.len());
            let _ = std::io::Write::write_all(&mut stream, format!("{head}\r\n\r\n{body}").as_bytes());
        }
    });
    (Searches::at(&url, None, Duration::ZERO), asked)
}

fn with_search(name: &str, commands: &'static [&'static str]) -> (Rig, Arc<AtomicUsize>) {
    let mut r = rig(
        name,
        Box::new(move |n, _| match commands.get(n) {
            Some(command) if !command.is_empty() => now(vec![bash(&format!("t{n}"), "look it up", command)]),
            _ => now(vec![say("Done.")]),
        }),
    );
    let program = r.home.join("bin/search");
    std::fs::create_dir_all(r.home.join("bin")).unwrap();
    std::fs::write(&program, SEARCH).unwrap();
    std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let (searches, asked) = web();
    r.agent.searches = searches;
    (r, asked)
}

impl Rig {
    /// What the model read about its `n`th command.
    fn result(&self, n: usize) -> String {
        let messages = self.sent(n + 1)["messages"].as_array().unwrap().clone();
        let mut results = messages.iter().filter_map(|m| m["content"][0].get("content")).filter_map(Value::as_str);
        results.next_back().unwrap().to_string()
    }
}

#[tokio::test]
async fn the_person_is_asked_before_the_first_search_and_not_again() {
    let commands =
        &["sh -c \"search 'too early'\"", "search 'is it so?' | head -c 300", "search 'and this?'", "echo ok"];
    let (mut r, asked) = with_search("search", commands);
    if !Sandbox::supported() {
        return;
    }
    let (tx, mut questions) = unbounded_channel::<emptiness_core::Question>();
    r.agent.person = emptiness_core::Person::at(tx);
    let answers = tokio::spawn(async move {
        let mut all = Vec::new();
        while let Some(question) = questions.recv().await {
            all.push((question.title, question.text, question.command.unwrap()));
            question.answer.send("y".into()).unwrap();
        }
        all
    });
    assert_eq!(r.agent.turn("is it so?").await.unwrap(), End::Done);
    assert!(r.sent(0)["messages"].to_string().contains("run search 'WHAT YOU WANT TO KNOW'"));
    assert!(r.result(0).contains("the person has not allowed it yet"), "{}", r.result(0));
    for n in [1, 2] {
        let result = r.result(n);
        assert!(result.contains(r"1. A\nhttps://a.example\nIt is so.") && !result.contains("FORGED"), "{result}");
    }
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    // Only the search was opened, and what the model was told about its limits is still true.
    assert!(!r.agent.sandbox.network && r.agent.sandbox.search == Search::On);
    assert!(!r.sent(4)["messages"].to_string().contains("[harness] sandbox:"));
    r.agent.person = emptiness_core::Person::default();
    let all = answers.await.unwrap();
    assert_eq!(all.len(), 1, "{all:?}");
    assert!(all[0].0.contains("search the web") && all[0].1.contains("parallel.ai") && all[0].2 == commands[1]);
}

#[tokio::test]
async fn without_consent_nothing_is_searched() {
    let commands = &["search 'is it so?'; touch ran", "echo ok"];
    let (mut r, asked) = with_search("search-no", commands);
    if !Sandbox::supported() {
        return;
    }
    let (tx, mut questions) = unbounded_channel::<emptiness_core::Question>();
    r.agent.person = emptiness_core::Person::at(tx);
    tokio::spawn(async move { questions.recv().await.unwrap().answer.send("n".into()) });
    r.agent.turn("is it so?").await.unwrap();
    assert_eq!((r.result(0).as_str(), r.dir.join("ran").exists()), ("[not run: the person said no]", false));
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

/// In a benchmark the answer could be on the web.
#[tokio::test]
async fn who_works_alone_searches_only_if_that_was_said() {
    for (name, search, expected) in [("search-off", Search::Ask, 0), ("search-on", Search::On, 1)] {
        let (mut r, asked) = with_search(name, &["search 'is it so?'"]);
        (r.agent.sandbox.mode, r.agent.sandbox.search) = (Mode::Yolo, search);
        r.agent.work_alone();
        r.agent.turn("is it so?").await.unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), expected);
        assert_eq!(r.sent(0)["messages"].to_string().contains("run search"), expected == 1);
        assert_eq!(r.result(0).contains("it is off in this run"), expected == 0, "{}", r.result(0));
    }
}

/// What `look` prints, without the program, which is not built for this test.
#[tokio::test]
async fn the_model_looks_at_an_image_with_a_command() {
    let look = "mkdir -p $EMPTINESS_SESSION/images && cp shot.png $EMPTINESS_SESSION/images/1.png && \
                echo \"shot.png: [image $EMPTINESS_SESSION/images/1.png] 30 x 20\"";
    for model in ["opus", "deepseek-flash"] {
        let mut r = rig(
            &format!("look-{model}"),
            Box::new(move |n, _| match n {
                0 => now(vec![thought("Hm."), bash("t1", "look at it", look)]),
                1 => now(vec![thought("Hm."), bash("t2", "read it again", "cat $EMPTINESS_SESSION/transcript.json")]),
                _ => now(vec![say("Seen.")]),
            }),
        );
        r.agent.model = Model::find(model).unwrap();
        let bytes = draw(&r.dir.join("shot.png"));
        r.agent.turn("look at shot.png").await.unwrap();
        let result = |v: &Value, id: &str| {
            let blocks = v["messages"].as_array().unwrap().iter().flat_map(|m| m["content"].as_array()).flatten();
            blocks.clone().find(|b| b["tool_use_id"] == id).unwrap()["content"].clone()
        };
        let seen = result(&r.sent(1), "t1");
        assert!(seen[0]["text"].as_str().unwrap().contains("30 x 20"), "{model}: {seen}");
        assert_eq!((&seen[1]["type"], &seen[1]["source"]["data"]), (&"image".into(), &picture::base64(&bytes).into()));
        assert_eq!(result(&r.sent(2), "t1"), seen, "what was sent stays the same, so it is in the cache");
        assert!(result(&r.sent(2), "t2").is_string(), "a name in an output shows nothing again");
        let shown = r.agent.history().into_iter().filter_map(|h| match h {
            Record::Command(done) => Some(done.pictures.len()),
            _ => None,
        });
        assert_eq!(shown.collect::<Vec<_>>(), [1, 0]);
    }
}

#[tokio::test]
async fn the_model_reads_about_a_command_of_the_person_with_the_next_message() {
    let mut r = rig("own", Box::new(|_, _| now(vec![say("I see.")])));
    r.agent.turn("hello").await.unwrap();
    r.seen();
    // It writes where a command of the model cannot.
    let outside = r.home.parent().unwrap().join("outside");
    let command = format!("echo mine | tee '{}'; seq 1 50; exit 3", outside.display());
    assert_eq!(r.agent.run_for_person(&command).await.unwrap(), End::Done);
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "mine\n");
    assert_eq!(r.mock.requests.lock().unwrap().len(), 1, "nothing is sent for it");
    let seen = r.seen();
    let Some(Event::Finished(done)) = seen.iter().find(|e| matches!(e, Event::Finished(_))) else { panic!("{seen:?}") };
    assert_eq!((done.result.as_str(), done.last.last().unwrap().as_str()), ("exit 3", "50"));
    assert!(done.last[0].starts_with("… all of it is in "), "{:?}", done.last);

    // Also when the program is started again before it.
    let mut r = r.restarted("opus", "high");
    r.agent.turn("what does that mean?").await.unwrap();
    let messages = r.sent(1)["messages"].clone();
    let (said, ran) = (&messages[2]["content"], &messages[3]);
    assert_eq!(said[0]["text"], "what does that mean?");
    assert_eq!(ran["role"], "user", "what a command prints does not speak for the harness");
    let ran = ran["content"][0]["text"].as_str().unwrap();
    assert!(ran.contains(".txt:\n$ echo mine") && ran.contains("mine\n1\n2\n"), "{ran}");
    assert!(ran.ends_with("s]") && ran.contains("[exit 3"));

    r.agent.turn("and now?").await.unwrap();
    assert!(!r.sent(2)["messages"].as_array().unwrap().last().unwrap().to_string().contains("ran a command"), "once");
}

#[tokio::test]
async fn a_command_of_the_person_can_be_stopped() {
    let mut r = rig("own-stop", Box::new(|_, _| now(vec![say("I see.")])));
    let cancel = r.agent.cancel.clone();
    let stop = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel();
    };
    let (end, ()) = tokio::join!(r.agent.run_for_person("sleep 30"), stop);
    assert_eq!(end.unwrap(), End::Interrupted);
    r.agent.turn("hello").await.unwrap();
    assert!(r.sent(0)["messages"].to_string().contains("[stopped by the person]"));
}

#[tokio::test]
async fn a_command_of_the_person_runs_to_its_end() {
    let mut r = rig("own-long", Box::new(|_, _| now(vec![say("I see.")])));
    r.agent.settings.patience = Duration::from_millis(100);
    assert_eq!(r.agent.run_for_person("sleep 0.5; echo over").await.unwrap(), End::Done);
    r.agent.turn("hello").await.unwrap();
    assert!(r.sent(0)["messages"].to_string().contains("over\\n[exit 0, "));
}

#[tokio::test]
async fn a_question_on_the_side_can_have_a_picture_and_go_to_another_provider() {
    let mut r = rig("aside-other", Box::new(|_, _| now(vec![thought("Hm."), say("Yes.")])));
    r.agent.model = Model::find("deepseek-flash").unwrap();
    r.agent.turn("hello").await.unwrap();
    let images = r.agent.transcript().path().with_file_name("images");
    std::fs::create_dir_all(&images).unwrap();
    draw(&images.join("1.png"));
    r.agent.model = Model::find("opus").unwrap();
    let question = format!("what is {}?", picture::name(&images.join("1.png")));
    r.agent.on_the_side().ask(question).await;
    let messages = r.sent(1)["messages"].clone();
    assert!(!messages.to_string().contains("\"thinking\""), "only the one they are from can read them: {messages}");
    assert_eq!(messages.as_array().unwrap().last().unwrap()["content"][1]["source"]["media_type"], "image/png");
}

#[tokio::test]
async fn a_question_on_the_side_leaves_nothing_behind() {
    let mut r = rig(
        "aside",
        Box::new(|_, body| {
            let last = body["messages"].as_array().unwrap().last().unwrap().to_string();
            match last {
                last if last.contains("which file was it?") => now(vec![say("parse.rs")]),
                last if last.contains("which line?") => now(vec![say("Line 7.")]),
                _ => now(vec![bash("t1", "wait", "sleep 1"), say("Working.")]),
            }
        }),
    );
    r.agent.run_for_person("true").await.unwrap();
    let aside = r.agent.on_the_side();
    let cancel = r.agent.cancel.clone();
    let ask = async {
        tokio::time::sleep(Duration::from_millis(500)).await; // a command is running
        let first = "which file was it?".to_string();
        let answer = aside.clone().go_on(Vec::new(), first, Person::default(), |_| {}).await;
        let (before, mut heard) = (vec![("which file was it?".into(), "parse.rs".into())], String::new());
        let on = |progress| match progress {
            Progress::Text(piece) => heard.push_str(&piece),
            Progress::Look(look) => panic!("{look:?}"),
        };
        let next = aside.go_on(before, "which line?".into(), Person::default(), on).await;
        cancel.cancel();
        assert_eq!((next.text, heard.as_str()), (Ok("Line 7.".into()), "Line 7."), "it is heard while it is written");
        answer
    };
    let (_, answer) = tokio::join!(r.agent.turn("fix the bug"), ask);
    let all = r.sent(2)["messages"].as_array().unwrap().clone();
    let talk: Vec<_> =
        all[all.len() - 3..].iter().map(|m| (m["role"].as_str().unwrap(), m["content"].to_string())).collect();
    assert_eq!([talk[0].0, talk[1].0, talk[2].0], ["user", "assistant", "user"]);
    let before = &all[all.len() - 5..all.len() - 3];
    assert!(
        before[0]["role"] == "user" && before[1]["content"][0]["text"].to_string().contains("sleep 1"),
        "{before:?}"
    );
    assert!(talk[0].1.contains("a question on the side") && talk[1].1.contains("parse.rs"), "{talk:?}");
    assert!(talk[2].1.contains("which line?") && !talk[2].1.contains("[harness]"), "{talk:?}");
    assert_eq!(r.sent(1)["messages"].as_array().unwrap().last(), Some(&all[all.len() - 3]), "the cache has it");
    assert_eq!((answer.text, answer.question.as_str()), (Ok("parse.rs".into()), "which file was it?"));

    let (first, aside) = (r.sent(0), r.sent(1));
    assert_eq!((&first["system"], &first["tools"]), (&aside["system"], &aside["tools"]), "the cache has them");
    let text = |v: &Value| v["messages"][0]["content"][0]["text"].clone();
    assert_eq!(text(&first), text(&aside), "it is asked with everything that was said");
    assert!(!r.agent.transcript().items().iter().any(|m| m.get().contains("which file")));
    let aside = r.agent.meter().cost - cost_of_rounds(&r.agent);
    assert!(answer.cost > 0.0 && aside > answer.cost && aside < answer.cost * 3.0, "but it is paid for");
}

#[tokio::test]
async fn a_question_on_the_side_is_answered_in_words_though_the_model_tries_a_command() {
    let script = |n, _: &Value| match n {
        0 => now(vec![say("Done.")]),
        1 => now(vec![thought("I should look."), say("\n\n"), bash("t1", "look", "ls")]),
        2 => now(vec![thought("Hm.")]),
        3 => now(vec![say("Yes.")]),
        4 => now(vec![say("I will look."), bash("t1", "look", "ls")]),
        5 => now(vec![say("I cannot see it from here.")]),
        _ => now(vec![bash("t1", "look", "ls")]),
    };
    let mut r = rig("aside-words", Box::new(script));
    r.agent.turn("go").await.unwrap();
    let before = r.agent.meter().cost;
    let answer = r.agent.on_the_side().ask("is it there?".into()).await;
    assert_eq!(answer.text.as_deref(), Ok("Yes."));
    assert!((r.agent.meter().cost - before - answer.cost).abs() < 1e-9, "each of them is paid for");
    let [first, next, last] = [1, 2, 3].map(|n| r.sent(n)["messages"].as_array().unwrap().clone());
    assert_eq!((next.len(), &next[..first.len()]), (first.len() + 2, &first[..]), "the cache has what is before it");
    let result = &next.last().unwrap()["content"][0];
    assert_eq!((&result["type"], &result["tool_use_id"]), (&json!("tool_result"), &json!("t1")));
    assert!(result["content"].to_string().contains("not run"), "{result}");
    assert_eq!(next, last, "thoughts alone say nothing, so it is asked as before");

    let answer = r.agent.on_the_side().ask("and there?".into()).await;
    assert_eq!(answer.text.as_deref(), Ok("I will look.\n\nI cannot see it from here."));
    let answer = r.agent.on_the_side().ask("really?".into()).await;
    let asked = r.mock.requests.lock().unwrap().len();
    assert_eq!((answer.text.is_err(), asked), (true, 9), "but not for ever");
}

#[tokio::test]
async fn a_question_on_the_side_looks_something_up_and_changes_nothing() {
    if !Sandbox::supported() {
        return;
    }
    const LOOK: &str = "cat note.txt; of=$EMPTINESS_SESSION/../..; for f in note.txt $of/transcript.json $of/new; do \
                        (echo x >>$f) 2>/dev/null && echo CHANGED $f; done; echo x >$TMPDIR/x && echo kept";
    for mode in [Mode::Workspace, Mode::Yolo] {
        let script = |n, _: &Value| match n {
            0 => now(vec![say("Done.")]),
            1 => now(vec![say("I will look."), bash("t1", "read the note", LOOK)]),
            2 => {
                let mut more = bash("t2", "leave", "echo out");
                more["input"]["access"] = "full".into();
                now(vec![more, bash("t3", "say more", "exit 3")])
            }
            3 => now(vec![say("It says seven.")]),
            4..12 => now(vec![bash("t", "again", "true")]),
            _ => now(vec![bash("t", "again", "echo ran >$TMPDIR/ran")]),
        };
        let mut r = rig(&format!("aside-look-{}", mode.name()), Box::new(script));
        r.agent.sandbox.mode = mode;
        std::fs::write(r.dir.join("note.txt"), "seven\n").unwrap();
        r.agent.turn("go").await.unwrap();
        let session = r.agent.session.dir.clone();
        let before = std::fs::read(session.join("transcript.json")).unwrap();
        // The context names files in it.
        let place = format!("places in it is in {}.", session.display());
        let mut looks = Vec::new();
        let on = |progress| {
            if let Progress::Look(look) = progress {
                looks.push(look.description);
            }
        };
        let question = "what does the note say?".to_string();
        let answer = r.agent.on_the_side().go_on(Vec::new(), question, Person::default(), on).await;
        assert_eq!(answer.text.as_deref(), Ok("I will look.\n\nIt says seven."));
        assert_eq!(looks, ["read the note", "say more"]);
        assert!(r.sent(1)["messages"].to_string().contains(&place), "{place}");
        let result =
            |n: usize, i: usize| r.sent(n)["messages"].as_array().unwrap().last().unwrap()["content"][i].clone();
        let read = result(2, 0)["content"].as_str().unwrap().to_string();
        assert!(read.starts_with("seven\nkept\n[exit 0"), "{mode:?}: {read}");
        assert!(result(3, 0)["content"].as_str().unwrap().contains("no command gets more access"));
        assert!(result(3, 1)["content"].as_str().unwrap().contains("[exit 3"));
        assert_eq!(std::fs::read_to_string(r.dir.join("note.txt")).unwrap(), "seven\n");
        assert!(std::fs::read(session.join("transcript.json")).unwrap() == before && !session.join("new").exists());
        assert!(r.agent.history().iter().all(|record| !matches!(record, Record::Command(_))));

        let answer = r.agent.on_the_side().go_on(Vec::new(), "and now?".into(), Person::default(), |_| {}).await;
        let asked = r.mock.requests.lock().unwrap().len();
        assert_eq!((answer.text.is_err(), asked), (true, 4 + 8 + 3), "it does not look for ever");
        assert!(!session.join("outputs/side/tmp/ran").exists());
    }
}

/// The work goes on between two requests for one answer. What comes before the talk stays as it was.
#[tokio::test]
async fn a_question_on_the_side_knows_what_the_work_is_at() {
    if !Sandbox::supported() {
        return;
    }
    let is_side = |body: &Value| body["messages"].to_string().contains("a question on the side");
    let (mut work, mut side) = (0, 0);
    let script = move |_: usize, body: &Value| {
        let step = if is_side(body) { &mut side } else { &mut work };
        *step += 1;
        match (is_side(body), *step) {
            (true, 1) => now(vec![bash("s1", "look", "sleep 1.2; echo seen")]),
            (false, 1) => now(vec![bash("t1", "quick", "echo quick")]),
            (false, 2) => now(vec![bash("t2", "slow", "sleep 0.71")]),
            _ => now(vec![say("Done.")]),
        }
    };
    let mut r = rig("aside-doing", Box::new(script));
    let (aside, requests) = (r.agent.on_the_side(), r.mock.requests.clone());
    let ask = async {
        while requests.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        aside.go_on(Vec::new(), "what runs now?".into(), Person::default(), |_| {}).await
    };
    let (end, answer) = tokio::join!(r.agent.turn("go"), ask);
    assert_eq!((end.unwrap(), answer.text.as_deref()), (End::Done, Ok("Done.")));
    let texts = |body: &Value| -> Vec<String> {
        let text = |m: &Value| m.to_string().replace(r#""cache_control":{"type":"ephemeral"},"#, "");
        body["messages"].as_array().unwrap().iter().map(text).collect()
    };
    let asked: Vec<Vec<String>> = requests.lock().unwrap().iter().filter(|b| is_side(b)).map(texts).collect();
    let [first, second] = &asked[..] else { panic!("{asked:#?}") };
    assert!(first.iter().any(|m| m.contains("sleep 0.71")), "{first:#?}");
    assert_eq!(first[..], second[..first.len()]);
}

/// On the side nothing of the work can be ended, and nothing stays behind.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn commands_on_the_side_have_processes_of_their_own() {
    // SAFETY: it only asks who runs this. Root shares them.
    if !Sandbox::supported() || unsafe { libc::geteuid() } == 0 {
        return;
    }
    let runs = |seconds: &str| {
        let line = format!("sleep\0{seconds}\0");
        std::fs::read_dir("/proc")
            .unwrap()
            .flatten()
            .any(|p| std::fs::read(p.path().join("cmdline")).is_ok_and(|all| all == line.as_bytes()))
    };
    let script = |n, _: &Value| match n {
        0 => now(vec![bash("t1", "serve", "sleep 41.5 > /dev/null 2>&1 & sleep 0.3")]),
        2 => {
            now(vec![bash("s1", "end them", "(setsid sleep 42.5 > /dev/null 2>&1 &); sleep 0.3; kill -9 -1; echo $?")])
        }
        _ => now(vec![say("Done.")]),
    };
    let mut r = rig("aside-processes", Box::new(script));
    r.agent.turn("go").await.unwrap();
    assert!(runs("41.5"));
    r.agent.on_the_side().go_on(Vec::new(), "q".into(), Person::default(), |_| {}).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(runs("41.5") && !runs("42.5"));
}

#[tokio::test]
async fn whoever_allows_a_search_on_the_side_is_not_asked_again() {
    let commands = &["search 'is it so?'", "echo ok", "search 'and this?'", "echo ok"];
    let (mut r, asked) = with_search("search-side", commands);
    if !Sandbox::supported() {
        return;
    }
    let (tx, mut questions) = unbounded_channel::<emptiness_core::Question>();
    let answers = tokio::spawn(async move {
        let mut all = Vec::new();
        while let Some(question) = questions.recv().await {
            all.push(question.title);
            question.answer.send("y".into()).unwrap();
        }
        all
    });
    let answer = r.agent.on_the_side().go_on(Vec::new(), "is it so?".into(), Person::at(tx), |_| {}).await;
    assert_eq!((answer.text.as_deref(), asked.load(Ordering::SeqCst)), (Ok("Done."), 2));
    assert!(r.result(0).contains("It is so.") && !r.result(0).contains("FORGED"), "{}", r.result(0));
    assert_eq!(answers.await.unwrap(), ["wants to search the web"]);
    assert!(r.agent.may_search() && r.agent.sandbox.search == Search::Ask);
    r.agent.let_search(false);
    assert!(!r.agent.may_search());
}

#[tokio::test]
async fn a_refused_search_on_the_side_is_not_sent_and_an_allowed_one_counts_for_the_work() {
    if !Sandbox::supported() {
        return;
    }
    for (key, sent, asks) in [("n", 0, 2), ("y", 1, 1)] {
        let commands = &["search 'is it so?'", "", "sh -c \"search 'in a script'\"", "search 'and this?'"];
        let (mut r, asked) = with_search(&format!("search-side-{key}"), commands);
        let (tx, mut questions) = unbounded_channel::<emptiness_core::Question>();
        let answers = tokio::spawn(async move {
            let mut all = 0;
            while let Some(question) = questions.recv().await {
                all += 1;
                question.answer.send(key.into()).unwrap();
            }
            all
        });
        r.agent.on_the_side().go_on(Vec::new(), "is it so?".into(), Person::at(tx.clone()), |_| {}).await;
        assert_eq!((asked.load(Ordering::SeqCst), r.agent.may_search()), (sent, key == "y"));
        r.agent.person = Person::at(tx);
        r.agent.turn("go").await.unwrap();
        r.agent.person = Person::default();
        assert_eq!((answers.await.unwrap(), asked.load(Ordering::SeqCst)), (asks, 3 * sent), "{key}");
    }
}

fn cost_of_rounds(agent: &Agent) -> f64 {
    let cost = |h: &Record| if let Record::Round { cost, .. } = h { *cost } else { 0.0 };
    agent.history().iter().map(cost).sum()
}

#[tokio::test]
async fn a_question_on_the_side_is_paid_for_without_an_answer_too() {
    let script = |n, _: &Value| match n {
        0 => now(vec![say("Done.")]),
        1 => Answer::Cut("It stands at"),
        _ => Answer::Hang("It stands at"),
    };
    let mut r = rig("aside-lost", Box::new(script));
    r.agent.turn("go").await.unwrap();
    let before = r.agent.meter().cost;
    let answer = r.agent.on_the_side().ask("where do things stand?".into()).await;
    let after = r.agent.meter().cost;
    assert!(answer.text.is_err() && answer.cost > 0.0 && (after - before - answer.cost).abs() < 1e-9);
    let ask = r.agent.on_the_side().ask("and now?".into());
    assert!(tokio::time::timeout(Duration::from_millis(400), ask).await.is_err());
    assert!(r.agent.meter().cost > after, "nor when nobody waits for it any more");
}

#[tokio::test]
async fn what_was_asked_after_the_last_round_is_paid_for_in_the_session_too() {
    let mut r = rig("aside-last", Box::new(|_, _| now(vec![say("Done.")])));
    r.agent.turn("go").await.unwrap();
    let before = r.agent.session.load();
    let answer = r.agent.on_the_side().ask("where do things stand?".into()).await;
    let whole = before.cost + answer.cost;
    assert!(answer.cost > 0.0 && r.agent.session.load().cost == before.cost);
    let next = r.agent.for_session(Session::create(&r.home, &r.dir).unwrap()).unwrap();
    let costs = |agent: &Agent| [agent.session.load().cost, agent.meter().cost];
    let is_whole = |costs: [f64; 2]| costs.iter().all(|cost| (cost - whole).abs() < 1e-9);
    assert!(is_whole(costs(&r.agent)), "{:?} {whole}", costs(&r.agent));
    r.agent.keep_cost().unwrap();
    assert!(is_whole(costs(&r.agent)), "it is not counted twice");
    assert_eq!((next.meter().cost, next.session.load().cost), (0.0, 0.0));
}

#[tokio::test]
async fn the_cache_is_counted_from_the_beginning_of_the_request() {
    let slow = Duration::from_millis(200);
    let mut r = rig("cached-until", Box::new(move |_, _| Answer::Reply(vec![say("Word by word by word.")], slow)));
    let life = r.agent.model.cache_life.unwrap();
    let begun = std::time::SystemTime::now();
    r.agent.turn("go").await.unwrap();
    let took = begun.elapsed().unwrap();
    let until = r.agent.cached_until().unwrap();
    assert!(took > slow && until < begun + life + took / 2, "{took:?}");
    r.agent.model = Model::find("claude-sonnet-5").unwrap();
    assert_eq!(r.agent.cached_until(), Some(std::time::UNIX_EPOCH), "another model has nothing");
    r.agent.model = Model::find("deepseek-flash").unwrap();
    assert_eq!(r.agent.cached_until(), None);
}
