//! Keys for other servers. Alone in its process, because it changes variables.

use std::sync::Arc;

use emptiness_core::auth::{Credential, Secret, Store};
use emptiness_core::provider::claude::Claude;
use emptiness_core::provider::deepseek::DeepSeek;
use emptiness_core::provider::openai::OpenAi;
use emptiness_core::provider::vercel::Vercel;
use emptiness_core::{Accounts, provider::Provider};

#[tokio::test]
async fn a_key_beside_the_address_of_another_server_is_the_one_for_it() {
    let home = std::env::temp_dir().join(format!("emptiness-other-server-{}", std::process::id()));
    let providers: [(Arc<dyn Provider>, &str, &str); 4] = [
        (Arc::new(Claude::default()), "ANTHROPIC", "https://api.anthropic.com"),
        (Arc::new(DeepSeek::default()), "DEEPSEEK", "https://api.deepseek.com/v1"),
        (Arc::new(OpenAi::default()), "OPENAI", "https://eu.api.openai.com/v1"),
        (Arc::new(Vercel::default()), "AI_GATEWAY", "https://ai-gateway.vercel.sh/v1"),
    ];
    let accounts = Accounts::with(&home, providers.iter().map(|p| p.0.clone()).collect());
    for (provider, name, own) in providers {
        let stored = Credential::ApiKey { key: Secret::new("stored") };
        Store::new(&home, None).write(provider.id(), Some(&stored)).await.unwrap();
        let (address, key) = (format!("{name}_BASE_URL"), format!("{name}_API_KEY"));
        let source = |url: &str, there: &str| {
            // SAFETY: nothing else runs in this process.
            unsafe {
                std::env::set_var(&address, url);
                std::env::set_var(&key, there);
            }
            accounts.source(&*provider).unwrap()
        };
        assert_eq!(source("http://localhost:8123", "there"), key);
        assert_eq!(accounts.auth(&*provider).await.unwrap().source, key);
        for (url, there) in [("http://localhost:8123", ""), (own, "there"), ("", "there")] {
            assert_eq!(source(url, there), "stored API key", "{name} at {url:?}");
        }
    }
    std::fs::remove_dir_all(home).unwrap();
}
