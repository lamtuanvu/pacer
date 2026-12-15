//! `pacer report` (the executor's outcome report) and `pacer report-limit`.
//!
//! `report` proves itself with the run directory and the report token, or, for a person, with
//! `--task`; it writes the attempt's report files and needs no service, as before. `report-limit`
//! calls `limits.report`.
use crate::common::{service_hint, stringify, text};
use crate::lifecycle::gate;
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use pacer_foundation::api::Code;
use pacer_session_host::report_dest::report_destination;
use pacer_sessions::reports::{write_held_report, write_report};
use serde_json::{Map, json};

pub const REPORT_ARGS: &[Arg] = &[Arg::optional("task-id", "the task (or give --task)")];
pub const REPORT_FLAGS: &[Flag] = &[
    Flag::valued("task", "<task-id>", "the task, from a person's own CLI"),
    Flag::valued("outcome", "done|failed|needs-input|running", "the outcome"),
    Flag::valued("status", "done|failed|needs-input|running", "the outcome"),
    Flag::valued("summary", "<text>", "what happened"),
];
const REPORT_USAGE: &str =
    "usage: pacer report [task-id] --status done|failed|needs-input|running --summary <text>";

pub const LIMIT_ARGS: &[Arg] = &[Arg::required("provider", "the executor or account")];
pub const LIMIT_FLAGS: &[Flag] = &[Flag::valued(
    "until",
    "<unix-seconds>",
    "when the limit ends (default: the provider's cooldown)",
)];

pub fn report(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let task = inv.args.flag("task").map(str::to_owned);
    let positional = inv.args.pos(0).map(str::to_owned);
    if task.is_some() && positional.is_some() {
        return Err(CliError::invalid(REPORT_USAGE));
    }
    let status = inv
        .args
        .flag("outcome")
        .or_else(|| inv.args.flag("status"))
        .unwrap_or_default()
        .to_owned();
    let summary = inv.args.flag("summary").unwrap_or_default().to_owned();
    let destination = report_destination(
        &inv.env.vars,
        &inv.env.pacer_home,
        task.as_deref().or(positional.as_deref()),
        task.is_some(),
    )
    .map_err(|e| CliError::new(Code::NotAllowed, e))?;
    write_report(
        &destination.dir,
        &status,
        &summary,
        Some(destination.source),
    )
    .map_err(|e| CliError::new(Code::InvalidInput, e.to_string()))?;
    // The explicit completion keeps its own record: hooks rewrite the live status file.
    if status == "done" || status == "failed" {
        write_held_report(&destination.dir, &status, &summary, destination.attempt)
            .map_err(|e| CliError::new(Code::Internal, e.to_string()))?;
    }
    if let Some(note) = &destination.note {
        inv.io.error_line(note);
    }
    inv.io.line(&format!("Reported {status}"));
    Ok(0)
}

/// `Number(text)` for the spellings a person types: decimal, `Infinity`, and `0x`/`0o`/`0b`.
pub(crate) fn js_number(raw: &str) -> f64 {
    let t = raw.trim();
    if t.is_empty() {
        return 0.0;
    }
    let radix =
        |digits: &str, base| u64::from_str_radix(digits, base).map_or(f64::NAN, |n| n as f64);
    match t.get(..2) {
        Some("0x" | "0X") => return radix(&t[2..], 16),
        Some("0o" | "0O") => return radix(&t[2..], 8),
        Some("0b" | "0B") => return radix(&t[2..], 2),
        _ => {}
    }
    match t {
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ if t
            .chars()
            .any(|c| c.is_ascii_alphabetic() && c != 'e' && c != 'E') =>
        {
            f64::NAN
        }
        _ => t.parse().unwrap_or(f64::NAN),
    }
}

pub fn report_limit(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let provider = inv.args.pos(0).unwrap_or_default().to_owned();
    let mut params = Map::new();
    params.insert("provider".into(), json!(provider));
    if let Some(raw) = inv.args.flag("until") {
        let until = js_number(raw);
        if !until.is_finite() {
            return Err(CliError::invalid("until must be unix seconds"));
        }
        params.insert("until".into(), json!(until));
    }
    gate(inv, "limits.report", &params)?;
    let result = inv
        .call("limits.report", serde_json::Value::Object(params))
        .map_err(service_hint)?;
    inv.io.line(&format!(
        "{} exhausted until {}",
        text(&result["provider"]),
        stringify(&result["exhaustedUntil"], None)
    ));
    Ok(0)
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
