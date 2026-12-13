//! Plugin management over the service's native process owner.
use super::s2::*;
use crate::{error::CliError, router::Invocation, table::Flag};
use serde_json::{Value, json};
pub const FLAGS: &[Flag] = &[
    Flag::boolean("json", "print JSON"),
    Flag::boolean("yes", "grant capabilities"),
    Flag::valued("values", "<json>", "settings values"),
    Flag::valued("rev", "<n>", "expected revision"),
];
fn call(inv: &mut Invocation<'_>, op: &str, p: Value) -> Result<Value, CliError> {
    if inv.client_for(op)?.kind() == crate::client::Kind::InProcess {
        let mut e = CliError::new(
            pacer_foundation::api::Code::Unavailable,
            "plugin process owner is unavailable",
        )
        .hint("Start pacer serve; plugins run in its native process owner.");
        e.exit = Some(1);
        return Err(e);
    }
    inv.call(op, p).map_err(|mut e| {
        e.exit = Some(1);
        e
    })
}
fn skill_lines(r: &Value) -> String {
    list(&r["skillNotes"])
        .iter()
        .filter_map(Value::as_str)
        .map(|s| {
            format!(
                "\n  skills: {}",
                crate::output::strip_controls(s)
                    .replace(['\n', '\r', '\t'], " ")
                    .replace(['\u{200e}', '\u{200f}'], "")
            )
        })
        .collect()
}
fn joined(r: &Value, key: &str) -> String {
    list(&r[key])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}
pub fn worker(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    if inv.env.core {
        return Err(CliError::pass_to_core());
    }
    // The reduced S2 registry has no bundled child executables. Installed plugins are owned
    // by serve; never start a second registry in a short-lived CLI.
    inv.io.error_line(&format!(
        "pacer: no bundled plugin {}",
        inv.args.pos(0).unwrap_or_default()
    ));
    Ok(1)
}
pub fn run(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let pos = inv.args.positionals.clone();
    let words = pos.iter().map(String::as_str).collect::<Vec<_>>();
    match words.as_slice() {
        ["install" | "update" | "status" | "uninstall", ..] => {
            return Err(CliError::invalid(
                "the Orca panel plugin was retired at cutover (decision 9.2)",
            ));
        }
        ["list"] => {
            check_flags(inv, &["json"])?;
            let r = call(inv, "plugin.list", json!({}))?;
            let plugins = list(&r["plugins"]);
            let out = if inv.args.has("json") {
                pretty(&json!({"plugins":plugins}))
            } else {
                let lines = plugins
                    .iter()
                    .map(|p| {
                        format!(
                            "{:<24} {:<10} {:<12} {:<10} {}{}{}",
                            text(p, "id"),
                            text(p, "version"),
                            text(p, "state"),
                            text(p, "tier"),
                            if p["bundled"] == true {
                                "bundled"
                            } else {
                                "installed"
                            },
                            if list(&p["contributes"]).is_empty() {
                                String::new()
                            } else {
                                format!("  {}", joined(p, "contributes"))
                            },
                            p["error"]
                                .as_str()
                                .map(|e| format!("\n  {e}"))
                                .unwrap_or_default()
                        )
                    })
                    .collect::<Vec<_>>();
                if lines.is_empty() {
                    "no plugins".into()
                } else {
                    lines.join("\n")
                }
            };
            inv.io.line(&out);
        }
        ["enable", id] => {
            check_flags(inv, &["yes"])?;
            let mut r = call(inv, "plugin.enable", json!({"id":id}))?;
            if r["state"] == "needs_grant" {
                if !inv.args.has("yes") {
                    inv.io.error_line(&format!("pacer: {id} not enabled. {id} asks for: {}. It runs as you, with your access, until plugin sandboxing lands. Re-run with --yes to grant.",joined(&r,"needs")));
                    return Ok(1);
                }
                r = call(inv, "plugin.enable", json!({"id":id,"grant":true}))?;
            }
            inv.io.line(&format!(
                "{}: {}{}",
                text(&r, "id"),
                text(&r, "state"),
                skill_lines(&r)
            ));
        }
        [verb @ ("disable" | "remove"), id] => {
            check_flags(inv, &[])?;
            let r = call(inv, &format!("plugin.{verb}"), json!({"id":id}))?;
            inv.io.line(&format!(
                "{}{}",
                if *verb == "remove" {
                    format!("removed {id}")
                } else {
                    format!("{}: {}", text(&r, "id"), text(&r, "state"))
                },
                skill_lines(&r)
            ));
        }
        ["doctor", ..] if words.len() <= 2 => {
            check_flags(inv, &["json"])?;
            let p = words.get(1).map_or(json!({}), |id| json!({"id":id}));
            let r = call(inv, "plugin.doctor", p)?;
            let reports = list(&r["reports"]);
            let out = if inv.args.has("json") {
                pretty(&json!({"reports":reports}))
            } else {
                let lines = reports
                    .iter()
                    .map(|r| {
                        format!(
                            "{:<24} {}  {}  protocol {} (host {})  serves {}  restarts {}{}",
                            text(r, "id"),
                            if r["ok"] == true { "ok" } else { "FAIL" },
                            text(r, "state"),
                            r["protocol"]["plugin"].as_str().unwrap_or("?"),
                            text(&r["protocol"], "host"),
                            if list(&r["served"]).is_empty() {
                                "-".into()
                            } else {
                                joined(r, "served")
                            },
                            r["restarts"],
                            r["error"]
                                .as_str()
                                .map(|e| format!("\n  {e}"))
                                .unwrap_or_default()
                        )
                    })
                    .collect::<Vec<_>>();
                if lines.is_empty() {
                    "no plugins".into()
                } else {
                    lines.join("\n")
                }
            };
            inv.io.line(&out);
            return Ok(if reports.iter().all(|r| r["ok"] == true) {
                0
            } else {
                1
            });
        }
        ["ui", "list"] => {
            check_flags(inv, &["json"])?;
            let r = call(inv, "plugin.ui.list", json!({}))?;
            let out = if inv.args.has("json") {
                pretty(&r)
            } else {
                let lines = list(&r["surfaces"])
                    .iter()
                    .map(|s| {
                        format!(
                            "{:<24} {:<10} {:<20} {}{}",
                            text(s, "plugin"),
                            text(s, "surface"),
                            text(s, "id"),
                            text(s, "title"),
                            if s["visible"] == true {
                                ""
                            } else {
                                "  (hidden)"
                            }
                        )
                    })
                    .collect::<Vec<_>>();
                if lines.is_empty() {
                    "no plugin surfaces".into()
                } else {
                    lines.join("\n")
                }
            };
            inv.io.line(&out);
        }
        ["tools"] => {
            check_flags(inv, &["json"])?;
            let r = call(inv, "plugin.tool.list", json!({}))?;
            // The operation owns the allow-list; derive one entry per contributing plugin.
            let mut ids = std::collections::BTreeMap::new();
            for item in list(&r["tools"]).into_iter().chain(list(&r["commands"])) {
                if let Some(id) = item["plugin"].as_str() {
                    ids.insert(id.to_owned(), item["allowed"] != false);
                }
            }
            let plugins = ids
                .iter()
                .map(|(id, allowed)| json!({"id":id,"allowed":allowed}))
                .collect::<Vec<_>>();
            let out = if inv.args.has("json") {
                pretty(&json!({"plugins":plugins}))
            } else if ids.is_empty() {
                "no plugin has tools or commands".into()
            } else {
                ids.iter()
                    .map(|(id, a)| format!("{id:<24} {}", if *a { "on" } else { "off" }))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            inv.io.line(&out);
        }
        ["tools", id, action @ ("on" | "off")] => {
            check_flags(inv, &[])?;
            call(
                inv,
                "plugin.tool.allow",
                json!({"plugin":id,"allow":*action=="on"}),
            )?;
            inv.io.line(&format!(
                "planner sessions {} use the tools and commands of {id}",
                if *action == "on" { "may" } else { "may not" }
            ));
        }
        ["settings", action @ ("get" | "set"), id] => {
            check_flags(inv, &["values", "rev"])?;
            let current = call(inv, "plugin.settings.get", json!({"plugin":id}))?;
            if *action == "get" {
                inv.io.line(&pretty(&current));
                return Ok(0);
            }
            let raw = inv.args.flag("values").ok_or_else(|| {
                CliError::invalid(
                    "usage: pacer plugin settings set <id> --values '<json object>' [--rev <n>]",
                )
            })?;
            let values: Value = serde_json::from_str(raw)
                .map_err(|_| CliError::invalid("--values is not valid JSON"))?;
            if !values.is_object() {
                return Err(CliError::invalid("--values must be a JSON object"));
            }
            inv.secrets = crate::output::secrets(&values);
            let rev = inv
                .args
                .flag("rev")
                .map(number)
                .transpose()?
                .unwrap_or(current["rev"].clone());
            let r = call(
                inv,
                "plugin.settings.set",
                json!({"plugin":id,"values":values,"expect_rev":rev}),
            )?;
            inv.io
                .line(&format!("saved {id} settings (revision {})", r["rev"]));
        }
        _ => {
            return Err(usage(
                inv,
                "list [--json] | enable <id> [--yes] | disable <id> | remove <id> | doctor [<id>] [--json] | settings get|set <id> | ui list | tools [<id> on|off]",
            ));
        }
    }
    Ok(0)
}
