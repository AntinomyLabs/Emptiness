//! The model, how much it thinks, and the sign-ins.

use std::io::{self, Stdout};
use std::sync::Arc;

use emptiness_core::agent::{Loss, WORTH_A_WORD};
use emptiness_core::provider::{Provider, old};
use emptiness_core::session::home;
use emptiness_core::{EFFORTS, End, Model, models};
use futures_util::future::join_all;

use super::{ask, show_opening};
use crate::app::{App, OnPick};
use crate::format::{dollars, short};
use crate::host::Host;
use crate::menu::Item;
use crate::options::{ask_for_models, find_model, pick_effort, pick_model};
use crate::settings;
use crate::ui::Ui;

pub(super) async fn change_model(ui: &mut Ui, host: &mut Host, name: &str) -> io::Result<()> {
    if name.is_empty() {
        let used = host.agent.model.name();
        let there = see_sign_ins(ui, host);
        let names: Vec<_> = host.accounts.providers().iter().map(|p| (p.id(), p.name())).collect();
        let items = move || list_models(&names, &there, &used);
        ui.app.show_picker("model", items(), true, OnPick::RunCommand("/model"));
        ui.app.note_on_picker("dollars per million tokens");
        // There may be others by now.
        let accounts = host.accounts.clone();
        ui.beside(async move {
            let silent = ask_for_models(&accounts).await;
            move |app: &mut App<Stdout>| {
                if app.renew_picker("model", items()) && !silent.is_empty() {
                    app.notice("model", &format!("The list may be an older one.\n{}", silent.join("\n")));
                }
            }
        });
        return Ok(());
    }
    let picked = match find_model(name, &host.accounts) {
        Some(model) => Some(Ok(model)),
        None => ask_for_model(ui, host, name).await?,
    };
    let model = match picked {
        Some(Ok(model)) => model,
        Some(Err(why)) => {
            ui.app.notice("model", &why);
            return Ok(());
        }
        None => return Ok(()),
    };
    let answer = confirm_model(ui, host, &model).await?;
    let anew = answer == Some('s');
    let goes = anew || answer == Some('y');
    // Without a sign-in nothing could be asked of it, now or at the next start.
    let provider = host.accounts.provider(&model);
    let ready =
        goes && (host.accounts.source(&*provider).is_some() || sign_in(ui, host, &*provider, Some(&model)).await?);
    if anew || !ready {
        ui.app.restore_queued(); // typed while the model was looked for, and meant for it
    }
    if !ready {
        return Ok(());
    }
    if anew {
        host.new_session()?;
    }
    // A sign-in brings a new list, which can say more about it.
    use_model(ui, host, Model::find(&model.name()).unwrap_or(model));
    if anew {
        show_opening(ui, host);
    }
    Ok(())
}

/// Looks for a model that is not known yet. `None` when the person did not want to wait.
async fn ask_for_model(ui: &mut Ui, host: &mut Host, name: &str) -> io::Result<Option<Result<Model, String>>> {
    let cancel = host.agent.cancel.clone();
    cancel.reset();
    ui.app.begin_wait("ASKING FOR MODELS");
    let asked = async {
        tokio::select! {
            picked = pick_model(name, &host.accounts) => Some(picked),
            _ = cancel.cancelled() => None,
        }
    };
    let picked = ui.drive(&mut host.feed, &cancel, asked).await?;
    if !matches!(picked, Some(Ok(_))) {
        ui.app.restore_queued(); // it was meant for the new model, so no other gets it
    }
    ui.app.end_turn(End::Done);
    Ok(picked)
}

/// In the middle of a conversation another model has to read all of it again. The person decides whether that is worth
/// it: `y` is to switch, `s` to do so in a new session.
async fn confirm_model(ui: &mut Ui, host: &mut Host, model: &Model) -> io::Result<Option<char>> {
    // It is in use already, or nobody could go back to the one before.
    let there = see_sign_ins(ui, host);
    let is_choice = |loss: &Loss| host.agent.model.name() != model.name() && there.contains(&loss.from.provider);
    let Some(loss) = host.agent.loss_with(model).filter(is_choice) else { return Ok(Some('y')) };
    let (old, new) = tell_apart(&loss.from, model);
    let choices = [
        ('n', &*format!("go on with {old}")),
        ('s', &format!("start a new session with {new}")),
        ('y', "switch in this conversation anyway"),
    ];
    let text = what_a_switch_costs(&new, &loss);
    let answer = ask(ui, host, "you are about to switch the model", &text, &choices).await?;
    // Another one may be chosen already that was not used yet.
    if answer == Some('n') && host.agent.model.name() != loss.from.name() {
        use_model(ui, host, loss.from);
    }
    Ok(answer)
}

fn what_a_switch_costs(new: &str, loss: &Loss) -> String {
    let price = |cost: f64| if cost < 0.0005 { "less than $0.001".into() } else { format!("about {}", dollars(cost)) };
    let costs = loss
        .costs
        .map(|(stay, switch)| format!(", and the next request costs {} instead of {}", price(switch), price(stay)));
    format!(
        "Not recommended in the middle of a conversation. The cache is lost: {new} has to read all {} tokens again{}. \
         Better start a new session with it.",
        short(loss.tokens),
        costs.unwrap_or_default()
    )
}

fn use_model(ui: &mut Ui, host: &mut Host, model: Model) {
    let before = std::mem::replace(&mut host.agent.model, model);
    host.usual = model;
    settings::set("model", &name_to_keep(&model));
    ui.app.sync(&host.agent);
    if before.name() != model.name() {
        let provider = host.accounts.provider(&model);
        let via = if ui.app.names_provider { format!(" via {}", provider.name()) } else { String::new() };
        ui.app.note("model", &format!("Now {}{via}.", short_name(&model)));
    }
}

/// The models by their providers, those with a sign-in first.
fn list_models(names: &[(&str, &str)], there: &[&str], used: &str) -> Vec<Item> {
    let mut models = models();
    models.sort_by_key(|m| !there.contains(&m.provider));
    let item = |m: &Model| {
        let provider = names.iter().find(|name| name.0 == m.provider).map_or(m.provider, |name| name.1);
        let note = if there.contains(&m.provider) { "" } else { "not signed in" };
        Item::new(m.id, price(m), m.name()).current(m.name() == used).under(provider, note)
    };
    models.iter().map(item).collect()
}

fn price(m: &Model) -> String {
    let end = m.retires.map_or_else(String::new, |day| format!("; out of service on {day}"));
    if m.plan {
        return format!("part of your plan{end}");
    }
    if !m.has_price() {
        return format!("price not known here, so its costs are not counted{end}");
    }
    let peak = if m.peak_hours.is_empty() { "" } else { "; twice that at peak hours" };
    let long = m.long_from.map_or_else(String::new, |most| format!("; more with over {} of context", short(most)));
    format!("{} in, {} out{peak}{long}{end}", dollars(m.input), dollars(m.output))
}

pub(super) fn describe_retirement(model: &Model) -> Option<String> {
    Some(format!("{} goes out of service on {}. /model has others.", model.id, model.retires?))
}

/// Looks for new models beside everything else, once a day. Says so if that was the end of the one in use.
pub fn look_for_models(ui: &mut Ui, host: &Host) {
    if old(&home()) {
        let (accounts, model) = (host.accounts.clone(), host.agent.model);
        ui.beside(async move {
            ask_for_models(&accounts).await;
            let now = Model::find(&model.name()).filter(|now| now.retires != model.retires);
            move |app: &mut App<Stdout>| {
                if let Some(text) = now.as_ref().and_then(describe_retirement) {
                    app.notice("model", &text);
                }
            }
        });
    }
}

/// Without the provider where that is clear: version 0.1.0 does not know the longer names, and would take another model.
fn name_to_keep(model: &Model) -> String {
    let is_clear = Model::find(model.id).is_some_and(|found| found.name() == model.name());
    if is_clear { model.id.into() } else { model.name() }
}

/// Without the maker, which gateways put before it.
fn short_name(model: &Model) -> &'static str {
    model.id.rsplit('/').next().unwrap_or(model.id)
}

/// Two models by their short names, and with their providers where those are the same.
pub(super) fn tell_apart(one: &Model, other: &Model) -> (String, String) {
    let same = short_name(one) == short_name(other);
    let name = |m: &Model| if same { format!("{} via {}", short_name(m), m.provider) } else { short_name(m).into() };
    (name(one), name(other))
}

pub(super) fn change_effort(ui: &mut Ui, host: &mut Host, level: &str) {
    let model = &host.agent.model;
    if level.is_empty() {
        let notes = ["for simple tasks", "for most tasks", "thinks longer", "for hard tasks", "slow and expensive"];
        let levels = EFFORTS.iter().zip(notes).filter(|(level, _)| model.efforts.contains(level));
        let now = model.effort(&host.agent.effort);
        let default = |level| if level == model.default_effort { "; the default" } else { "" };
        let items = levels
            .map(|(&level, note)| Item::new(level, format!("{note}{}", default(level)), level).current(level == now));
        return ui.app.show_picker("effort", items.collect(), false, OnPick::RunCommand("/effort"));
    }
    match pick_effort(level, model.efforts) {
        Ok(effort) => {
            let changed = model.effort(&host.agent.effort) != effort;
            let price = price_of_new_effort(model, host.agent.meter().context).filter(|_| changed);
            settings::set("effort", &effort);
            if changed {
                ui.app.note("effort", &format!("Now {effort}."));
            }
            host.agent.effort = effort;
            ui.app.sync(&host.agent);
            if let Some(price) = price {
                ui.app.explain(&price);
            }
        }
        Err(why) => ui.app.notice("effort", &why),
    }
}

/// What a change costs where it makes the cache useless.
fn price_of_new_effort(model: &Model, context: u64) -> Option<String> {
    let (read, write) = model.cache_cost(context);
    let more = if model.has_price() { format!(", about {} more", dollars(write - read)) } else { String::new() };
    (!model.effort_inside && context >= WORTH_A_WORD).then(|| {
        format!(
            "This model reads the effort at the beginning of a conversation, so the cache is probably lost: the next \
             request may pay for all {} tokens again{more}.",
            short(context)
        )
    })
}

/// Signs in. Whoever does that wants to use the provider, so a model of it comes with that.
pub(super) async fn log_in(ui: &mut Ui, host: &mut Host, name: &str) -> io::Result<()> {
    let Some(provider) = find_provider(host, name) else {
        list_providers(ui, host, "/login");
        return Ok(());
    };
    let model = model_there(provider.id(), &host.agent.model);
    if sign_in(ui, host, &*provider, model.as_ref()).await?
        && let Some(model) = model_there(provider.id(), &host.agent.model)
    {
        change_model(ui, host, &model.name()).await?;
    }
    Ok(())
}

/// What to use at a provider in the place of `used`: the same model, or else the one to begin with there.
fn model_there(provider: &str, used: &Model) -> Option<Model> {
    let theirs: Vec<Model> = models().into_iter().filter(|m| m.provider == provider).collect();
    theirs.iter().find(|m| m.id == used.id).or(theirs.first()).copied()
}

pub(super) async fn log_out(ui: &mut Ui, host: &mut Host, name: &str) {
    let Some(provider) = find_provider(host, name) else { return list_providers(ui, host, "/logout") };
    match host.accounts.sign_out(&*provider).await {
        Ok(said) => ui.app.note("sign-in", &format!("{}: {said}", provider.name())),
        Err(why) => ui.app.notice("sign-in", &why),
    }
    see_sign_ins(ui, host);
}

/// Asks for a sign-in, to use `model` with it. Says whether there is one now.
async fn sign_in(ui: &mut Ui, host: &mut Host, provider: &dyn Provider, model: Option<&Model>) -> io::Result<bool> {
    let cancel = host.agent.cancel.clone();
    model.iter().for_each(|model| ui.app.foresee(model, &host.agent.effort));
    ui.app.begin_wait("SIGNING IN");
    let signing_in = async {
        let mut outcome = host.accounts.sign_in(provider, &host.person).await;
        // It may have others than are known here, and this tells whether the sign-in is good.
        if let Some(Ok(said)) = &mut outcome
            && let Err(why) = host.accounts.ask_for_models(provider).await
        {
            *said += &format!("\nIt did not say which models it has: {}", why.text);
        }
        outcome
    };
    let outcome = ui.drive(&mut host.feed, &cancel, signing_in).await?;
    ui.app.withdraw_question();
    ui.app.end_turn(End::Done);
    ui.app.sync(&host.agent);
    let there = see_sign_ins(ui, host);
    match &outcome {
        Some(Ok(said)) => ui.app.note("sign-in", said),
        Some(Err(said)) => ui.app.notice("sign-in", said),
        None => {}
    }
    Ok(there.contains(&provider.id()))
}

/// Looks up who there is a sign-in for. With several of them the status line says which one it is.
pub(super) fn see_sign_ins(ui: &mut Ui, host: &Host) -> Vec<&'static str> {
    let there: Vec<_> = host.accounts.signed_in().iter().map(|p| p.id()).collect();
    ui.app.names_provider = there.len() > 1;
    there
}

fn find_provider(host: &Host, name: &str) -> Option<Arc<dyn Provider>> {
    host.accounts.providers().iter().find(|p| p.id().eq_ignore_ascii_case(name)).cloned()
}

fn list_providers(ui: &mut Ui, host: &Host, command: &'static str) {
    let item = |p: &Arc<dyn Provider>| {
        let source = host.accounts.source(&**p).unwrap_or("not signed in".into());
        Item::new(p.name(), source, p.id()).current(p.id() == host.agent.model.provider)
    };
    let mut items: Vec<Item> = host.accounts.providers().iter().map(item).collect();
    ui.app.show_picker(&command[1..], items.clone(), false, OnPick::RunCommand(command));
    let accounts = host.accounts.clone();
    ui.beside(async move {
        let left = join_all(accounts.providers().iter().map(|p| accounts.balance(&**p))).await;
        for (item, left) in items.iter_mut().zip(left) {
            item.note.extend(left.map(|left| format!("; {left}")));
        }
        move |app: &mut App<Stdout>| {
            app.renew_picker(&command[1..], items);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_stand_under_their_providers_and_those_with_a_sign_in_come_first() {
        let names = [("claude", "Claude"), ("vercel", "Vercel AI Gateway")];
        let used = "vercel:deepseek/deepseek-v4.1-flash-1214";
        let items = list_models(&names, &["vercel"], used);
        assert_eq!(items[0].group, ("Vercel AI Gateway".into(), String::new()));
        assert_eq!(items.iter().filter(|i| i.current).map(|i| &*i.value).collect::<Vec<_>>(), [used]);
        let claude = items.iter().find(|i| i.value == "claude:claude-opus-5-6").unwrap();
        assert_eq!(claude.group, ("Claude".into(), "not signed in".into()));
        // Every provider has one heading, however the models are sorted.
        let mut groups: Vec<_> = items.iter().map(|i| &i.group).collect();
        groups.dedup();
        assert_eq!(groups.len(), groups.iter().collect::<std::collections::HashSet<_>>().len());
    }

    #[test]
    fn a_sign_in_brings_the_same_model_or_the_first_one() {
        let there = |provider, used| model_there(provider, &Model::find(used).unwrap()).map(|m| m.name());
        assert_eq!(there("chatgpt", "deepseek").as_deref(), Some("chatgpt:gpt-6.2-sol"));
        assert_eq!(there("chatgpt", "openai:gpt-6-luna").as_deref(), Some("chatgpt:gpt-6-luna"));
        assert_eq!(there("chatgpt", "chatgpt:astra").as_deref(), Some("chatgpt:gpt-6.3-astra"), "signed in again");
        assert_eq!(there("nobody", "opus"), None);
    }

    #[test]
    fn a_plan_has_no_prices() {
        let find = |name: &str| Model::find(name).unwrap();
        let (plan, paid) = (find("chatgpt:sol"), find("openai:sol"));
        assert_eq!((plan.id, price(&plan)), (paid.id, "part of your plan".into()));
        assert_eq!((name_to_keep(&plan), name_to_keep(&paid)), ("chatgpt:gpt-6.2-sol".into(), "gpt-6.2-sol".into()));
        for model in [plan, paid] {
            assert_eq!(find(&name_to_keep(&model)).provider, model.provider, "the next start pays in the same way");
        }
        let told = |model| price_of_new_effort(&model, 200_000);
        assert!(told(plan).unwrap().ends_with("pay for all 200K tokens again.") && told(paid).is_none());
    }

    #[test]
    fn a_switch_in_the_middle_is_told_with_its_price() {
        let mut loss = Loss { from: models()[0], tokens: 133_200, costs: Some((0.0004, 0.0133)) };
        let text = what_a_switch_costs("gpt-6-luna", &loss);
        assert!(
            text.contains("read all 133.2K tokens again") && text.contains("about $0.013 instead of less than $0.001."),
            "{text}"
        );
        let names = |one: &str, other: &str| tell_apart(&Model::find(one).unwrap(), &Model::find(other).unwrap());
        assert_eq!(names("opus", "vercel:1214"), ("claude-opus-5-6".into(), "deepseek-v4.1-flash-1214".into()));
        assert_eq!(names("opus", "opus").0, "claude-opus-5-6 via claude");
        loss.costs = None;
        assert!(what_a_switch_costs("mine", &loss).contains("tokens again. Better"));
    }
}
