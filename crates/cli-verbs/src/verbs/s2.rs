//! Shared presentation for the S2 verbs. All state access goes through operations.
use crate::{error::CliError, invocation::Invocation, table::Arg};
use serde_json::{Value, json};

pub const FAMILY_ARGS: &[Arg] = &[Arg {
    name: "command",
    kind: crate::table::Kind::Str,
    required: true,
    variadic: true,
    help: "subcommand and its arguments",
}];
pub fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}
pub fn list(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}
pub fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}
pub fn table(headers: &[&str], rows: Vec<Vec<String>>) -> String {
    let mut rows = rows;
    rows.insert(0, headers.iter().map(|s| (*s).to_owned()).collect());
    let widths: Vec<usize> = (0..headers.len())
        .map(|i| {
            rows.iter()
                .map(|r| r[i].encode_utf16().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    rows.iter()
        .map(|r| {
            r.iter()
                .enumerate()
                .map(|(i, s)| {
                    if i + 1 == r.len() {
                        s.clone()
                    } else {
                        format!(
                            "{s}{}",
                            " ".repeat(widths[i].saturating_sub(s.encode_utf16().count()))
                        )
                    }
                })
                .collect::<Vec<_>>()
                .join("  ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}
pub fn usage(inv: &Invocation<'_>, syntax: &str) -> CliError {
    CliError::invalid(format!("usage: pacer {} {syntax}", inv.verb.path[0]))
}
pub fn check_flags(inv: &Invocation<'_>, allowed: &[&str]) -> Result<(), CliError> {
    if let Some((name, _)) = inv
        .args
        .flags
        .iter()
        .find(|(name, _)| !allowed.contains(name))
    {
        return Err(CliError::invalid(format!("unknown option: --{name}")));
    }
    Ok(())
}
pub fn string_flags(inv: &Invocation<'_>, params: &mut Value, names: &[(&str, &str)]) {
    for (flag, key) in names {
        if let Some(v) = inv.args.flag(flag) {
            params[*key] = json!(v);
        }
    }
}
pub fn number(value: &str) -> Result<Value, CliError> {
    value
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .map(|n| json!(n))
        .ok_or_else(|| CliError::invalid("expected a number"))
}
pub fn boolean(value: &str, flag: &str) -> Result<bool, CliError> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(CliError::invalid(format!("--{flag} must be true or false"))),
    }
}
pub fn warnings(inv: &mut Invocation<'_>, value: &Value) {
    for warning in list(&value["warnings"]) {
        if let Some(w) = warning.as_str() {
            inv.io.line(w);
        }
    }
}
pub fn strategy(inv: &mut Invocation<'_>) -> Result<Value, CliError> {
    let strategies = inv.call("strategy.list", json!({}))?;
    let name = list(&strategies)
        .into_iter()
        .find(|s| s["active"] == true)
        .and_then(|s| s["name"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "default".into());
    let value = inv.call("strategy.show", json!({"name":name}))?;
    pacer_config::strategy::parse_strategy(
        text(&value, "yaml"),
        &inv.env.pacer_home.join("strategy.yaml"),
        &name,
    )
    .map_err(|e| CliError::invalid(e.to_string()))
}
