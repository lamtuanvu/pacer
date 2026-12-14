//! `runner`: configure runners without starting a check task (as the TS CLI does).
use super::s2::*;
use crate::{error::CliError, invocation::Invocation, table::Flag};
use serde_json::json;
pub const FLAGS: &[Flag] = &[
    Flag::boolean("json", "print JSON"),
    Flag::valued("model", "<m>", "model"),
];
pub fn run(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let pos = inv.args.positionals.clone();
    match pos
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["list"] => {
            check_flags(inv, &["json"])?;
            let s = strategy(inv)?;
            let rows = s["runners"]
                .as_object()
                .map(|r| r.values().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            let out = if inv.args.has("json") {
                pretty(&json!(rows))
            } else {
                table(
                    &["RUNNER", "ACCOUNT", "MODEL"],
                    rows.iter()
                        .map(|r| {
                            vec![
                                text(r, "id").into(),
                                text(r, "account").into(),
                                r["model"].as_str().unwrap_or("default model").into(),
                            ]
                        })
                        .collect(),
                )
            };
            inv.io.line(&out);
        }
        [verb @ ("add" | "rm"), id] => {
            check_flags(inv, if *verb == "add" { &["model"] } else { &[] })?;
            let mut p = if *verb == "add" {
                let (agent, account, host) = pacer_config::config_writes::parse_runner_ref(id)
                    .ok_or_else(|| CliError::invalid("invalid runner id"))?;
                let mut p = json!({"agent":agent,"test":false});
                if let Some(account) = account {
                    p["account"] = json!(account);
                }
                if let Some(host) = host {
                    p["host"] = json!(host);
                }
                p
            } else {
                json!({"id":id})
            };
            string_flags(inv, &mut p, &[("model", "model")]);
            let r = inv.call(
                if *verb == "add" {
                    "runner.add"
                } else {
                    "runner.remove"
                },
                p,
            )?;
            let id = r["id"].as_str().unwrap_or(id);
            inv.io.line(&format!(
                "{} runner {id}.",
                if *verb == "add" { "Added" } else { "Removed" }
            ));
            if let Some(diff) = r["diff"].as_str().filter(|s| !s.is_empty()) {
                inv.io.line(diff);
            }
        }
        ["add"] => {
            check_flags(inv, &[])?;
            let id = super::prompt::ask(inv, "Runner (agent#account)", "account/runner setup")?;
            let model = if id.starts_with("opencode#") {
                super::prompt::ask(
                    inv,
                    "Model (provider/model, empty for account default)",
                    "account/runner setup",
                )?
            } else {
                String::new()
            };
            inv.args.positionals.push(id);
            if !model.is_empty() {
                inv.args.flags.push(("model", model));
            }
            return run(inv);
        }
        _ => {
            return Err(usage(
                inv,
                "list [--json] | add <agent#account> [--model <m>] | rm <agent#account>",
            ));
        }
    }
    Ok(0)
}
