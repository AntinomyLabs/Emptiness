//! Where the browser goes when a sign-in is done: a server on this computer that hears one answer and is gone.

use std::io;
use std::time::Duration;

use reqwest::Url;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::timeout;

/// The service remembers it with everything but the port.
const PATH: &str = "/auth/callback";
/// How long the browser may take for a request, and how large that may be.
const PATIENCE: Duration = Duration::from_secs(10);
const LARGEST: usize = 16 * 1024;

pub struct Callback {
    listener: TcpListener,
    /// Where the browser has to go.
    pub address: String,
    /// The word that only the answer to this sign-in has.
    pub state: String,
}

/// What the page of the service had to say.
#[derive(Debug, PartialEq)]
pub enum Said {
    /// A code that gets the tokens, and the name this program has with the service from now on, if that is new.
    Yes {
        code: String,
        client: Option<String>,
    },
    No(String),
}

impl Callback {
    pub async fn open(state: String) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let address = format!("http://{}{PATH}", listener.local_addr()?);
        Ok(Self { listener, address, state })
    }

    /// Waits for the browser. It opens connections that it never uses, so none of them may hold up the others.
    pub async fn heard(&self) -> Said {
        let mut open = JoinSet::new();
        loop {
            tokio::select! {
                came = self.listener.accept() => match came {
                    Ok((stream, _)) => drop(open.spawn(answer(stream, self.state.clone()))),
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                },
                Some(done) = open.join_next(), if !open.is_empty() => {
                    if let Ok(Some(said)) = done {
                        return said;
                    }
                }
            }
        }
    }

    /// The same from the address of that page, which the person brings from a browser that cannot reach this computer.
    pub fn read(&self, address: &str) -> Option<Said> {
        read(&Url::parse(address.trim()).ok()?, &self.state)
    }
}

/// `None` when it belongs to another sign-in, or to none.
fn read(url: &Url, state: &str) -> Option<Said> {
    let field = |name: &str| url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned());
    if url.path() != PATH || field("state")? != state {
        return None;
    }
    if let Some(code) = field("code") {
        return Some(Said::Yes { code, client: field("client_id").filter(|id| !id.is_empty()) });
    }
    Some(Said::No(field("error_description").or(field("error"))?))
}

/// Answers one request of the browser.
async fn answer(mut stream: TcpStream, state: String) -> Option<Said> {
    let head = timeout(PATIENCE, head(&mut stream)).await.ok()??;
    let path = head.strip_prefix("GET ")?.split(' ').next()?;
    let said = Url::parse(&format!("http://127.0.0.1{path}")).ok().and_then(|url| read(&url, &state));
    let (status, text) = match &said {
        Some(Said::Yes { .. }) => ("200 OK", "Emptiness has your answer. You can close this page and go back to it."),
        Some(Said::No(_)) => ("200 OK", "Nothing was allowed. You can close this page and go back to Emptiness."),
        None => ("404 Not Found", "There is no sign-in that waits for this page."),
    };
    let page = format!(
        "<!doctype html><meta charset=utf-8><meta name=color-scheme content=\"light dark\"><title>Emptiness</title>\
         <p style=\"font:18px system-ui;margin:20vh auto;max-width:28em;padding:0 1em\">{text}"
    );
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        page.len()
    );
    let _ = timeout(PATIENCE, async {
        stream.write_all((head + &page).as_bytes()).await?;
        stream.shutdown().await
    })
    .await;
    said
}

async fn head(stream: &mut TcpStream) -> Option<String> {
    let (mut head, mut piece) = (Vec::new(), [0; 2048]);
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        let n = stream.read(&mut piece).await.ok().filter(|n| *n > 0 && head.len() < LARGEST)?;
        head.extend_from_slice(&piece[..n]);
    }
    String::from_utf8(head).ok()
}
