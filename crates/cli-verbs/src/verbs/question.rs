//! Structured run question command adapters.
use super::run::{call, terminal_json};
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use serde_json::{Value, json};
pub const ARGS: &[Arg] = super::run::WORDS;
pub const FLAGS: &[Flag] = &[
    Flag::boolean("json", "print JSON"),
    Flag::valued("run", "<id>", "run"),
    Flag::valued("status", "<status>", "question status"),
    Flag::valued("suggested", "<text>", "suggested answer"),
    Flag::valued("reason", "<text>", "escalation reason"),
    Flag::valued("expect-rev", "<n>", "revision"),
];
fn execute(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let p = inv.args.positionals.clone();
    let sub = p.first().map(String::as_str).unwrap_or_default();
    let usage = || {
        CliError::invalid(
            "usage: pacer question escalate <id> --suggested <text> --reason <text> [--expect-rev N] | get <id> | list [--run <id>] [--status open|answered|withdrawn] | convert <task-id> [--json]",
        )
    };
    let (op, mut params) = match sub {
        "convert" if p.len() == 2 => {
            return Err(CliError::new(
                pacer_foundation::api::Code::Unavailable,
                "question.convert_prompt is unavailable: prompt conversion was dropped; use pacer ask to record a question",
            ));
        }
        "get" if p.len() == 2 => ("question.get", json!({"id":p[1]})),
        "list" if p.len() == 1 => {
            let mut p = json!({});
            for k in ["run", "status"] {
                if let Some(v) = inv.args.flag(k).filter(|v| !v.is_empty()) {
                    p[k] = json!(v);
                }
            }
            ("question.list", p)
        }
        "escalate" if p.len() == 2 => {
            let suggested = inv
                .args
                .flag("suggested")
                .filter(|s| !s.is_empty())
                .ok_or_else(usage)?;
            let reason = inv
                .args
                .flag("reason")
                .filter(|s| !s.is_empty())
                .ok_or_else(usage)?;
            (
                "question.escalate",
                json!({"id":p[1],"suggested":suggested,"reason":reason}),
            )
        }
        _ => return Err(usage()),
    };
    if sub == "escalate" {
        params["expect_rev"] = match inv
            .args
            .flag("expect-rev")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
        {
            Some(n) => json!(n),
            None => call(inv, "question.get", json!({"id":p[1]}))?["rev"].clone(),
        };
    }
    let r: Value = call(inv, op, params)?;
    inv.io.line(&terminal_json(&r, inv.args.has("json")));
    Ok(0)
}
pub fn question(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    match execute(inv) {
        Ok(code) => Ok(code),
        Err(e) if e.pass_to_core => Err(e),
        Err(e) => {
            inv.io.error_line(&super::run::text(&e.message));
            Ok(2)
        }
    }
}
