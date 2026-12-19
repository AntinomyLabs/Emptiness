//! Sign-ins: where they are kept, which one a request gets, and renewing those that run out.
//!
//! A provider only knows how to obtain and renew a credential; it is stored here, one
//! for each provider in `auth.json`, and the interface does the asking. A stored sign-in comes before one from the
//! environment, because someone chose it here.

use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ask::Person;
use crate::provider::{self, Failure, Model, Provider, SignIn};

/// A token with less time left than this is renewed before it is used.
const MARGIN_S: u64 = 300;
/// How long to wait for another process that is changing the file.
const PATIENCE: Duration = Duration::from_secs(30);

/// Text that must not end up in a log or an error message.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    pub fn reveal(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[secret]")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Credential {
    ApiKey { key: Secret },
    Oauth(OAuth),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OAuth {
    pub access: Secret,
    pub refresh: Secret,
    /// In seconds since 1970.
    pub expires: u64,
    /// Whatever else the provider needs to remember, such as an account.
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

impl OAuth {
    fn runs_out(&self) -> bool {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        self.expires <= now + MARGIN_S
    }
}

/// What one request is sent with.
#[derive(Debug, Clone, PartialEq)]
pub struct Auth {
    pub key: Key,
    /// Where it comes from, for the person.
    pub source: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Key {
    Api(Secret),
    Bearer(Secret),
    /// The provider's own library finds it.
    Ambient,
}

/// `auth.json`. Every change reads the file again under a lock, so that two processes cannot undo each other's.
#[derive(Debug, Clone)]
pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn at(home: &Path) -> Self {
        Self { path: home.join("auth.json") }
    }

    fn load(&self) -> io::Result<Map<String, Value>> {
        match fs::read(&self.path) {
            Ok(raw) => serde_json::from_slice(&raw)
                .map_err(|e| io::Error::other(format!("{} is not valid: {e}", self.path.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Map::new()),
            Err(e) => Err(e),
        }
    }

    pub fn read(&self, provider: &str) -> io::Result<Option<Credential>> {
        let Some(v) = self.load()?.remove(provider) else { return Ok(None) };
        // Without the reason: it could quote what it failed on.
        let unknown =
            |_| io::Error::other(format!("the sign-in for {provider} in {} is not valid", self.path.display()));
        serde_json::from_value(v).map(Some).map_err(unknown)
    }

    /// Keeps `credential` for `provider`, or forgets the one there is.
    pub async fn write(&self, provider: &str, credential: Option<&Credential>) -> io::Result<()> {
        let lock = self.lock().await?;
        self.put(provider, credential)?;
        drop(lock);
        Ok(())
    }

    fn put(&self, provider: &str, credential: Option<&Credential>) -> io::Result<()> {
        let mut all = self.load()?;
        match credential {
            Some(c) => all.insert(provider.into(), serde_json::to_value(c)?),
            None => all.remove(provider),
        };
        let tmp = self.path.with_extension("json.tmp");
        let _ = fs::remove_file(&tmp);
        let mut file = File::options().write(true).create_new(true).mode(0o600).open(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(&all)?)?;
        file.sync_all()?;
        fs::rename(tmp, &self.path)
    }

    /// Held until the file is dropped. Beside `auth.json`, because that one is replaced with every change.
    async fn lock(&self) -> io::Result<File> {
        if let Some(home) = self.path.parent() {
            fs::create_dir_all(home)?;
        }
        let file = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(self.path.with_extension("lock"))?;
        let started = std::time::Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) if started.elapsed() < PATIENCE => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(io::Error::other("another process keeps the file of sign-ins locked"));
                }
                Err(TryLockError::Error(e)) => return Err(e),
            }
        }
    }
}

/// The providers, and the sign-ins to them.
#[derive(Clone)]
pub struct Accounts {
    providers: Vec<Arc<dyn Provider>>,
    store: Store,
}

impl Accounts {
    pub fn new(home: &Path) -> Self {
        Self::with(home, provider::all())
    }

    pub fn with(home: &Path, providers: Vec<Arc<dyn Provider>>) -> Self {
        Self { providers, store: Store::at(home) }
    }

    pub fn provider(&self, model: &Model) -> Arc<dyn Provider> {
        let found = self.providers.iter().find(|p| p.id() == model.provider);
        found.expect("every model names a provider there is").clone()
    }

    pub fn providers(&self) -> &[Arc<dyn Provider>] {
        &self.providers
    }

    /// The first model there is a sign-in for.
    pub fn first_model(&self) -> Option<Model> {
        provider::models().into_iter().find(|m| self.source(&*self.provider(m)).is_some())
    }

    /// Where the sign-in comes from that a request would use now.
    pub fn source(&self, provider: &dyn Provider) -> Option<String> {
        match self.store.read(provider.id()) {
            Ok(Some(Credential::ApiKey { .. })) => Some("stored API key".into()),
            Ok(Some(Credential::Oauth(_))) => Some("stored sign-in".into()),
            Ok(None) => provider.ambient().map(|a| a.source),
            Err(e) => Some(e.to_string()),
        }
    }

    /// What to send a request with. A token about to run out is renewed first.
    pub async fn auth(&self, provider: &dyn Provider) -> Result<Auth, Failure> {
        let broken = |e: io::Error| Failure::fatal(e.to_string());
        let stored = match self.store.read(provider.id()).map_err(broken)? {
            Some(Credential::Oauth(token)) if token.runs_out() => self.renew(provider).await?,
            other => other,
        };
        match stored {
            Some(Credential::ApiKey { key }) => Ok(Auth { key: Key::Api(key), source: "stored API key".into() }),
            Some(Credential::Oauth(token)) => {
                Ok(Auth { key: Key::Bearer(token.access), source: "stored sign-in".into() })
            }
            None => provider.ambient().ok_or_else(|| {
                let (name, variable) = (provider.name(), provider.variable());
                Failure::fatal(format!("not signed in to {name}. Type /login, or set {variable}."))
            }),
        }
    }

    /// One process renews, under the lock; the others find its token when they get there. A renewal that has begun is
    /// not given up, because the old token may already be worthless.
    async fn renew(&self, provider: &dyn Provider) -> Result<Option<Credential>, Failure> {
        let broken = |e: io::Error| Failure::fatal(e.to_string());
        let _lock = self.store.lock().await.map_err(broken)?;
        let current = self.store.read(provider.id()).map_err(broken)?;
        let Some(Credential::Oauth(old)) =
            current.as_ref().filter(|c| matches!(c, Credential::Oauth(t) if t.runs_out()))
        else {
            return Ok(current);
        };
        let new = Credential::Oauth(provider.renew(old).await?);
        self.store.put(provider.id(), Some(&new)).map_err(broken)?;
        Ok(Some(new))
    }

    /// Signs in and says how it went. `None` when the person thought better of it.
    pub async fn sign_in(&self, provider: &dyn Provider, person: &Person) -> Option<Result<String, String>> {
        match provider.sign_in(person).await {
            SignIn::Done(credential) => {
                let kept = self.store.write(provider.id(), Some(&credential)).await;
                let said = format!("Signed in to {}. Stored in {}.", provider.name(), self.store.path.display());
                Some(kept.map(|()| said).map_err(|e| e.to_string()))
            }
            SignIn::Elsewhere(how) => Some(Ok(how)),
            SignIn::Failed(why) => Some(Err(why)),
            SignIn::Cancelled => None,
        }
    }

    /// Forgets the stored sign-in and says what is left.
    pub async fn sign_out(&self, provider: &dyn Provider) -> Result<String, String> {
        let had = self.store.read(provider.id()).map_or(true, |c| c.is_some());
        if had {
            self.store.write(provider.id(), None).await.map_err(|e| e.to_string())?;
        }
        let first = if had { "The stored sign-in is gone." } else { "There is no stored sign-in." };
        Ok(match provider.ambient() {
            Some(auth) => format!("{first}\nStill signed in through {}.", auth.source),
            None => first.into(),
        })
    }
}
