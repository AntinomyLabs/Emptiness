//! Sign-ins: where they are kept, which one a request gets, and renewing those that run out.
//!
//! A provider only knows how to obtain and renew a credential; it is stored here, and the interface does the asking. A
//! stored sign-in comes before one from the environment, because someone chose it here. Only where the environment names
//! another server too, its key comes first: the stored one is not for that server.

use std::fs::{self, DirBuilder, File, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::ask::Person;
use crate::keychain::{Keychain, ROOM};
use crate::provider::{self, Failure, Model, Provider, SignIn};

/// A token with less time left than this is renewed before it is used.
const MARGIN_S: u64 = 300;
/// How long to wait for another process that is changing the file.
const PATIENCE: Duration = Duration::from_secs(30);
/// A sign-in of more letters than this gets items of its own in the Keychain.
const LONG: usize = 500;
/// How often to look for a sign-in that another process is writing.
const LOOKS: usize = 20;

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

/// Where the file of sign-ins is, in this program's directory. In a folder of its own, which stays closed to commands
/// also when the file in it is replaced.
pub const FOLDER: &str = "sign-ins";

/// What stands among the sign-ins in the Keychain for one that is too long to be there itself, as tokens are: how many
/// items of its own it has, and how to know that they belong together.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Apart {
    items: usize,
    sum: String,
}

impl Apart {
    fn of(v: &Value) -> Option<Self> {
        Self::deserialize(v).ok()
    }

    /// Writes a sign-in into items of its own.
    fn write(keychain: &Keychain, provider: &str, text: &str) -> io::Result<Self> {
        let (mut items, mut rest) = (0, text);
        while !rest.is_empty() {
            let (piece, after) = rest.split_at(rest.floor_char_boundary(ROOM));
            (items, rest) = (items + 1, after);
            keychain.beside(&format!("{provider} {items}")).write(piece)?;
        }
        Ok(Self { items, sum: sum(text) })
    }

    /// `None` when they do not belong together: another process is writing them.
    fn read(&self, keychain: &Keychain, provider: &str) -> io::Result<Option<String>> {
        let mut text = String::new();
        for n in 1..=self.items {
            text += &keychain.beside(&format!("{provider} {n}")).read()?.unwrap_or_default();
        }
        Ok(Some(text).filter(|text| sum(text) == self.sum))
    }

    /// Removes the items after the first `kept`.
    fn remove(&self, keychain: &Keychain, provider: &str, kept: usize) -> io::Result<()> {
        (kept + 1..=self.items).try_for_each(|n| keychain.beside(&format!("{provider} {n}")).remove())
    }
}

fn sum(text: &str) -> String {
    Sha256::digest(text).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// The sign-ins, one for each provider: in the Keychain, or where there is none in `auth.json`, which nobody else can
/// read. Every change reads them again under a lock, so that two processes cannot undo each other's.
#[derive(Debug, Clone)]
pub struct Store {
    /// This program's directory.
    home: PathBuf,
    path: PathBuf,
    /// Where earlier versions had it.
    before: PathBuf,
    keychain: Option<Keychain>,
}

impl Store {
    pub fn new(home: &Path, keychain: Option<Keychain>) -> Self {
        let folder = home.join(FOLDER);
        // Before the first command: what comes later is not closed to one that runs already.
        let _ = DirBuilder::new().recursive(true).mode(0o700).create(&folder);
        let (path, before) = (folder.join("auth.json"), home.join("auth.json"));
        let store = Self { home: home.into(), path, before, keychain };
        // A file from an earlier version moves. If that fails it stays, and is read as before.
        if store.before.exists() || store.keychain.is_some() && store.path.exists() {
            let _ = store.load().and_then(|mut all| store.save(&mut all));
        }
        store
    }

    /// Where they are, for the person.
    fn place(&self) -> String {
        match &self.keychain {
            Some(_) => "the macOS Keychain".into(),
            None => self.path.display().to_string(),
        }
    }

    fn load(&self) -> io::Result<Map<String, Value>> {
        let parse = |raw: &[u8], place: String| {
            serde_json::from_slice::<Map<String, Value>>(raw)
                .map_err(|e| io::Error::other(format!("{place} is not valid: {e}")))
        };
        let mut all = match &self.keychain {
            Some(keychain) => keychain.read()?.map(|text| parse(text.as_bytes(), self.place())).transpose()?,
            None => None,
        }
        .unwrap_or_default();
        for path in [&self.path, &self.before] {
            match fs::read(path) {
                Ok(raw) => all.extend(parse(&raw, path.display().to_string())?),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(all)
    }

    /// What gets items of its own is replaced in `all` by what stands there for it.
    fn save(&self, all: &mut Map<String, Value>) -> io::Result<()> {
        if let Some(keychain) = &self.keychain {
            for (provider, v) in all.iter_mut() {
                let text = v.to_string();
                if text.len() > LONG {
                    *v = serde_json::to_value(Apart::write(keychain, provider, &text)?)?;
                }
            }
            if all.is_empty() {
                keychain.remove()?
            } else {
                keychain.write(&serde_json::to_string(all)?)?
            }
            return remove(&self.path).and(remove(&self.before));
        }
        let tmp = self.path.with_extension("json.tmp");
        let _ = fs::remove_file(&tmp);
        let mut file = File::options().write(true).create_new(true).mode(0o600).open(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(all)?)?;
        file.sync_all()?;
        fs::rename(tmp, &self.path)?;
        remove(&self.before)
    }

    pub fn read(&self, provider: &str) -> io::Result<Option<Credential>> {
        // Without the reason: it could quote what it failed on.
        let unknown = || io::Error::other(format!("the sign-in for {provider} in {} is not valid", self.place()));
        for _ in 0..LOOKS {
            let Some(v) = self.load()?.remove(provider) else { return Ok(None) };
            let whole = match (&self.keychain, Apart::of(&v)) {
                (Some(keychain), Some(apart)) => apart.read(keychain, provider)?,
                _ => return serde_json::from_value(v).map(Some).map_err(|_| unknown()),
            };
            if let Some(text) = whole {
                return serde_json::from_str(&text).map(Some).map_err(|_| unknown());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(unknown())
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
        let before = match credential {
            Some(c) => all.insert(provider.into(), serde_json::to_value(c)?),
            None => all.remove(provider),
        };
        self.save(&mut all)?;
        if let (Some(keychain), Some(old)) = (&self.keychain, before.as_ref().and_then(Apart::of)) {
            let kept = all.get(provider).and_then(Apart::of).map_or(0, |new| new.items);
            old.remove(keychain, provider, kept)?;
        }
        Ok(())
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

/// Removes a file, if there is one.
fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The key in the environment, if that names another server too.
fn for_elsewhere(provider: &dyn Provider) -> Option<Auth> {
    provider.ambient().filter(|_| provider.elsewhere())
}

/// The providers, and the sign-ins to them.
#[derive(Clone)]
pub struct Accounts {
    providers: Vec<Arc<dyn Provider>>,
    store: Store,
}

impl Accounts {
    /// Takes the lists of models from the last time too.
    pub fn new(home: &Path) -> Self {
        provider::load(home);
        let keychain = Keychain::login(&home.display().to_string());
        Self { providers: provider::all(), store: Store::new(home, keychain) }
    }

    /// With other providers, and without the person's Keychain, which a test has no business in.
    pub fn with(home: &Path, providers: Vec<Arc<dyn Provider>>) -> Self {
        Self { providers, store: Store::new(home, None) }
    }

    pub fn provider(&self, model: &Model) -> Arc<dyn Provider> {
        let found = self.providers.iter().find(|p| p.id() == model.provider);
        found.expect("every model names a provider there is").clone()
    }

    pub fn providers(&self) -> &[Arc<dyn Provider>] {
        &self.providers
    }

    /// Asks which models there are now, for [`provider::models`] from here on.
    pub async fn ask_for_models(&self, provider: &dyn Provider) -> Result<(), Failure> {
        let list = provider.list(&self.auth(provider).await?).await?;
        provider::keep(&self.store.home, provider, list).map_err(|e| Failure::fatal(e.to_string()))
    }

    /// What is left to spend, where the provider tells and can be reached.
    pub async fn balance(&self, provider: &dyn Provider) -> Option<String> {
        provider.balance(&self.auth(provider).await.ok()?).await.ok()?
    }

    /// The providers that have a [`Self::source`]. The store is read only once for that, since the Keychain takes its time.
    pub fn signed_in(&self) -> Vec<Arc<dyn Provider>> {
        let stored = self.store.load();
        let is_stored = |p: &dyn Provider| stored.as_ref().map_or(true, |all| all.contains_key(p.id()));
        let is_there = |p: &dyn Provider| for_elsewhere(p).is_some() || is_stored(p) || p.ambient().is_some();
        self.providers.iter().filter(|p| is_there(&***p)).cloned().collect()
    }

    /// The first model there is a sign-in for.
    pub fn first_model(&self) -> Option<Model> {
        let signed_in = self.signed_in().into_iter().next()?;
        provider::models().into_iter().find(|m| m.provider == signed_in.id())
    }

    /// Where the sign-in comes from that a request would use now.
    pub fn source(&self, provider: &dyn Provider) -> Option<String> {
        if let Some(there) = for_elsewhere(provider) {
            return Some(there.source);
        }
        match self.store.read(provider.id()) {
            Ok(Some(Credential::ApiKey { .. })) => Some("stored API key".into()),
            Ok(Some(Credential::Oauth(_))) => Some("stored sign-in".into()),
            Ok(None) => provider.ambient().map(|a| a.source),
            Err(e) => Some(e.to_string()),
        }
    }

    /// What to send a request with. A token about to run out is renewed first.
    pub async fn auth(&self, provider: &dyn Provider) -> Result<Auth, Failure> {
        if let Some(there) = for_elsewhere(provider) {
            return Ok(there);
        }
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
                let unset = provider.variable().map(|variable| format!(", and {variable} is not set"));
                Failure::signed_out(format!("not signed in to {}{}", provider.name(), unset.unwrap_or_default()))
            }),
        }
    }

    /// One process renews, under the lock; the others find its token when they get there. A renewal that has begun goes
    /// on also when nobody waits for it any more, because the old token may already be worthless.
    async fn renew(&self, provider: &dyn Provider) -> Result<Option<Credential>, Failure> {
        let broken = |e: io::Error| Failure::fatal(e.to_string());
        let lock = self.store.lock().await.map_err(broken)?;
        let current = self.store.read(provider.id()).map_err(broken)?;
        let Some(Credential::Oauth(old)) =
            current.as_ref().filter(|c| matches!(c, Credential::Oauth(t) if t.runs_out()))
        else {
            return Ok(current);
        };
        let (renewal, store, id) = (provider.renew(old.clone()), self.store.clone(), provider.id());
        let renewed = tokio::spawn(async move {
            let _lock = lock;
            let new = Credential::Oauth(renewal.await?);
            store.put(id, Some(&new)).map_err(broken)?;
            Ok(Some(new))
        });
        renewed.await.map_err(|e| Failure::fatal(e.to_string()))?
    }

    /// Signs in and says how it went. `None` when the person thought better of it.
    pub async fn sign_in(&self, provider: &dyn Provider, person: &Person) -> Option<Result<String, String>> {
        let outcome = match self.store.read(provider.id()) {
            Ok(Some(Credential::Oauth(before))) => provider.sign_in_again(person, &before).await,
            _ => provider.sign_in(person).await,
        };
        match outcome {
            SignIn::Done(credential) => {
                let kept = self.store.write(provider.id(), Some(&credential)).await;
                let what = if matches!(credential, Credential::ApiKey { .. }) { "key" } else { "sign-in" };
                let mut said = format!("Signed in to {}. The {what} is in {}.", provider.name(), self.store.place());
                if let Some(there) = for_elsewhere(provider) {
                    said += &format!("\n{} is used before it, as the environment names another server.", there.source);
                }
                Some(kept.map(|()| said).map_err(|e| e.to_string()))
            }
            SignIn::Elsewhere(how) => Some(Err(how)),
            SignIn::Failed(why) => Some(Err(why)),
            SignIn::Cancelled => None,
        }
    }

    /// Forgets the stored sign-in and says what is left.
    pub async fn sign_out(&self, provider: &dyn Provider) -> Result<String, String> {
        let still = provider.ambient().map(|auth| format!("\nStill signed in through {}.", auth.source));
        let mut still = still.unwrap_or_default();
        let stored = self.store.read(provider.id());
        if matches!(stored, Ok(None)) {
            return Err(format!("There is no stored sign-in.{still}"));
        }
        self.store.write(provider.id(), None).await.map_err(|e| e.to_string())?;
        if let Ok(Some(Credential::Oauth(token))) = stored
            && let Err(why) = provider.sign_out(&token).await
        {
            still += &format!("\n{} could not be told, so it still knows of it: {}", provider.name(), why.text);
        }
        Ok(format!("The stored sign-in is gone.{still}"))
    }
}
