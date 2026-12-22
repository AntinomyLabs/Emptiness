//! `search`, a program for the model's commands: it looks something up on the web, or reads a page.
//!
//! It is held to the limits of any other command, so it has no network. It leaves what it was asked in the folder of the
//! session, the harness puts that to Parallel, a search service, and the answer comes back in a file that no command can
//! write. The network stays closed to everything else.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task::JoinSet;
use tokio::time::sleep;

const USAGE: &str = "usage: search 'WHAT YOU WANT TO KNOW' ['KEYWORDS' ...]   what pages on the web say about it\n       \
                     search URL ...                             the text of these pages\n       \
                     search URL ... 'QUESTION'                  what they say about it";

pub const NAME: &str = "search";
/// The key for Parallel. Without one it answers too, but only a few questions at a time.
pub const VARIABLE: &str = "PARALLEL_API_KEY";
const SERVER: &str = "https://mcp.parallel.ai/mcp";
/// Where a session keeps the questions. Commands write there, so nothing in it is trusted.
const QUESTIONS: &str = "searches";
/// How the names of the answers begin, among the outputs of commands.
const ANSWER: &str = "search-";
/// How long the program waits, and how old a question may be. Nobody waits for one that is older.
const PATIENCE: Duration = Duration::from_secs(300);
const LOOK_EVERY: Duration = Duration::from_millis(50);
const LONGEST_QUESTION: u64 = 20_000;
/// How many questions are put at the same time.
const AT_ONCE: usize = 4;
/// The waits before a question is put again that was one too many, or that the network lost.
const WAITS: [u64; 4] = [2, 4, 8, 16];
/// How much of the pages that were found is shown, and of each of them. All of it stays below what is cut out of the
/// middle of an output.
const SHOWN: usize = 9_000;
const SHOWN_OF_EACH: usize = 1_500;
/// In bytes. A link that is longer is not shown whole beside what a page says.
const LONG_LINK: usize = 200;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Question {
    urls: Vec<String>,
    words: Vec<String>,
}

/// The program. Returns what was found, or why there is nothing.
pub fn run(args: &[String]) -> Result<String, String> {
    let session = std::env::var_os("EMPTINESS_SESSION").ok_or("search: it only works in a command of the harness")?;
    ask(Path::new(&session), args)
}

fn ask(session: &Path, args: &[String]) -> Result<String, String> {
    if args.iter().all(|arg| arg.trim().is_empty()) || args[0].starts_with('-') {
        return Err(USAGE.into());
    }
    let is_url = |arg: &String| arg.starts_with("http://") || arg.starts_with("https://");
    let (urls, mut words): (Vec<String>, Vec<String>) = args.iter().cloned().partition(is_url);
    // Without quotes it is one question all the same.
    if words.len() > 1 && !words.iter().any(|word| word.contains(' ')) {
        words = vec![words.join(" ")];
    }
    let failed = |e: std::io::Error| format!("search: {e}");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let name = format!("{}-{now}", std::process::id());
    let folder = session.join(QUESTIONS);
    let (asked, answer) = (folder.join(&name), session.join("outputs").join(format!("{ANSWER}{name}")));
    fs::create_dir_all(&folder).map_err(failed)?;
    put(&asked, &json!(Question { urls, words })).map_err(failed)?;
    let begun = Instant::now();
    let text = loop {
        match fs::read(&answer) {
            Ok(text) => break text,
            Err(_) if begun.elapsed() < PATIENCE => std::thread::sleep(LOOK_EVERY),
            Err(_) => break br#"{"Err": "there was no answer"}"#.to_vec(),
        }
    };
    let _ = fs::remove_file(&asked); // that also says that the answer was read
    let found: Result<String, String> = serde_json::from_slice(&text).map_err(|e| failed(e.into()))?;
    found.map_err(|why| format!("search: {why}"))
}

/// Writes a file that is there as a whole or not at all.
fn put(path: &Path, content: &Value) -> std::io::Result<()> {
    let new = path.with_extension("new");
    fs::write(&new, content.to_string())?;
    fs::rename(new, path)
}

/// The other side: it puts the questions of commands to the service.
#[derive(Debug, Clone)]
pub struct Searches(Arc<Service>);

#[derive(Debug)]
struct Service {
    server: String,
    key: Option<String>,
    client: OnceLock<Client>,
    /// The first wait before a question is put again is that of [`WAITS`] times this.
    pace: Duration,
}

impl Default for Searches {
    fn default() -> Self {
        let key = std::env::var(VARIABLE).ok().filter(|key| !key.is_empty());
        Self::at(SERVER, key, Duration::from_secs(1))
    }
}

impl Searches {
    pub fn at(server: &str, key: Option<String>, pace: Duration) -> Self {
        Self(Arc::new(Service { server: server.into(), key, client: OnceLock::new(), pace }))
    }

    /// Does the work of a command, and meanwhile answers what is asked in the folder of its session. With a reason why
    /// not, that is the answer.
    pub async fn during<T>(&self, session: &Path, refused: Option<&str>, work: impl Future<Output = T>) -> T {
        tokio::select! {
            biased;
            done = work => done,
            never = self.serve(session, refused) => match never {},
        }
    }

    async fn serve(&self, session: &Path, refused: Option<&str>) -> std::convert::Infallible {
        let outputs = session.join("outputs");
        let answers = fs::read_dir(&outputs).into_iter().flatten().flatten();
        let answers = answers.filter_map(|e| Some(e.file_name().to_str()?.strip_prefix(ANSWER)?.to_string()));
        let mut seen: HashSet<String> = answers.collect();
        // Ends with this, and what is not answered by then is asked again when someone waits for the command.
        let mut under_way = JoinSet::new();
        loop {
            let waiting = questions(session);
            seen.retain(|name| {
                let read = !waiting.contains(name);
                if read {
                    let _ = fs::remove_file(outputs.join(format!("{ANSWER}{name}")));
                }
                !read
            });
            while under_way.try_join_next().is_some() {}
            for name in waiting {
                if under_way.len() == AT_ONCE {
                    break;
                }
                if seen.contains(&name) {
                    continue;
                }
                let question = read(&session.join(QUESTIONS).join(&name));
                let (service, refused) = (self.0.clone(), refused.map(str::to_string));
                let answer = outputs.join(format!("{ANSWER}{name}"));
                seen.insert(name);
                under_way.spawn(async move {
                    let found = match (question, refused) {
                        (_, Some(why)) => Err(why),
                        (Some(question), None) => service.answer(&question).await,
                        (None, None) => Err("this is no question".into()),
                    };
                    let _ = put(&answer, &json!(found));
                });
            }
            sleep(LOOK_EVERY).await;
        }
    }
}

/// The names of what is asked and may still be waited for.
fn questions(session: &Path) -> Vec<String> {
    let folder = session.join(QUESTIONS);
    if !fs::symlink_metadata(&folder).is_ok_and(|folder| folder.is_dir()) {
        return Vec::new();
    }
    let recent = |file: &fs::DirEntry| {
        let written = file.metadata().and_then(|about| about.modified()).ok();
        written.is_some_and(|time| time.elapsed().unwrap_or_default() < PATIENCE)
    };
    let files = fs::read_dir(folder).into_iter().flatten().flatten().filter(recent);
    let names = files.filter_map(|file| file.file_name().into_string().ok());
    let mut names: Vec<String> = names.filter(|name| name.bytes().all(|b| b.is_ascii_digit() || b == b'-')).collect();
    names.sort();
    names
}

/// A command can put anything there, a link to a file it cannot read itself included.
fn read(path: &Path) -> Option<Question> {
    let file = File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(LONGEST_QUESTION).read_to_string(&mut text).ok()?;
    serde_json::from_str(&text).ok()
}

impl Service {
    async fn answer(&self, question: &Question) -> Result<String, String> {
        let Question { urls, words } = question;
        let about = words.first().map(String::as_str).unwrap_or_default();
        let keywords = if words.len() > 1 { &words[1..] } else { &words[..] };
        let (tool, asked) = match (urls.is_empty(), words.is_empty()) {
            (true, _) => ("web_search", json!({"objective": about, "search_queries": keywords})),
            (_, true) => ("web_fetch", json!({"urls": urls, "full_content": true})),
            (_, false) => {
                let about: String = about.chars().take(200).collect(); // the most it takes
                ("web_fetch", json!({"urls": urls, "objective": about, "search_queries": keywords}))
            }
        };
        let found = self.call(tool, &asked).await?;
        let results = found["results"].as_array().map(Vec::as_slice).unwrap_or_default();
        let missing = found["errors"].as_array().into_iter().flatten().map(|error| {
            let status = error["http_status_code"].as_u64().map_or_else(String::new, |status| format!(" {status}"));
            format!("{}: {}{status}", text(error, "url"), text(error, "error_type"))
        });
        let missing: Vec<String> = missing.collect();
        match (results, missing.is_empty()) {
            ([], true) => Ok("nothing was found".into()),
            ([], false) => Err(missing.join("\n")),
            _ if urls.is_empty() => Ok(list(results)),
            _ => Ok(results.iter().map(page).chain(missing).collect::<Vec<_>>().join("\n\n")),
        }
    }

    /// Calls a tool of the service, again after a while where that helps.
    async fn call(&self, tool: &str, arguments: &Value) -> Result<Value, String> {
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"name": tool, "arguments": arguments}});
        let mut waits = WAITS.iter();
        loop {
            let (why, status) = match self.post(&call).await {
                Ok((status, reply)) if status.is_success() => return result(reply),
                Ok((StatusCode::TOO_MANY_REQUESTS, _)) if self.key.is_none() => {
                    let why =
                        format!("too many at a time. Without a key only a few are free: the person can set {VARIABLE}");
                    (why, Some(StatusCode::TOO_MANY_REQUESTS))
                }
                Ok((status, reply)) => {
                    let why = reply["error"]["message"].as_str().or(reply["message"].as_str()).unwrap_or_default();
                    (format!("HTTP {}: {why}", status.as_u16()), Some(status))
                }
                Err(why) => (why, None),
            };
            let passes = status.is_none_or(|s| s.is_server_error() || s == StatusCode::TOO_MANY_REQUESTS);
            match waits.next().filter(|_| passes) {
                Some(wait) => sleep(self.pace * *wait as u32).await,
                None => return Err(why),
            }
        }
    }

    async fn post(&self, call: &Value) -> Result<(StatusCode, Value), String> {
        let request = self.client()?.post(&self.server).header("content-type", "application/json");
        let mut request = request.header("accept", "application/json, text/event-stream").body(call.to_string());
        if let Some(key) = &self.key {
            request = request.header("x-api-key", key);
        }
        let unreachable = |e: reqwest::Error| format!("the search service cannot be reached: {}", reason(&e));
        let reply = request.send().await.map_err(unreachable)?;
        let (status, body) = (reply.status(), reply.text().await.map_err(unreachable)?);
        // It comes alone, or as the only event of a stream.
        let json = body.lines().filter_map(|line| line.strip_prefix("data:")).next_back().unwrap_or(&body);
        Ok((status, serde_json::from_str(json).unwrap_or_default()))
    }

    fn client(&self) -> Result<Client, String> {
        if let Some(client) = self.client.get() {
            return Ok(client.clone());
        }
        let builder = || Client::builder().connect_timeout(Duration::from_secs(15)).timeout(Duration::from_secs(60));
        let client = builder().build();
        #[cfg(target_os = "linux")]
        let client = client.or_else(|_| builder().tls_certs_merge(crate::provider::certificates::all()).build());
        let client = client.map_err(|e| reason(&e))?;
        Ok(self.client.get_or_init(|| client).clone())
    }
}

/// What a tool gave, or what it had against the call.
fn result(mut reply: Value) -> Result<Value, String> {
    let result = &mut reply["result"];
    if result["isError"] == false && result["structuredContent"].is_object() {
        return Ok(result["structuredContent"].take());
    }
    let why = reply["result"]["content"][0]["text"].as_str().or(reply["error"]["message"].as_str());
    Err(why.unwrap_or("the search service gave no answer that can be read").into())
}

/// The error at the bottom of others, which says the most.
fn reason(error: &dyn std::error::Error) -> String {
    std::iter::successors(Some(error), |error| error.source()).last().map(ToString::to_string).unwrap_or_default()
}

fn text<'a>(of: &'a Value, field: &str) -> &'a str {
    of[field].as_str().unwrap_or_default().trim()
}

fn excerpts(page: &Value) -> String {
    let excerpts = page["excerpts"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::trim);
    shortened(&excerpts.collect::<Vec<_>>().join("\n[...]\n"))
}

/// Without the long ends of links. The one behind "Run this example" may carry all of the example once more. In the
/// text of a whole page they stay.
fn shortened(text: &str) -> String {
    let (mut short, mut rest) = (String::with_capacity(text.len()), text);
    while let Some(at) = ["https://", "http://", "data:image/"].iter().filter_map(|begin| rest.find(begin)).min() {
        let (before, link) = rest.split_at(at);
        // In Markdown a link stands in brackets, and may have some of its own.
        let mut open = 0;
        let ends = |c: char| {
            open += i32::from(c == '(') - i32::from(c == ')');
            open < 0 || c.is_whitespace() || matches!(c, '"' | '<' | '>' | '`')
        };
        let (link, after) = link.split_at(link.find(ends).unwrap_or(link.len()));
        short += before;
        if link.len() > LONG_LINK {
            let kept = link.find('?').map_or(LONG_LINK, |at| at + 1).min(LONG_LINK / 2);
            short += &link[..link.floor_char_boundary(kept)];
            short.push('…');
        } else {
            short += link;
        }
        rest = after;
    }
    short + rest
}

/// Pages that were found, the best first, with what they say. Of those there is no more room for, only where they are.
fn list(results: &[Value]) -> String {
    let mut all = String::new();
    for (i, page) in results.iter().enumerate() {
        let date = page["publish_date"].as_str().map_or_else(String::new, |date| format!(" ({date})"));
        let head = format!("{}. {}{date}\n{}\n", i + 1, text(page, "title"), text(page, "url"));
        let mut says = excerpts(page).replace("\n\n", "\n");
        if says.len() > SHOWN_OF_EACH {
            says.truncate(says.floor_char_boundary(SHOWN_OF_EACH));
            says += " [...]";
        }
        all += &head;
        if all.len() + says.len() < SHOWN {
            all += &says;
            all += "\n";
        }
        all += "\n";
    }
    all.trim_end().into()
}

/// A page as a whole, or what it says about a question.
fn page(page: &Value) -> String {
    let says = Some(text(page, "full_content")).filter(|all| !all.is_empty());
    let says = says.map_or_else(|| excerpts(page), str::to_string);
    format!("{}\n{}\n\n{says}", text(page, "title"), text(page, "url"))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::*;

    type Asked = Arc<Mutex<Vec<(String, Value)>>>;

    /// A stand-in for the service: it gives these answers, one after the other, and keeps what it was asked.
    fn service(answers: Vec<(u16, Value)>) -> (String, Asked) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let asked = Asked::default();
        let kept = asked.clone();
        std::thread::spawn(move || {
            for (status, answer) in answers {
                let mut stream = listener.accept().unwrap().0;
                let (mut request, mut piece) = (Vec::new(), [0; 4096]);
                let (head, body) = loop {
                    let read = stream.read(&mut piece).unwrap();
                    request.extend(&piece[..read]);
                    let text = String::from_utf8_lossy(&request).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n")
                        && let Ok(body) = serde_json::from_str(body)
                    {
                        break (head.to_lowercase(), body);
                    }
                };
                kept.lock().unwrap().push((head, body));
                let body = format!("event: message\ndata: {answer}\n\n");
                let head = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close", body.len());
                write!(stream, "{head}\r\n\r\n{body}").unwrap();
            }
        });
        (url, asked)
    }

    fn found(content: Value) -> (u16, Value) {
        (200, json!({"jsonrpc": "2.0", "id": 1, "result": {"isError": false, "structuredContent": content}}))
    }

    fn session(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("emptiness-search-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("outputs")).unwrap();
        dir
    }

    /// Asks as a command would, one question after the other, while the harness waits for the command.
    async fn asking(
        dir: &Path,
        searches: &Searches,
        refused: Option<&str>,
        questions: &[&[&str]],
    ) -> Vec<Result<String, String>> {
        let own = |args: &&[&str]| -> Vec<String> { args.iter().map(ToString::to_string).collect() };
        let (dir_there, questions): (_, Vec<Vec<String>>) = (dir.to_path_buf(), questions.iter().map(own).collect());
        let command = tokio::task::spawn_blocking(move || questions.iter().map(|q| ask(&dir_there, q)).collect());
        searches.during(dir, refused, command).await.unwrap()
    }

    #[tokio::test]
    async fn a_command_gets_what_was_found() {
        let results = json!([
            {"url": "https://a.example/1", "title": "One", "publish_date": "2026-12-01", "excerpts": ["Yes.\n\nIt is.", "So."]},
            {"url": "https://b.example/2", "title": null, "publish_date": null, "excerpts": ["é".repeat(2000)]},
        ]);
        let whole = json!([{"url": "https://a.example/1", "title": "One", "excerpts": ["Yes."], "full_content": "All\n\nof it."}]);
        let gone = json!([{"url": "https://a.example/3", "error_type": "http_error", "http_status_code": 404}]);
        let (url, asked) = service(vec![
            found(json!({"results": results})),
            found(json!({"results": whole, "errors": gone})),
            found(json!({"results": [], "errors": gone})),
            found(json!({"results": []})),
        ]);
        let (dir, searches) = (session("found"), Searches::at(&url, None, Duration::ZERO));
        let questions: [&[&str]; 4] = [
            &["is it so?", "it so", "so it"],
            &["https://a.example/1", "https://a.example/3"],
            &["https://a.example/3", "is it there?"],
            &["nothing", "quoted"],
        ];
        let answers = asking(&dir, &searches, None, &questions).await;
        let first = answers[0].as_ref().unwrap();
        assert!(
            first.starts_with("1. One (2026-12-01)\nhttps://a.example/1\nYes.\nIt is.\n[...]\nSo.\n\n2. \nhttps://b")
        );
        assert!(first.ends_with("é [...]") && first.len() < 1_700, "{}", first.len());
        let page = "One\nhttps://a.example/1\n\nAll\n\nof it.\n\nhttps://a.example/3: http_error 404";
        assert_eq!(answers[1].as_deref(), Ok(page));
        assert_eq!(answers[2], Err("search: https://a.example/3: http_error 404".into()));
        assert_eq!(answers[3].as_deref(), Ok("nothing was found"));

        let asked = asked.lock().unwrap().clone();
        let call = |n: usize| (&asked[n].1["params"]["name"], &asked[n].1["params"]["arguments"]);
        let words = json!({"objective": "is it so?", "search_queries": ["it so", "so it"]});
        assert_eq!(call(0), (&json!("web_search"), &words));
        let pages = json!({"urls": ["https://a.example/1", "https://a.example/3"], "full_content": true});
        assert_eq!(call(1), (&json!("web_fetch"), &pages));
        assert_eq!(call(2).1["objective"], "is it there?");
        assert_eq!(call(3).1["search_queries"], json!(["nothing quoted"]));
        assert!(asked.iter().all(|(head, _)| !head.contains("x-api-key") && !head.contains("user-agent")));
        // The last answer goes when the next command looks.
        searches.during(&dir, None, sleep(LOOK_EVERY)).await;
        assert_eq!(["outputs", QUESTIONS].map(|f| fs::read_dir(dir.join(f)).unwrap().count()), [0, 0]);
    }

    #[tokio::test]
    async fn one_too_many_is_put_again_and_a_wrong_key_is_not() {
        let many = (429, json!({"error": {"code": -32000, "message": "sign in to Parallel"}}));
        let wrong = (401, json!({"code": 401, "message": "Unauthorized"}));
        let refused = (200, json!({"result": {"isError": true, "content": [{"type": "text", "text": "No."}]}}));
        let mut answers = vec![many.clone(), found(json!({"results": []}))];
        answers.extend(std::iter::repeat_n(many, 5));
        let (url, asked) = service(answers);
        let (dir, searches) = (session("many"), Searches::at(&url, None, Duration::ZERO));
        let answers = asking(&dir, &searches, None, &[&["a b"], &["c d"]]).await;
        assert_eq!(answers[0].as_deref(), Ok("nothing was found"));
        assert!(answers[1].as_ref().unwrap_err().contains("the person can set PARALLEL_API_KEY"), "{answers:?}");
        assert_eq!(asked.lock().unwrap().len(), 7);

        let (url, asked) = service(vec![wrong, refused]);
        let searches = Searches::at(&url, Some("p-key".into()), Duration::ZERO);
        let answers = asking(&dir, &searches, None, &[&["a b"], &["c d"]]).await;
        assert_eq!(answers, [Err("search: HTTP 401: Unauthorized".into()), Err("search: No.".into())]);
        assert!(asked.lock().unwrap()[0].0.contains("x-api-key: p-key"));
    }

    #[tokio::test]
    async fn what_is_not_allowed_or_no_question_goes_nowhere() {
        // Nobody listens there.
        let (dir, searches) = (session("no"), Searches::at("http://127.0.0.1:9/mcp", None, Duration::ZERO));
        let answers = asking(&dir, &searches, Some("not here"), &[&["a b"], &[], &["--help"]]).await;
        assert_eq!(answers, [Err("search: not here".into()), Err(USAGE.into()), Err(USAGE.into())]);

        let secret = dir.join("secret");
        fs::write(&secret, r#"{"urls": [], "words": ["a key"]}"#).unwrap();
        std::os::unix::fs::symlink(&secret, dir.join(QUESTIONS).join("1-1")).unwrap();
        fs::write(dir.join(QUESTIONS).join("1-2"), r#"{"key": "secret"}"#).unwrap();
        fs::write(dir.join(QUESTIONS).join("..x"), "{}").unwrap();
        assert_eq!(questions(&dir), ["1-1", "1-2"]);
        assert!(["1-1", "1-2"].iter().all(|name| read(&dir.join(QUESTIONS).join(name)).is_none()));
        let answered = async {
            while !["1-1", "1-2"].iter().all(|name| dir.join("outputs").join(format!("{ANSWER}{name}")).exists()) {
                sleep(LOOK_EVERY).await;
            }
        };
        searches.during(&dir, None, answered).await;
        let answer = fs::read_to_string(dir.join("outputs").join(format!("{ANSWER}1-1"))).unwrap();
        assert_eq!(answer, r#"{"Err":"this is no question"}"#);
        // A folder that is a link leads nowhere either.
        let other = session("other");
        std::os::unix::fs::symlink(dir.join(QUESTIONS), other.join(QUESTIONS)).unwrap();
        assert!(questions(&other).is_empty());
    }

    #[test]
    fn long_links_are_shortened_beside_what_a_page_says() {
        let code = "fn+main()+%7B%0A++++assert_eq!(a.len(),+3);%0A%7D".repeat(6);
        let run = format!("https://play.example/?code={code}&edition=2024");
        let usual = "see [len](https://d.example/str.html#len \"str::len\"), (https://d.example/a_(b)) and https://e.example/色";
        let says = |link: &str| format!("```\nlet a = 1;\n```\n[]({link} \"Run\") 1.0\n{usual}");
        assert_eq!(shortened(&says(&run)), says("https://play.example/?…"));
        assert_eq!(shortened(&format!("cut off: {run}")), "cut off: https://play.example/?…");
        assert_eq!(shortened(&"https://e.example/色".repeat(20)).chars().last(), Some('…'));
        assert_eq!(shortened(&format!("![]({})", "data:image/png;base64,".to_owned() + &"A".repeat(5000))).len(), 108);

        let found = json!({"url": "https://a.example/1", "title": "One", "excerpts": [run], "full_content": null});
        assert!(page(&found).ends_with("/?…") && list(std::slice::from_ref(&found)).ends_with("/?…"));
        let whole = json!({"url": "https://a.example/1", "title": "One", "excerpts": [], "full_content": run});
        assert!(page(&whole).ends_with(&run), "the whole page has its links as they are");
    }

    #[test]
    fn a_long_list_ends_with_addresses() {
        let page =
            |n: usize| json!({"url": format!("https://e.example/{n}"), "title": "T", "excerpts": ["x".repeat(1400)]});
        let all = list(&(1..=10).map(page).collect::<Vec<_>>());
        assert!(all.len() < 9_500 && all.ends_with("10. T\nhttps://e.example/10"), "{}", all.len());
        assert_eq!(all.matches(&"x".repeat(1400)).count(), 6);
    }
}
