//! Executor settings, model declarations and user blocks over the native API.
use super::s2::*;
use crate::{error::CliError, invocation::Invocation, table::Flag};
use serde_json::{Value, json};
pub const FLAGS: &[Flag] = &[
    Flag::valued("enabled", "<true|false>", "enable executor"),
    Flag::valued("model", "<m>", "default model or null"),
    Flag::valued("max-tasks", "<n>", "task limit"),
    Flag::valued("rank", "<n>", "routing rank"),
    Flag::valued("for", "<duration>", "block duration"),
    Flag::valued("reason", "<text>", "block reason"),
    Flag::valued("default", "<m>", "default model"),
    Flag {
        repeatable: true,
        ..Flag::valued("allow", "<m>:<tier>", "declare a model")
    },
    Flag {
        repeatable: true,
        ..Flag::valued("remove", "<m>", "remove a declaration")
    },
];
fn iso(v: &Value) -> String {
    v.as_f64()
        .and_then(|s| jiff::Timestamp::from_millisecond((s * 1000.0) as i64).ok())
        .map(|t| format!("{t:.3}"))
        .unwrap_or_else(|| "unblocked".into())
}
fn quota(r: &Value) -> String {
    let until = if r["until"].is_null() {
        "until its next reset".into()
    } else {
        format!("until {}", iso(&r["until"]))
    };
    let id = text(r, "id");
    let account = id
        .split_once('#')
        .map_or(id, |(_, a)| a.split('@').next().unwrap_or(a));
    format!(
        "quota limit reached {until}; paid overflow is off for account {account} (allow_paid: false)"
    )
}
fn row(r: &Value) -> String {
    let id = text(r, "id");
    let reason = text(r, "reason");
    match text(r, "state") {
        "blocked" => format!(
            "{id}: blocked by user until {} · {reason}",
            iso(&r["until"])
        ),
        "broken" => format!("{id}: not working until {} · {reason}", iso(&r["until"])),
        "exhausted" => format!("{id}: {}", quota(r)),
        _ => format!("{id}: ok"),
    }
}
fn models(inv: &mut Invocation<'_>, id: &str) -> Result<(), CliError> {
    check_flags(inv, &["default", "allow", "remove"])?;
    let current = inv.call("runner.models.get", json!({"id":id}))?;
    if inv.args.flags.is_empty() {
        let available = inv.call("executor.models.available", json!({"runner":id}))?;
        let declared = list(&current["models"]);
        let allowed = if declared.is_empty() {
            "Allowed models: none declared; the default model always launches".into()
        } else {
            format!(
                "Allowed models:\n{}",
                declared
                    .iter()
                    .map(|m| format!("  {} ({})", text(m, "id"), text(m, "tier")))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        };
        let found = if available["models"].is_null() {
            format!(
                "unknown{}",
                if text(&available, "note").is_empty() {
                    String::new()
                } else {
                    format!(" ({})", text(&available, "note"))
                }
            )
        } else {
            let ids = list(&available["models"])
                .iter()
                .map(|m| text(m, "id").to_owned())
                .collect::<Vec<_>>()
                .join(", ");
            if ids.is_empty() { "none".into() } else { ids }
        };
        inv.io.line(&format!(
            "{}\nDefault model: {}\n{allowed}\nAvailable models: {found}",
            text(&current, "runner"),
            current["default"].as_str().unwrap_or("(agent default)")
        ));
        let s = strategy(inv)?;
        let runner = &s["runners"][text(&current, "runner")];
        let declarations = list(&runner["models"]);
        if runner["models"].is_array()
            && runner["model"].is_string()
            && !declarations.iter().any(|m| m["id"] == runner["model"])
        {
            inv.io.line(&format!(
                "runners.{}: default model \"{}\" is not in models",
                text(&current, "runner"),
                text(runner, "model")
            ));
        }
        for m in declarations.iter().filter(|m| m["tier"] == "unknown") {
            inv.io.line(&format!(
                "runners.{}: model \"{}\" is unrated (tier unknown)",
                text(&current, "runner"),
                text(m, "id")
            ));
        }
        return Ok(());
    }
    let mut declared = list(&current["models"]);
    let mut default = current["default"].as_str().map(str::to_owned);
    for (key, value) in &inv.args.flags {
        match *key {
            "default" => default = Some(value.clone()),
            "allow" => {
                let (id,tier)=value.rsplit_once(':').filter(|(id,tier)|!id.is_empty()&&["small","medium","frontier","unknown"].contains(tier)).ok_or_else(||CliError::invalid("--allow expects <model>:<tier>, tier one of small, medium, frontier, unknown"))?;
                if let Some(m) = declared.iter_mut().find(|m| m["id"] == id) {
                    m["tier"] = json!(tier);
                } else {
                    declared.push(json!({"id":id,"tier":tier}));
                }
            }
            "remove" => {
                let i = declared
                    .iter()
                    .position(|m| m["id"] == *value)
                    .ok_or_else(|| {
                        CliError::invalid(format!(
                            "{value} is not a declared model for {}",
                            text(&current, "runner")
                        ))
                    })?;
                declared.remove(i);
            }
            _ => {}
        }
    }
    let default = default.ok_or_else(|| {
        CliError::invalid("this executor has no default model; provide --default")
    })?;
    let r=inv.call("runner.models.set",json!({"id":current["runner"],"expectedRevision":current["revision"],"default":default,"models":declared}))?;
    inv.io.line(&format!("{}: updated", text(&r, "runner")));
    warnings(inv, &r);
    Ok(())
}
pub fn run(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let pos = inv.args.positionals.clone();
    match pos
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["list"] => {
            check_flags(inv, &[])?;
            let r = inv.call("runner.list", json!({}))?;
            let out = list(&r).iter().map(row).collect::<Vec<_>>().join("\n");
            if !out.is_empty() {
                inv.io.line(&out);
            }
        }
        ["models", id] => models(inv, id)?,
        ["set", id] => {
            check_flags(inv, &["enabled", "model", "max-tasks", "rank"])?;
            let mut p = json!({"id":id});
            if let Some(v) = inv.args.flag("enabled") {
                p["enabled"] = json!(boolean(v, "enabled")?);
            }
            if let Some(v) = inv.args.flag("model") {
                p["model"] = if v == "null" { Value::Null } else { json!(v) };
            }
            for (flag, key) in [("max-tasks", "max_tasks"), ("rank", "rank")] {
                if let Some(v) = inv.args.flag(flag) {
                    p[key] = number(v)?;
                }
            }
            let r = inv.call("runner.set", p)?;
            inv.io
                .line(&format!("{}: updated", r["id"].as_str().unwrap_or(id)));
            warnings(inv, &r);
        }
        ["block", id] => {
            check_flags(inv, &["for", "reason"])?;
            let mut p = json!({"id":id});
            string_flags(inv, &mut p, &[("for", "for"), ("reason", "reason")]);
            inv.call("runner.block", p)?;
            inv.io.line(&format!("{id}: Blocked by you"));
        }
        ["unblock", id] => {
            check_flags(inv, &[])?;
            let before = inv.call("runner.list", json!({}))?;
            let was = list(&before)
                .iter()
                .any(|r| r["id"] == *id && r["state"] == "blocked");
            inv.call("runner.unblock", json!({"id":id}))?;
            inv.io.line(&format!(
                "{id}: {}",
                if was {
                    "unblocked"
                } else {
                    "was not blocked by you"
                }
            ));
            let after = inv.call("runner.list", json!({}))?;
            if let Some(r) = list(&after)
                .iter()
                .find(|r| r["id"] == *id && r["state"] != "ok")
            {
                inv.io.line(&format!(
                    "{id}: still excluded · {}",
                    if r["state"] == "exhausted" {
                        quota(r)
                    } else {
                        text(r, "reason").into()
                    }
                ));
            }
        }
        _ => {
            return Err(usage(
                inv,
                "set <id> [--enabled true|false] [--model <m>] [--max-tasks <n>] | models <id> [--default <m>] [--allow <m>:<tier>] [--remove <m>] | block <id> [--for <duration>] [--reason <text>] | unblock <id> | list",
            ));
        }
    }
    Ok(0)
}
