//! Synchronous host CLI results over the existing native SSH implementation.
use crate::{
    caller_policy,
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use pacer_foundation::{Ctx, ctx::unix_now};
use serde_json::{Value, json};
use std::io::{IsTerminal, Write};
pub const ARGS: &[Arg] = &[
    Arg::required("action", "list, check, setup or clean"),
    Arg::optional("alias", "host alias"),
];
pub const FLAGS: &[Flag] = &[
    Flag::boolean("json", "print JSON"),
    Flag::valued("repo", "<path>", "local repository"),
];
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}
pub fn host(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let action = inv.args.pos(0).unwrap_or("").to_owned();
    let alias = inv.args.pos(1).unwrap_or("").to_owned();
    if !["list", "check", "setup", "clean"].contains(&action.as_str())
        || (action == "list" && !alias.is_empty())
        || (action != "list" && alias.is_empty())
        || (inv.args.has("repo") && !["check", "setup"].contains(&action.as_str()))
        || (action == "setup" && inv.args.has("json"))
    {
        return Err(CliError::invalid(
            "usage: pacer host list|check|setup|clean [alias] [--repo <path>] [--json]",
        ));
    }
    let cwd = std::env::current_dir().map_err(|e| CliError::invalid(e.to_string()))?;
    let op = match action.as_str() {
        "list" => "host.list",
        "check" => "host.check",
        "setup" => "host.repo.setup",
        _ => "host.clean",
    };
    caller_policy::check(inv.env, op, &serde_json::Map::new(), Some(&cwd)).map_err(
        |mut error| {
            error.exit = Some(2);
            error
        },
    )?;
    let ctx = Ctx::with(
        inv.env.home.clone(),
        inv.env.pacer_home.clone(),
        inv.env.vars.clone(),
        unix_now(),
    );
    let result = match action.as_str() {
        "list" => {
            // Like the TS host command, configured host reads are caller-local.
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| CliError::invalid(e.to_string()))?;
            runtime
                .block_on(pacer_remote::list(&ctx, json!({})))
                .map_err(CliError::from)?
        }
        "check" => {
            pacer_remote::check(&ctx, &alias, inv.args.flag("repo")).map_err(CliError::from)?
        }
        "clean" => pacer_remote::clean(&ctx, &alias, false).map_err(CliError::from)?,
        _ => {
            inv.io.flush();
            let repo = inv
                .args
                .flag("repo")
                .map(str::to_owned)
                .unwrap_or_else(|| cwd.to_string_lossy().into_owned());
            pacer_remote::confirm_setup(&ctx, &alias, &repo, |question| {
                if !std::io::stdin().is_terminal() {
                    println!("{question} [y/N] (confirmation required)");
                    return false;
                }
                print!("{question} [y/N] ");
                let _ = std::io::stdout().flush();
                let mut input = String::new();
                std::io::stdin().read_line(&mut input).is_ok()
                    && ["y", "yes"].contains(&input.trim().to_ascii_lowercase().as_str())
            })
            .map_err(CliError::from)?
        }
    };
    let output = if inv.args.has("json") {
        result.to_string()
    } else {
        match action.as_str() {
            "list" => {
                let rows = result
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|h| {
                        format!(
                            "{}  {}/{} running  {}",
                            text(h, "alias"),
                            h["running"],
                            h["maxTasks"],
                            h["repos"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    })
                    .collect::<Vec<_>>();
                if rows.is_empty() {
                    "no hosts".into()
                } else {
                    rows.join("\n")
                }
            }
            "clean" => {
                let mut rows = result["removed"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|id| format!("{id} removed"))
                    .collect::<Vec<_>>();
                rows.extend(
                    result["kept"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|k| format!("{} kept: {}", text(k, "id"), text(k, "reason"))),
                );
                if rows.is_empty() {
                    "nothing to clean".into()
                } else {
                    rows.join("\n")
                }
            }
            _ => result["checks"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    format!(
                        "{} {}{}",
                        if c["ok"] == true { "ok " } else { "FAIL" },
                        text(c, "name"),
                        if c["ok"] != true && !text(c, "detail").is_empty() {
                            format!(": {}", text(c, "detail"))
                        } else {
                            String::new()
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    };
    inv.io.line(&output);
    Ok(
        if ["check", "setup"].contains(&action.as_str()) && result["ok"] != true {
            1
        } else {
            0
        },
    )
}
