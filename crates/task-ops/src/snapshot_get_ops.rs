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

/// Higher-layer workflow attention, composed at the operation boundary to keep
/// the task/read-model crates independent of the workflow engine.
pub type WorkflowAttention = fn(&Ctx) -> Result<Vec<Value>, CoreError>;
static WORKFLOW_ATTENTION: OnceLock<WorkflowAttention> = OnceLock::new();
pub fn install_workflow_attention(derive: WorkflowAttention) {
    let _ = WORKFLOW_ATTENTION.set(derive);
}
pub fn workflow_attention(ctx: &Ctx) -> Result<Vec<Value>, CoreError> {
    if !pacer_foundation::core_off::is_off() {
        return Ok(vec![]);
    }
    WORKFLOW_ATTENTION
        .get()
        .map_or_else(|| Ok(vec![]), |derive| derive(ctx))
}
/// Merge native workflow items into a fully composed snapshot. They use the
/// same attention store and total ordering as ordinary items.
pub fn with_workflow_attention(ctx: &Ctx, mut wire: Value) -> Result<Value, CoreError> {
    if !pacer_foundation::core_off::is_off() || WORKFLOW_ATTENTION.get().is_none() {
        return Ok(wire);
    }
    let extra = workflow_attention(ctx)?;
    let owned: HashSet<String> = extra
        .iter()
        .filter_map(|item| item["id"].as_str().map(str::to_owned))
        .collect();
    let visible = apply_workflow_store(ctx, extra)?;
    if let Some(items) = wire["snapshot"]["attention"].as_array_mut() {
        // The read model also derives workflow items. The installed engine adapter
        // supplies the current run semantics; replace matching identities once.
        items.retain(|item| !item["id"].as_str().is_some_and(|id| owned.contains(id)));
        items.extend(visible);
        pacer_read_model::attention::sort(items);
        let total = items.len();
        let problems = items.iter().filter(|a| a["severity"] != "decide").count();
        wire["snapshot"]["counts"]["attention"] = serde_json::json!(total);
        wire["snapshot"]["counts"]["problems"] = serde_json::json!(problems);
    }
    Ok(wire)
}

/// A full pass for budget ids only: prune resolved episodes so a dismissal
/// cannot hide a later exhaustion, while leaving ordinary attention untouched.
fn apply_workflow_store(ctx: &Ctx, extra: Vec<Value>) -> Result<Vec<Value>, CoreError> {
    use pacer_foundation::{
        fsutil::{read_json, write_private},
        lock::{LockOptions, with_lock},
    };
    with_lock(ctx, "attention", LockOptions::default(), || {
        let path = ctx.pacer_home.join("state/attention.json");
        let mut store = read_json::<serde_json::Map<String, Value>>(&path).unwrap_or_default();
        let before = store.clone();
        let ids: HashSet<_> = extra.iter().filter_map(|i| i["id"].as_str()).collect();
        store.retain(|id, _| !id.starts_with("budget_") || ids.contains(id.as_str()));
        let mut visible = Vec::new();
        for mut item in extra {
            let id = item["id"].as_str().unwrap_or_default().to_owned();
            let entry = store
                .entry(id)
                .or_insert_with(|| serde_json::json!({"since":ctx.now}));
            let since = entry
                .get("since")
                .cloned()
                .unwrap_or_else(|| serde_json::json!(ctx.now));
            if entry.get("dismissedSince") == Some(&since)
                || entry["snoozedUntil"]
                    .as_f64()
                    .is_some_and(|at| at > ctx.now)
            {
                continue;
            }
            item["since"] = since.clone();
            item["raisedAt"] = since;
            if let Some(until) = entry.get("snoozedUntil") {
                item["snoozedUntil"] = until.clone();
            }
            visible.push(item);
        }
        if store != before {
            write_private(
                &path,
                serde_json::to_string(&store)
                    .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
                    .as_bytes(),
            )
            .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
        }
        Ok(visible)
    })
    .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
}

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

pub fn local_zone(ctx: &Ctx) -> chrono_tz::Tz {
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
    let repo = crate::status_ops::repo_param(&params)?;
    let bridge = parse_snapshot_parts(parts)?;
    let alive_pids = bridge.alive_pids;
    compose(ctx, repo, &bridge.probes, bridge.status, &move |pid| {
        alive_pids.contains(&pid)
    })
}

/// The snapshot wire over composed probes. FIX3: with a `repo`, the status the snapshot is read
/// from lists the runners that repo's project policy leaves out as excluded.
pub fn compose(
    ctx: &Ctx,
    repo: Option<String>,
    probes: &Probes,
    mut status: StatusInput,
    alive: &dyn Fn(i64) -> bool,
) -> Result<Value, CoreError> {
    if let (Some(repo), StatusInput::Provided(status)) = (repo, &mut status) {
        let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home)?;
        crate::status_ops::scope_status_to_repo(ctx, &strategy, status, &repo)?;
    }
    let input = SnapshotInput::new(probes, status);
    let result = model()
        .lock()
        .map_err(|_| CoreError::new(Code::Internal, "read model lock poisoned"))?
        .snapshot(ctx, input, local_zone(ctx), alive)
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
    let mut wire = with_workflow_attention(ctx, result.wire())?;
    mark_unreachable_repos(&mut wire);
    Ok(wire)
}

/// `repos[].unreachable` (`src/api/read-model/index.ts`): the path probe's cached verdict, then a
/// background refresh, so a read never touches a repo path that may hang.
fn mark_unreachable_repos(wire: &mut Value) {
    let Some(repos) = wire["snapshot"]["repos"].as_array_mut() else {
        return;
    };
    for repo in repos {
        let Some(path) = repo["path"].as_str().map(str::to_owned) else {
            continue;
        };
        if pacer_repos::cached_path(&path).unreachable {
            repo["unreachable"] = Value::Bool(true);
        }
        pacer_repos::schedule_refresh(&path);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    #[test]
    fn a_repo_the_path_probe_marked_unreachable_says_so() {
        pacer_repos::mark_unreachable("/pacer-s155-unreachable/a");
        let mut wire = json!({"snapshot": {"repos": [
            {"key": "a", "path": "/pacer-s155-unreachable/a", "label": "a"},
            {"key": "b", "path": "/pacer-s155-reachable/b", "label": "b"},
        ]}});
        mark_unreachable_repos(&mut wire);
        let repos = &wire["snapshot"]["repos"];
        assert_eq!(repos[0]["unreachable"], true);
        assert!(repos[1].get("unreachable").is_none());
    }

    #[test]
    fn resolved_budget_dismissal_does_not_hide_the_next_episode() {
        let tmp = tempfile::tempdir().unwrap();
        let mut ctx = Ctx::with(
            tmp.path().into(),
            tmp.path().join("pacer"),
            Default::default(),
            100.0,
        );
        let item = serde_json::json!({"id":"budget_warn:run_a","kind":"question","since":80});
        assert_eq!(
            apply_workflow_store(&ctx, vec![item.clone()]).unwrap()[0]["since"],
            100.0
        );
        let path = ctx.pacer_home.join("state/attention.json");
        pacer_foundation::fsutil::write_private(
            &path,
            br#"{"budget_warn:run_a":{"since":100,"dismissedSince":100},"update:v1":{"since":1}}"#,
        )
        .unwrap();
        assert!(
            apply_workflow_store(&ctx, vec![item.clone()])
                .unwrap()
                .is_empty()
        );
        apply_workflow_store(&ctx, vec![]).unwrap();
        ctx.now = 200.0;
        assert_eq!(
            apply_workflow_store(&ctx, vec![item]).unwrap()[0]["since"],
            200.0
        );
        let store: Value = pacer_foundation::fsutil::read_json(&path).unwrap();
        assert_eq!(store["update:v1"]["since"], 1);
    }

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
