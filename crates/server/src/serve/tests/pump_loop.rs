#![allow(clippy::unwrap_used)]
use super::*;
use pacer_events::RecordingNotifier;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};

struct StoreLock(std::process::Child);
impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct LockedInputs {
    serve: ServeInputs,
    held: Mutex<Option<StoreLock>>,
    lock: AtomicBool,
    workflow_home: std::path::PathBuf,
}
impl PumpInputs for LockedInputs {
    fn status(&self, _: &Ctx) -> Result<Value, String> {
        Ok(json!({}))
    }
    fn title(&self, _: &Value) -> String {
        String::new()
    }
    fn account_model(&self, _: &Value) -> (Option<String>, Option<String>) {
        (None, None)
    }
    fn attention_checked(&self, ctx: &Ctx, view: &PassView<'_>) -> Result<Vec<Value>, String> {
        if self.lock.swap(false, Ordering::SeqCst) {
            // WAL permits writers alongside readers. Drop the cached model
            // and use a separate process's rollback-journal exclusive lock:
            // opening/closing other file descriptors cannot release its lock.
            *self.serve.model.lock().unwrap() = ReadModel::new();
            let child = std::process::Command::new("python3")
                .args(["-c", "import sqlite3,sys; db=sqlite3.connect(sys.argv[1]); db.execute('PRAGMA journal_mode=DELETE'); db.execute('BEGIN EXCLUSIVE'); print('locked',flush=True); sys.stdin.readline()"])
                .arg(self.workflow_home.join("state/tasks.db"))
                .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
                .spawn().unwrap();
            let mut held = StoreLock(child);
            use std::io::BufRead;
            let mut line = String::new();
            std::io::BufReader::new(held.0.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            *self.held.lock().unwrap() = Some(held);
            assert_eq!(line.trim(), "locked");
            let probe =
                rusqlite::Connection::open(self.workflow_home.join("state/tasks.db")).unwrap();
            probe.busy_timeout(Duration::ZERO).unwrap();
            assert!(
                probe
                    .query_row("SELECT count(*) FROM workflow_runs", [], |r| r
                        .get::<_, i64>(0))
                    .is_err()
            );
        }
        self.serve.attention_checked(
            &Ctx {
                pacer_home: self.workflow_home.clone(),
                ..ctx.clone()
            },
            view,
        )
    }
    fn entities_checked(&self, ctx: &Ctx, view: &PassView<'_>) -> Result<Vec<EntityRow>, String> {
        self.serve.entities_checked(
            &Ctx {
                pacer_home: self.workflow_home.clone(),
                ..ctx.clone()
            },
            view,
        )
    }
}

#[test]
fn locked_workflow_snapshot_keeps_entities_attention_and_retries_next_tick() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().join("home"),
        dir.path().join("pacer"),
        Default::default(),
        1000.0,
    );
    let workflow_home = dir.path().join("workflow");
    std::fs::create_dir_all(workflow_home.join("state")).unwrap();
    let db = rusqlite::Connection::open(workflow_home.join("state/tasks.db")).unwrap();
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../read-model/tests/fixtures/workflow-read-pattern.json"
    ))
    .unwrap();
    db.execute_batch(fixture["schema"].as_str().unwrap())
        .unwrap();
    db.execute_batch("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,orchestrator_state) VALUES('run_fixture','test',1,'/tmp/fixture','B','Ship','running','{}',1,10,20,'blocked');").unwrap();
    drop(db);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let core = Arc::new(super::super::core_child::CoreChild::unavailable());
    let inputs = Arc::new(LockedInputs {
        serve: ServeInputs {
            cache: StatusCache::new(crate::native::status_runtime::serve_runtime(core)),
            handle: runtime.handle().clone(),
            model: Mutex::new(ReadModel::new()),
            last: Mutex::new(None),
        },
        held: Mutex::new(None),
        lock: AtomicBool::new(false),
        workflow_home,
    });
    let notifier = Arc::new(RecordingNotifier::new());
    let pump = Pump::new(inputs.clone(), notifier.clone());
    let poll = TickOpts {
        poll: true,
        reconcile: false,
    };
    pump.tick(&ctx, poll).unwrap();
    let seen_path = ctx.pacer_home.join("link/entities-seen.json");
    let seen = std::fs::read_to_string(&seen_path).unwrap();
    assert!(seen.contains("orchestrator_failed:run_fixture"));
    let attention_path = inputs.workflow_home.join("state/attention.json");
    let attention = std::fs::read(&attention_path).ok();
    let seq = pacer_store::read_latest(&ctx)["seq"].as_u64().unwrap();
    let notified = notifier.messages().len();
    inputs.lock.store(true, Ordering::SeqCst);
    let result = pump.tick(
        &Ctx {
            now: 1020.0,
            ..ctx.clone()
        },
        poll,
    );
    assert_eq!(std::fs::read_to_string(&seen_path).unwrap(), seen);
    assert_eq!(std::fs::read(&attention_path).ok(), attention);
    let outbox = std::fs::read_to_string(ctx.pacer_home.join("link/outbox.jsonl")).unwrap();
    for event in outbox
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["seq"].as_u64().unwrap() > seq)
    {
        assert_ne!(event["data"]["removed"], true, "no entity removal: {event}");
        assert_ne!(
            event["data"]["kind"], "notify",
            "no notification acknowledgement: {event}"
        );
    }
    assert_eq!(notifier.messages().len(), notified);
    let error = result.unwrap_err().to_string();
    assert!(error.contains("locked"), "diagnostic: {error}");
    drop(inputs.held.lock().unwrap().take());
    let db = rusqlite::Connection::open(inputs.workflow_home.join("state/tasks.db")).unwrap();
    db.execute_batch("UPDATE workflow_runs SET spent='{\"orchestrator_turns\":60}', reason='turn budget spent' WHERE id='run_fixture';").unwrap();
    let events = pump
        .tick(
            &Ctx {
                now: 1020.5,
                ..ctx.clone()
            },
            poll,
        )
        .unwrap();
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "entity" && e["data"]["id"] == "budget_spent:run_fixture"),
        "retry immediately publishes recovered attention: {events:?}"
    );
}
