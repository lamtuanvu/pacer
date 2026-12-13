//! The status line's own view of `/v3/snapshot`. The line shows a count of what needs
//! the person and a planner meter; it keeps the narrower attention view it has always
//! had: no LAN discovery items, no workflow (run) attention, no `setup:connect`, and
//! no setup row whose checklist item is done. This is a private projection of the v3
//! model for one renderer, not a protocol surface.
use serde_json::{Value, json};

fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn is_discovery_item_id(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.starts_with("discovery:") || s.starts_with("discovery-network:"))
}

/// Workflow attention ids (and the orchestrator_failed kind) are not counted on the line.
fn is_workflow_attention_id(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        [
            "question:q_",
            "budget_warn:",
            "budget_spent:",
            "budget_msg_warn:",
            "budget_msg_spent:",
            "orchestrator_failed:",
            "step_failed:",
            "unresolved_wake:",
            "prompt_wait:",
            "run_review:",
            "publish_hold:",
            "missing_tool:",
            "canvas_delivery:",
        ]
        .iter()
        .any(|prefix| s.starts_with(prefix))
    })
}

fn is_workflow_attention_item(item: &Value) -> bool {
    is_workflow_attention_id(&item["id"])
        || item.get("kind").and_then(Value::as_str) == Some("orchestrator_failed")
        || item.get("run").is_some()
        || item.get("unblocks").is_some()
}

/// The checklist rows the line cares about: `(id, title, status, required)`.
fn setup_rows(setup: &Value) -> (Vec<(&'static str, &'static str, String, bool)>, usize) {
    let find = |id: &str| rows(&setup["items"]).find(|i| i["id"] == id);
    let planner = find("planner");
    let connect = find("connect");
    let strategy = if planner.is_some_and(|p| p["status"] == "failed") {
        "failed"
    } else if planner
        .and_then(|p| p["detail"].as_str())
        .is_some_and(|d| !d.is_empty() && d != "Choose a planner")
    {
        "done"
    } else {
        "pending"
    };
    let mut items = Vec::new();
    for (id, title, required) in [
        ("binary", "Binary", true),
        ("strategy", "Strategy", true),
        ("service", "Login service", true),
        ("link", "Link", true),
        ("live", "Live plugin", false),
        ("agent:claude-code", "Claude Code", false),
        ("agent:codex", "Codex", false),
        ("agent:cursor", "Cursor", false),
        ("agent:opencode", "OpenCode", false),
    ] {
        let status = if id == "strategy" {
            strategy.to_owned()
        } else {
            find(id)
                .and_then(|i| i["status"].as_str())
                .or_else(|| {
                    id.strip_prefix("agent:")
                        .and_then(|agent| connect.filter(|c| c["agent"] == agent))
                        .and_then(|c| c["status"].as_str())
                })
                .unwrap_or("pending")
                .to_owned()
        };
        items.push((id, title, status, required));
    }
    let open = items
        .iter()
        .filter(|(_, _, status, required)| *required && status != "done")
        .count();
    (items, open)
}

fn field_or(value: Option<&Value>, fallback: Value) -> Value {
    value.filter(|v| !v.is_null()).cloned().unwrap_or(fallback)
}

/// The planner's budget block, the fallback the line reads when `planner` lacks a figure.
fn budget(s: &Value) -> Value {
    let truthy = |v: &Value| {
        !matches!(v, Value::Null | Value::Bool(false)) && v != &json!(0) && v != &json!("")
    };
    if !truthy(&s["planner"]) {
        return Value::Null;
    }
    let account = |e: &Value| rows(&s["accounts"]).find(|a| a["name"] == e["account"]);
    let providers: Vec<Value> = rows(&s["executors"])
        .map(|e| {
            let a = account(e);
            let mut p = json!({});
            if truthy(&e["eligibility"]) {
                p["eligibility"] = e["eligibility"].clone();
            }
            for key in ["id", "agent", "account", "usedPct", "pacePct"] {
                if let Some(v) = e.get(key) {
                    p[key] = v.clone();
                }
            }
            p["verdict"] = field_or(a.and_then(|a| a.get("verdict")), json!("UNKNOWN"));
            for key in ["resetsAt", "window"] {
                p[key] = field_or(a.and_then(|a| a.get(key)), Value::Null);
            }
            p["stale"] = if e["rank"] == "planner" {
                s["planner"]["stale"].clone()
            } else {
                json!(false)
            };
            p
        })
        .collect();
    json!({
        "generatedAt": s["at"],
        "planner": s["planner"]["runner"],
        "mode": s["planner"]["mode"],
        "providers": providers,
    })
}

/// Project a `/v3/snapshot` body's `snapshot` for the status line.
pub(super) fn line_view(s: &Value) -> Value {
    let (items, open) = setup_rows(&s["setup"]);
    let mut attention = Vec::new();
    for a in rows(&s["attention"]) {
        if a["id"] == "setup:connect"
            || is_discovery_item_id(&a["id"])
            || is_workflow_attention_item(a)
        {
            continue;
        }
        let id = if a["id"] == "setup:planner" {
            "setup:strategy"
        } else {
            a["id"].as_str().unwrap_or("")
        };
        let done = items
            .iter()
            .any(|(item, _, status, _)| format!("setup:{item}") == id && status == "done");
        if done {
            continue;
        }
        attention.push(a.clone());
    }
    let mut out = s.clone();
    out["counts"]["attention"] = json!(attention.len());
    out["counts"]["problems"] = json!(
        attention
            .iter()
            .filter(|a| a["severity"] != "decide")
            .count()
    );
    out["counts"]["setupOpen"] = json!(open);
    out["attention"] = json!(attention);
    out["budget"] = budget(s);
    out
}

#[cfg(test)]
mod tests {
    use super::line_view;
    use serde_json::json;

    #[test]
    fn the_line_ignores_discovery_workflow_and_connect_attention() {
        let view = line_view(&json!({
            "counts": {"attention": 5, "problems": 5},
            "attention": [
                {"id": "setup:connect", "severity": "problem"},
                {"id": "discovery:abc", "severity": "decide"},
                {"id": "run_review:r1", "severity": "decide"},
                {"id": "step_failed:s1", "severity": "problem"},
                {"id": "task_failed:t1", "severity": "problem"},
                {"id": "t-1:ask", "severity": "decide", "run": "r"},
            ],
            "setup": {"items": []},
        }));
        assert_eq!(view["counts"]["attention"], 1);
        assert_eq!(view["counts"]["problems"], 1);
        assert_eq!(view["attention"][0]["id"], "task_failed:t1");
    }

    #[test]
    fn a_done_setup_row_leaves_the_count() {
        let view = line_view(&json!({
            "counts": {},
            "attention": [{"id": "setup:planner", "severity": "problem"}],
            "setup": {"items": [{"id": "planner", "status": "done", "detail": "Claude Code"}]},
        }));
        assert_eq!(view["counts"]["attention"], 0);
    }
}
