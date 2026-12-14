//! The account CLI is a thin client of the native S2 operations.
use super::s2::*;
mod wizard;
use crate::{error::CliError, invocation::Invocation, table::Flag};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Read},
    process::{Command, Stdio},
};
pub const FLAGS: &[Flag] = &[
    Flag::boolean("json", "print JSON"),
    Flag::boolean("no-login", "skip login"),
    Flag::boolean("no-test", "skip test"),
    Flag::boolean("refresh", "refresh models"),
    Flag::boolean("delete-home", "delete managed home after confirmation"),
    Flag::boolean("delete-key", "delete endpoint key"),
    Flag::valued("home", "<path>", "account home"),
    Flag::valued("orca", "<id>", "retired Orca source"),
    Flag::valued("usage", "<kind>", "usage class"),
    Flag::valued("quota-source", "<source>", "quota source"),
    Flag::valued("weekly-tokens", "<n>", "weekly tokens"),
    Flag::valued("base-url", "<url>", "endpoint URL"),
    Flag::valued("key", "<source>", "key source"),
    Flag::valued("models", "<ids>", "model ids"),
    Flag::valued("context", "<size>", "context size"),
    Flag::valued("output", "<size>", "output size"),
    Flag::valued("cap-usd", "<n>", "weekly spend cap"),
    Flag::valued("model", "<id>", "provider model"),
    Flag::valued("name", "<name>", "provider account name"),
    Flag::valued("allow-paid", "<true|false>", "paid overflow"),
    Flag::valued("target", "<target>", "sign-in terminal"),
];
pub(super) fn endpoint_message(name: &str, r: &Value, added: bool) -> String {
    let state = r
        .get("endpoint")
        .or_else(|| r.get("state").filter(|v| v.is_object()))
        .unwrap_or(r);
    let label = match text(state, "state") {
        "ready" => "Ready",
        "not_working" => "Not working",
        "key_missing" => "Key missing",
        _ => "Not tested",
    };
    let detail = text(state, "detail");
    format!(
        "{label}: opencode#{name}{}{}{}",
        if detail.is_empty() {
            String::new()
        } else {
            format!(" · {detail}")
        },
        if label == "Not working" {
            format!("\nRetry: pacer account test {name}")
        } else {
            String::new()
        },
        if added {
            "\nRouting: added to the end of the default rule. Move it in the app’s Executors screen."
        } else {
            ""
        }
    )
}
pub(super) fn size(value: Option<&str>, fallback: u64) -> Result<u64, CliError> {
    let Some(value) = value else {
        return Ok(fallback);
    };
    let upper = value.to_ascii_uppercase();
    let (n, m) = if let Some(n) = upper.strip_suffix('K') {
        (n, 1000.0)
    } else if let Some(n) = upper.strip_suffix('M') {
        (n, 1000000.0)
    } else {
        (upper.as_str(), 1.0)
    };
    let n = n.parse::<f64>().unwrap_or(0.0) * m;
    if n > 0.0 && n.fract() == 0.0 && n <= 9_007_199_254_740_991.0 {
        Ok(n as u64)
    } else {
        Err(CliError::invalid("model limits must be positive integers"))
    }
}
fn endpoint_flags(inv: &mut Invocation<'_>, name: &str, edit: bool) -> Result<Value, CliError> {
    let mut p = json!({"name":name,"kind":"endpoint","test":!edit && !inv.args.has("no-test")});
    string_flags(
        inv,
        &mut p,
        &[
            ("base-url", "base_url"),
            ("usage", "usage"),
            ("quota-source", "quota_source"),
        ],
    );
    if let Some(key) = inv.args.flag("key") {
        if let Some(var) = key.strip_prefix("env:") {
            p["key_source"] = json!("env");
            p["env_var"] = json!(var);
        } else if key == "none" {
            p["key_source"] = json!("none");
        } else if matches!(key, "file" | "keychain") {
            if io::stdin().is_terminal() {
                return Err(CliError::invalid("pipe the endpoint key on stdin"));
            }
            p["key_source"] = json!(key);
            let mut bytes = Vec::new();
            io::stdin()
                .lock()
                .take(256 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| CliError::invalid(e.to_string()))?;
            if bytes.len() > 256 * 1024 {
                return Err(CliError::invalid("endpoint key input is over 256 KiB"));
            }
            let key = String::from_utf8(bytes)
                .map_err(|_| CliError::invalid("endpoint key is not UTF-8 text"))?;
            let key = match key.strip_suffix('\n') {
                Some(line) => line.strip_suffix('\r').unwrap_or(line).to_owned(),
                None => key,
            };
            if !key.is_empty() {
                inv.secrets.push(key.clone());
            }
            p["key"] = json!(key);
        } else {
            p["key_source"] = json!(key);
        }
    }
    if !edit
        && ["base_url", "key_source", "usage"]
            .iter()
            .any(|k| p.get(k).is_none())
        || !edit && !inv.args.has("models")
    {
        return Err(CliError::invalid(
            "endpoint requires --base-url, --key, --models and --usage",
        ));
    }

    if let Some(models) = inv.args.flag("models") {
        let context = size(inv.args.flag("context"), 128000)?;
        let output = size(inv.args.flag("output"), 16000)?;
        p["models"] = json!(
            models
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|id| json!({"id":id,"context":context,"output":output,"tools":true}))
                .collect::<Vec<_>>()
        );
    }
    if let Some(n) = inv.args.flag("weekly-tokens") {
        p["weekly_tokens"] = json!(size(Some(n), 0)?);
    }
    Ok(p)
}
fn account_list(inv: &mut Invocation<'_>) -> Result<(), CliError> {
    let mut rows = inv.call("account.list", json!({}))?;
    for row in rows.as_array_mut().into_iter().flatten() {
        if let Some(row) = row.as_object_mut() {
            row.remove("signin_command");
        }
    }
    if inv.args.has("json") {
        inv.io.line(&pretty(&rows));
        return Ok(());
    }
    let data = list(&rows)
        .iter()
        .map(|r| {
            let folder = r["folder"]
                .as_str()
                .map(|s| {
                    let home = inv.env.home.to_string_lossy();
                    let s = if s == home {
                        "~".to_owned()
                    } else if let Some(t) = s.strip_prefix(&format!("{home}/")) {
                        format!("~/{t}")
                    } else {
                        s.into()
                    };
                    let chars = s.chars().collect::<Vec<_>>();
                    if chars.len() > 40 {
                        format!(
                            "{}…{}",
                            chars[..19].iter().collect::<String>(),
                            chars[chars.len() - 20..].iter().collect::<String>()
                        )
                    } else {
                        s
                    }
                })
                .unwrap_or_else(|| "—".into());
            let runners = list(&r["runners"])
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let usage = r
                .get("usageState")
                .filter(|s| s.is_object())
                .unwrap_or(&r["usageReading"]);
            let mut shown = if usage["figure"].is_object() {
                format!(
                    "{}: {}%",
                    text(&usage["figure"], "window"),
                    usage["figure"]["usedPct"]
                )
            } else {
                list(&usage["windows"])
                    .iter()
                    .map(|w| {
                        format!(
                            "{}: {}%",
                            text(w, "name"),
                            w["usedPct"]
                                .as_f64()
                                .map(|n| n.to_string())
                                .unwrap_or_else(|| "?".into())
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            if shown.is_empty() {
                shown = text(r, "usage").into();
            }
            if let Some(spend) = spend_copy(r) {
                shown = spend;
            }
            if r["runnable"] == false {
                shown.push_str(" · usage-only: account folder not found");
            }
            if r["allowPaid"] == true {
                shown.push_str(" · paid overflow on");
            }
            vec![
                text(r, "name").into(),
                text(r, "kind").into(),
                text(r, "source").into(),
                folder,
                if runners.is_empty() {
                    "no runners".into()
                } else {
                    runners
                },
                shown,
            ]
        })
        .collect();
    inv.io.line(&table(
        &["ACCOUNT", "KIND", "SOURCE", "FOLDER", "RUNNERS", "USAGE"],
        data,
    ));
    Ok(())
}
fn login(inv: &mut Invocation<'_>, kind: &str, name: &str, folder: &str) -> Result<i32, CliError> {
    let message = if kind == "codex" {
        "Starting codex login."
    } else {
        "Starting Claude; run /login to sign in, then exit to return to pacer."
    };
    // TS prints the login notice before spawning, then returns the accumulated
    // account output (including the notice) after the login exits.
    let account_output = std::mem::take(&mut inv.io.out);
    inv.io.line(message);
    inv.io.flush();
    let mut cmd = Command::new(if kind == "codex" { "codex" } else { "claude" });
    if kind == "codex" {
        cmd.arg("login");
    }
    let code = cmd
        .env_clear()
        .envs(&inv.env.vars)
        .env(
            if kind == "codex" {
                "CODEX_HOME"
            } else {
                "CLAUDE_CONFIG_DIR"
            },
            folder,
        )
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| CliError::invalid(e.to_string()))?
        .code()
        .unwrap_or(1);
    inv.io.out.extend_from_slice(&account_output);
    inv.io.line(message);
    if code != 0 {
        inv.io.error_line(&format!(
            "Login exited {code}; account {name} remains configured."
        ));
    }
    Ok(code)
}
pub fn run(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let pos = inv.args.positionals.clone();
    // Forms whose native effects are absent stay with the core during coexistence. Decide
    // before reading stdin or changing state, so the original command can run intact.

    match pos
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["list"] => {
            check_flags(inv, &["json"])?;
            account_list(inv)?;
        }
        ["add"] => return wizard::account(inv),
        ["add", kind @ ("claude" | "codex"), name] => {
            check_flags(inv, &["home", "no-login", "orca"])?;
            let mut p = json!({"kind":kind,"name":name});
            string_flags(inv, &mut p, &[("home", "home"), ("orca", "orca")]);
            let r = inv.call("account.add", p)?;
            inv.io.line(&format!("Added account {name}."));
            if let Some(d) = r["diff"].as_str() {
                inv.io.line(d);
            }
            if !inv.args.has("no-login") {
                let rows = inv.call("account.list", json!({}))?;
                let folder = list(&rows)
                    .into_iter()
                    .find(|r| r["name"] == *name)
                    .and_then(|r| r["folder"].as_str().map(str::to_owned))
                    .ok_or_else(|| CliError::invalid("account folder not found"))?;
                return login(inv, kind, name, &folder);
            }
        }
        ["add", "endpoint", name] | ["edit", name] => {
            let edit = pos[0] == "edit";
            check_flags(
                inv,
                &[
                    "base-url",
                    "key",
                    "models",
                    "context",
                    "output",
                    "usage",
                    "weekly-tokens",
                    "quota-source",
                    "no-test",
                ],
            )?;
            if inv.args.flags.is_empty() {
                return wizard::endpoint(inv, name, edit);
            }
            let p = endpoint_flags(inv, name, edit)?;
            let r = inv.call(if edit { "account.edit" } else { "account.add" }, p)?;
            inv.io.line(&endpoint_message(name, &r, !edit));
        }
        ["add", "opencode", provider] => {
            check_flags(inv, &["model", "name", "usage", "cap-usd", "no-test"])?;
            let model = match inv.args.flag("model") {
                Some(m) => m.to_owned(),
                None => {
                    let r = inv.call(
                        "executor.setup.models",
                        json!({"provider":provider,"group":"signed_in"}),
                    )?;
                    r["pick"]["id"].as_str().map(str::to_owned).ok_or_else(|| {
                        CliError::invalid(if let Some(note) = r["note"].as_str() {
                            format!("{note} Or pass --model <id>.")
                        } else {
                            format!("no usable model found for {provider}; pass --model <id>")
                        })
                    })?
                }
            };
            let mut p = json!({"kind":"endpoint","source":"opencode","provider":provider,"model":model,"test":!inv.args.has("no-test")});
            string_flags(inv, &mut p, &[("name", "name"), ("usage", "usage")]);
            let cap = inv
                .args
                .flag("cap-usd")
                .map(|n| {
                    n.parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite() && *n > 0.0)
                        .ok_or_else(|| {
                            CliError::invalid(
                                "--cap-usd must be a positive number of dollars, e.g. 10",
                            )
                        })
                })
                .transpose()?;
            if let Some(n) = cap {
                p["cap_usd"] = json!(n);
            }
            let r = inv.call("account.add", p)?;
            let name = text(&r["account"], "name");
            let shown = endpoint_message(name, &r, true).replace(
                &format!("opencode#{name}"),
                &format!(
                    "opencode#{name} ({provider}/{model}){}",
                    cap.map(|n| format!(" · cap ${n}/week")).unwrap_or_default()
                ),
            );
            inv.io.line(&shown);
        }
        ["set", name] => {
            check_flags(inv, &["allow-paid"])?;
            let value = inv.args.flag("allow-paid").ok_or_else(|| {
                CliError::invalid("usage: pacer account set <name> --allow-paid true|false")
            })?;
            let allow = boolean(value, "allow-paid")?;
            if allow {
                let cwd = std::env::current_dir().map_err(|_| {
                    CliError::new(
                        pacer_foundation::api::Code::Internal,
                        "Cannot resolve caller directory",
                    )
                })?;
                if crate::caller_policy::executor_session_by_role(inv.env, &cwd) {
                    return Err(CliError::new(
                        pacer_foundation::api::Code::NotAllowed,
                        "PACER_ROLE=executor: enabling allow_paid can spend paid credits; ask the user to run it outside a delegated task.",
                    ));
                }
            }
            let r = inv.call("account.set", json!({"name":name,"allow_paid":allow}))?;
            inv.io.line(&format!(
                "{name}: allow_paid {} → {}",
                r["previous"], r["allowPaid"]
            ));
            if r["allowPaid"] == true && r["previous"] != true {
                inv.io.line("pacer may now launch this account after its included quota is used up; this can spend paid credits.");
            }
            if let Some(d) = r["diff"].as_str().filter(|d| !d.is_empty()) {
                inv.io.line(d);
            }
        }
        ["signin", name] => {
            check_flags(inv, &["target"])?;
            let mut p = json!({"name":name});
            string_flags(inv, &mut p, &[("target", "target")]);
            let r = inv.call("account.signin", p)?;
            if let Some(command) = r["command"].as_str() {
                inv.io.line(command);
            }
        }
        ["test", name] => {
            check_flags(inv, &[])?;
            let r = inv.call("account.test", json!({"name":name}))?;
            inv.io.line(&endpoint_message(name, &r, false));
        }
        ["models", name] => {
            check_flags(inv, &["refresh"])?;
            let s = strategy(inv)?;
            let a = &s["accounts"][name];
            if !a["connection"].is_object() {
                return Err(CliError::invalid(
                    "a configured endpoint connection is required",
                ));
            }
            let models = &a["connection"]["models"];
            if inv.args.has("refresh") {
                let discovered = inv.call("account.models", json!({"name":name}))?;
                let models = wizard::choose_models(inv, &discovered)?;
                let r = inv.call("account.edit", json!({"name":name,"models":models}))?;
                inv.io.line(&endpoint_message(name, &r, false));
                return Ok(0);
            }
            inv.io.line(&table(
                &["MODEL", "CONTEXT", "OUTPUT"],
                list(models)
                    .iter()
                    .map(|m| {
                        vec![
                            text(m, "id").into(),
                            m["context"].to_string(),
                            m["output"].to_string(),
                        ]
                    })
                    .collect(),
            ));
        }
        ["rm", name] => {
            check_flags(inv, &["delete-home", "delete-key"])?;
            let s = strategy(inv)?;
            let account = &s["accounts"][name];
            if account.is_null() {
                return Err(CliError::invalid(format!("unknown account: {name}")));
            }
            if s["planner"]["account"] == *name
                || s["runners"]
                    .as_object()
                    .is_some_and(|rs| rs.values().any(|r| r["account"] == *name))
            {
                return Err(CliError::invalid(format!("account {name} is in use")));
            }
            if inv.args.has("delete-home") {
                if !io::stdin().is_terminal() {
                    return Err(CliError::invalid("account removal cancelled"));
                }
                let rows = inv.call("account.list", json!({}))?;
                let folder = list(&rows)
                    .into_iter()
                    .find(|r| r["name"] == *name)
                    .and_then(|r| r["folder"].as_str().map(str::to_owned));
                if let Some(folder) = folder
                    && !super::prompt::confirm(inv, &format!("Delete account home {folder}?"))?
                {
                    return Err(CliError::invalid("account removal cancelled"));
                }
            }
            let stored = account["connection"]["key"]
                .as_str()
                .is_some_and(|s| matches!(s, "file" | "keychain"));
            let delete_key = stored
                && (inv.args.has("delete-key")
                    || super::prompt::confirm(
                        inv,
                        &format!("Delete stored key for endpoint {name}?"),
                    )?);
            let r = inv.call(
                "account.remove",
                json!({"name":name,"delete_home":inv.args.has("delete-home"),"delete_key":delete_key}),
            )?;
            inv.io.line(&format!("Removed account {name}."));
            if let Some(d) = r["diff"].as_str() {
                inv.io.line(d);
            }
        }
        _ => {
            return Err(usage(
                inv,
                "list [--json] | add <kind> <name> [options] | models <name> [--refresh] | test <name> | edit <name> | signin <name> | rm <name> [--delete-home] [--delete-key]",
            ));
        }
    }
    Ok(0)
}

// Number.toFixed(2) rounds an exact binary64 midpoint away from zero. Rust's
// decimal formatter uses ties-to-even; integer arithmetic keeps the TS behavior.
fn fixed_two(value: f64) -> String {
    let bits = value.abs().to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1_u64 << 52) - 1);
    let significand = if exponent == 0 {
        fraction
    } else {
        fraction | (1_u64 << 52)
    };
    let shift = if exponent == 0 {
        -1074
    } else {
        exponent - 1023 - 52
    };
    let numerator = u128::from(significand) * 100;
    let cents = if shift >= 0 {
        numerator.checked_shl(shift as u32)
    } else if -shift >= 128 {
        Some(0)
    } else {
        let divisor = 1_u128 << (-shift as u32);
        Some(numerator / divisor + u128::from(numerator % divisor >= divisor / 2))
    };
    match cents {
        Some(cents) if value.abs() < 1e21 => format!(
            "{}{}.{:02}",
            if value < 0.0 { "-" } else { "" },
            cents / 100,
            cents % 100
        ),
        _ => value.to_string(),
    }
}
fn spend_copy(row: &Value) -> Option<String> {
    let spend = row["usageState"]["spend"]["usdWeek"]
        .as_f64()
        .or_else(|| row["usageReading"]["spendUsd"].as_f64())?;
    let shown = format!("${}", fixed_two(spend));
    match row["weeklyUsd"].as_f64().filter(|n| *n != 0.0) {
        Some(cap) => Some(format!(
            "{shown} of ${cap} this week{}",
            if spend >= cap { " · cap reached" } else { "" }
        )),
        None => Some(format!("{shown} this week")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spend_copy_matches_the_typescript_usage_column() {
        assert_eq!(fixed_two(1.125), "1.13");
        assert_eq!(fixed_two(2.675), "2.67");
        assert_eq!(fixed_two(-1.125), "-1.13");
        assert_eq!(spend_copy(&json!({})), None);
        assert_eq!(
            spend_copy(&json!({"usageReading":{"spendUsd":0}})),
            Some("$0.00 this week".into())
        );
        assert_eq!(
            spend_copy(
                &json!({"usageState":{"spend":{"usdWeek":2.25}},"usageReading":{"spendUsd":9},"weeklyUsd":2})
            ),
            Some("$2.25 of $2 this week · cap reached".into())
        );
        assert_eq!(
            spend_copy(&json!({"usageReading":{"spendUsd":1.25},"weeklyUsd":0})),
            Some("$1.25 this week".into())
        );
    }
}
