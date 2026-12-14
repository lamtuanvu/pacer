//! `renderText` (`src/render/text.ts`): the plain-text status a planner reads, and the view-model
//! helpers it uses (`runnerLabel`, `accountGroups`, `eligibilityPresentation`, `policyWords`,
//! `pauseLine`). Input is the status document as JSON; a missing field reads as TypeScript's
//! `undefined`. The pause time uses the `TZ` zone, else UTC (the process zone is not read).
use chrono::TimeZone;
use pacer_config::strategy::provider_name;
use serde_json::Value;

/// JavaScript truthiness of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

/// `Number.prototype.toFixed(0)`: ties round away from zero.
fn fixed0(x: f64) -> String {
    let rounded = x.round();
    if rounded == 0.0 && x.is_sign_negative() && x != 0.0 {
        return "-0".into();
    }
    format!("{rounded:.0}")
}

fn parse_runner(id: &str) -> Option<(&str, Option<&str>)> {
    let name = |s: &str| {
        let mut chars = s.chars();
        chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    };
    let (rest, host) = id.split_once('@').map_or((id, None), |(r, h)| (r, Some(h)));
    let (agent, account) = rest
        .split_once('#')
        .map_or((rest, None), |(a, b)| (a, Some(b)));
    let agents = ["claude-code", "codex", "cursor", "grok", "agy", "opencode"];
    (name(agent) && agents.contains(&agent) && account.is_none_or(name) && host.is_none_or(name))
        .then_some((agent, account))
}

fn display_name(id: &str) -> String {
    match parse_runner(id) {
        Some(("opencode", Some(account))) => provider_name(account),
        Some((agent, Some(account))) => format!(
            "{} ({account})",
            if agent == "claude-code" {
                "Claude Code".into()
            } else {
                provider_name(agent)
            }
        ),
        Some((agent, None)) => provider_name(agent),
        None => provider_name(id),
    }
}

fn runner_label(p: &Value) -> String {
    let account = &p["account"];
    if p["agent"] == "opencode" && truthy(account) {
        provider_name(text(account))
    } else {
        display_name(text(&p["id"]))
    }
}

fn mode_guidance(mode: &str, p: &str) -> String {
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
        _ => format!(
            "{p}'s quota is EXHAUSTED or nearly so. Delegate everything possible; keep {p} to one-line decisions."
        ),
    }
}

fn fmt_window(w: &Value) -> String {
    let Some(used) = w["usedPct"].as_f64() else {
        return format!("{} ?", text(&w["name"]));
    };
    let mut s = format!("{} {}%", text(&w["name"]), fixed0(used));
    if let Some(pace) = w["pace"].as_f64() {
        s += &format!(
            " (pace {}%, {} active-h left)",
            fixed0(pace),
            fixed0(w["activeHoursLeft"].as_f64().unwrap_or(0.0))
        );
    }
    if truthy(&w["rolled"]) {
        s += " [reset since last reading]";
    }
    format!("{s} {}", text(&w["verdict"]))
}

fn reason_words(code: &str) -> &'static str {
    match code {
        "budget_exhausted" => "Budget exhausted; paid overflow is off (allow_paid: false)",
        "budget_missing" => "No budget observation is available",
        "budget_expired_or_unknown" => "Budget evidence has expired or is incomplete",
        "evidence_conflicting" => "Current observations disagree",
        "evidence_missing" => "Execution evidence is missing",
        "availability_unknown" => "Executor availability is not confirmed",
        "subscription_missing" => "No active subscription",
        "subscription_failed" => "Subscription is unavailable",
        "subscription_response_invalid" => "Subscription status could not be read",
        "authentication_failed" | "signed_out" => "Sign-in is required",
        "refresh_failed" => "Could not refresh execution evidence",
        "disabled" => "Disabled",
        "not_installed" => "Not installed",
        "blocked" => "Blocked by you",
        "broken" => "Executor is not working",
        "unavailable" => "Executor is unavailable",
        "planner" => "Reserved for planning",
        "not_configured" => "Not configured",
        "quota_failure" => "The executor reported a quota limit",
        _ => "Execution evidence needs attention",
    }
}

/// `eligibilityPresentation`: (label, detail, age).
fn eligibility(decision: &Value, now: f64) -> (&'static str, String, Option<String>) {
    let age_s = decision["evidenceAgeS"].as_f64().map(|age| {
        let evaluated = decision["evaluatedAt"].as_f64().unwrap_or(0.0);
        (age + now - evaluated).max(0.0)
    });
    let age = age_s.map(|s| {
        if s >= 172_800.0 {
            format!("observed {}d ago", (s / 86_400.0).floor())
        } else if s < 60.0 {
            format!("observed {}s ago", s.floor())
        } else if s < 3600.0 {
            format!("observed {}m ago", (s / 60.0).floor())
        } else {
            format!("observed {}h ago", (s / 3600.0).floor())
        }
    });
    let detail = decision["reasons"]
        .as_array()
        .map(|reasons| {
            reasons
                .iter()
                .map(|r| reason_words(text(&r["code"])))
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    match text(&decision["state"]) {
        "ineligible" => ("Unavailable", detail, age),
        "uncertain" => ("Uncertain fallback", detail, age),
        _ => (
            "Eligible",
            if decision["budget"] == "exhausted" {
                "Paid execution allowed".into()
            } else {
                "Execution permitted".into()
            },
            age,
        ),
    }
}

fn policy_words(policy: &Value) -> String {
    if !truthy(policy) {
        return "policy: unknown".into();
    }
    if policy["mode"] == "closed" {
        let n = policy["plugins"].as_u64().unwrap_or(0);
        return format!(
            "policy: closed ({n} {})",
            if n == 1 { "plugin" } else { "plugins" }
        );
    }
    "policy: open".into()
}

fn pause_line(state: &Value, env_zone: Option<&str>) -> String {
    let when = state["until"].as_f64().map_or_else(
        || "resumed".to_owned(),
        |until| {
            let zone: chrono_tz::Tz = env_zone
                .and_then(|z| z.parse().ok())
                .unwrap_or(chrono_tz::UTC);
            zone.timestamp_opt(until.floor() as i64, 0)
                .single()
                .map_or_else(String::new, |d| d.format("%H:%M").to_string())
        },
    );
    format!("Delegation paused until {when} — do the work yourself or wait.")
}

fn provider_row(p: &Value, now: f64) -> String {
    let record = &p["usageState"];
    let windows: Vec<Value> = if record["windows"].is_null() {
        p["windows"].as_array().cloned().unwrap_or_default()
    } else {
        record["windows"].as_array().cloned().unwrap_or_default()
    };
    let name = runner_label(p);
    let tail = |each: &dyn Fn(&Value) -> String| -> String {
        if windows.is_empty() {
            String::new()
        } else {
            format!(
                " · {}",
                windows.iter().map(each).collect::<Vec<_>>().join("; ")
            )
        }
    };
    if truthy(&p["eligibility"]) {
        let (label, detail, age) = eligibility(&p["eligibility"], now);
        let age = age.map_or_else(String::new, |a| format!(" · {a}"));
        let marked = |w: &Value| {
            format!(
                "{}{}",
                fmt_window(w),
                if truthy(&w["stale"]) {
                    " [historical]"
                } else {
                    ""
                }
            )
        };
        return format!("- {name}: {label} · {detail}{age}{}", tail(&marked));
    }
    if truthy(&p["agent"]) && truthy(&p["unavailableReason"]) {
        return format!(
            "- {name}: usage-only · {}{}",
            text(&p["unavailableReason"]),
            tail(&fmt_window)
        );
    }
    if truthy(&p["brokenReason"]) {
        return format!("- {name}: Not working · {}", text(&p["brokenReason"]));
    }
    if truthy(&p["blockedReason"]) {
        return format!("- {name}: Blocked by you");
    }
    if p["usage"] == "unmetered" {
        return format!("- {name}: local, unmetered OK");
    }
    if windows.is_empty() {
        let error = if truthy(&p["error"]) {
            text(&p["error"])
        } else {
            "no data"
        };
        return format!("- {name}: unavailable ({error})");
    }
    let historical = if record.is_null() || !truthy(record) {
        truthy(&p["stale"])
    } else {
        record["freshness"] == "historical"
    };
    format!(
        "- {name}: {}{}",
        windows
            .iter()
            .map(fmt_window)
            .collect::<Vec<_>>()
            .join("; "),
        if historical { " [stale]" } else { "" }
    )
}

/// `renderText(status)`; `zone` is the `TZ` value for the pause time.
pub fn render_text(status: &Value, zone: Option<&str>) -> String {
    let providers: Vec<Value> = status["providers"].as_array().cloned().unwrap_or_default();
    let now = status["generatedAt"].as_f64().unwrap_or(0.0);
    // First-seen account order, stable runner order within each account.
    let mut groups: Vec<(Option<String>, Vec<&Value>)> = Vec::new();
    for row in &providers {
        let account = truthy(&row["agent"])
            .then(|| row["account"].as_str().map(str::to_owned))
            .flatten();
        match groups.iter_mut().find(|g| g.0 == account) {
            Some(group) => group.1.push(row),
            None => groups.push((account, vec![row])),
        }
    }
    let mut lines: Vec<String> = Vec::new();
    for (account, rows) in &groups {
        if let Some(account) = account.as_ref().filter(|a| !a.is_empty()) {
            lines.push(format!("Account {account}"));
        }
        lines.extend(rows.iter().map(|p| provider_row(p, now)));
    }
    let planner_id = text(&status["planner"]);
    let planner_row = providers.iter().find(|p| text(&p["id"]) == planner_id);
    let planner = runner_label(planner_row.unwrap_or(&serde_json::json!({"id": planner_id})));
    if truthy(&status["paused"]) {
        lines.push(pause_line(&status["paused"], zone));
    }
    let ex = &status["executors"];
    let ranked: &[Value] = ex["ranked"].as_array().map_or(&[], Vec::as_slice);
    let guidance = match planner_row {
        Some(p) if p["verdict"] != "UNKNOWN" => mode_guidance(text(&status["mode"]), &planner),
        _ => {
            let waiting = planner_id == "claude-code"
                || planner_row.is_some_and(|p| p["agent"] == "claude-code");
            format!(
                "{planner} usage not measured yet{}.{}",
                if waiting {
                    " (waiting for the first status-line update)"
                } else {
                    ""
                },
                if ranked.is_empty() {
                    ""
                } else {
                    " Delegate substantial execution work."
                }
            )
        }
    };
    lines.push(policy_words(&status["policy"]));
    lines.push(format!(
        "Mode: {} - {guidance}",
        text(&status["mode"]).to_uppercase()
    ));
    let excluded: Vec<String> = ex["excluded"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter(|e| e["reason"] != "planner")
        .map(|e| format!("{}: {}", text(&e["id"]), text(&e["reason"])))
        .collect();
    if ranked.is_empty() {
        let note = if excluded.is_empty() {
            String::new()
        } else {
            format!(" ({})", excluded.join(", "))
        };
        lines.push(format!(
            "No executor available{note}. {planner} does the work; keep it lean."
        ));
    } else {
        let order: Vec<String> = ranked
            .iter()
            .map(|e| {
                format!(
                    "{}{}",
                    text(&e["id"]),
                    if truthy(&e["fallback"]) {
                        " (uncertain fallback)"
                    } else {
                        ""
                    }
                )
            })
            .collect();
        let note = if excluded.is_empty() {
            String::new()
        } else {
            format!(" (excluded: {})", excluded.join(", "))
        };
        lines.push(format!("Executor preference: {}{note}", order.join(" > ")));
    }
    if truthy(&ex["tierFallback"]) {
        let t = &ex["tierFallback"];
        lines.push(format!(
            "Tier fallback: complex tasks route to {} (no other {} executor available).",
            text(&t["runner"]),
            text(&t["targetTier"])
        ));
    }
    lines.push(format!(
        "Pace clock: {}",
        if truthy(&status["calendarPace"]) {
            "calendar (not enough activity history yet)"
        } else {
            "learned activity"
        }
    ));
    lines.join("\n")
}

#[cfg(test)]
mod tests;
