//! `pacer config get [key] [--json] | set <key> <value> | migrate`.
//!
//! `get` and `set` call `config.get` and `config.set` and print what the TypeScript CLI printed.
//! `migrate` checks the strategy: the current schema has nothing to change; the legacy
//! `providers:` schema is refused and never converted (R7a), which `docs/testing/s1-divergences.md`
//! records.
use crate::common::{pretty, service_hint, stringify, text};
use crate::lifecycle::gate;
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use pacer_config::settings::CONFIG_KEYS;
use pacer_config::strategy::{StrategyError, load_strategy};
use pacer_foundation::api::Code;
use serde_json::{Map, Value, json};

pub const ARGS: &[Arg] = &[
    Arg::optional("action", "get, set or migrate"),
    Arg::optional("key", "the setting"),
    Arg::optional("value", "the new value"),
];
pub const FLAGS: &[Flag] = &[Flag::boolean(
    "json",
    "print the JSON the operation returned (get)",
)];

const USAGE: &str = "usage: pacer config get [key] [--json] | set <key> <value> | migrate";

pub fn config(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let count = inv.args.positionals.len();
    let action = inv.args.pos(0).unwrap_or_default().to_owned();
    if inv.args.has("json") && action != "get" {
        return Err(CliError::invalid("unknown option or missing value: --json"));
    }
    match action.as_str() {
        "get" if count <= 2 => get(inv),
        "set" if count == 3 => set(inv),
        "migrate" if count == 1 => migrate(inv),
        _ => Err(CliError::invalid(USAGE)),
    }
}

fn entry_line(key: &str, entry: &Value) -> String {
    format!(
        "{key}: {} ({})",
        stringify(&entry["value"], None),
        text(&entry["source"])
    )
}

fn get(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let result = inv.call("config.get", json!({})).map_err(service_hint)?;
    let keys = &result["keys"];
    let json_out = inv.args.has("json");
    let text_out = if let Some(key) = inv.args.pos(1) {
        let Some(entry) = keys.get(key) else {
            return Err(CliError::invalid(format!("unknown config key: {key}")));
        };
        if json_out {
            pretty(entry, 2)
        } else {
            entry_line(key, entry)
        }
    } else if json_out {
        pretty(keys, 2)
    } else {
        keys.as_object()
            .into_iter()
            .flatten()
            .map(|(key, entry)| entry_line(key, entry))
            .collect::<Vec<_>>()
            .join("\n")
    };
    inv.io.line(&text_out);
    Ok(0)
}

/// The lines `config set` prints: the change, its diff, the notes the operation keeps, the undo.
pub(crate) fn set_lines(result: &Value) -> String {
    let mut lines = vec![format!(
        "{}: {} → {}",
        text(&result["key"]),
        stringify(&result["previous"], None),
        stringify(&result["value"], None)
    )];
    for field in ["diff", "hint", "warning"] {
        if let Some(line) = result[field].as_str().filter(|s| !s.is_empty()) {
            lines.push(line.to_owned());
        }
    }
    lines.push(format!("Undo: {}", text(&result["undo"])));
    lines.join("\n")
}

fn set(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let key = inv.args.pos(1).unwrap_or_default().to_owned();
    if !CONFIG_KEYS.contains(&key.as_str()) {
        return Err(CliError::invalid(format!("unknown config key: {key}")));
    }
    let mut params = Map::new();
    params.insert("key".into(), json!(key));
    params.insert("value".into(), json!(inv.args.pos(2).unwrap_or_default()));
    params.insert("integrations".into(), json!("install"));
    gate(inv, "config.set", &params)?;
    let result = inv
        .call("config.set", Value::Object(params))
        .map_err(service_hint)?;
    inv.io.line(&set_lines(&result));
    Ok(0)
}

fn migrate(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    match load_strategy(&inv.env.pacer_home) {
        Ok(_) => {
            inv.io
                .line("Strategy already uses accounts and runners; nothing changed.");
            Ok(0)
        }
        Err(error) => {
            let mut out = CliError::new(Code::InvalidInput, error.to_string());
            if let Some(hint) = error.hint() {
                out = out.hint(hint);
            }
            if matches!(error, StrategyError::Io(_) | StrategyError::Other(_)) {
                out.code = Code::Internal;
            }
            Err(out)
        }
    }
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
