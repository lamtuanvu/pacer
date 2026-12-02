//! Status and session-start rendering, ported from `src/render/text.ts`,
//! `src/render/line.ts` (view-model helpers) and the `renderHook` session-start
//! output of `src/commands/status.ts`.
//!
//! All functions are pure: they take a parsed `routing.status` `serde_json::Value`
//! and produce bytes. They never touch the task store or the filesystem; the CLI
//! supplies the running-work rows it gathered.

use serde_json::{Value, json};
use std::fmt::Write as _;

/// Session-start output for an OFF policy.
pub const OFF: &str =
    "pacer delegation policy is OFF for this session (PACER=off). Do the work directly.";

/// `src/render/text.ts` `modeGuidance`.
pub fn mode_guidance(mode: &str, p: &str) -> String {
    match mode {
        "strict" => format!(
            "{p} is AHEAD of its weekly pace. Delegate ALL implementation, test runs, refactors, searches and bulk edits to executors. {p} only plans, decides and reviews; keep turns short."
        ),
        "normal" => format!(
            "{p} is on pace. Delegate execution (multi-file edits, test/fix loops, boilerplate, migrations). {p} may do tiny edits (about 20 lines, one file) itself."
        ),
        "relaxed" => format!(
            "{p} is BEHIND pace or its window resets soon with quota unused. {p} may do small and medium edits itself; still delegate bulk or mechanical work."
        ),
        "emergency" => format!(
            "{p}'s quota is EXHAUSTED or nearly so. Delegate everything possible; keep {p} to one-line decisions."
        ),
        _ => String::new(),
    }
}

/// `src/view-model/words.ts` `policyWords`.
pub fn policy_words(policy: Option<&Value>) -> String {
    match policy.filter(|p| p.is_object()) {
        None => "policy: unknown".to_string(),
        Some(p) => {
            if p.get("mode").and_then(Value::as_str) == Some("closed") {
                let plugins = p.get("plugins").and_then(Value::as_u64).unwrap_or(0);
                format!(
                    "policy: closed ({plugins} {})",
                    if plugins == 1 { "plugin" } else { "plugins" }
                )
            } else {
                "policy: open".to_string()
            }
        }
    }
}

/// `src/view-model/eligibility.ts` `eligibilityPresentation`.
pub fn eligibility_presentation(decision: Option<&Value>, now: f64) -> (String, String, Option<String>) {
    let Some(d) = decision.filter(|d| d.is_object()) else {
        // (label, detail, age)
        return (
            "Eligibility unknown".into(),
            "No execution decision is available".into(),
            None,
        );
    };
    let evidence_age_s = d.get("evidenceAgeS").and_then(Value::as_f64);
    let evaluated_at = d.get("evaluatedAt").and_then(Value::as_f64).unwrap_or(now);
    let age_s = evidence_age_s.map(|a| {
        let raw = a + now - evaluated_at;
        if raw < 0.0 { 0.0 } else { raw }
    });
    let age = age_s.map(|age_s| {
        if age_s >= 172800.0 {
            format!("observed {}d ago", (age_s / 86400.0).floor())
        } else if age_s < 60.0 {
            format!("observed {}s ago", age_s.floor())
        } else if age_s < 3600.0 {
            format!("observed {}m ago", (age_s / 60.0).floor())
        } else {
            format!("observed {}h ago", (age_s / 3600.0).floor())
        }
    });
    let reasons = d
        .get("reasons")
        .and_then(Value::as_array)
        .map(|rs| {
            rs.iter()
                .map(|r| {
                    r.get("code")
                        .and_then(Value::as_str)
                        .map(eligibility_reason)
                        .unwrap_or_else(|| "Execution evidence needs attention".into())
                })
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    match d.get("state").and_then(Value::as_str) {
        Some("ineligible") => ("Unavailable".into(), reasons, age),
        Some("uncertain") => ("Uncertain fallback".into(), reasons, age),
        _ => {
            let detail = if d.get("budget").and_then(Value::as_str) == Some("exhausted") {
                "Paid execution allowed"
            } else {
                "Execution permitted"
            };
            ("Eligible".into(), detail.into(), age)
        }
    }
}

fn eligibility_reason(code: &str) -> String {
    const REASONS: &[(&str, &str)] = &[
        ("budget_exhausted", "Budget exhausted; paid overflow is off (allow_paid: false)"),
        ("budget_missing", "No budget observation is available"),
        ("budget_expired_or_unknown", "Budget evidence has expired or is incomplete"),
        ("evidence_conflicting", "Current observations disagree"),
        ("evidence_missing", "Execution evidence is missing"),
        ("availability_unknown", "Executor availability is not confirmed"),
        ("subscription_missing", "No active subscription"),
        ("subscription_failed", "Subscription is unavailable"),
        ("subscription_response_invalid", "Subscription status could not be read"),
        ("authentication_failed", "Sign-in is required"),
        ("refresh_failed", "Could not refresh execution evidence"),
        ("disabled", "Disabled"),
        ("not_installed", "Not installed"),
        ("signed_out", "Sign-in is required"),
        ("blocked", "Blocked by you"),
        ("broken", "Executor is not working"),
        ("unavailable", "Executor is unavailable"),
        ("planner", "Reserved for planning"),
        ("not_configured", "Not configured"),
        ("quota_failure", "The executor reported a quota limit"),
    ];
    REASONS
        .iter()
        .find(|(k, _)| *k == code)
        .map(|(_, v)| v.to_string())
        .unwrap_or_else(|| "Execution evidence needs attention".to_string())
}

/// `src/core/pause.ts` `pauseTime` + `pauseLine`.
fn pause_line(state: &Value) -> String {
    let until = state.get("until").and_then(Value::as_f64);
    match until {
        None => "resumed".to_string(),
        Some(_) => format!(
            "Delegation paused until {} — do the work yourself or wait.",
            pause_time(state)
        ),
    }
}

fn pause_time(state: &Value) -> String {
    let Some(until) = state.get("until").and_then(Value::as_f64) else {
        return "resumed".into();
    };
    let secs = until as i64;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let hh = (rem / 3600) % 24;
    let mm = (rem / 60) % 60;
    let mut prefix = String::new();
    if days > 0 {
        let _ = write!(prefix, "{days}d ");
    }
    format!("{prefix}{hh:02}:{mm:02}")
}

/// `src/render/accounts.ts` `names` / `providerName`.
fn provider_name(id: &str) -> String {
    const NAMES: &[(&str, &str)] = &[
        ("claude-code", "Claude"),
        ("codex", "Codex"),
        ("cursor", "Cursor"),
        ("agy", "Antigravity"),
        ("byteplus", "BytePlus"),
        ("local", "Local"),
        ("opencode", "OpenCode"),
    ];
    if let Some((_, name)) = NAMES.iter().find(|(k, _)| *k == id) {
        return name.to_string();
    }
    let mut chars = id.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() => {
            let first = first.to_uppercase().collect::<String>();
            format!("{first}{}", chars.collect::<String>())
        }
        _ => id.to_string(),
    }
}

/// `parseRunnerId` (subset): agent, optional `#account`, optional `@host`.
fn parse_runner_id(id: &str) -> Option<(String, Option<String>, Option<String>)> {
    let (agent, rest) = {
        let mut split = id.splitn(2, '#');
        (split.next()?.to_string(), split.next())
    };
    let agent = if agent.is_empty() { return None } else { agent };
    if !agent.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || !agent.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b.is_ascii_digit()) {
        return None;
    }
    let (account, host) = match rest {
        None => (None, None),
        Some(r) => {
            let mut s = r.splitn(2, '@');
            (Some(s.next()?.to_string()), s.next().map(String::from))
        }
    };
    Some((agent, account, host))
}

/// `src/render/accounts.ts` `displayName`.
fn display_name(id: &str) -> String {
    let Some((runner_agent, account, _host)) = parse_runner_id(id) else {
        return provider_name(id);
    };
    match account {
        None => provider_name(&runner_agent),
        Some(account) if runner_agent == "opencode" => provider_name(&account),
        Some(account) => {
            let agent_label = if runner_agent == "claude-code" {
                "Claude Code".to_string()
            } else {
                provider_name(&runner_agent)
            };
            format!("{agent_label} ({account})")
        }
    }
}

/// `src/render/accounts.ts` `runnerLabel`.
fn runner_label(p: &Value) -> String {
    let agent = p.get("agent").and_then(Value::as_str).unwrap_or("");
    if agent == "opencode" {
        if let Some(account) = p.get("account").and_then(Value::as_str) {
            return provider_name(account);
        }
    }
    let id = p.get("id").and_then(Value::as_str).unwrap_or("");
    display_name(id)
}

/// `src/render/text.ts` `fmtWindow` for a window entry in a provider's usage.
fn fmt_window(w: &Value) -> String {
    let name = w.get("name").and_then(Value::as_str).unwrap_or("");
    let used_pct = w.get("usedPct").and_then(Value::as_f64);
    let Some(used_pct) = used_pct else {
        return format!("{name} ?");
    };
    let mut s = format!("{name} {:.0}%", used_pct);
    if let Some(pace) = w.get("pace").and_then(Value::as_f64) {
        let hours = w.get("activeHoursLeft").and_then(Value::as_f64).unwrap_or(0.0);
        let _ = write!(s, " (pace {:.0}%, {:.0} active-h left)", pace, hours);
    }
    if w.get("rolled").and_then(Value::as_bool).unwrap_or(false) {
        s.push_str(" [reset since last reading]");
    }
    if let Some(verdict) = w.get("verdict").and_then(Value::as_str) {
        let _ = write!(s, " {verdict}");
    }
    s
}

/// `src/render/accounts.ts` `accountGroups`: first-seen account order, stable
/// runner order within each account.
fn account_groups<'v>(rows: &'v [Value]) -> Vec<(Option<String>, Vec<&'v Value>)> {
    let mut groups: Vec<(Option<String>, Vec<&'v Value>)> = Vec::new();
    for row in rows {
        let agent = row.get("agent").and_then(Value::as_str);
        let account = if agent.is_some() {
            row.get("account").and_then(Value::as_str).map(String::from)
        } else {
            None
        };
        if let Some(pos) = groups.iter().position(|(a, _)| *a == account) {
            groups[pos].1.push(row);
        } else {
            groups.push((account, vec![row]));
        }
    }
    groups
}

/// `src/render/text.ts` `renderText` — the `pacer status` body.
pub fn render_text(st: &Value, policy: Option<&Value>) -> String {
    let providers = st
        .get("providers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let generated_at = st.get("generatedAt").and_then(Value::as_f64).unwrap_or(0.0);
    let now = generated_at;
    let mut lines: Vec<String> = Vec::new();
    for group in account_groups(&providers) {
        if let Some(account) = group.0 {
            lines.push(format!("Account {account}"));
        }
        for p in group.1 {
            let name = runner_label(p);
            let windows = p
                .get("windows")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let record = p.get("usageState").filter(|u| u.is_object());
            let usage_windows: Vec<Value> = record
                .and_then(|r| r.get("windows").and_then(Value::as_array).cloned())
                .unwrap_or_else(|| windows.clone());
            if let Some(eligibility) = p.get("eligibility") {
                let (label, detail, age) = eligibility_presentation(Some(eligibility), now);
                let mut l = format!("- {name}: {label} · {detail}");
                if let Some(age) = age {
                    let _ = write!(l, " · {age}");
                }
                if !usage_windows.is_empty() {
                    let _ = write!(l, " · {}", windows_line(&usage_windows, true));
                }
                lines.push(l);
                continue;
            }
            if p.get("agent").is_some() {
                if let Some(reason) = p.get("unavailableReason").and_then(Value::as_str) {
                    let mut l = format!("- {name}: usage-only · {reason}");
                    if !usage_windows.is_empty() {
                        let _ = write!(l, " · {}", windows_line(&usage_windows, false));
                    }
                    lines.push(l);
                    continue;
                }
            }
            if let Some(reason) = p.get("brokenReason").and_then(Value::as_str) {
                lines.push(format!("- {name}: Not working · {reason}"));
                continue;
            }
            if p.get("blockedReason").is_some() {
                lines.push(format!("- {name}: Blocked by you"));
                continue;
            }
            if p.get("usage").and_then(Value::as_str) == Some("unmetered") {
                lines.push(format!("- {name}: local, unmetered OK"));
                continue;
            }
            if usage_windows.is_empty() {
                let err = p.get("error").and_then(Value::as_str).unwrap_or("no data");
                lines.push(format!("- {name}: unavailable ({err})"));
                continue;
            }
            let stale = record
                .map(|r| r.get("freshness").and_then(Value::as_str) == Some("historical"))
                .or_else(|| p.get("stale").and_then(Value::as_bool))
                .unwrap_or(false);
            let mut l = format!("- {name}: {}", windows_line(&usage_windows, true));
            if stale {
                l.push_str(" [stale]");
            }
            lines.push(l);
        }
    }
    let planner_id = st.get("planner").and_then(Value::as_str).unwrap_or("");
    let planner = runner_label(&json!({ "id": planner_id }));
    if let Some(paused) = st.get("paused") {
        if paused.is_object() {
            lines.push(pause_line(paused));
        }
    }
    let provider = st
        .get("providers")
        .and_then(Value::as_array)
        .and_then(|ps| ps.iter().find(|p| p.get("id").and_then(Value::as_str) == Some(planner_id)));
    let guidance = match provider {
        Some(p) if p.get("verdict").and_then(Value::as_str) != Some("UNKNOWN") => {
            mode_guidance(st.get("mode").and_then(Value::as_str).unwrap_or("normal"), &planner)
        }
        _ => {
            let mut msg = format!("{planner} usage not measured yet");
            let use_msg = planner_id == "claude-code"
                || provider
                    .and_then(|p| p.get("agent").and_then(Value::as_str))
                    == Some("claude-code");
            if use_msg {
                msg.push_str(" (waiting for the first status-line update)");
            }
            msg.push('.');
            if st
                .get("executors")
                .and_then(|e| e.get("ranked"))
                .and_then(Value::as_array)
                .map(|a| !a.is_empty())
                .unwrap_or(false)
            {
                msg.push_str(" Delegate substantial execution work.");
            }
            msg
        }
    };
    lines.push(policy_words(policy.or_else(|| st.get("policy"))));
    lines.push(format!(
        "Mode: {} - {guidance}",
        st.get("mode").and_then(Value::as_str).unwrap_or("normal").to_uppercase()
    ));
    let ex = st.get("executors").cloned().unwrap_or_else(|| json!({}));
    let excluded: Vec<String> = ex
        .get("excluded")
        .and_then(Value::as_array)
        .map(|es| {
            es.iter()
                .filter(|e| e.get("reason").and_then(Value::as_str) != Some("planner"))
                .map(|e| {
                    let id = e.get("id").and_then(Value::as_str).unwrap_or("");
                    let reason = e.get("reason").and_then(Value::as_str).unwrap_or("");
                    format!("{id}: {reason}")
                })
                .collect()
        })
        .unwrap_or_default();
    let ranked: Vec<Value> = ex
        .get("ranked")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !ranked.is_empty() {
        let ranked_str = ranked
            .iter()
            .map(|e| {
                let id = e.get("id").and_then(Value::as_str).unwrap_or("");
                if fallback_uncertain(e) {
                    format!("{id} (uncertain fallback)")
                } else {
                    id.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" > ");
        if excluded.is_empty() {
            lines.push(format!("Executor preference: {ranked_str}"));
        } else {
            lines.push(format!(
                "Executor preference: {ranked_str} (excluded: {})",
                excluded.join(", ")
            ));
        }
    } else if excluded.is_empty() {
        lines.push(format!(
            "No executor available. {planner} does the work; keep it lean."
        ));
    } else {
        lines.push(format!(
            "No executor available ({}). {planner} does the work; keep it lean.",
            excluded.join(", ")
        ));
    }
    if let Some(tf) = ex.get("tierFallback") {
        if tf.is_object() {
            let runner = tf.get("runner").and_then(Value::as_str).unwrap_or("");
            let target = tf.get("targetTier").and_then(Value::as_str).unwrap_or("");
            lines.push(format!(
                "Tier fallback: complex tasks route to {runner} (no other {target} executor available)."
            ));
        }
    }
    let calendar = st
        .get("calendarPace")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    lines.push(if calendar {
        "Pace clock: calendar (not enough activity history yet)".to_string()
    } else {
        "Pace clock: learned activity".to_string()
    });
    lines.join("\n")
}

/// TypeScript treats any present `fallback` value as uncertain (`e.fallback`
/// is truthy for both `true` and `"uncertain"`).
fn fallback_uncertain(executor: &Value) -> bool {
    match executor.get("fallback") {
        Some(Value::Bool(value)) => *value,
        Some(Value::String(value)) => !value.is_empty(),
        Some(Value::Null) | None => false,
        Some(_) => true,
    }
}

fn windows_line(windows: &[Value], include_stale: bool) -> String {
    windows
        .iter()
        .map(|w| {
            let mut s = fmt_window(w);
            if include_stale && w.get("stale").and_then(Value::as_bool).unwrap_or(false) {
                s.push_str(" [historical]");
            }
            s
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// `src/commands/status.ts` `renderHook`: session-start output for a planner.
pub fn render_hook(st: &Value, planner: &str) -> String {
    let disabled = st.get("disabled").and_then(Value::as_bool).unwrap_or(false);
    let context = if disabled {
        OFF.to_string()
    } else {
        format!("Subscription budget status (pacer):\n{}", render_text(st, None))
    };
    let warnings: Vec<String> = st
        .get("warnings")
        .and_then(Value::as_array)
        .map(|ws| {
            ws.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let mut body = context;
    if !warnings.is_empty() {
        let _ = write!(body, "\nWarning: {}", warnings.join("; "));
    }
    if planner == "claude-code" {
        let mut obj = serde_json::Map::new();
        if !warnings.is_empty() {
            obj.insert(
                "warnings".into(),
                Value::Array(warnings.iter().cloned().map(Value::String).collect()),
            );
        }
        obj.insert(
            "hookSpecificOutput".into(),
            json!({ "hookEventName": "SessionStart", "additionalContext": body }),
        );
        return Value::Object(obj).to_string();
    }
    body
}

/// A running task row (see `RunningWork` in `src/service/running-work.ts`).
pub struct RunningTask {
    pub task_id: String,
    pub runner_pacer: Option<String>,
    pub older: bool,
}

/// A running live-session host row.
pub struct RunningSession {
    pub kind: &'static str,
    pub id: String,
    pub pacer: Option<String>,
    pub older: bool,
    pub reopen_to_update: bool,
}

pub fn is_version(v: &str) -> bool {
    v.starts_with('v') && v[1..].chars().next().is_some_and(|c| c.is_ascii_digit())
        && v.matches('.').count() >= 2
}

/// The current pacer version (build version when set, else the crate version).
pub fn pacer_version() -> String {
    option_env!("PACER_BUILD_VERSION")
        .unwrap_or(env!("CARGO_PKG_VERSION"))
        .to_owned()
}

/// Numeric triple comparison of `vX.Y.Z` semver strings (`0` when either is
/// not a valid numeric release). Mirrors the subset of `compareVersions` the
/// running-work "older release" hint needs.
fn compare_releases(a: &str, b: &str) -> i32 {
    let triple = |v: &str| -> Option<(i64, i64, i64)> {
        let core = v
            .trim_start_matches('v')
            .split(['-', '+'])
            .next()
            .unwrap_or("");
        let mut parts = core.split('.');
        let (major, minor, patch) = (
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
        );
        Some((major, minor, patch))
    };
    match (triple(a), triple(b)) {
        (Some(x), Some(y)) if x < y => -1,
        (Some(x), Some(y)) if x > y => 1,
        _ => 0,
    }
}

/// `older()` (`src/service/running-work.ts`): a nil or unreadable matching
/// version counts as older; otherwise it is older when strictly below the
/// current pacer version.
pub fn version_is_older(runner_pacer: Option<&str>, current: &str) -> bool {
    let Some(_version) = runner_pacer else {
        return true;
    };
    compare_releases(_version, current) < 0
}

/// `src/service/running-work.ts` `runningWorkLines`.
pub fn running_work_lines(tasks: &[RunningTask], sessions: &[RunningSession]) -> Vec<String> {
    let task_count = tasks.len();
    let session_count = sessions.len();
    if task_count + session_count == 0 {
        return Vec::new();
    }
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    let safe = |value: &str| -> String {
        value.replace(|c| (c as u32) < 0x20 || (0x7f..=0x9f).contains(&(c as u32)), "?")
    };
    let version = |value: Option<&String>| -> String {
        match value {
            Some(v) if is_version(v) => v.clone(),
            _ => "from an older release".to_string(),
        }
    };
    let mut out = vec![format!(
        "running work: {}, {}",
        plural(task_count, "task"),
        plural(session_count, "session")
    )];
    for t in tasks.iter().filter(|t| t.older) {
        out.push(format!(
            "  task {} on runner {} (older)",
            safe(&t.task_id),
            version(t.runner_pacer.as_ref())
        ));
    }
    for s in sessions.iter().filter(|s| s.older) {
        out.push(format!(
            "  {} {} on host {} (older{})",
            if s.kind == "terminal" { "terminal" } else { "session" },
            safe(&s.id),
            version(s.pacer.as_ref()),
            if s.reopen_to_update { "; Reopen to update" } else { "" }
        ));
    }
    out
}

/// Update-line helper: sanity-clean a control character out of a label. (`pacer
/// status --line` uses the full status-line module; this keeps the port useful
/// for the status plugin's short one-liner.)
pub fn clean_ctl(value: &str) -> String {
    value.replace(|c| (c as u32) < 0x20 || (0x7f..=0x9f).contains(&(c as u32)), " ")
}