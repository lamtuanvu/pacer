//! TypeScript `render/text.ts`, `render/hook.ts`, and shared account/eligibility words.
use serde_json::{Value, json};
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn rows(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}
fn rounded(v: &Value) -> String {
    format!("{:.0}", num(v).round())
}
fn provider_name(id: &str) -> String {
    match id {
        "claude-code" => "Claude".into(),
        "codex" => "Codex".into(),
        "cursor" => "Cursor".into(),
        "grok" => "Grok Build".into(),
        "agy" => "Antigravity".into(),
        "byteplus" => "BytePlus".into(),
        "local" => "Local".into(),
        "opencode" => "OpenCode".into(),
        _ => {
            let mut chars = id.chars();
            chars.next().map_or(String::new(), |c| {
                format!("{}{}", c.to_uppercase(), chars.as_str())
            })
        }
    }
}
pub(super) fn name(id: &str) -> String {
    let id = id.split('@').next().unwrap_or(id);
    if let Some((agent, account)) = id.split_once('#') {
        if agent == "opencode" {
            return provider_name(account);
        }
        return format!(
            "{} ({account})",
            if agent == "claude-code" {
                "Claude Code".into()
            } else {
                provider_name(agent)
            }
        );
    }
    provider_name(id)
}
fn label(p: &Value) -> String {
    if p["agent"] == "opencode" && p["account"].is_string() {
        provider_name(s(&p["account"]))
    } else {
        name(s(&p["id"]))
    }
}
fn window(w: &Value) -> String {
    if w["usedPct"].is_null() {
        return format!("{} ?", s(&w["name"]));
    }
    let mut out = format!("{} {}%", s(&w["name"]), rounded(&w["usedPct"]));
    if w.get("pace").is_some() {
        out += &format!(
            " (pace {}%, {} active-h left)",
            rounded(&w["pace"]),
            rounded(&w["activeHoursLeft"])
        );
    }
    if w["rolled"] == true {
        out += " [reset since last reading]";
    }
    format!("{out} {}", s(&w["verdict"]))
}
fn eligibility(e: &Value, now: f64) -> String {
    let detail = if e["state"] == "eligible" {
        if e["budget"] == "exhausted" {
            "Paid execution allowed".into()
        } else {
            "Execution permitted".into()
        }
    } else {
        rows(&e["reasons"])
            .iter()
            .map(|r| match s(&r["code"]) {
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
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let label = match s(&e["state"]) {
        "ineligible" => "Unavailable",
        "uncertain" => "Uncertain fallback",
        _ => "Eligible",
    };
    let mut out = format!("{label} · {detail}");
    if let Some(age) = e["evidenceAgeS"].as_f64() {
        let age = (age + now - num(&e["evaluatedAt"])).max(0.0);
        let (age, unit) = if age >= 172800.0 {
            (age / 86400.0, "d")
        } else if age >= 3600.0 {
            (age / 3600.0, "h")
        } else if age >= 60.0 {
            (age / 60.0, "m")
        } else {
            (age, "s")
        };
        out += &format!(" · observed {}{unit} ago", age.floor());
    }
    out
}
fn guidance(mode: &str, p: &str) -> String {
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
pub(super) fn render(st: &Value) -> String {
    let providers = rows(&st["providers"]);
    let mut groups: Vec<(Option<&str>, Vec<&Value>)> = Vec::new();
    for p in providers {
        let account = p.get("agent").and_then(|_| p["account"].as_str());
        if let Some(g) = groups.iter_mut().find(|g| g.0 == account) {
            g.1.push(p);
        } else {
            groups.push((account, vec![p]));
        }
    }
    let mut lines = Vec::new();
    for (account, providers) in groups {
        if let Some(a) = account.filter(|a| !a.is_empty()) {
            lines.push(format!("Account {a}"));
        }
        for p in providers {
            let windows = rows(p["usageState"].get("windows").unwrap_or(&p["windows"]));
            let ws = |historical: bool| {
                windows
                    .iter()
                    .map(|w| {
                        format!(
                            "{}{}",
                            window(w),
                            if historical && w["stale"] == true {
                                " [historical]"
                            } else {
                                ""
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            let body = if p["eligibility"].is_object() {
                format!(
                    "{}{}",
                    eligibility(&p["eligibility"], num(&st["generatedAt"])),
                    if windows.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", ws(true))
                    }
                )
            } else if p["agent"].is_string() && p["unavailableReason"].is_string() {
                format!(
                    "usage-only · {}{}",
                    s(&p["unavailableReason"]),
                    if windows.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", ws(false))
                    }
                )
            } else if p["brokenReason"].is_string() {
                format!("Not working · {}", s(&p["brokenReason"]))
            } else if p["blockedReason"].is_string() {
                "Blocked by you".into()
            } else if p["usage"] == "unmetered" {
                "local, unmetered OK".into()
            } else if windows.is_empty() {
                format!("unavailable ({})", p["error"].as_str().unwrap_or("no data"))
            } else {
                format!(
                    "{}{}",
                    ws(false),
                    if p["usageState"]["freshness"] == "historical"
                        || (p["usageState"].is_null() && p["stale"] == true)
                    {
                        " [stale]"
                    } else {
                        ""
                    }
                )
            };
            lines.push(format!("- {}: {body}", label(p)));
        }
    }
    let provider = providers.iter().find(|p| p["id"] == st["planner"]);
    let planner = provider.map_or_else(|| name(s(&st["planner"])), label);
    if st["paused"].is_object() {
        let paused = &st["paused"];
        let time = paused["until"]
            .as_f64()
            .and_then(|until| jiff::Timestamp::from_second(until as i64).ok())
            .map(|ts| ts.to_zoned(jiff::tz::TimeZone::system()))
            .map_or_else(
                || "resumed".into(),
                |d| format!("{:02}:{:02}", d.hour(), d.minute()),
            );
        lines.push(format!(
            "Delegation paused until {time} — do the work yourself or wait."
        ));
    }
    let ranked = rows(&st["executors"]["ranked"]);
    let guide = if provider.is_none_or(|p| p["verdict"] == "UNKNOWN") {
        format!(
            "{planner} usage not measured yet{}.{}",
            if st["planner"] == "claude-code"
                || provider.is_some_and(|p| p["agent"] == "claude-code")
            {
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
    } else {
        guidance(s(&st["mode"]), &planner)
    };
    let policy = &st["policy"];
    lines.push(if policy.is_null() {
        "policy: unknown".into()
    } else if policy["mode"] == "closed" {
        let count = num(&policy["plugins"]);
        format!(
            "policy: closed ({} {})",
            count,
            if count == 1.0 { "plugin" } else { "plugins" }
        )
    } else {
        "policy: open".into()
    });
    lines.push(format!("Mode: {} - {guide}", s(&st["mode"]).to_uppercase()));
    let excluded = rows(&st["executors"]["excluded"])
        .iter()
        .filter(|e| e["reason"] != "planner")
        .map(|e| format!("{}: {}", s(&e["id"]), s(&e["reason"])))
        .collect::<Vec<_>>()
        .join(", ");
    lines.push(if !ranked.is_empty() {
        format!(
            "Executor preference: {}{}",
            ranked
                .iter()
                .map(|e| format!(
                    "{}{}",
                    s(&e["id"]),
                    if e["fallback"] == true {
                        " (uncertain fallback)"
                    } else {
                        ""
                    }
                ))
                .collect::<Vec<_>>()
                .join(" > "),
            if excluded.is_empty() {
                String::new()
            } else {
                format!(" (excluded: {excluded})")
            }
        )
    } else {
        format!(
            "No executor available{}. {planner} does the work; keep it lean.",
            if excluded.is_empty() {
                String::new()
            } else {
                format!(" ({excluded})")
            }
        )
    });
    if let Some(t) = st["executors"]
        .get("tierFallback")
        .filter(|v| v.is_object())
    {
        lines.push(format!(
            "Tier fallback: complex tasks route to {} (no other {} executor available).",
            s(&t["runner"]),
            s(&t["targetTier"])
        ));
    }
    lines.push(format!(
        "Pace clock: {}",
        if st["calendarPace"] == true {
            "calendar (not enough activity history yet)"
        } else {
            "learned activity"
        }
    ));
    lines.join("\n")
}
pub(super) fn hook(st: &Value, planner: &str) -> String {
    let mut context = if st["disabled"] == true {
        super::session::OFF.into()
    } else {
        format!("Subscription budget status (pacer):\n{}", render(st))
    };
    let warnings = rows(&st["warnings"]);
    if !warnings.is_empty() {
        context += &format!(
            "\nWarning: {}",
            warnings.iter().map(s).collect::<Vec<_>>().join("; ")
        );
    }
    if planner == "claude-code" {
        let mut out = json!({});
        if !warnings.is_empty() {
            out["warnings"] = st["warnings"].clone();
        }
        out["hookSpecificOutput"] =
            json!({"hookEventName":"SessionStart","additionalContext":context});
        out.to_string()
    } else {
        context
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn renders_typescript_hook_fixtures() {
        if super::super::tests::ran_in_utc("text::tests::renders_typescript_hook_fixtures") {
            return;
        }
        let fixture: Value = serde_json::from_str(include_str!("render-fixtures.json")).unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            assert_eq!(render(&case["status"]), case["text"].as_str().unwrap());
            assert_eq!(
                hook(&case["status"], "claude-code"),
                case["hook"].as_str().unwrap()
            );
        }
    }
}
