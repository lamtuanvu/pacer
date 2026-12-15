//! `pacer limits check` and `pacer limits refresh [account]`.
use crate::common::{js_round, pretty, service_hint, text};
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use serde_json::{Value, json};

pub const ARGS: &[Arg] = &[
    Arg::required("action", "check or refresh"),
    Arg::optional("account", "the account to refresh"),
];
pub const FLAGS: &[Flag] = &[Flag::boolean(
    "json",
    "print the JSON the operation returned",
)];

const USAGE: &str = "usage: pacer limits check [--json] | refresh [account] [--json]";

pub fn limits(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let count = inv.args.positionals.len();
    match inv.args.pos(0) {
        Some("refresh") if count <= 2 => refresh(inv),
        Some("check") if count == 1 => check(inv),
        _ => {
            inv.io.error_line(USAGE);
            Ok(2)
        }
    }
}

fn refresh(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let params = match inv.args.pos(1) {
        Some(account) => json!({"account": account}),
        None => json!({}),
    };
    // A refresh that fails exits 1, as it did.
    let result = inv.call("limits.refresh", params).map_err(|mut error| {
        error.exit = Some(1);
        service_hint(error)
    })?;
    if inv.args.has("json") {
        inv.io.line(&pretty(&result, 2));
        return Ok(0);
    }
    let rows = result["accounts"].as_array().map_or(&[][..], Vec::as_slice);
    let lines: Vec<String> = rows
        .iter()
        .map(|row| {
            let error = text(&row["error"]);
            format!(
                "{}: {}{}",
                text(&row["account"]),
                text(&row["outcome"]),
                if error.is_empty() {
                    String::new()
                } else {
                    format!(" · {error}")
                }
            )
        })
        .collect();
    inv.io.line(&lines.join("\n"));
    Ok(0)
}

fn age(seconds: &Value) -> String {
    let Some(s) = seconds.as_f64() else {
        return "never".into();
    };
    if s < 3600.0 {
        format!("{}m ago", js_round(s / 60.0))
    } else if s < 86400.0 {
        format!("{}h ago", js_round(s / 3600.0))
    } else {
        format!("{}d ago", js_round(s / 86400.0))
    }
}

/// One account's lines: the row, then its error or hint.
fn account_lines(row: &Value) -> Vec<String> {
    let source = row["source"].as_str().unwrap_or("no data");
    let used = row["usedPct"]
        .as_f64()
        .map_or(String::new(), |p| format!(" {}%", js_round(p)));
    let window = row["window"]
        .as_str()
        .filter(|w| !w.is_empty())
        .map_or(String::new(), |w| format!(" {w}"));
    let mut lines = vec![format!(
        "{} ({}) · {source} · {}{} · {}{used}{window}",
        text(&row["account"]),
        text(&row["kind"]),
        age(&row["ageS"]),
        if row["stale"] == true {
            " · stale"
        } else {
            ""
        },
        text(&row["verdict"]),
    )];
    let note = match (&row["error"], &row["hint"]) {
        (Value::String(e), _) if !e.is_empty() => Some(e.as_str()),
        (Value::Null, Value::String(h)) if !h.is_empty() => Some(h.as_str()),
        _ => None,
    };
    if let Some(note) = note {
        lines.push(format!("  {note}"));
    }
    lines
}

fn check(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let rows = inv.call("limits.check", json!({})).map_err(service_hint)?;
    if inv.args.has("json") {
        inv.io.line(&pretty(&rows, 1));
        return Ok(0);
    }
    let lines: Vec<String> = rows
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .flat_map(account_lines)
        .collect();
    inv.io.line(&if lines.is_empty() {
        "no accounts".to_owned()
    } else {
        lines.join("\n")
    });
    Ok(0)
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
