//! The strategy as the assistant reads it: accounts and runners in the order a JavaScript object lists
//! them, and which model a choice of account and runner answers on (`endpointFor`, `runnerModel`).
use super::backends;
use pacer_config::strategy::load_strategy;
use pacer_foundation::{Ctx, api::CoreError};
use pacer_read_model::js::truth;
use serde_json::{Map, Value};

pub(crate) fn array_index(key: &str) -> bool {
    key.parse::<u32>()
        .is_ok_and(|n| n < u32::MAX && n.to_string() == key)
}

/// `Object.entries(map)`: array-index keys ascending, then the rest in insertion order.
pub(crate) fn entries(map: Option<&Value>) -> Vec<(&String, &Value)> {
    let Some(map) = map.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out: Vec<_> = map.iter().filter(|(k, _)| array_index(k)).collect();
    out.sort_by_key(|(k, _)| k.parse::<u32>().unwrap_or(0));
    out.extend(map.iter().filter(|(k, _)| !array_index(k)));
    out
}

/// `loadStrategy`.
pub(crate) fn load(ctx: &Ctx) -> Result<Value, CoreError> {
    Ok(load_strategy(&ctx.pacer_home)?)
}

/// Inserts like a JavaScript object literal: an `undefined` value is dropped.
pub(crate) fn put(out: &mut Map<String, Value>, key: &str, value: Option<&Value>) {
    if let Some(value) = value {
        out.insert(key.into(), value.clone());
    }
}

/// `agentInfo(agent).name` for the agents pacer names; any other id stands for itself.
pub(crate) fn agent_name(agent: &str) -> &str {
    match agent {
        "claude-code" | "claude" => "Claude Code",
        "codex" => "Codex",
        "cursor" => "Cursor",
        "grok" => "Grok Build",
        "agy" | "antigravity" => "Antigravity",
        "byteplus" => "BytePlus",
        "local" => "Local model",
        "opencode" => "OpenCode",
        "gemini" => "Gemini",
        other => other,
    }
}

/// Where the assistant runs, as settings or a save would put it.
pub(crate) struct Place {
    pub account: Option<String>,
    pub backend: String,
    pub runner: Option<String>,
    pub model: Option<String>,
}

/// The account a choice answers on. Its model is what the turn engine resolves again from the same chain.
pub(crate) struct Endpoint {
    pub name: String,
}

fn text(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

/// The settings runner's model, else the first runner of this account that declares one.
pub(crate) fn runner_model<'a>(
    strategy: &'a Value,
    account: &str,
    runner: Option<&str>,
) -> Option<&'a str> {
    if let Some(id) = runner.filter(|r| !r.is_empty())
        && let Some(model) =
            text(strategy["runners"].get(id).and_then(|r| r.get("model"))).filter(|m| !m.is_empty())
    {
        return Some(model);
    }
    entries(strategy.get("runners"))
        .into_iter()
        .filter(|(_, r)| text(r.get("account")) == Some(account))
        .find_map(|(_, r)| text(r.get("model")).filter(|m| !m.is_empty()))
}

/// `endpointFor`: the account a choice runs on and its model, or `None` when the account cannot answer.
pub(crate) fn endpoint_for(ctx: &Ctx, strategy: &Value, place: &Place) -> Option<Endpoint> {
    let name = place.account.as_deref().filter(|a| !a.is_empty())?;
    let account = strategy["accounts"].get(name)?;
    let pick = |ids: [Option<&str>; 4]| ids.into_iter().flatten().next().map(str::to_owned);
    let first_model = text(
        account["connection"]["models"]
            .get(0)
            .and_then(|m| m.get("id")),
    );
    let chain = |place: &Place| {
        pick([
            place.model.as_deref(),
            runner_model(strategy, name, place.runner.as_deref()),
            text(account.get("model")),
            first_model,
        ])
    };
    // The executor backend runs the account through its agent CLI, which holds the connection itself.
    if place.backend == "executor" {
        backends::ask_adapter_for(ctx, account)?;
        return Some(Endpoint {
            name: name.to_owned(),
        });
    }
    if text(account.get("kind")) != Some("endpoint")
        || !account.get("connection").is_some_and(truth)
    {
        return None;
    }
    chain(place).filter(|m| !m.is_empty())?;
    Some(Endpoint {
        name: name.to_owned(),
    })
}

/// Where a `pacer` backend turn runs: the endpoint account, its connection and the model the choice resolves to.
pub(crate) struct PacerEndpoint {
    pub name: String,
    pub model: String,
    /// `connection.api`: `openai-compatible` (the default), `anthropic` or `gemini`.
    pub api: String,
    pub base_url: Option<String>,
    /// `connection.key`: `keychain`, `file`, `none` or `env:<NAME>`.
    pub key: String,
}

/// `endpointFor` for the `pacer` backend, with the connection the turn needs.
pub(crate) fn pacer_endpoint(strategy: &Value, place: &Place) -> Option<PacerEndpoint> {
    let name = place.account.as_deref().filter(|a| !a.is_empty())?;
    let account = strategy["accounts"].get(name)?;
    if text(account.get("kind")) != Some("endpoint")
        || !account.get("connection").is_some_and(truth)
    {
        return None;
    }
    let connection = &account["connection"];
    let model = [
        place.model.as_deref(),
        runner_model(strategy, name, place.runner.as_deref()),
        text(account.get("model")),
        text(connection["models"].get(0).and_then(|m| m.get("id"))),
    ]
    .into_iter()
    .flatten()
    .next()
    .filter(|m| !m.is_empty())?
    .to_owned();
    Some(PacerEndpoint {
        name: name.to_owned(),
        model,
        api: text(connection.get("api"))
            .unwrap_or("openai-compatible")
            .to_owned(),
        base_url: text(connection.get("base_url")).map(str::to_owned),
        key: text(connection.get("key")).unwrap_or("").to_owned(),
    })
}

/// `assistantBackendChoiceLabel`: one account and backend in words.
pub(crate) fn choice_label(account: &str, backend: &str, cli: Option<&str>) -> String {
    if backend != "executor" {
        return format!("{account} · pacer's agent");
    }
    format!("{account} · via {}", agent_name(cli.unwrap_or("opencode")))
}
