//! Pure transformations for the frozen 2.x protocol.
use serde_json::{Value, json};
mod js;
mod snapshot;
mod surface;
use js::{spread, string};
pub use snapshot::snapshot;
pub use surface::{V2_EVENT_TYPES, V2_PROTOCOL, V3_ONLY_OPS, hello, is_v3_only_op, op_schemas};

pub const V3_CURSOR_BASE: f64 = 3_000_000_000_000.0;

fn object_without(value: &Value, keys: &[&str]) -> Value {
    let mut value = if value.is_array() {
        spread(value)
    } else {
        value.clone()
    };
    if let Some(map) = value.as_object_mut() {
        for key in keys {
            map.shift_remove(*key);
        }
    }
    value
}

pub fn params(name: &str, value: &Value) -> Result<Value, &'static str> {
    if !value.is_object() {
        return Ok(value.clone());
    }
    match name {
        "task.delegate" => Ok(object_without(value, &["dispatch"])),
        "client.register" => Ok(object_without(
            value,
            &["capture", "notification_permission", "notification_alerts"],
        )),
        "client.heartbeat" => Ok(object_without(
            value,
            &["notifier", "notification_permission", "notification_alerts"],
        )),
        "runner.add" if value["agent"] == "grok" => {
            if value["interactive"] == "runner-add" {
                // An ignored interactive field cannot select the v3 direct form.
                Ok(object_without(value, &["agent"]))
            } else {
                Err("agent: \"grok\" requires protocol 3")
            }
        }
        // `update_channel` is a protocol 3 addition; the frozen 2.x config.set keys stay as documented.
        "config.set" if value.get("key").is_some_and(|key| key == "update_channel") => {
            Err("key: \"update_channel\" requires protocol 3")
        }
        // The planner tier fallback is a protocol 3 addition (setting and route difficulty).
        "config.set"
            if value
                .get("key")
                .is_some_and(|key| key == "pacing.planner_tier_fallback") =>
        {
            Err("key: \"pacing.planner_tier_fallback\" requires protocol 3")
        }
        "routing.route" if value.get("difficulty").is_some() => {
            Err("params: Unrecognized key: \"difficulty\"")
        }
        // `q` and `include_run_steps` are protocol 3 additions; 2.x rejects them like any unrecognized key.
        "task.list" if value.get("q").is_some() || value.get("include_run_steps").is_some() => {
            Err(if value.get("q").is_some() {
                "params: Unrecognized key: \"q\""
            } else {
                "params: Unrecognized key: \"include_run_steps\""
            })
        }
        "task.review" => {
            let accepted = value.get("accepted");
            if accepted.is_some_and(|v| !v.is_boolean()) {
                return Err("accepted: expected boolean");
            }
            let mut result = object_without(value, &["accepted"]);
            if value.get("verdict").is_none()
                && let Some(b) = accepted.and_then(Value::as_bool)
            {
                result["verdict"] = json!(if b { "accept" } else { "reject" });
            }
            Ok(result)
        }
        _ => Ok(value.clone()),
    }
}

fn legacy_task(value: &Value) -> Value {
    // promptWait is a v3-only field (M-g); 2.x task JSON stays frozen without it.
    object_without(value, &["fullTitle", "promptWait"])
}

pub fn op_result(name: &str, value: &Value) -> Value {
    op_result_with_legacy(name, value, None)
}

/// `legacy` carries the non-JSON LEGACY_TASK_LIST symbol separately.
pub fn op_result_with_legacy(name: &str, value: &Value, legacy: Option<&Value>) -> Value {
    match name {
        "setup.check" => setup(value, true),
        "client.register" if value.is_object() || value.is_array() => {
            object_without(value, &["capture_worker"])
        }
        "version.get" => {
            let mut v = spread(value);
            if let Some(m) = v.as_object_mut() {
                m.insert("protocol".into(), json!("2.8.0"));
            }
            v
        }
        "task.diff" => {
            let mut v = spread(value);
            if let Some(m) = v.as_object_mut() {
                m.shift_remove("diff");
                if let Some(patch) = value.get("patch") {
                    m.insert("diff".into(), patch.clone());
                }
            }
            v
        }
        "task.list" => {
            let value = legacy.filter(|v| !v.is_null()).unwrap_or(value);
            if let Some(items) = value.as_array() {
                return Value::Array(items.iter().map(legacy_task).collect());
            }
            let mut v = value.clone();
            if let Some(items) = value.get("tasks").and_then(Value::as_array) {
                v["tasks"] = Value::Array(items.iter().map(legacy_task).collect());
            }
            v
        }
        "task.get" if value.is_object() || value.is_array() => {
            object_without(&legacy_task(value), &["derived", "work"])
        }
        "task.review" if value.is_object() => {
            if let Some(task) = value.get("task") {
                let mut v = value.clone();
                v["task"] = legacy_task(task);
                v
            } else {
                legacy_task(value)
            }
        }
        _ => value.clone(),
    }
}

pub fn is_discovery_item_id(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.starts_with("discovery:") || s.starts_with("discovery-network:"))
}

/// Workflow attention ids (and the orchestrator_failed kind) stay on protocol 3.
pub fn is_workflow_attention_id(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        // Run structured questions use question:q_<id>; ordinary task asks use question:<taskId>.
        s.starts_with("question:q_")
            || s.starts_with("budget_warn:")
            || s.starts_with("budget_spent:")
            || s.starts_with("budget_msg_warn:")
            || s.starts_with("budget_msg_spent:")
            || s.starts_with("orchestrator_failed:")
            || s.starts_with("step_failed:")
            || s.starts_with("unresolved_wake:")
            || s.starts_with("prompt_wait:")
            || s.starts_with("run_review:")
            || s.starts_with("publish_hold:")
            || s.starts_with("missing_tool:")
            || s.starts_with("canvas_delivery:")
    })
}

pub fn is_workflow_attention_item(item: &Value) -> bool {
    is_workflow_attention_id(&item["id"])
        || item.get("kind").and_then(Value::as_str) == Some("orchestrator_failed")
        || item.get("run").is_some()
        || item.get("unblocks").is_some()
}

pub fn v3_only_event(event: &Value) -> bool {
    let data = &event["data"];
    match event["type"].as_str() {
        Some("discovery.found") => true,
        Some("config") => data["area"] == "discovery",
        Some("attention") => {
            is_discovery_item_id(&data["id"])
                || is_workflow_attention_id(&data["id"])
                || data.get("kind").and_then(Value::as_str) == Some("orchestrator_failed")
        }
        Some("notify") => {
            is_discovery_item_id(&data["key"]) || is_workflow_attention_id(&data["key"])
        }
        _ => false,
    }
}

pub fn event(value: &Value, legacy: Option<&Value>) -> Value {
    let kind = value["type"].as_str().unwrap_or("");
    if kind == "desktop.update" {
        return Value::Null;
    }
    if let Some(legacy) = legacy {
        return legacy.clone();
    }
    if matches!(
        kind,
        "planner"
            | "assistant"
            | "machine"
            | "message"
            | "run"
            | "decision"
            | "question"
            | "discovery.found"
            | "control"
            | "terminal"
            | "canvas_project"
            | "canvas_board"
            | "canvas_comment"
            | "canvas_attachment"
            | "canvas_finding"
    ) || kind == "config"
        && matches!(
            string(&value["data"]["area"]).as_str(),
            "machine" | "discovery"
        )
    {
        return Value::Null;
    }
    let mut result = value.clone();
    if let Some(seq) = value["seq"].as_f64().filter(|s| *s >= V3_CURSOR_BASE) {
        let converted = seq - V3_CURSOR_BASE;
        result["seq"] = if converted.fract() == 0.0
            && converted >= i64::MIN as f64
            && converted < i64::MAX as f64
        {
            json!(converted as i64)
        } else {
            json!(converted)
        };
    }
    // promptWait is v3-only; strip it from task event payloads on the frozen 2.x surface.
    if kind == "task" {
        result["data"] = object_without(&result["data"], &["promptWait"]);
    }
    result
}

/// Convert the setup checklist to the frozen v2 shape.
pub fn setup(value: &Value, check: bool) -> Value {
    let empty = Vec::new();
    let source = value["items"].as_array().unwrap_or(&empty);
    let find = |id: &str| source.iter().find(|i| i["id"] == id);
    let planner = find("planner");
    let connect = find("connect");
    let strategy_status = if planner.is_some_and(|p| p["status"] == "failed") {
        "failed"
    } else if planner
        .and_then(|p| p["detail"].as_str())
        .is_some_and(|d| !d.is_empty() && d != "Choose a planner")
    {
        "done"
    } else {
        "pending"
    };
    let definitions = [
        ("binary", "Binary", true),
        ("strategy", "Strategy", true),
        ("service", "Login service", true),
        ("link", "Link", true),
        ("live", "Live plugin", false),
        ("agent:claude-code", "Claude Code", false),
        ("agent:codex", "Codex", false),
        ("agent:cursor", "Cursor", false),
        ("agent:opencode", "OpenCode", false),
    ];
    let mut items = Vec::new();
    for (id, title, required) in definitions {
        let original = find(id);
        let status = if id == "strategy" {
            strategy_status
        } else {
            original
                .and_then(|i| i["status"].as_str())
                .or_else(|| {
                    id.strip_prefix("agent:")
                        .and_then(|agent| connect.filter(|c| c["agent"] == agent))
                        .and_then(|c| c["status"].as_str())
                })
                .unwrap_or("pending")
        };
        let mut item = json!({"id":id,"title":title,"status":status,"required":required});
        if check {
            let agent = id.starts_with("agent:");
            if agent {
                let installed = original
                    .and_then(|x| x.get("installed"))
                    .filter(|x| !x.is_null())
                    .or_else(|| {
                        connect
                            .filter(|c| id.strip_prefix("agent:").is_some_and(|a| c["agent"] == a))
                            .and_then(|c| c.get("installed"))
                    })
                    .cloned()
                    .unwrap_or(json!(false));
                item["installed"] = installed;
            }
            let detail = if id == "strategy" {
                planner.and_then(|p| p["detail"].as_str()).and_then(|d| {
                    if strategy_status == "failed" {
                        Some(d.to_string())
                    } else if !d.is_empty() && d != "Choose a planner" {
                        Some(format!(
                            "Planner: {}",
                            d.strip_suffix(" · signed out").unwrap_or(d)
                        ))
                    } else {
                        None
                    }
                })
            } else if agent {
                Some(
                    if status == "done" {
                        "Connected"
                    } else {
                        "Optional · not connected"
                    }
                    .to_string(),
                )
            } else {
                original
                    .and_then(|x| x["detail"].as_str())
                    .map(str::to_string)
            };
            if let Some(d) = detail.filter(|d| !d.is_empty()) {
                item["detail"] = json!(d);
            }
            if status != "done" {
                item["command"] = json!("pacer init");
            }
        }
        items.push(item);
    }
    let open = items
        .iter()
        .filter(|i| i["required"] == true && i["status"] != "done")
        .count();
    if check {
        json!({"checkedAt":value["checkedAt"],"complete":open == 0,"items":items})
    } else {
        json!({"complete":open == 0,"open":open,"items":items})
    }
}

/// Validate visibility and adapt arguments before a caller invokes its dispatcher.
/// No operations are registered or executed here; TS remains the runtime fallback.
#[allow(clippy::result_large_err)] // Match the dispatcher's CoreError API by value.
pub fn call_params(name: &str, value: &Value) -> Result<Value, pacer_foundation::api::CoreError> {
    use pacer_foundation::api::{Code, CoreError};
    if is_v3_only_op(name) {
        return Err(
            CoreError::new(Code::UnknownOp, format!("unknown operation \"{name}\""))
                .hint(format!("{name} requires protocol 3")),
        );
    }
    let value = if name == "client.register" && value.is_array() {
        object_without(
            value,
            &["capture", "notification_permission", "notification_alerts"],
        )
    } else {
        value.clone()
    };
    params(name, &value).map_err(|message| CoreError::new(Code::InvalidInput, message))
}

#[cfg(test)]
mod workflow_attention_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn workflow_attention_ids_and_kind_are_v3_only() {
        for id in [
            "budget_warn:r1",
            "budget_spent:r1",
            "budget_msg_warn:r1",
            "budget_msg_spent:r1",
            "orchestrator_failed:r1",
            "unresolved_wake:r1",
            "step_failed:r1:build#1",
            "run_review:t-1",
            "publish_hold:r1",
            "missing_tool:r1:build#1",
            "question:q_abcdefghij",
        ] {
            assert!(is_workflow_attention_id(&json!(id)));
            assert!(v3_only_event(&json!({"type":"attention","data":{"id":id}})));
            assert!(v3_only_event(&json!({"type":"notify","data":{"key":id}})));
        }
        assert!(is_workflow_attention_item(&json!({
            "id":"custom:x","kind":"orchestrator_failed"
        })));
        assert!(v3_only_event(&json!({
            "type":"attention",
            "data":{"id":"custom:x","kind":"orchestrator_failed"}
        })));
        assert!(!is_workflow_attention_item(&json!({
            "id":"failed:t","kind":"failed"
        })));
        assert!(!v3_only_event(&json!({
            "type":"attention","data":{"id":"failed:t","kind":"failed"}
        })));
    }

    #[test]
    fn snapshot_strips_workflow_attention_and_keeps_others() {
        let source = json!({
            "attention":[
                {"id":"budget_warn:r1","kind":"question","severity":"problem","title":"w","detail":"d","raisedAt":1,"actions":[]},
                {"id":"orchestrator_failed:r1","kind":"orchestrator_failed","severity":"blocked","title":"f","detail":"d","raisedAt":1,"actions":[{"label":"Retry","op":"run.retry_orchestrator","params":{"id":"r1"}}]},
                {"id":"failed:t","kind":"failed","severity":"problem","title":"keep","detail":"d","raisedAt":1,"actions":[{"label":"Retry","op":"task.retry","params":{"id":"t"}}]}
            ],
            "setup":{"items":[]},
            "counts":{},
            "executors":[],
            "accounts":[],
            "strategies":[],
            "seq":0,
            "service":{},
            "machine":{"unlimited":false,"max":1,"used":0}
        });
        let result = snapshot(&source, None);
        assert_eq!(result["attention"].as_array().map(Vec::len), Some(1));
        assert_eq!(result["attention"][0]["id"], "failed:t");
        assert_eq!(result["alerts"].as_array().map(Vec::len), Some(1));
        assert_eq!(result["alerts"][0]["key"], "failed:t");
    }

    #[test]
    fn task_list_rejects_include_run_steps_and_strips_the_schema() {
        assert_eq!(
            params("task.list", &json!({"include_run_steps": true})),
            Err("params: Unrecognized key: \"include_run_steps\"")
        );
        assert_eq!(
            params(
                "task.list",
                &json!({"q": "find", "include_run_steps": true})
            ),
            Err("params: Unrecognized key: \"q\"")
        );
        let schemas = op_schemas(&json!({
            "task.list": {"params": {"properties": {"limit": {}, "q": {}, "include_run_steps": {}}}}
        }));
        let properties = &schemas["task.list"]["params"]["properties"];
        assert!(properties.get("include_run_steps").is_none());
        assert!(properties.get("q").is_none());
        assert!(properties.get("limit").is_some());
    }
}
