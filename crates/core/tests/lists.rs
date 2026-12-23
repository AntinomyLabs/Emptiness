//! The lists of models, from stand-ins for the providers on localhost.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use emptiness_core::auth::{Auth, Credential, Key, Secret, Store};
use emptiness_core::provider::claude::Claude;
use emptiness_core::provider::deepseek::DeepSeek;
use emptiness_core::provider::openai::OpenAi;
use emptiness_core::provider::vercel::Vercel;
use emptiness_core::provider::{Listed, Prices, Provider};
use emptiness_core::{Accounts, Model};
use serde_json::{Value, json};

/// Answers every request with the same, and keeps what it was sent.
fn serve(status: u16, answer: &Value) -> (String, Arc<Mutex<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let heads = Arc::new(Mutex::new(String::new()));
    let (kept, body) = (heads.clone(), answer.to_string());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let lines = BufReader::new(&stream).lines().map_while(Result::ok);
            let head: Vec<String> = lines.take_while(|line| !line.is_empty()).collect();
            *kept.lock().unwrap() += &head.join("\n").to_lowercase();
            let length = body.len();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {length}\r\n\
                 connection: close\r\n\r\n{body}"
            );
        }
    });
    (url, heads)
}

async fn listed(provider: &dyn Provider) -> Vec<Listed> {
    let auth = Auth { key: Key::Api(Secret::new("k-1")), source: "test".into() };
    provider.list(&auth).await.unwrap()
}

#[tokio::test]
async fn claude_lists_what_thinks_by_itself() {
    let yes = json!({"supported": true});
    let can = |adaptive: bool| {
        json!({
            "image_input": yes, "thinking": {"types": {"adaptive": {"supported": adaptive}}},
            "effort": {"supported": true, "low": yes, "medium": yes, "high": yes, "xhigh": {"supported": false}, "max": yes}
        })
    };
    let model = |id: &str, can: Value| json!({"id": id, "type": "model", "lifecycle": "deprecated", "retires_at": "2027-02-05T00:00:00Z", "max_input_tokens": 2_000_000, "max_tokens": 128_000, "capabilities": can});
    let answer =
        json!({"data": [model("claude-new-6", can(true)), model("claude-old-4", can(false)), model("x", Value::Null)]});
    let (url, heads) = serve(200, &answer);
    let efforts = ["low", "medium", "high", "max"].map(String::from).to_vec();
    let new = Listed {
        id: "claude-new-6".into(),
        window: Some(2_000_000),
        max_tokens: Some(128_000),
        efforts,
        sees: Some(true),
        retires: Some("2027-02-05".into()),
        ..Listed::default()
    };
    assert_eq!(listed(&Claude::at(&url)).await, [new]);
    let heads = heads.lock().unwrap();
    assert!(heads.starts_with("get /v1/models?limit=1000 ") && heads.contains("k-1"), "{heads}");
}

#[tokio::test]
async fn deepseek_has_its_list_beside_the_other_format() {
    let answer = json!({"object": "list", "data": [
        {"id": "deepseek-v5", "context_window": 1_048_576, "max_output_tokens": 393_216,
         "input_modalities": ["text"], "effort": {"supported_levels": ["low", "high", "max"], "default_level": "high"},
         "api_capabilities": {"anthropic_messages": {"system_prompt_update": "in-history"}}},
        {"id": "deepseek-without-thoughts"}
    ]});
    let (url, heads) = serve(200, &answer);
    let found = listed(&DeepSeek::at(&format!("{url}/anthropic/v1/"))).await;
    let facts = |m: &Listed| (m.id.clone(), m.sees, m.system_notes, m.default_effort.clone());
    let new = ("deepseek-v5".into(), Some(false), Some(true), Some("high".into()));
    assert_eq!((found.len(), facts(&found[0])), (2, new));
    let heads = heads.lock().unwrap();
    assert!(heads.starts_with("get /models ") && heads.contains("authorization: bearer k-1"), "{heads}");
}

#[tokio::test]
async fn openai_lists_what_is_like_the_models_known_here() {
    let model = |id: &str, created: u64| json!({"id": id, "object": "model", "created": created, "owned_by": "system"});
    let mut leaving = model("gpt-6-luna", 5);
    leaving["shutdown_date"] = "2027-06-30".into();
    let others = ["gpt-4o", "gpt-6-sol", "gpt-image-3", "gpt-7-transcribe", "gpt-6.2-sol-2026-11-02", "whisper-1"];
    let mut data: Vec<Value> = others.iter().map(|id| model(id, 9)).collect();
    data.extend([leaving, model("gpt-6.2-sol", 7), model("gpt-6.10-sol", 8)]);
    let (url, heads) = serve(200, &json!({"object": "list", "data": data}));
    let found = listed(&OpenAi::at(&format!("{url}/v1"))).await;
    let ids: Vec<_> = found.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["gpt-6.10-sol", "gpt-6.2-sol", "gpt-6-luna"]);
    assert_eq!((found[2].retires.as_deref(), found[2].efforts.len()), (Some("2027-06-30"), 5));
    let heads = heads.lock().unwrap();
    assert!(heads.starts_with("get /v1/models ") && heads.contains("authorization: bearer k-1"), "{heads}");
}

#[tokio::test]
async fn the_gateway_lists_the_newest_first_with_prices() {
    let model = |id: &str, owner: &str, released: u64, tags: Value| {
        json!({
            "id": id, "owned_by": owner, "released": released, "type": "language", "tags": tags,
            "context_window": 256_000, "max_tokens": 64_000, "modalities": {"input": ["text", "image"]},
            "reasoning_options": [{"type": "toggle"}, {"type": "effort", "values": ["none", "low", "high"]}],
            "pricing": {"input": "0.0000005", "output": "0.000002", "input_cache_read": "0.00000005"}
        })
    };
    let answer = json!({"data": [
        model("a/old", "a", 1, json!(["tool-use"])),
        model("a/new", "a", 2, json!(["reasoning", "tool-use"])),
        model("a/talks-only", "a", 3, json!([])),
        model("anthropic/claude", "anthropic", 4, json!(["tool-use"])),
    ]});
    let (url, heads) = serve(200, &answer);
    let found = listed(&Vercel::at(&format!("{url}/v1"))).await;
    assert!(heads.lock().unwrap().starts_with("get /v1/models "), "the address may have the beginning of the path");
    assert_eq!(found.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["a/new", "a/old"]);
    let Prices { input, output, cache_read, cache_write } = found[0].prices.unwrap();
    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
    assert!(near(input, 0.5) && near(output, 2.0) && near(cache_read, 0.05) && near(cache_write, 0.5));
    assert_eq!(
        (found[0].efforts.as_slice(), found[0].sees),
        (&["none".into(), "low".into(), "high".into()][..], Some(true))
    );
}

#[tokio::test]
async fn a_list_is_kept_and_the_old_one_stays_when_there_is_no_new_one() {
    let home = std::env::temp_dir().join(format!("emptiness-ask-{}", std::process::id()));
    let (good, _) = serve(200, &json!({"data": [{"id": "deepseek-v9", "effort": {"supported_levels": ["high"]}}]}));
    let (bad, _) = serve(503, &json!({"error": {"type": "api_error", "message": "closed today"}}));
    let providers: Vec<Arc<dyn Provider>> = vec![Arc::new(DeepSeek::at(&good)), Arc::new(DeepSeek::at(&bad))];
    let key = Credential::ApiKey { key: Secret::new("k") };
    Store::new(&home, None).write("deepseek", Some(&key)).await.unwrap();
    let accounts = Accounts::with(&home, providers.clone());

    assert!(Model::find("deepseek-v9").is_none());
    accounts.ask_for_models(&*providers[0]).await.unwrap();
    let why = accounts.ask_for_models(&*providers[1]).await.unwrap_err();
    assert!(why.text.contains("closed today"), "{why:?}");
    let new = Model::find("deepseek-v9").unwrap();
    assert_eq!((new.provider, new.efforts, new.has_price()), ("deepseek", &["high"][..], false));
    assert!(std::fs::read_to_string(home.join("models.json")).unwrap().contains("deepseek-v9"));
    assert_eq!(accounts.balance(&*providers[1]).await, None);
    std::fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn deepseek_says_what_is_left() {
    let auth = Auth { key: Key::Api(Secret::new("k-1")), source: "test".into() };
    let sum = |available: bool| json!({"is_available": available, "balance_infos": [{"currency": "CNY", "total_balance": "110.00"}]});
    for (available, text) in [(true, "110.00 CNY left"), (false, "110.00 CNY left, too little for a request")] {
        let (url, heads) = serve(200, &sum(available));
        let left = DeepSeek::at(&format!("{url}/anthropic")).balance(&auth).await.unwrap();
        assert_eq!(left.as_deref(), Some(text));
        assert!(heads.lock().unwrap().starts_with("get /user/balance "));
    }
}
