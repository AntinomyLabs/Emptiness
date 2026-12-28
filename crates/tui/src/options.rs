//! The command line and the environment.

use std::path::PathBuf;
use std::time::Duration;

use emptiness_core::agent::REFRESH_AFTER;
use emptiness_core::provider::server;
use emptiness_core::session::home;
use emptiness_core::{Accounts, EFFORTS, Mode, Model, Sandbox, Search, models};
use futures_util::future::join_all;

use crate::{arguments, print_out, settings};

const USAGE: &str = "\
Emptiness: a coding agent that works through bash and manages its own context

usage: emptiness [options] [message]

  -c, --continue        resume the last session in this directory
  -r, --resume          choose an earlier session of this directory
  -p, --print           print the answer to the message and exit; what comes through a
                        pipe is added to it, and with - or no message it is the message
      --model NAME      opus (default), sonnet, fable, deepseek, gpt, or a full model ID;
                        PROVIDER:NAME for the one of claude, deepseek, openai,
                        chatgpt or vercel
      --effort LEVEL    low, medium, high (default), xhigh, max
      --sandbox MODE    workspace (default): commands write only in the project
                        read-only: they change nothing   yolo: no limits
      --yolo            the same as --sandbox yolo: commands can do anything you
                        can, and nothing is asked
      --network         open the network to sandboxed commands
      --search          with --print: let the model search the web, which it can
                        do without this only where somebody is there
      --add-dir DIR     another folder that commands may write in; can be repeated
      --time-limit TIME how long the work may take, such as 15m or 900s: the
                        model is told, and hears it when little is left, but
                        nothing ends the work then
      --budget DOLLARS  with --print: ends the work when it has cost that much
  -h, --help
  -V, --version

Inside the sandbox commands run without asking. What needs more is asked about first.

sign in:  /login, also with ChatGPT to use your plan, or set ANTHROPIC_API_KEY,
          DEEPSEEK_API_KEY, OPENAI_API_KEY or AI_GATEWAY_API_KEY
search:   works without a key, a few at a time; PARALLEL_API_KEY allows more
server:   any other that speaks the Claude Messages format: EMPTINESS_SERVER_URL,
          EMPTINESS_SERVER_MODEL and EMPTINESS_SERVER_API_KEY, and for the model
          EMPTINESS_SERVER_WINDOW and EMPTINESS_SERVER_MAX_TOKENS (in tokens), and
          EMPTINESS_SERVER_IMAGES=off if it cannot see images
also:     EMPTINESS_MODEL, EMPTINESS_EFFORT, EMPTINESS_SANDBOX, EMPTINESS_HOME,
          EMPTINESS_THEME=light|dark, EMPTINESS_MOTION=off,
          EMPTINESS_KEEP_CACHE=off (or seconds, 240), EMPTINESS_CONTEXT (how large
          the context may get, 512000 tokens)";

pub struct Options {
    pub message: String,
    /// Go on with the last session, or choose one.
    pub resume: bool,
    pub choose: bool,
    pub print: bool,
    pub model: Model,
    /// Whether it was named for this start, and not only remembered.
    pub names_model: bool,
    pub effort: String,
    pub keep_cache: Option<Duration>,
    pub context_limit: Option<u64>,
    pub sandbox: Mode,
    pub network: bool,
    pub search: Search,
    pub folders: Vec<PathBuf>,
    pub time_limit: Option<Duration>,
    pub budget: Option<f64>,
}

/// Reads the command line. `None` when it only asked for a text that is printed already.
pub async fn parse() -> Result<Option<Options>, String> {
    let set = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
    let (mut model, mut effort) = (set("EMPTINESS_MODEL"), set("EMPTINESS_EFFORT"));
    let (mut message, mut resume, mut choose, mut print) = (Vec::new(), false, false, false);
    let (mut sandbox, mut folders) = (set("EMPTINESS_SANDBOX"), Vec::new());
    let (mut network, mut search) = (false, false);
    let (mut time_limit, mut budget) = (None, None);
    let mut args = arguments()?.into_iter();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "-h" | "--help" => {
                print_out(USAGE)?;
                return Ok(None);
            }
            "-V" | "--version" => {
                // The commit it was built from, where the build names one.
                let commit = option_env!("EMPTINESS_COMMIT").map_or_else(String::new, |commit| format!("+{commit}"));
                print_out(&format!("emptiness {}{commit}", env!("CARGO_PKG_VERSION")))?;
                return Ok(None);
            }
            "-c" | "--continue" => resume = true,
            "-r" | "--resume" => choose = true,
            "-p" | "--print" => print = true,
            "--model" => model = Some(value("--model")?),
            "--effort" => effort = Some(value("--effort")?),
            "--sandbox" => sandbox = Some(value("--sandbox")?),
            "--yolo" => sandbox = Some("yolo".into()),
            "--network" => network = true,
            "--search" => search = true,
            "--add-dir" => folders.push(value("--add-dir")?.into()),
            "--time-limit" => time_limit = Some(duration(&value("--time-limit")?)?),
            "--budget" => budget = Some(dollars(&value("--budget")?)?),
            "--" => message.extend(args.by_ref()),
            a if a.starts_with('-') && a.len() > 1 => return Err(format!("unknown option {a}; see emptiness --help")),
            _ => message.push(arg),
        }
    }
    if print && choose {
        return Err("--resume asks which session; with --print use --continue".into());
    }
    if budget.is_some() && !print {
        return Err("--budget is for --print".into());
    }
    let named = server::named().as_ref().map_err(Clone::clone)?;
    // What was chosen the last time, or else a model there is a sign-in for.
    let accounts = Accounts::new(&home());
    let names_model = model.is_some() || named.is_some();
    let model = match (model, named) {
        (Some(name), _) => pick_model(&name, &accounts).await?,
        (None, Some(named)) => named.model,
        (None, None) => settings::get("model")
            .and_then(|m| Model::find(&m))
            .or_else(|| accounts.first_model())
            .unwrap_or(models()[0]),
    };
    if budget.is_some() && !model.has_price() {
        return Err(format!("--budget needs prices, and those of {} are not known", model.id));
    }
    let effort = match effort {
        Some(level) => pick_effort(&level, &EFFORTS)?,
        None => {
            settings::get("effort").and_then(|e| pick_effort(&e, &EFFORTS).ok()).unwrap_or(model.default_effort.into())
        }
    };
    Ok(Some(Options {
        message: message.join(" "),
        resume,
        choose,
        print,
        model,
        names_model,
        effort,
        keep_cache: keep_cache(set("EMPTINESS_KEEP_CACHE").as_deref())?,
        context_limit: context_limit(set("EMPTINESS_CONTEXT").as_deref())?,
        sandbox: pick_mode(sandbox.as_deref())?,
        network,
        search: who_searches(search, print, settings::get("search").as_deref()),
        folders,
        time_limit,
        budget,
    }))
}

/// Whether the model may search the web. Where nobody is there, only if that was `said`: a benchmark is not to find its
/// answers there by accident.
fn who_searches(said: bool, print: bool, kept: Option<&str>) -> Search {
    match (said, print, kept) {
        (true, ..) => Search::On,
        (_, true, _) => Search::Off,
        (.., Some("ask")) => Search::Ask,
        _ => Search::On,
    }
}

/// Such as 90s, 15m or 2h. A number alone is seconds.
fn duration(text: &str) -> Result<Duration, String> {
    let (number, unit) = text.split_at(text.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(text.len()));
    let seconds = match unit {
        "" | "s" => 1.0,
        "m" => 60.0,
        "h" => 3600.0,
        _ => f64::NAN,
    };
    number
        .parse::<f64>()
        .ok()
        .map(|n| n * seconds)
        .filter(|s| s.is_finite() && *s >= 1.0)
        .map(Duration::from_secs_f64)
        .ok_or(format!("--time-limit takes a time such as 15m or 900s, not {text}"))
}

/// Such as 3 or $2.50.
fn dollars(text: &str) -> Result<f64, String> {
    let sum = text.trim_start_matches('$').parse().ok().filter(|sum: &f64| sum.is_finite() && *sum > 0.0);
    sum.ok_or(format!("--budget takes dollars such as 3 or 2.50, not {text}"))
}

/// When the prompt cache is refreshed during a long command. It lives for five minutes.
fn keep_cache(value: Option<&str>) -> Result<Option<Duration>, String> {
    match value {
        None => Ok(Some(REFRESH_AFTER)),
        Some("off") => Ok(None),
        Some(seconds) => match seconds.parse() {
            Ok(s @ 1..300) => Ok(Some(Duration::from_secs(s))),
            _ => Err("EMPTINESS_KEEP_CACHE is off, or a number of seconds below 300".into()),
        },
    }
}

/// How large the context may get, in tokens.
fn context_limit(value: Option<&str>) -> Result<Option<u64>, String> {
    let Some(value) = value else { return Ok(None) };
    let tokens = value.replace([',', '_'], "").parse().ok().filter(|tokens| *tokens >= 10_000);
    tokens.map(Some).ok_or("EMPTINESS_CONTEXT is a number of tokens, 10000 or more".into())
}

/// Without a sandbox for this system the person has to say that they go without.
pub fn pick_mode(name: Option<&str>) -> Result<Mode, String> {
    let mode =
        name.map_or(Some(Mode::Workspace), Mode::find).ok_or("the sandbox is one of: read-only, workspace, yolo")?;
    if mode != Mode::Yolo
        && let Some(why) = Sandbox::missing()
    {
        return Err(format!("{why}. Commands would have all your rights: if that is fine, start with --yolo"));
    }
    Ok(mode)
}

/// Asks everyone there is a sign-in for which models they have now. Says who did not answer, and why.
pub async fn ask_for_models(accounts: &Accounts) -> Vec<String> {
    let asked = accounts.signed_in().into_iter().map(|p| async move {
        let why = accounts.ask_for_models(&*p).await.err()?;
        Some(format!("{}: {}", p.name(), why.text))
    });
    join_all(asked).await.into_iter().flatten().collect()
}

/// The model that a person means. The same one can be at several providers: then it is where there is a sign-in for it,
/// and with several of them where nothing has to be paid.
pub fn find_model(name: &str, accounts: &Accounts) -> Option<Model> {
    let model = Model::find(name)?;
    let mut same: Vec<Model> = models().into_iter().filter(|m| m.id == model.id).collect();
    if same.len() > 1 && !name.contains(':') {
        let there: Vec<_> = accounts.signed_in().iter().map(|p| p.id()).collect();
        same.retain(|m| there.contains(&m.provider));
        same.sort_by_key(|m| !m.plan);
        return same.first().copied().or(Some(model));
    }
    Some(model)
}

/// A name that means nothing yet may be that of a new model, so the providers are asked.
pub async fn pick_model(name: &str, accounts: &Accounts) -> Result<Model, String> {
    if let Some(model) = find_model(name, accounts) {
        return Ok(model);
    }
    let silent = ask_for_models(accounts).await;
    find_model(name, accounts).ok_or_else(|| {
        let none = format!("there is no model {name:?} here; /model shows those there are");
        [vec![none], silent].concat().join("\n")
    })
}

pub fn pick_effort(level: &str, known: &[&str]) -> Result<String, String> {
    let level = level.trim().to_lowercase();
    if known.contains(&level.as_str()) { Ok(level) } else { Err(format!("effort is one of: {}", known.join(", "))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_limit_is_read_in_several_units() {
        let read = |text| duration(text).map(|d| d.as_secs());
        assert_eq!((read("900"), read("90s"), read("15m"), read("2h")), (Ok(900), Ok(90), Ok(900), Ok(7200)));
        assert!(read("15 minutes").is_err() && read("0s").is_err() && read("m").is_err());
    }

    #[test]
    fn the_model_searches_the_web_unless_nobody_is_there_or_wants_that() {
        assert_eq!(
            (who_searches(false, false, None), who_searches(false, false, Some("ask"))),
            (Search::On, Search::Ask)
        );
        assert_eq!(
            (who_searches(false, true, None), who_searches(false, true, Some("on"))),
            (Search::Off, Search::Off)
        );
        assert_eq!((who_searches(true, true, None), who_searches(true, false, Some("ask"))), (Search::On, Search::On));
    }

    #[test]
    fn a_budget_is_more_than_nothing() {
        assert_eq!((dollars("3"), dollars("$2.50")), (Ok(3.0), Ok(2.5)));
        assert!(["0", "-1", "inf", "NaN", "three"].iter().all(|text| dollars(text).is_err()));
    }
}
