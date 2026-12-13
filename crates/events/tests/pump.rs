#![allow(clippy::unwrap_used)]
mod support;
use pacer_events::{Pump, RecordingNotifier, TickOpts};
use serde_json::{Value, json};
use std::sync::Arc;
use support::*;

fn pump(inputs: Arc<Inputs>) -> (Pump, Arc<RecordingNotifier>) {
    let notifier = Arc::new(RecordingNotifier::new());
    (Pump::new(inputs, notifier.clone()), notifier)
}
const POLL: TickOpts = TickOpts {
    poll: true,
    reconcile: false,
};

#[test]
fn a_first_tick_publishes_state_and_a_quiet_second_tick_publishes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    insert(home, &task(A, "running", 1000.0), 1000.0);
    let (pump, _) = pump(Arc::new(Inputs::with_status(status("normal"))));
    let first = pump.tick(&ctx(home, 1010.0), POLL).unwrap();
    let kinds: Vec<_> = first.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["budget", "mode", "task"], "{first:?}");
    // The first mode has no previous one, so it raises no alert.
    assert_eq!(first[1]["data"]["previous"], Value::Null);
    let again = pump.tick(&ctx(home, 1011.0), POLL).unwrap();
    assert!(again.is_empty(), "{again:?}");
    // The first budgets-refreshed activity line is published as an entity before the batch.
    assert_eq!(types(home), ["entity", "budget", "mode", "task"]);
    let seqs: Vec<_> = outbox(home)
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, [1, 2, 3, 4]);
}

#[test]
fn only_changed_task_data_is_republished_and_progress_is_coalesced_to_one_second() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    insert(home, &task(A, "running", 1000.0), 1000.0);
    let (pump, _) = pump(Arc::new(Inputs::with_status(status("normal"))));
    pump.tick(&ctx(home, 1010.0), POLL).unwrap();
    let progress = |phase: &str| {
        let phase = phase.to_owned();
        move |t: &mut Value| {
            t["progress"] =
                json!({"phase":phase,"lastOutputAt":1010.2,"files":1,"commits":0,"logBytes":10})
        }
    };
    update(home, A, 1010.3, progress("working"));
    // A progress-only change inside the same second as the last event is held back (FIX14).
    let held = pump.tick(&ctx(home, 1010.5), POLL).unwrap();
    assert!(held.iter().all(|e| e["type"] != "task"), "{held:?}");
    let later = pump.tick(&ctx(home, 1012.0), POLL).unwrap();
    let task = later.iter().find(|e| e["type"] == "task").unwrap();
    assert_eq!(task["data"]["progress"]["phase"], "working");
    assert_eq!(task["data"]["currentAttempt"]["phase"], "working");
    assert_eq!(task["data"]["currentAttempt"]["executor"], "codex");
}

#[test]
fn a_failed_task_alerts_once_with_an_activity_line_and_a_notify_candidate() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    insert(home, &task(A, "running", 1000.0), 1000.0);
    let (pump, _) = pump(Arc::new(Inputs::with_status(status("normal"))));
    pump.tick(&ctx(home, 1010.0), POLL).unwrap();
    update(home, A, 1020.0, |t| t["state"] = json!("failed"));
    let events = pump.tick(&ctx(home, 1021.0), POLL).unwrap();
    let alert = events.iter().find(|e| e["type"] == "alert").unwrap();
    assert_eq!(alert["data"]["key"], format!("task-{A}"));
    assert_eq!(alert["data"]["title"], "Task failed on Codex");
    assert_eq!(alert["data"]["level"], "warn");
    assert_eq!(alert["data"]["notification"]["kind"], "failed");
    let log = std::fs::read_to_string(home.join("state/activity.jsonl")).unwrap_or_default();
    assert!(
        log.contains("failed “Task t-20261210-100000-aaaa”"),
        "{log}"
    );
    let again = pump.tick(&ctx(home, 1030.0), POLL).unwrap();
    assert!(again.iter().all(|e| e["type"] != "alert"), "{again:?}");
}

#[test]
fn a_quick_success_is_quiet_but_a_panel_task_or_a_long_one_alerts() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    insert(home, &task(A, "running", 1000.0), 1000.0);
    insert(home, &task(B, "running", 1000.0), 1000.0);
    let (pump, _) = pump(Arc::new(Inputs::with_status(status("normal"))));
    pump.tick(&ctx(home, 1010.0), POLL).unwrap();
    update(home, A, 1020.0, |t| t["state"] = json!("done"));
    update(home, B, 1020.0, |t| {
        t["state"] = json!("done");
        t["fromPanel"] = json!(true);
    });
    let events = pump.tick(&ctx(home, 1021.0), POLL).unwrap();
    let keys: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "alert")
        .map(|e| e["data"]["key"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(keys, [format!("task-{B}")]);
}

#[test]
fn mode_changes_alert_and_a_status_error_alerts_once_per_message() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let inputs = Arc::new(Inputs::with_status(status("normal")));
    let (pump, _) = pump(inputs.clone());
    pump.tick(&ctx(home, 1010.0), TickOpts::default()).unwrap();
    *inputs.status.lock().unwrap() = Some(Ok(status("emergency")));
    let events = pump.tick(&ctx(home, 1030.0), TickOpts::default()).unwrap();
    let alert = events.iter().find(|e| e["type"] == "alert").unwrap();
    assert_eq!(alert["data"]["key"], "mode");
    assert_eq!(alert["data"]["level"], "warn");
    assert_eq!(
        alert["data"]["body"],
        "normal -> emergency (strategy default)"
    );
    *inputs.status.lock().unwrap() = Some(Err("usage store unreadable".into()));
    let first = pump.tick(&ctx(home, 1050.0), TickOpts::default()).unwrap();
    assert_eq!(first[0]["data"]["key"], "status-error");
    let second = pump.tick(&ctx(home, 1070.0), TickOpts::default()).unwrap();
    assert!(second.is_empty(), "{second:?}");
}

#[test]
fn quota_alerts_wait_thirty_minutes_per_provider_and_verdict() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let inputs = Arc::new(Inputs::with_status(status("normal")));
    let (pump, _) = pump(inputs.clone());
    pump.tick(&ctx(home, 1010.0), TickOpts::default()).unwrap();
    let with = |verdict: &str| {
        let mut s = status("normal");
        s["providers"][0]["verdict"] = json!(verdict);
        s
    };
    let quota = |events: &[Value]| events.iter().filter(|e| e["type"] == "alert").count();
    *inputs.status.lock().unwrap() = Some(Ok(with("EXHAUSTED")));
    assert_eq!(
        quota(&pump.tick(&ctx(home, 1030.0), TickOpts::default()).unwrap()),
        1
    );
    *inputs.status.lock().unwrap() = Some(Ok(with("ON_PACE")));
    pump.tick(&ctx(home, 1050.0), TickOpts::default()).unwrap();
    *inputs.status.lock().unwrap() = Some(Ok(with("EXHAUSTED")));
    assert_eq!(
        quota(&pump.tick(&ctx(home, 1070.0), TickOpts::default()).unwrap()),
        0,
        "inside the guard"
    );
    *inputs.status.lock().unwrap() = Some(Ok(with("ON_PACE")));
    pump.tick(&ctx(home, 3000.0), TickOpts::default()).unwrap();
    *inputs.status.lock().unwrap() = Some(Ok(with("EXHAUSTED")));
    assert_eq!(
        quota(&pump.tick(&ctx(home, 3030.0), TickOpts::default()).unwrap()),
        1
    );
}

#[test]
fn an_expired_pause_publishes_removed_and_deletes_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    std::fs::create_dir_all(home.join("state")).unwrap();
    std::fs::write(
        home.join("state/pause.json"),
        r#"{"until":1500,"reason":null,"by":null}"#,
    )
    .unwrap();
    let (pump, _) = pump(Arc::new(Inputs::with_status(status("normal"))));
    let early = pump.tick(&ctx(home, 1400.0), TickOpts::default()).unwrap();
    assert!(early.iter().all(|e| e["type"] != "pause"));
    assert!(home.join("state/pause.json").exists());
    let events = pump.tick(&ctx(home, 1600.0), TickOpts::default()).unwrap();
    let pause = events.iter().find(|e| e["type"] == "pause").unwrap();
    assert_eq!(pause["data"], json!({"removed": true}));
    assert!(!home.join("state/pause.json").exists());
}

#[test]
fn a_pause_written_while_publishing_is_not_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    std::fs::create_dir_all(home.join("state")).unwrap();
    // A different (still valid) pause than the one the pump read: left alone.
    std::fs::write(
        home.join("state/pause.json"),
        r#"{"until":9999999999,"reason":null,"by":null}"#,
    )
    .unwrap();
    let (pump, _) = pump(Arc::new(Inputs::with_status(status("normal"))));
    let events = pump.tick(&ctx(home, 1600.0), TickOpts::default()).unwrap();
    assert!(events.iter().all(|e| e["type"] != "pause"));
    assert!(home.join("state/pause.json").exists());
}

#[test]
fn a_running_task_without_progress_is_stalled_but_one_with_a_question_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let mut quiet = task(A, "running", 1000.0);
    quiet["attemptStartedAt"] = json!(1000.0);
    quiet["progress"] =
        json!({"phase":"idle","lastOutputAt":1000.0,"files":0,"commits":0,"logBytes":5});
    let mut asking = task(B, "running", 1000.0);
    asking["attemptStartedAt"] = json!(1000.0);
    asking["question"] = json!({"text":"which?","at":1001.0});
    insert(home, &quiet, 1000.0);
    insert(home, &asking, 1000.0);
    let inputs = Arc::new(Inputs::with_status(status("normal")));
    *inputs.no_progress.lock().unwrap() = 120.0;
    let (pump, notifier) = pump(inputs);
    let events = pump.tick(&ctx(home, 1200.0), POLL).unwrap();
    let phase_of = |id: &str| {
        events
            .iter()
            .find(|e| e["type"] == "task" && e["data"]["id"] == id)
            .map(|e| e["data"]["progress"]["phase"].clone())
    };
    assert_eq!(phase_of(A), Some(json!("stalled")));
    assert_ne!(phase_of(B), Some(json!("stalled")));
    // No presenter client is registered, so the Notifier gets it, at the default level.
    let messages = notifier.messages();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].key.starts_with(&format!("stalled:{A}")));
}

#[test]
fn a_registered_presenter_receives_a_notify_entity_and_the_ledger_stops_repeats() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    std::fs::create_dir_all(home.join("state")).unwrap();
    std::fs::write(
        home.join("state/clients.json"),
        json!([{"client_id":"c1","kind":"desktop","version":"1","notifier":true,"registeredAt":1000,"heartbeatAt":1195}]).to_string(),
    )
    .unwrap();
    let inputs = Arc::new(Inputs::with_status(status("normal")));
    inputs
        .items
        .lock()
        .unwrap()
        .push(json!({"id":"update:x","kind":"update","severity":"decide",
        "title":"Update ready","detail":"v2","actions":[],"since":1000,"notify":"important"}));
    let (pump, notifier) = pump(inputs);
    let events = pump.tick(&ctx(home, 1200.0), TickOpts::default()).unwrap();
    let notify = events
        .iter()
        .find(|e| e["data"]["kind"] == "notify")
        .unwrap();
    assert_eq!(notify["data"]["id"], "update:x:1000");
    assert_eq!(notify["data"]["value"]["recipients"], json!(["c1"]));
    assert!(notifier.messages().is_empty());
    let ledger: Value =
        serde_json::from_str(&std::fs::read_to_string(home.join("state/notified.json")).unwrap())
            .unwrap();
    assert!(ledger.get("update:x:1000").is_some());
    let again = pump.tick(&ctx(home, 1230.0), TickOpts::default()).unwrap();
    assert!(again.iter().all(|e| e["data"]["kind"] != "notify"));
}

#[test]
fn level_off_delivers_nothing_and_level_important_skips_quiet_items() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let inputs = Arc::new(Inputs::with_status(status("normal")));
    inputs.items.lock().unwrap().push(json!({"id":"quiet","kind":"x","severity":"decide","title":"t","detail":"d","actions":[],"since":1,"notify":"all"}));
    let (pump, notifier) = pump(inputs);
    pump.tick(&ctx(home, 1200.0), TickOpts::default()).unwrap();
    assert!(notifier.messages().is_empty());
    std::fs::write(home.join("settings.json"), r#"{"notifications":"all"}"#).unwrap();
    pump.tick(&ctx(home, 1230.0), TickOpts::default()).unwrap();
    assert_eq!(notifier.messages().len(), 1);
    std::fs::write(home.join("settings.json"), r#"{"notifications":"off"}"#).unwrap();
    std::fs::write(home.join("state/notified.json"), "{}").unwrap();
    pump.tick(&ctx(home, 1260.0), TickOpts::default()).unwrap();
    assert_eq!(notifier.messages().len(), 1);
}

#[test]
fn entity_rows_publish_on_change_and_removals_come_first() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let inputs = Arc::new(Inputs::with_status(status("normal")));
    let row = |kind: &str, id: &str, v: Value| pacer_events::EntityRow {
        kind: kind.into(),
        id: id.into(),
        value: v,
    };
    *inputs.entities.lock().unwrap() = vec![
        row("repo", "r1", json!({"n":1})),
        row("counts", "counts", json!({"c":1})),
    ];
    let (pump, _) = pump(inputs.clone());
    let first = pump.tick(&ctx(home, 1200.0), TickOpts::default()).unwrap();
    assert_eq!(first.iter().filter(|e| e["type"] == "entity").count(), 2);
    *inputs.entities.lock().unwrap() = vec![row("counts", "counts", json!({"c":2}))];
    let second = pump.tick(&ctx(home, 1230.0), TickOpts::default()).unwrap();
    let entities: Vec<_> = second.iter().filter(|e| e["type"] == "entity").collect();
    assert_eq!(entities[0]["data"]["removed"], true);
    assert_eq!(entities[1]["data"]["kind"], "counts");
}

fn quiet_running(id: &str) -> Value {
    let mut quiet = task(id, "running", 1000.0);
    quiet["attemptStartedAt"] = json!(1000.0);
    quiet["progress"] =
        json!({"phase":"idle","lastOutputAt":1000.0,"files":0,"commits":0,"logBytes":5});
    quiet
}

#[test]
fn a_liveness_stalled_item_still_interrupts_at_the_default_level() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    insert(home, &quiet_running(A), 1000.0);
    let inputs = Arc::new(Inputs::with_status(status("normal")));
    *inputs.no_progress.lock().unwrap() = 120.0;
    // The read model raised the same id from liveness, at the level `all`.
    inputs.items.lock().unwrap().push(json!({
        "id": format!("stalled:{A}"), "kind": "stalled", "severity": "blocked", "repo": null,
        "title": "t", "detail": "No progress", "raisedAt": 1000.0, "since": 1000.0,
        "actions": [], "notify": "all", "taskId": A,
    }));
    let (pump, notifier) = pump(inputs);
    pump.tick(&ctx(home, 1200.0), POLL).unwrap();
    let messages = notifier.messages();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].key.starts_with(&format!("stalled:{A}")));
}

#[test]
fn without_a_no_progress_threshold_nothing_is_stalled() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    insert(home, &quiet_running(A), 1000.0);
    let inputs = Arc::new(Inputs::with_status(status("normal")));
    *inputs.no_progress.lock().unwrap() = 0.0;
    let (pump, notifier) = pump(inputs);
    let events = pump.tick(&ctx(home, 100_000.0), POLL).unwrap();
    let task = events.iter().find(|e| e["type"] == "task").unwrap();
    assert_ne!(task["data"]["progress"]["phase"], "stalled");
    assert!(notifier.messages().is_empty());
}

#[test]
fn a_checkpoint_drops_session_rows_left_by_the_typescript_pump() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    insert(home, &task(A, "running", 1000.0), 1000.0);
    let (pump, _) = pump(Arc::new(Inputs::with_status(status("normal"))));
    pump.tick(&ctx(home, 1010.0), POLL).unwrap();
    let mut store = pacer_store::TaskStore::open(home).unwrap();
    let db = store.connection().unwrap();
    db.execute("INSERT INTO pump_session(task_id) VALUES(?)", [A])
        .unwrap();
    // A change to the task selects it again; its checkpoint drops the row.
    update(home, A, 1020.0, |t| t["title"] = json!("renamed"));
    pump.tick(&ctx(home, 1022.0), POLL).unwrap();
    let rows: i64 = db
        .query_row("SELECT COUNT(*) FROM pump_session", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn failed_model_inputs_preserve_entities_and_defer_notifications_until_next_tick() {
    for source in ["attention", "entities"] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let inputs = Arc::new(Inputs::with_status(status("normal")));
        inputs
            .entities
            .lock()
            .unwrap()
            .push(pacer_events::EntityRow {
                kind: "planner".into(),
                id: "planner".into(),
                value: json!({"id":"planner"}),
            });
        let (pump, notifier) = pump(inputs.clone());
        pump.tick(&ctx(home, 1000.0), POLL).unwrap();
        let seen = std::fs::read(home.join("link/entities-seen.json")).unwrap();
        inputs.items.lock().unwrap().push(json!({"id":"pending","kind":"question","severity":"blocked","title":"Answer","detail":"Question","actions":[],"since":1010,"notify":"important"}));
        *inputs.read_error.lock().unwrap() = Some(source.into());
        let seq = pacer_store::read_latest(&ctx(home, 1020.0))["seq"].clone();
        let error = pump.tick(&ctx(home, 1020.0), POLL).unwrap_err();
        assert!(error.to_string().contains(source), "{error}");
        assert_eq!(
            std::fs::read(home.join("link/entities-seen.json")).unwrap(),
            seen
        );
        assert_eq!(pacer_store::read_latest(&ctx(home, 1020.0))["seq"], seq);
        assert!(notifier.messages().is_empty());
        *inputs.read_error.lock().unwrap() = None;
        pump.tick(&ctx(home, 1020.5), POLL).unwrap();
        let messages = notifier.messages();
        assert_eq!(messages.len(), 1, "{source}: {messages:?}");
        assert!(messages[0].key.starts_with("pending:"));
    }
}
