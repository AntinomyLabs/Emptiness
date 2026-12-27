//! Getting, renewing and giving back the tokens of a ChatGPT account.
//! <https://developers.openai.com/siwc/token-sharing-open-source/sign-in>
//!
//! Nobody registers this program with OpenAI: the first sign-in on a computer does, for the account that allows it, and
//! gets a name that belongs to its tokens from then on.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::{Client, Url};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::auth::{OAuth, Secret};
use crate::picture::base64;
use crate::provider::Failure;

const AUTHORIZE: &str = "/api/accounts/authorize";
const TOKEN: &str = "/api/accounts/oauth/token";
const REVOKE: &str = "/api/accounts/oauth/revoke";
/// The name of a program that has none yet.
const NEW: &str = "dynamic_agent_client";
/// What the tokens are for.
const RESOURCE: &str = "https://api.openai.com/v1";
/// Without it the service knows who the person is, but their plan pays for nothing.
const USE_PLAN: &str = "chatgpt.tokens.use.direct";
/// Where [`OAuth::more`] has the name of the program.
const CLIENT: &str = "client";
/// The file with the name of this computer, in this program's directory.
const HOST: &str = "host-id";
const PATIENCE: Duration = Duration::from_secs(30);
/// Nobody should wait long for a goodbye.
const BRIEFLY: Duration = Duration::from_secs(5);

/// One attempt to sign in.
pub struct Attempt {
    /// The page for the browser.
    pub page: String,
    verifier: String,
    /// Where the page goes in the end.
    back: String,
    /// The name from an earlier sign-in. It is good for that account only.
    client: Option<String>,
}

/// A word that nobody can guess.
pub fn secret_word() -> io::Result<String> {
    Ok(for_url(&random::<32>()?))
}

impl Attempt {
    pub fn new(issuer: &str, home: &Path, state: &str, back: &str, before: Option<&OAuth>) -> io::Result<Self> {
        let (verifier, nonce, host) = (secret_word()?, secret_word()?, host(home)?);
        let client = before.and_then(client_of).map(str::to_string);
        let challenge = for_url(&Sha256::digest(&verifier));
        let scope = format!("openid profile email offline_access resource.invoke {USE_PLAN}");
        let mut fields = vec![
            ("client_id", client.as_deref().unwrap_or(NEW)),
            ("ext_agent_host_id", &host),
            ("response_type", "code"),
            ("redirect_uri", back),
            ("scope", &scope),
            ("resource", RESOURCE),
            ("state", state),
            ("nonce", &nonce),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ];
        if client.is_none() {
            fields.push(("agent_name_hint", "Emptiness"));
        }
        let page = Url::parse_with_params(&format!("{issuer}{AUTHORIZE}"), &fields).map_err(io::Error::other)?;
        Ok(Self { page: page.into(), verifier, back: back.into(), client })
    }

    /// Whether it is for the account of an earlier sign-in.
    pub fn is_again(&self) -> bool {
        self.client.is_some()
    }

    /// Gets the tokens for the code that the page gave.
    pub async fn finish(self, issuer: &str, code: &str, client: Option<String>) -> Result<OAuth, Failure> {
        let client = match (self.client, client) {
            (Some(old), Some(new)) if old != new => {
                return Err(Failure::fatal(
                    "this is not the account of the last sign-in; for another one, /logout first",
                ));
            }
            (Some(old), _) => old,
            (None, Some(new)) => new,
            (None, None) => return Err(Failure::fatal("OpenAI did not say what name this program has there")),
        };
        let fields = [
            ("grant_type", "authorization_code"),
            ("client_id", &client),
            ("code", code),
            ("code_verifier", &self.verifier),
            ("redirect_uri", &self.back),
            ("resource", RESOURCE),
        ];
        let answer = post(issuer, TOKEN, &fields, PATIENCE).await?;
        // The ID token in it says who the person is. Nothing here depends on that, so it is neither read nor kept.
        read(&answer, client)
    }
}

/// New tokens for old ones. The service takes each of those only once.
pub async fn renew(issuer: String, old: OAuth) -> Result<OAuth, Failure> {
    let client = client_of(&old).ok_or_else(over)?;
    let fields = [
        ("grant_type", "refresh_token"),
        ("client_id", client),
        ("refresh_token", old.refresh.reveal()),
        ("resource", RESOURCE),
    ];
    read(&post(&issuer, TOKEN, &fields, PATIENCE).await?, client.into())
}

/// Tells the service that nobody will use these any more.
pub async fn give_back(issuer: &str, old: &OAuth) -> Result<(), Failure> {
    let client = client_of(old).ok_or_else(over)?;
    let fields = [("token", old.refresh.reveal()), ("token_type_hint", "refresh_token"), ("client_id", client)];
    post(issuer, REVOKE, &fields, BRIEFLY).await.map(drop)
}

fn client_of(token: &OAuth) -> Option<&str> {
    token.more.get(CLIENT)?.as_str()
}

fn over() -> Failure {
    Failure::signed_out("the ChatGPT sign-in has ended")
}

fn read(answer: &Value, client: String) -> Result<OAuth, Failure> {
    let field = |name: &str| answer[name].as_str().filter(|text| !text.is_empty());
    let (Some(access), Some(refresh)) = (field("access_token"), field("refresh_token")) else {
        return Err(Failure::fatal("OpenAI gave no tokens"));
    };
    if !field("scope").unwrap_or_default().split(' ').any(|scope| scope == USE_PLAN) {
        return Err(Failure::signed_out("this ChatGPT account does not let Emptiness use its plan"));
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    Ok(OAuth {
        access: Secret::new(access),
        refresh: Secret::new(refresh),
        expires: now + answer["expires_in"].as_u64().unwrap_or(3600),
        more: Map::from_iter([(CLIENT.to_string(), client.into())]),
    })
}

/// Sends a form. What comes back is JSON, or nothing.
async fn post(issuer: &str, path: &str, fields: &[(&str, &str)], patience: Duration) -> Result<Value, Failure> {
    let form = Url::parse_with_params("http://form", fields).map_err(|e| Failure::fatal(e.to_string()))?;
    let call = client()?
        .post(format!("{issuer}{path}"))
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .timeout(patience)
        .body(form.query().unwrap_or_default().to_string());
    // The reasons of the library name the address, and nothing of what was sent.
    let lost = |e: reqwest::Error| Failure::unreached(format!("OpenAI could not be reached for the sign-in: {e}"));
    let answer = call.send().await.map_err(lost)?;
    let status = answer.status();
    let body: Value = serde_json::from_slice(&answer.bytes().await.map_err(lost)?).unwrap_or_default();
    if status.is_success() {
        return Ok(body);
    }
    let code = body["error"].as_str().or(body["error"]["code"].as_str()).unwrap_or_default();
    let ended = ["invalid_grant", "invalid_refresh_token", "token_expired"].contains(&code);
    if ended || code.starts_with("refresh_token_") {
        return Err(over());
    }
    let why = body["error_description"].as_str().or(body["error"]["message"].as_str()).unwrap_or(code);
    Err(Failure {
        status: status.as_u16(),
        retry: status.is_server_error() || status.as_u16() == 429,
        ..Failure::fatal(format!(
            "OpenAI did not accept the sign-in: {}",
            if why.is_empty() { status.as_str() } else { why }
        ))
    })
}

fn client() -> Result<Client, Failure> {
    // No redirects: the tokens are for this server.
    let builder = || Client::builder().redirect(reqwest::redirect::Policy::none());
    let client = builder().build();
    #[cfg(target_os = "linux")]
    let client = client.or_else(|_| builder().tls_certs_merge(crate::provider::certificates::all()).build());
    client.map_err(|e| Failure::fatal(e.to_string()))
}

/// The name of this computer with OpenAI: random, and always the same.
fn host(home: &Path) -> io::Result<String> {
    let file = home.join(HOST);
    if let Some(name) = fs::read_to_string(&file).ok().filter(|name| name.starts_with("urn:uuid:")) {
        return Ok(name.trim().into());
    }
    let mut bytes = random::<16>()?;
    // How a UUID says that it is a random one.
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let name = format!("urn:uuid:{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]);
    fs::create_dir_all(home)?;
    File::create(file)?.write_all(name.as_bytes())?;
    Ok(name)
}

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Base64 in the letters that an address can have.
fn for_url(bytes: &[u8]) -> String {
    base64(bytes).trim_end_matches('=').replace('+', "-").replace('/', "_")
}
