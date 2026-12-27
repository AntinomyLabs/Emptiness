//! Signing in with ChatGPT and using its plan, against a stand-in for OpenAI.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use emptiness_core::auth::{Credential, Key, Secret, Store};
use emptiness_core::provider::chatgpt::ChatGpt;
use emptiness_core::provider::{Provider, Remedy};
use emptiness_core::{Accounts, Model, Person, Question};
use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;

/// What was asked: the first line of the request, and its body.
type Asked = Arc<Mutex<Vec<(String, String)>>>;

fn serve(mut answer: impl FnMut(&str, &str) -> (u16, Value) + Send + 'static) -> (String, Asked) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let asked = Asked::default();
    let kept = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut first, mut length) = (String::new(), 0);
            reader.read_line(&mut first).unwrap();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                if line.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body = String::from_utf8(body).unwrap();
            let (status, said) = answer(&first, &body);
            kept.lock().unwrap().push((first.trim().to_string(), body));
            let said = said.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{said}",
                said.len()
            );
        }
    });
    (url, asked)
}

fn home(name: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("emptiness-chatgpt-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    home
}

fn tokens(n: u32, lasts: u64) -> Value {
    json!({
        "access_token": format!("access-{n}"), "refresh_token": format!("refresh-{n}"), "id_token": "x.y.z",
        "expires_in": lasts, "scope": "openid resource.invoke chatgpt.tokens.use.direct"
    })
}

fn fields(form: &str) -> HashMap<String, String> {
    let url = reqwest::Url::parse(&format!("http://form/?{form}")).unwrap();
    url.query_pairs().map(|(key, value)| (key.into_owned(), value.into_owned())).collect()
}

/// What a browser does with an address: it leaves a connection unused too. Returns the page.
fn visit(address: &str) -> String {
    let (host, path) = address.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let _unused = TcpStream::connect(host).unwrap();
    let mut stream = TcpStream::connect(host).unwrap();
    write!(stream, "GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    let mut page = String::new();
    stream.read_to_string(&mut page).unwrap();
    page
}

/// Signs in, with what `person` does about the page. That gets the fields of its address, and says what is pasted.
async fn sign_in(
    accounts: &Accounts,
    provider: &dyn Provider,
    person: impl FnOnce(HashMap<String, String>) -> Option<String> + Send + 'static,
) -> Option<Result<String, String>> {
    let (tx, mut questions) = unbounded_channel::<Question>();
    let someone = Person::at(tx);
    let (outcome, ()) = tokio::join!(accounts.sign_in(provider, &someone), async {
        let question = questions.recv().await.unwrap();
        let page = question.link.unwrap();
        assert!(page.contains("/api/accounts/authorize?") && question.choices.is_empty());
        let page = fields(page.split_once('?').unwrap().1);
        if let Some(pasted) = tokio::task::spawn_blocking(move || person(page)).await.unwrap() {
            question.answer.send(pasted).unwrap();
        } else {
            let mut answer = question.answer;
            answer.closed().await; // until nobody waits for it
        }
    });
    outcome
}

#[tokio::test]
async fn the_browser_signs_in_and_the_tokens_are_renewed_and_given_back() {
    let home = home("whole");
    let mut n = 0;
    let (issuer, asked) = serve(move |first, _| match first.contains("/revoke") {
        true => (200, Value::Null),
        false => {
            n += 1;
            (200, tokens(n, if n == 1 { 60 } else { 3600 }))
        }
    });
    let provider = ChatGpt::at("http://localhost:9", &issuer, &home);
    let accounts = Accounts::with(&home, Vec::new());
    let said = sign_in(&accounts, &provider, |page| {
        let expected = [
            ("client_id", "dynamic_agent_client"),
            ("agent_name_hint", "Emptiness"),
            ("resource", "https://api.openai.com/v1"),
            ("code_challenge_method", "S256"),
        ];
        assert!(expected.iter().all(|(key, value)| page[*key] == *value), "{page:?}");
        assert!(page["scope"].ends_with(" chatgpt.tokens.use.direct") && page["code_challenge"].len() == 43);
        assert!(page["ext_agent_host_id"].starts_with("urn:uuid:") && page["ext_agent_host_id"].len() == 45);
        let back = &page["redirect_uri"];
        assert!(back.starts_with("http://127.0.0.1:") && back.ends_with("/auth/callback"), "{back}");
        assert!(visit(&format!("{back}?code=c&state=other")).starts_with("HTTP/1.1 404"), "of another sign-in");
        let done = visit(&format!("{back}?code=c-1&client_id=oaiapp_1&state={}", page["state"]));
        assert!(done.starts_with("HTTP/1.1 200") && done.contains("You can close this page"), "{done}");
        None
    });
    let said = said.await.unwrap().unwrap();
    assert!(said.starts_with("Signed in to ChatGPT (OAuth). The sign-in is in "), "{said}");
    let first = fields(&asked.lock().unwrap()[0].1);
    assert_eq!((&*first["client_id"], &*first["code"]), ("oaiapp_1", "c-1"));
    assert_eq!(first["code_verifier"].len(), 43);

    // It has a minute left.
    assert_eq!(accounts.auth(&provider).await.unwrap().key, Key::Bearer(Secret::new("access-2")));
    let second = fields(&asked.lock().unwrap()[1].1);
    assert_eq!((&*second["grant_type"], &*second["refresh_token"]), ("refresh_token", "refresh-1"));
    assert_eq!((&*second["client_id"], second.contains_key("scope")), ("oaiapp_1", false));

    // Again, for the same account: the browser is on another computer, so its address is pasted.
    let host = std::fs::read_to_string(home.join("host-id")).unwrap();
    let again = sign_in(&accounts, &provider, move |page| {
        assert_eq!((&*page["client_id"], page.contains_key("agent_name_hint")), ("oaiapp_1", false));
        assert_eq!(page["ext_agent_host_id"], host);
        Some(format!("{}?code=c-2&state={}\n", page["redirect_uri"], page["state"]))
    });
    again.await.unwrap().unwrap();
    assert_eq!(accounts.auth(&provider).await.unwrap().key, Key::Bearer(Secret::new("access-3")));

    assert_eq!(accounts.sign_out(&provider).await.unwrap(), "The stored sign-in is gone.");
    let (line, form) = asked.lock().unwrap().last().unwrap().clone();
    assert!(line.starts_with("POST /api/accounts/oauth/revoke ") && fields(&form)["token"] == "refresh-3");
    let failure = accounts.auth(&provider).await.unwrap_err();
    assert_eq!((&*failure.text, failure.remedy()), ("not signed in to ChatGPT (OAuth)", Some(Remedy::SignIn)));
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn a_sign_in_that_fails_says_why_and_keeps_what_there_was() {
    let home = home("fails");
    let (issuer, asked) = serve(|_, form| match () {
        _ if form.contains("code=no-plan") => {
            (200, json!({"access_token": "a", "refresh_token": "r", "scope": "openid", "expires_in": 60}))
        }
        _ if form.contains("busy") => (503, json!({"error": {"message": "later"}})),
        _ => (400, json!({"error": "invalid_grant"})),
    });
    let provider = ChatGpt::at("http://localhost:9", &issuer, &home);
    let accounts = Accounts::with(&home, Vec::new());
    let answers = [
        ("error=access_denied", "ChatGPT did not allow it: access_denied"),
        ("code=no-plan&client_id=o", "this ChatGPT account does not let Emptiness use its plan"),
        ("code=late&client_id=o", "the ChatGPT sign-in has ended"),
        ("code=nameless", "OpenAI did not say what name this program has there"),
    ];
    for (answer, why) in answers {
        let come_back = move |page: HashMap<String, String>| {
            visit(&format!("{}?{answer}&state={}", page["redirect_uri"], page["state"]));
            None
        };
        assert_eq!(sign_in(&accounts, &provider, come_back).await, Some(Err(why.into())));
    }
    let wrong = sign_in(&accounts, &provider, |_| Some("https://example.com/".into())).await.unwrap().unwrap_err();
    assert!(wrong.contains("the address begins with http://127.0.0.1:"), "{wrong}");

    let old = |refresh: &str| {
        let kept = json!({"type": "oauth", "access": "a", "refresh": refresh, "expires": 0, "client": "o"});
        serde_json::from_value::<Credential>(kept).unwrap()
    };
    let store = Store::new(&home, None);
    store.write("chatgpt", Some(&old("busy"))).await.unwrap();
    let failure = accounts.auth(&provider).await.unwrap_err();
    assert!(failure.retry && failure.remedy().is_none() && failure.text.ends_with(": later"), "{failure:?}");
    assert_eq!(store.read("chatgpt").unwrap(), Some(old("busy")), "a trouble of the service costs no sign-in");
    store.write("chatgpt", Some(&old("spent"))).await.unwrap();
    let failure = accounts.auth(&provider).await.unwrap_err();
    assert!(!failure.retry && failure.remedy() == Some(Remedy::SignIn), "{failure:?}");
    assert_eq!(asked.lock().unwrap().len(), 4);
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn the_list_has_what_this_account_can_use_here() {
    let home = home("list");
    let model = |slug: &str, visibility: &str, most: u64| {
        let levels = ["low", "medium", "high", "xhigh", "max", "ultra"].map(|effort| json!({"effort": effort}));
        json!({
            "slug": slug, "visibility": visibility, "supported_in_api": true, "context_window": 272_000,
            "max_context_window": most,
            "supported_reasoning_levels": levels, "input_modalities": ["text", "image"]
        })
    };
    let list = json!({"models": [
        model("gpt-6.3-sol", "list", 600_000), model("gpt-6.2-sol", "list", 500_000), model("gpt-6-luna", "hide", 1),
        model("gpt-5.6-sol", "list", 272_000), model("codex-auto-review", "list", 272_000)
    ]});
    let (url, asked) = serve(move |_, _| (200, list.clone()));
    let store = Store::new(&home, None);
    let token = json!({"type": "oauth", "access": "a", "refresh": "r", "expires": u32::MAX, "client": "o"});
    store.write("chatgpt", Some(&serde_json::from_value(token).unwrap())).await.unwrap();
    let provider = ChatGpt::at(&url, "http://localhost:9", &home);
    Accounts::with(&home, Vec::new()).ask_for_models(&provider).await.unwrap();
    assert!(asked.lock().unwrap()[0].0.starts_with("GET /v1/models "));
    let new = Model::find("chatgpt:gpt-6.3-sol").unwrap();
    assert_eq!((new.window, new.sees, new.plan, new.efforts.len()), (600_000, true, true, 5));
    assert_eq!(Model::find("chatgpt:sol").map(|m| (m.id, m.window)), Some(("gpt-6.2-sol", 500_000)));
    let accounts = Accounts::with(&home, vec![std::sync::Arc::new(provider)]);
    let left = accounts.balance(&*accounts.providers()[0]).await;
    assert_eq!(left.as_deref(), Some("usage: chatgpt.com/settings/usage"), "only the person can see how much it is");
    assert!(["gpt-5.6-sol", "codex"].iter().all(|name| Model::find(&format!("chatgpt:{name}")).is_none()));
    std::fs::remove_dir_all(home).unwrap();
}
