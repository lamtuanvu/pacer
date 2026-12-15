//! `pacer status` and `pacer status --json`. The status line and the session hook stay in the
//! front door (`status --line`, `status --hook`); this handler answers the text report and JSON.
use crate::common::{pretty, service_hint, text};
use crate::{error::CliError, invocation::Invocation, table::Flag};
use serde_json::{Value, json};

pub const FLAGS: &[Flag] = &[
    Flag::boolean("line", "one-line status"),
    Flag::boolean("json", "print the JSON the operation returned"),
    Flag::valued("hook", "<planner>", "session hook output for a planner"),
    Flag::valued(
        "repo",
        "<path-or-key>",
        "list the runners this repository's policy excludes",
    ),
    Flag::valued("width", "<n>", "line width (with --line)"),
    Flag::boolean("no-color", "no colour (with --line)"),
];

const USAGE: &str = "usage: pacer status [--line | --json | --hook <planner>]";

pub fn status(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let json = inv.args.has("json");
    let line = inv.args.has("line");
    let hook = inv.args.has("hook");
    if usize::from(json) + usize::from(line) + usize::from(hook) > 1 {
        inv.io.error_line(&format!(
            "pacer status: give only one of --line, --json, --hook <planner>\n{USAGE}"
        ));
        return Ok(2);
    }
    // The front door answers these before the table; a caller that gets here is the core's.
    if line || hook {
        return Err(CliError::pass_to_core());
    }
    let params = inv
        .args
        .flag("repo")
        .map_or_else(|| json!({}), |repo| json!({"repo": repo}));
    let status = inv.call("routing.status", params).map_err(service_hint)?;
    if json {
        inv.io.line(&pretty(&status, 1));
        return Ok(0);
    }
    let zone = inv.env.vars.get("TZ").filter(|z| !z.is_empty()).cloned();
    let mut lines = vec![pacer_status::render_text::render_text(
        &status,
        zone.as_deref(),
    )];
    let work = inv.call("service.work", json!({}));
    let current = match &work {
        Ok(work) => work["pacer"].as_str().map(str::to_owned),
        Err(_) => None,
    };
    match work {
        Ok(work) => lines.extend(running_work_lines(&work)),
        Err(_) => lines.push("running work: unavailable".into()),
    }
    lines.push(update_line(inv, current.as_deref()));
    inv.io.line(
        &lines
            .into_iter()
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
    );
    Ok(0)
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn safe(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if matches!(u32::from(c), 0..=0x1f | 0x7f..=0x9f) {
                '?'
            } else {
                c
            }
        })
        .collect()
}

fn version(value: &Value) -> String {
    match value.as_str() {
        Some(v) if pacer_update::is_version(v) => v.to_owned(),
        _ => "from an older release".into(),
    }
}

/// `runningWorkLines`: totals, then each task or session still on an older runner or host.
pub(crate) fn running_work_lines(work: &Value) -> Vec<String> {
    let tasks = work["tasks"].as_array().map_or(&[][..], Vec::as_slice);
    let sessions = work["sessions"].as_array().map_or(&[][..], Vec::as_slice);
    if tasks.is_empty() && sessions.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![format!(
        "running work: {}, {}",
        plural(tasks.len(), "task"),
        plural(sessions.len(), "session")
    )];
    for task in tasks.iter().filter(|t| t["older"] == true) {
        lines.push(format!(
            "  task {} on runner {} (older)",
            safe(text(&task["task_id"])),
            version(&task["runner_pacer"])
        ));
    }
    for session in sessions.iter().filter(|s| s["older"] == true) {
        let kind = if session["kind"] == "terminal" {
            "terminal"
        } else {
            "session"
        };
        let reopen = if session["reopen_to_update"] == true {
            "; Reopen to update"
        } else {
            ""
        };
        lines.push(format!(
            "  {kind} {} on host {} (older{reopen})",
            safe(text(&session["id"])),
            version(&session["pacer"])
        ));
    }
    lines
}

/// `updateLine(readUpdateCheck(ctx))`: only the cached result, never a network read.
fn update_line(inv: &Invocation<'_>, running: Option<&str>) -> String {
    let ctx = pacer_foundation::Ctx::from_env();
    if !pacer_update::checks_enabled(&ctx) {
        return String::new();
    }
    let current = running
        .or(option_env!("PACER_BUILD_VERSION"))
        .unwrap_or(env!("CARGO_PKG_VERSION"));
    let Ok(bytes) = std::fs::read(inv.env.pacer_home.join("update-check.json")) else {
        return String::new();
    };
    let Ok(doc) = serde_json::from_slice::<Value>(&bytes) else {
        return String::new();
    };
    let nightly = pacer_update::update_channel_is_nightly(&ctx);
    let channel_ok = match doc.get("channel") {
        None | Some(Value::Null) => !nightly,
        Some(Value::String(c)) => c == if nightly { "nightly" } else { "stable" },
        Some(_) => false,
    };
    let Some(latest) = doc["latest"].as_str().filter(|_| channel_ok) else {
        return String::new();
    };
    if doc["checkedAt"].as_f64().is_none()
        || !pacer_update::is_version(latest)
        || !pacer_update::is_version(current)
        || pacer_update::compare_versions(latest, current) <= 0
    {
        return String::new();
    }
    format!("Update available: pacer {latest} (you have {current}). Run: pacer update")
}

#[cfg(test)]
#[path = "status_tests.rs"]
mod tests;
