//! Storing, choosing and renewing sign-ins, with a provider made up for it.

use std::cell::Cell;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use emptiness_core::auth::{Auth, Credential, Key, OAuth, Secret};
use emptiness_core::provider::{BoxFuture, Delta, Failure, Listed, Model, Provider, Remedy, Reply, Request, SignIn};
use emptiness_core::{Accounts, Person, Question};
#[cfg(target_os = "macos")]
use emptiness_core::{auth::Store, keychain::Keychain};
use tokio::sync::mpsc::unbounded_channel;

/// Signs in with a code and gives out tokens that can be renewed.
#[derive(Default)]
struct Other {
    renewed: Cell<u32>,
    variable: bool,
    elsewhere: bool,
}

fn token(n: u32, lasts: u64) -> OAuth {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let more = serde_json::from_str(r#"{"account": "a1"}"#).unwrap();
    OAuth {
        access: Secret::new(format!("access-{n}")),
        refresh: Secret::new(format!("refresh-{n}")),
        expires: now + lasts,
        more,
    }
}

impl Provider for Other {
    fn id(&self) -> &'static str {
        "other"
    }
    fn name(&self) -> &'static str {
        "Other"
    }
    fn variable(&self) -> &'static str {
        "OTHER_API_KEY"
    }
    fn sign_in<'a>(&'a self, person: &'a Person) -> BoxFuture<'a, SignIn> {
        Box::pin(async {
            match person.secret("code", "").await.as_deref() {
                Some("open") => SignIn::Done(Credential::Oauth(token(0, 60))),
                Some(_) => SignIn::Failed("wrong code".into()),
                None => SignIn::Cancelled,
            }
        })
    }
    fn ambient(&self) -> Option<Auth> {
        self.variable.then(|| Auth { key: Key::Ambient, source: "OTHER_API_KEY".into() })
    }
    fn elsewhere(&self) -> bool {
        self.elsewhere
    }
    fn renew<'a>(&'a self, old: &'a OAuth) -> BoxFuture<'a, Result<OAuth, Failure>> {
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(old.more["account"], "a1");
            self.renewed.set(self.renewed.get() + 1);
            Ok(token(self.renewed.get(), 3600))
        })
    }
    fn list<'a>(&'a self, _: &'a Auth) -> BoxFuture<'a, Result<Vec<Listed>, Failure>> {
        unimplemented!()
    }
    fn unknown(&self) -> Model {
        unimplemented!()
    }
    fn send<'a>(
        &'a self,
        _: &'a Auth,
        _: Request<'a>,
        _: &'a mut dyn FnMut(Delta),
    ) -> BoxFuture<'a, Result<Reply, Failure>> {
        unimplemented!()
    }
}

fn accounts(name: &str) -> (Accounts, PathBuf) {
    let home = std::env::temp_dir().join(format!("emptiness-auth-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    (Accounts::with(&home, Vec::<Arc<dyn Provider>>::new()), home)
}

async fn sign_in(accounts: &Accounts, provider: &dyn Provider, code: Option<&str>) -> Option<Result<String, String>> {
    let (tx, mut questions) = unbounded_channel::<Question>();
    let person = Person::at(tx);
    let (outcome, ()) = tokio::join!(accounts.sign_in(provider, &person), async {
        let question = questions.recv().await.unwrap();
        assert!(question.choices.is_empty(), "a secret is asked for as one");
        if let Some(code) = code {
            question.answer.send(code.into()).unwrap();
        }
    });
    outcome
}

#[tokio::test]
async fn a_sign_in_is_stored_renewed_once_and_forgotten() {
    let (accounts, home) = accounts("renew");
    let provider = Other::default();
    let failure = accounts.auth(&provider).await.unwrap_err();
    assert!(failure.text.starts_with("not signed in to Other, and "), "{}", failure.text);
    assert_eq!(failure.remedy(), Some(Remedy::SignIn));
    assert_eq!(sign_in(&accounts, &provider, None).await, None);
    assert_eq!(sign_in(&accounts, &provider, Some("no")).await, Some(Err("wrong code".into())));
    assert!(!home.join("sign-ins/auth.json").exists());

    assert!(sign_in(&accounts, &provider, Some("open")).await.unwrap().is_ok());
    let file = home.join("sign-ins/auth.json");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);

    // The token has a minute left. Two requests at a time need one that lasts, and only one of them gets it.
    let (a, b) = tokio::join!(accounts.auth(&provider), accounts.auth(&provider));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!((a.key.clone(), provider.renewed.get()), (Key::Bearer(Secret::new("access-1")), 1));
    assert_eq!(a, b);
    let kept = std::fs::read_to_string(&file).unwrap();
    assert!(kept.contains("refresh-1") && kept.contains("\"account\": \"a1\"") && !kept.contains("refresh-0"));
    assert!(!format!("{a:?}").contains("access-1"), "a token does not show up in a log");

    accounts.sign_out(&provider).await.unwrap();
    assert!(accounts.auth(&provider).await.is_err());

    let there = Other { variable: true, elsewhere: true, ..Other::default() };
    let said = sign_in(&accounts, &there, Some("open")).await.unwrap().unwrap();
    assert!(said.contains("OTHER_API_KEY is used before it"), "{said}");
    assert_eq!(accounts.auth(&there).await.unwrap().key, Key::Ambient, "that one is for the server named there");
}

#[tokio::test]
async fn a_stored_sign_in_comes_before_the_environment() {
    let (accounts, home) = accounts("order");
    let provider = Other { variable: true, ..Other::default() };
    assert_eq!(accounts.auth(&provider).await.unwrap().key, Key::Ambient);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("auth.json"), r#"{"other": {"type": "api_key", "key": "k"}, "x": {"new": 1}}"#).unwrap();
    assert_eq!(accounts.auth(&provider).await.unwrap().key, Key::Api(Secret::new("k")));
    assert!(accounts.sign_out(&provider).await.unwrap().contains("Still signed in through OTHER_API_KEY"));
    // The file was where earlier versions had it. It has moved.
    let kept = std::fs::read_to_string(home.join("sign-ins/auth.json")).unwrap();
    assert!(kept.contains("\"new\"") && !home.join("auth.json").exists(), "others are left alone");

    // A file that cannot be read is neither ignored nor overwritten, and not quoted.
    std::fs::write(home.join("auth.json"), r#"{"other": {"type": "api_key", "kee": "s3cret"}}"#).unwrap();
    let failure = accounts.auth(&provider).await.unwrap_err();
    assert!(failure.text.contains("is not valid") && !failure.text.contains("s3cret"));
}

/// A keychain that exists for this test only, not the person's.
#[cfg(target_os = "macos")]
struct Throwaway(PathBuf);

#[cfg(target_os = "macos")]
impl Throwaway {
    fn security(&self, args: &[&str]) -> bool {
        std::process::Command::new("/usr/bin/security").args(args).arg(&self.0).output().unwrap().status.success()
    }
}

#[cfg(target_os = "macos")]
impl Drop for Throwaway {
    fn drop(&mut self) {
        self.security(&["delete-keychain"]);
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn on_a_mac_sign_ins_are_in_the_keychain_and_a_file_moves_there() {
    let (_, home) = accounts("keychain");
    std::fs::create_dir_all(&home).unwrap();
    let keychain = Throwaway(home.join("a \"test\".keychain-db"));
    assert!(keychain.security(&["create-keychain", "-p", "made up"]));
    let file = home.join("auth.json");
    std::fs::write(&file, r#"{"other": {"type": "api_key", "key": "k-ü"}, "x": {"new": 1}}"#).unwrap();
    let store = || Store::new(&home, Some(Keychain::at(&keychain.0, "someone's \\ home")));

    let key = |k: &str| Some(Credential::ApiKey { key: Secret::new(k) });
    assert_eq!(store().read("other").unwrap(), key("k-ü"));
    assert!(!file.exists(), "nothing readable is left behind");
    assert_eq!(store().read("other").unwrap(), key("k-ü"));
    store().write("other", key("second").as_ref()).await.unwrap();
    assert_eq!(store().read("other").unwrap(), key("second"));

    // Too long for it: an error, and what was there stays.
    let error = store().write("other", key(&"long ".repeat(2000)).as_ref()).await.unwrap_err();
    assert!(!error.to_string().contains("long long"));
    assert_eq!(store().read("other").unwrap(), key("second"));

    store().write("other", None).await.unwrap();
    assert_eq!(store().read("other").unwrap(), None);
    store().write("x", None).await.unwrap();
    assert_eq!(store().read("x").unwrap(), None);
    assert!(!file.exists());
}
