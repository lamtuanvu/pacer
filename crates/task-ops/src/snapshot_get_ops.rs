#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_read_model::{
    ActiveSession, Probes, ReadModel, SessionProbe, SnapshotInput, StatusInput,
};
use pacer_store::read_only::open_read_only;
use serde_json::Value;
use std::{
    collections::HashSet,
    sync::{Mutex, OnceLock},
};

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub fn needs_snapshot_bridge(op: &str) -> bool {
    matches!(
        op,
        "snapshot.get" | "attention.dismiss" | "attention.snooze"
    )
}

/// `snapshot.get` while a workflow run is live: its run items
/// (`src/workflow/attention.ts`) are composed only by TypeScript, apart from
/// person questions. A missing store or table stays native; a store that cannot
/// be read is forwarded.
pub fn snapshot_get_stays_forwarded(ctx: &Ctx, op: &str) -> bool {
    if op != "snapshot.get" {
        return false;
    }
    let store = match open_read_only(&ctx.pacer_home.join("state").join("tasks.db")) {
        Ok(Some(store)) => store,
        Ok(None) => return false,
        Err(_) => return true,
    };
    store.tables.contains("workflow_runs")
        && store
            .db
            .prepare("SELECT 1 FROM workflow_runs WHERE status IN ('running', 'waiting')")
            .and_then(|mut statement| statement.exists([]))
            .unwrap_or(true)
}

fn parse_params(params: &Value) -> Result<(), CoreError> {
    let map = params.as_object().ok_or_else(|| {
        invalid(format!(
            "params: Invalid input: expected object, received {}",
            type_name(params)
        ))
    })?;
    if !map.is_empty() {
        return Err(invalid("params: Unrecognized key(s) in object"));
    }
    Ok(())
}

fn truth(value: &Value) -> bool {
    value.as_bool().unwrap_or(false)
}

fn array(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

pub struct SnapshotBridgeParts {
    pub probes: Probes,
    pub status: StatusInput,
    pub alive_pids: HashSet<i64>,
}

pub fn parse_snapshot_parts(value: Value) -> Result<SnapshotBridgeParts, CoreError> {
    let map = value
        .as_object()
        .ok_or_else(|| invalid("snapshot probe bridge returned a non-object payload"))?;
    let active = map
        .get("active")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("snapshot probe bridge missing active sessions"))?;
    let mut sessions = Vec::with_capacity(active.len());
    for (index, row) in active.iter().enumerate() {
        let Some(obj) = row.as_object() else {
            return Err(invalid(format!(
                "active.{index}: Invalid input: expected object, received {}",
                type_name(row)
            )));
        };
        let task_id = obj.get("task_id").and_then(Value::as_str).ok_or_else(|| {
            invalid(format!(
                "active.{index}.task_id: Invalid input: expected string, received undefined"
            ))
        })?;
        let executor = obj.get("executor").and_then(Value::as_str).ok_or_else(|| {
            invalid(format!(
                "active.{index}.executor: Invalid input: expected string, received undefined"
            ))
        })?;
        sessions.push(ActiveSession {
            task_id: task_id.into(),
            executor: executor.into(),
        });
    }
    let revision = map
        .get("revision")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let alive_pids = map
        .get("alivePids")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("snapshot probe bridge missing alivePids"))?
        .iter()
        .filter_map(|v| v.as_f64().filter(|n| n.is_finite() && n.fract() == 0.0))
        .map(|n| n as i64)
        .collect();
    let setup = map
        .get("setup")
        .cloned()
        .ok_or_else(|| invalid("snapshot probe bridge missing setup"))?;
    let policy = map
        .get("policy")
        .cloned()
        .ok_or_else(|| invalid("snapshot probe bridge missing policy"))?;
    let machine = map
        .get("machine")
        .cloned()
        .ok_or_else(|| invalid("snapshot probe bridge missing machine"))?;
    let service = map
        .get("service")
        .cloned()
        .ok_or_else(|| invalid("snapshot probe bridge missing service"))?;
    let desktop_updates = array(
        map.get("desktopUpdates")
            .ok_or_else(|| invalid("snapshot probe bridge missing desktopUpdates"))?,
    );
    let service_installed = map.get("serviceInstalled").map(truth).unwrap_or(false);
    let can_pair = map.get("canPair").map(truth).unwrap_or(false);
    let status = if map.get("statusCached").and_then(Value::as_bool) == Some(true) {
        // The front door found the read model's 60 s status cache fresh, so it
        // added no status value; the read model reuses its own cached one.
        StatusInput::Cached
    } else if let Some(message) = map.get("statusError").and_then(Value::as_str) {
        StatusInput::Failure(message.into())
    } else {
        StatusInput::Provided(
            map.get("status")
                .cloned()
                .ok_or_else(|| invalid("snapshot probe bridge missing status"))?,
        )
    };
    Ok(SnapshotBridgeParts {
        probes: Probes {
            setup,
            policy,
            machine,
            service,
            desktop_updates,
            service_installed,
            can_pair,
            sessions: SessionProbe {
                revision,
                active: sessions,
            },
        },
        status,
        alive_pids,
    })
}

pub fn model() -> &'static Mutex<ReadModel> {
    static MODEL: OnceLock<Mutex<ReadModel>> = OnceLock::new();
    MODEL.get_or_init(|| Mutex::new(ReadModel::new()))
}

pub(crate) fn local_zone(ctx: &Ctx) -> chrono_tz::Tz {
    if let Some(name) = ctx.env.get("TZ")
        && let Ok(zone) = name.parse()
    {
        return zone;
    }
    std::env::var("TZ")
        .ok()
        .and_then(|name| name.parse().ok())
        .unwrap_or(chrono_tz::UTC)
}

pub fn snapshot_get_stub(_: &Ctx, _: Value) -> pacer_foundation::api::OpFuture<'_> {
    Box::pin(async move {
        Err(CoreError::new(
            Code::Unavailable,
            "snapshot.get requires the snapshot probe bridge",
        ))
    })
}

pub async fn snapshot_get(ctx: &Ctx, params: Value, parts: Value) -> Result<Value, CoreError> {
    parse_params(&params)?;
    let bridge = parse_snapshot_parts(parts)?;
    let alive_pids = bridge.alive_pids;
    let alive = move |pid: i64| alive_pids.contains(&pid);
    let input = SnapshotInput::new(&bridge.probes, bridge.status);
    let result = model()
        .lock()
        .map_err(|_| CoreError::new(Code::Internal, "read model lock poisoned"))?
        .snapshot(ctx, input, local_zone(ctx), &alive)
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
    Ok(result.wire(3))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_snapshot_parts_builds_probes_and_alive_set() {
        let parts = parse_snapshot_parts(json!({
            "revision": "abc",
            "active": [{"task_id": "t-1", "executor": "codex"}],
            "alivePids": [42.0],
            "setup": {"open": 0, "items": []},
            "policy": {},
            "machine": {"os": "linux", "arch": "x64"},
            "service": {"version": "0.0.0", "protocol": "3.0.0", "pid": 1, "startedAt": 0, "notifier": null},
            "desktopUpdates": [],
            "serviceInstalled": false,
            "canPair": true,
            "status": {"generatedAt": 1.0, "strategy": "s", "planner": "p", "mode": "normal", "disabled": false, "calendarPace": false, "providers": [], "executors": {"ranked": [], "excluded": []}},
        }))
        .unwrap();
        assert!(parts.probes.can_pair);
        assert!(parts.alive_pids.contains(&42));
    }

    #[test]
    fn forwards_only_while_a_workflow_run_is_live() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            dir.path().into(),
            dir.path().into(),
            Default::default(),
            1.0,
        );
        let forwarded = || snapshot_get_stays_forwarded(&ctx, "snapshot.get");
        assert!(!forwarded(), "no task store");
        std::fs::create_dir_all(dir.path().join("state")).unwrap();
        let db = rusqlite::Connection::open(dir.path().join("state/tasks.db")).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE tasks(id TEXT)")
            .unwrap();
        assert!(!forwarded(), "no workflow table");
        db.execute_batch(
            "CREATE TABLE workflow_runs(id TEXT, status TEXT);
             INSERT INTO workflow_runs VALUES ('a','done'),('b','failed'),('c','stopped')",
        )
        .unwrap();
        assert!(!forwarded(), "only settled runs");
        for status in ["running", "waiting"] {
            db.execute("INSERT INTO workflow_runs VALUES ('live',?)", [status])
                .unwrap();
            assert!(forwarded(), "{status}");
            assert!(!snapshot_get_stays_forwarded(&ctx, "task.get"));
            db.execute("DELETE FROM workflow_runs WHERE id='live'", [])
                .unwrap();
            assert!(!forwarded());
        }
        drop(db);
        assert!(!forwarded(), "closed store");
        std::fs::write(dir.path().join("state/tasks.db"), "not a database").unwrap();
        assert!(forwarded(), "an unreadable store is TypeScript's to answer");
    }

    #[test]
    fn parse_snapshot_parts_accepts_a_cached_status_without_a_value() {
        let parts = parse_snapshot_parts(json!({
            "revision": "abc",
            "active": [],
            "alivePids": [],
            "setup": {"open": 0, "items": []},
            "policy": {},
            "machine": {"os": "linux", "arch": "x64"},
            "service": {"version": "0.0.0", "protocol": "3.0.0", "pid": 1, "startedAt": 0, "notifier": null},
            "desktopUpdates": [],
            "serviceInstalled": false,
            "canPair": false,
            "statusCached": true,
        }))
        .unwrap();
        assert!(matches!(parts.status, StatusInput::Cached));
        assert!(
            parse_snapshot_parts(json!({
                "revision": "abc", "active": [], "alivePids": [],
                "setup": {}, "policy": {}, "machine": {}, "service": {},
                "desktopUpdates": [], "serviceInstalled": false, "canPair": false,
            }))
            .is_err()
        );
    }
}
