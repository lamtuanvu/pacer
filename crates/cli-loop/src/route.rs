//! `pacer route [kind]` and `pacer route --explain`: the executors pacer would use, in order, and
//! why. The default repository is the one in the current directory, when it is registered.
use crate::common::{pretty, service_hint, text, truthy};
use crate::{
    error::CliError,
    invocation::Invocation,
    table::{Arg, Flag},
};
use serde_json::{Value, json};
use std::io::Read;

pub const ARGS: &[Arg] = &[Arg::optional("kind", "the task kind")];
pub const FLAGS: &[Flag] = &[
    Flag::valued("repo", "<path-or-key>", "repository checkout or its key"),
    Flag::valued("difficulty", "<d>", "simple, standard or complex"),
    Flag::boolean("json", "print the JSON the operation returned"),
    Flag::boolean("explain", "explain one routing decision"),
    Flag::valued("kind", "<k>", "the task kind (with --explain)"),
    Flag::valued("goal", "<text>", "the goal to route (with --explain)"),
    Flag::valued(
        "goal-file",
        "<path>",
        "read the goal from a file, or - for input",
    ),
    Flag::valued("executor", "<id>", "the executor you would choose"),
    Flag::valued(
        "via",
        "<delegate|dispatch>",
        "which door the work comes through",
    ),
];

/// The registered repository key of the current directory; reading never registers anything.
fn current_repo_key(inv: &Invocation<'_>) -> Option<String> {
    let cwd = std::env::current_dir().ok()?.canonicalize().ok()?;
    let repo = pacer_repos::registered_repo(&inv.env.pacer_home, cwd.to_str()?)?;
    repo["key"].as_str().map(str::to_owned)
}

pub fn route(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    if inv.args.has("explain") {
        return explain(inv);
    }
    let repo = inv
        .args
        .flag("repo")
        .map(str::to_owned)
        .or_else(|| current_repo_key(inv));
    let mut params = json!({});
    if let Some(kind) = inv.args.pos(0) {
        params["kind"] = json!(kind);
    }
    if let Some(repo) = repo {
        params["repo"] = json!(repo);
    }
    if let Some(difficulty) = inv.args.flag("difficulty") {
        params["difficulty"] = json!(difficulty);
    }
    let result = inv.call("routing.route", params).map_err(service_hint)?;
    if inv.args.has("json") {
        inv.io.line(&pretty(&result, 1));
        return Ok(0);
    }
    inv.io.line(&route_text(&result));
    Ok(0)
}

fn account_of(row: &Value) -> Option<&str> {
    truthy(&row["agent"]).then(|| text(&row["account"]))
}

/// `runnerLabel`: an `opencode` row shows its provider, the rest their display name.
fn runner_label(row: &Value) -> String {
    if row["agent"] == "opencode" && truthy(&row["account"]) {
        pacer_config::strategy::provider_name(text(&row["account"]))
    } else {
        pacer_config::strategy::display_name(text(&row["id"]))
    }
}

/// Rows of one account, with their position in the ranking.
type Group<'a> = (Option<&'a str>, Vec<(usize, &'a Value)>);

/// `renderRoute`: numbered rows, grouped under `Account <name>` when an account has two or more.
fn render_rows(rows: &[Value]) -> Vec<String> {
    let line = |index: usize, row: &Value| {
        format!(
            "{}. {} ({}): {}",
            index + 1,
            text(&row["id"]),
            runner_label(row),
            text(&row["reason"])
        )
    };
    let mut groups: Vec<Group<'_>> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let account = account_of(row);
        match groups.iter_mut().find(|g| g.0 == account) {
            Some(group) => group.1.push((index, row)),
            None => groups.push((account, vec![(index, row)])),
        }
    }
    let grouped = groups
        .iter()
        .any(|(account, rows)| account.is_some_and(|a| !a.is_empty()) && rows.len() >= 2);
    if !grouped {
        return rows.iter().enumerate().map(|(i, r)| line(i, r)).collect();
    }
    let mut out = Vec::new();
    for (account, rows) in &groups {
        if let Some(account) = account.filter(|a| !a.is_empty() && rows.len() >= 2) {
            out.push(format!("Account {account}"));
        }
        out.extend(rows.iter().map(|(i, r)| line(*i, r)));
    }
    out
}

fn route_text(result: &Value) -> String {
    let ranked = result["ranked"].as_array().map_or(&[][..], Vec::as_slice);
    let mut lines = render_rows(ranked);
    if lines.is_empty() {
        lines.push("no executor available".into());
    }
    if truthy(&result["policy"]) {
        lines.insert(
            0,
            format!(
                "Project order · {} · revision {}",
                text(&result["policy"]["repoKey"]),
                js_text(&result["policy"]["rev"])
            ),
        );
    }
    let excluded = result["excluded"].as_array().map_or(&[][..], Vec::as_slice);
    if !excluded.is_empty() {
        let rows: Vec<String> = excluded
            .iter()
            .map(|e| format!("{} ({})", text(&e["id"]), text(&e["reason"])))
            .collect();
        lines.push(format!("excluded: {}", rows.join(", ")));
    }
    lines.join("\n")
}

/// A value as a template string prints it.
fn js_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

fn goal_text(inv: &Invocation<'_>) -> Result<String, CliError> {
    let read = |path: &str| -> Result<String, CliError> {
        let mut out = String::new();
        let done = if path == "-" {
            std::io::stdin().read_to_string(&mut out)
        } else {
            std::fs::File::open(path).and_then(|mut f| f.read_to_string(&mut out))
        };
        done.map(|_| out)
            .map_err(|e| CliError::invalid(format!("cannot read {path}: {e}")))
    };
    let goal = match inv.args.flag("goal-file") {
        Some(path) => read(path)?,
        None => inv.args.flag("goal").unwrap_or_default().to_owned(),
    };
    if goal.trim().is_empty() {
        return Err(CliError::invalid(
            "--explain needs --goal <text> or --goal-file <path>",
        ));
    }
    Ok(goal)
}

fn explain(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let goal = goal_text(inv)?;
    let repo = match inv.args.flag("repo") {
        Some(repo) => repo.to_owned(),
        None => current_repo_key(inv)
            .or_else(|| {
                let cwd = std::env::current_dir().ok()?.canonicalize().ok()?;
                cwd.to_str().map(str::to_owned)
            })
            .unwrap_or_default(),
    };
    let mut params = json!({
        "via": inv.args.flag("via").unwrap_or("delegate"),
        "repo": repo,
        "goal": goal,
    });
    if let Some(kind) = inv.args.flag("kind").or_else(|| inv.args.pos(0)) {
        params["kind"] = json!(kind);
    }
    if let Some(executor) = inv.args.flag("executor") {
        params["executor"] = json!(executor);
    }
    // Any failure exits 2, as the TypeScript command did (the op is a stub until step 15.3).
    let result = inv.call("dispatch.explain", params).map_err(|mut error| {
        error.exit = Some(2);
        service_hint(error)
    })?;
    if inv.args.has("json") {
        inv.io.line(&pretty(&result, 1));
    } else {
        inv.io.line(&explain_text(&result));
    }
    Ok(0)
}

fn explain_text(r: &Value) -> String {
    let mark = |outcome: &Value| match outcome.as_str() {
        Some("pass") => "✓",
        Some("fail") => "✕",
        _ => "!",
    };
    let mut lines = Vec::new();
    lines.push(if truthy(&r["chosen"]) {
        let step = if truthy(&r["step"]) {
            format!(
                " · step {} {}",
                r["step"]["index"].as_f64().unwrap_or(0.0) as i64 + 1,
                text(&r["step"]["id"])
            )
        } else {
            String::new()
        };
        format!(
            "{}: {} ({}){step} · strategy {}",
            if r["outcome"] == "override" {
                "Chosen by you"
            } else {
                "Will go to"
            },
            text(&r["chosen"]["executor"]),
            text(&r["chosen"]["account"]),
            text(&r["strategy"]["name"])
        )
    } else {
        format!("Nothing would run now ({}).", text(&r["outcome"]))
    });
    lines.push(format!(
        "kind: {} ({})",
        r["kind"]["value"].as_str().unwrap_or("unknown"),
        text(&r["kind"]["source"])
    ));
    for reason in r["reasons"].as_array().map_or(&[][..], Vec::as_slice) {
        lines.push(format!(
            "{} {}",
            mark(&reason["outcome"]),
            text(&reason["text"])
        ));
    }
    let fallbacks = r["fallbacks"].as_array().map_or(&[][..], Vec::as_slice);
    if !fallbacks.is_empty() {
        lines.push("If it can't:".into());
        for f in fallbacks {
            let note = if f["state"] == "excluded" {
                format!(" — {}", f["reason"]["text"].as_str().unwrap_or("excluded"))
            } else if truthy(&f["step"]) {
                format!(" (step {})", js_text(&f["step"]))
            } else {
                String::new()
            };
            lines.push(format!("  {}{note}", text(&f["executor"])));
        }
    }
    let planner = &r["planner"];
    lines.push(if planner["state"] == "unknown" {
        format!(
            "Planner: {}",
            if planner["reason"] == "planner_is_executor" {
                "same account as the executor"
            } else {
                "not measured yet"
            }
        )
    } else {
        format!(
            "Planner: about {} tokens",
            js_text(&planner["tokens"]["median"])
        )
    });
    let uncertainty = r["uncertainty"].as_array().map_or(&[][..], Vec::as_slice);
    if !uncertainty.is_empty() {
        lines.push("Could differ:".into());
        lines.extend(
            uncertainty
                .iter()
                .map(|u| format!("  {}", text(&u["text"]))),
        );
    }
    lines.join("\n")
}

#[cfg(test)]
#[path = "route_tests.rs"]
mod tests;
