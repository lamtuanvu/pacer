#![allow(clippy::unwrap_used)]
use pacer_store::{StoreError, TaskFilter, TaskStore, is_task_id, retention_eligible};
use serde_json::{Value, json};
use std::{fs, thread, time::Duration, time::Instant};

const ID: &str = "t-20261101-184223-ea3b";
fn task() -> Value {
    json!({"id":ID,"rev":1,"state":"queued","createdAt":1000.0,"brief":{"repo":"/tmp/repo"},"attempts":[],"futureField":{"nested":[1,2]}})
}

#[test]
fn query_filter_matches_id_suffix_title_and_goal_case_insensitively() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    let keepalive = json!({"id":"t-20261110-093000-d90f","rev":1,"state":"done","createdAt":1000.0,"title":"Add SSH keepalive","brief":{"repo":"/tmp/repo","goal":"keep long sessions alive"},"attempts":[]});
    let webhook = json!({"id":"t-20261110-093005-e11f","rev":1,"state":"done","createdAt":1005.0,"title":"Payments webhook retry","brief":{"repo":"/tmp/repo","goal":"stop failed webhooks"},"attempts":[]});
    store.insert(&keepalive, 1000.0).unwrap();
    store.insert(&webhook, 1005.0).unwrap();
    let mut ids = |query: &str| -> Vec<String> {
        let mut rows = store
            .list(&TaskFilter {
                query: Some(query),
                ..Default::default()
            })
            .unwrap()
            .iter()
            .map(|record| record["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        rows.sort();
        rows
    };
    // The whole id, the short suffix users copy, and case-insensitive multi-word titles and goals.
    assert_eq!(
        ids("t-20261110-093000-D90F"),
        vec!["t-20261110-093000-d90f"]
    );
    assert_eq!(ids("ssh KEEP"), vec!["t-20261110-093000-d90f"]);
    assert_eq!(ids("WEBHOOK"), vec!["t-20261110-093005-e11f"]);
    // Every word must appear somewhere in the id, title or goal.
    assert_eq!(ids("keepalive alive"), vec!["t-20261110-093000-d90f"]);
    assert_eq!(ids("webhook ssh"), Vec::<String>::new());
    assert_eq!(ids("zzznope"), Vec::<String>::new());
}

#[test]
fn schema_write_read_filters_and_cas() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(dir.path().join("state/tasks.db"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(dir.path().join("state"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        // SQLite is the only record: no `tasks/` directory is created (A5).
        assert!(!dir.path().join("tasks").exists());
    }
    assert!(is_task_id(ID));
    assert!(!is_task_id("t-20261101-184223-ea3g"));
    let schema: i64 = store.connection().unwrap().query_row("SELECT count(*) FROM sqlite_master WHERE name IN ('tasks','task_first_settle','tasks_state','tasks_updated_at','tasks_created_at','tasks_retention')", [], |r| r.get(0)).unwrap();
    assert_eq!(schema, 6);
    store.insert(&task(), 1000.0).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["-wal", "-shm"] {
            let path = dir.path().join(format!("state/tasks.db{suffix}"));
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
    assert_eq!(store.list_active_and_recent(2000.0).unwrap().len(), 1);
    assert!(store.list_live().unwrap().is_empty());
    assert_eq!(
        store.insert(&task(), 1000.0).unwrap_err().to_string(),
        "task id collision"
    );
    assert_eq!(
        store.read(ID).unwrap().unwrap()["futureField"],
        task()["futureField"]
    );
    assert_eq!(
        store
            .list(&TaskFilter {
                states: Some(&["queued"]),
                ..Default::default()
            })
            .unwrap()
            .len(),
        1
    );
    assert!(
        store
            .list(&TaskFilter {
                states: Some(&[]),
                ..Default::default()
            })
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .list(&TaskFilter {
                before: Some(ID),
                ..Default::default()
            })
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .list(&TaskFilter {
                updated_since: Some(2000.0),
                ..Default::default()
            })
            .unwrap()
            .is_empty()
    );
    let version = store.version().unwrap();
    let running = store
        .update(ID, 1, 1999.0, |v| v["state"] = json!("running"))
        .unwrap();
    assert_eq!(running["rev"], 2);
    let changed = store
        .update(ID, 2, 2000.0, |v| {
            v["state"] = json!("stopped");
            v["review"] = json!({"at":2001.0});
            v["live"] = json!({"pid":42});
        })
        .unwrap();
    assert_eq!(store.list_live().unwrap().len(), 1);
    assert_eq!(changed["rev"], 3);
    assert_eq!(changed["settledAt"], 2000.0);
    assert_eq!(
        store.read(ID).unwrap().unwrap()["futureField"],
        task()["futureField"]
    );
    assert_ne!(store.version().unwrap(), version);
    assert!(matches!(
        store.update(ID, 1, 2002.0, |_| {}),
        Err(StoreError::Conflict)
    ));
    let first: f64 = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT at FROM task_first_settle WHERE task_id=?",
            [ID],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(first, 2000.0);
    // `reattach` (stopped -> running) leaves the settled states.
    let reopened = store
        .update(ID, 3, 2003.0, |v| v["state"] = json!("running"))
        .unwrap();
    assert!(reopened.get("settledAt").is_none());
    let resettled = store
        .update(ID, 4, 2004.0, |v| v["state"] = json!("failed"))
        .unwrap();
    assert_eq!(resettled["settledAt"], 2004.0);
    let first: f64 = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT at FROM task_first_settle WHERE task_id=?",
            [ID],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(first, 2000.0);
    assert_eq!(
        store
            .list(&TaskFilter {
                states: Some(&["failed"]),
                settled_before: Some(2005.0),
                limit: Some(1),
                ..Default::default()
            })
            .unwrap()
            .len(),
        1
    );
    assert_eq!(store.read(ID).unwrap().unwrap(), resettled);
    // No JSON copy is written (A5).
    assert!(!dir.path().join(format!("tasks/{ID}.json")).exists());
}

#[test]
fn list_active_and_recent_keeps_stale_needs_input() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    let mut old = task();
    old["id"] = json!("t-20261101-000000-abcd");
    old["state"] = json!("needs_input");
    old["createdAt"] = json!(100.0);
    old["question"] = json!({"text":"Which?","at":100.0}); // no answer -> still waiting
    store.insert(&old, 100.0).unwrap();
    // A purely done task far outside the recency window must not be selected.
    let mut settled = task();
    settled["id"] = json!("t-20261101-000000-ef01");
    settled["state"] = json!("done");
    settled["createdAt"] = json!(50.0);
    store.insert(&settled, 50.0).unwrap();
    // Well after 24h: the needs_input task is still selected, the done one is not.
    let rows = store.list_active_and_recent(1_000_000.0).unwrap();
    let ids: Vec<_> = rows.iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"t-20261101-000000-abcd"), "{ids:?}");
    assert!(!ids.contains(&"t-20261101-000000-ef01"), "{ids:?}");
}

#[test]
fn list_active_and_recent_only_keeps_unanswered_needs_input() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    // Open: still awaiting the answer.
    let mut open = task();
    open["id"] = json!("t-20261101-000000-abcd");
    open["state"] = json!("needs_input");
    open["createdAt"] = json!(100.0);
    open["question"] = json!({"text":"Which?","at":100.0});
    store.insert(&open, 100.0).unwrap();
    // Answered via the retry path.
    let mut answered = task();
    answered["id"] = json!("t-20261101-000000-ef01");
    answered["state"] = json!("needs_input");
    answered["createdAt"] = json!(100.0);
    answered["question"] = json!({"text":"Which?","answer":"postgres","at":100.0});
    store.insert(&answered, 100.0).unwrap();
    // Superseded by a retry (question still recorded as unanswered).
    let mut retried = task();
    retried["id"] = json!("t-20261101-000000-face");
    retried["state"] = json!("needs_input");
    retried["createdAt"] = json!(100.0);
    retried["question"] = json!({"text":"Which?","at":100.0});
    retried["retriedBy"] = json!("t-20261101-000000-abcd");
    store.insert(&retried, 100.0).unwrap();
    // Dismissed by the user.
    let mut dismissed = task();
    dismissed["id"] = json!("t-20261101-000000-1ce5");
    dismissed["state"] = json!("needs_input");
    dismissed["createdAt"] = json!(100.0);
    dismissed["question"] = json!({"text":"Which?","at":100.0});
    dismissed["dismissed"] = json!(true);
    store.insert(&dismissed, 100.0).unwrap();
    // Well after 24h only the still-unanswered task is retained by state.
    let rows = store.list_active_and_recent(1_000_000.0).unwrap();
    let ids: Vec<_> = rows.iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"t-20261101-000000-abcd"), "{ids:?}");
    assert!(!ids.contains(&"t-20261101-000000-ef01"), "{ids:?}");
    assert!(!ids.contains(&"t-20261101-000000-face"), "{ids:?}");
    assert!(!ids.contains(&"t-20261101-000000-1ce5"), "{ids:?}");
}

#[test]
fn update_without_change_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    store.insert(&task(), 1000.0).unwrap();
    let before_version = store.version().unwrap();
    let state = task()["state"].as_str().unwrap().to_owned();
    let returned = store
        .update(ID, 1, 2000.0, |v| v["state"] = json!(state.clone()))
        .unwrap();
    assert_eq!(returned["rev"], 1);
    let after = store.read(ID).unwrap().unwrap();
    assert_eq!(after["rev"], 1);
    assert_eq!(store.version().unwrap(), before_version);

    // A real change still writes and bumps the revision as before.
    let changed = store
        .update(ID, 1, 2001.0, |v| v["state"] = json!("running"))
        .unwrap();
    assert_eq!(changed["rev"], 2);
}

#[test]
fn update_without_record_change_keeps_side_writes_and_runs_after() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    store.insert(&task(), 1000.0).unwrap();
    let mut after_ran = false;
    let returned = store
        .update_admitted_then(
            ID,
            1,
            2000.0,
            |db, _| {
                db.execute_batch("CREATE TABLE side(x INTEGER); INSERT INTO side VALUES (7);")?;
                Ok(())
            },
            |_, _| {
                after_ran = true;
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(returned["rev"], 1);
    assert!(after_ran);
    let db = rusqlite::Connection::open(dir.path().join("state/tasks.db")).unwrap();
    let x: i64 = db
        .query_row("SELECT x FROM side", [], |r| r.get(0))
        .unwrap();
    assert_eq!(x, 7);
}

#[test]
fn json_import_revision_and_external_invalidation() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = TaskStore::open(dir.path()).unwrap();
    first.insert(&task(), 1000.0).unwrap();
    let version = first.version().unwrap();
    let mut second = TaskStore::open(dir.path()).unwrap();
    second
        .update(ID, 1, 1010.0, |v| v["unknown"] = json!("kept"))
        .unwrap();
    assert_ne!(first.version().unwrap(), version);
    assert_eq!(first.read(ID).unwrap().unwrap()["unknown"], "kept");
    std::thread::sleep(Duration::from_millis(2));
    fs::create_dir_all(dir.path().join("tasks")).unwrap();
    let mut older = task();
    older["rev"] = json!(1);
    older["unknown"] = json!("stale");
    fs::write(
        dir.path().join("tasks/stale.tmp"),
        serde_json::to_vec(&older).unwrap(),
    )
    .unwrap();
    fs::rename(
        dir.path().join("tasks/stale.tmp"),
        dir.path().join(format!("tasks/{ID}.json")),
    )
    .unwrap();
    // Opens never import again after the one-time import; only an explicit
    // reconcile reads JSON. The stale (lower) revision loses the rev guard.
    assert_eq!(first.reconcile_json().unwrap(), 0);
    assert_eq!(first.read(ID).unwrap().unwrap()["unknown"], "kept");
    std::thread::sleep(Duration::from_millis(2));
    let mut newer = task();
    newer["rev"] = json!(3);
    newer["unknown"] = json!("imported");
    fs::write(
        dir.path().join("tasks/newer.tmp"),
        serde_json::to_vec(&newer).unwrap(),
    )
    .unwrap();
    fs::rename(
        dir.path().join("tasks/newer.tmp"),
        dir.path().join(format!("tasks/{ID}.json")),
    )
    .unwrap();
    assert_eq!(first.reconcile_json().unwrap(), 1);
    assert_eq!(first.read(ID).unwrap().unwrap()["unknown"], "imported");
    fs::write(dir.path().join("tasks/t-20261101-184224-ea3b.json"), b"{").unwrap();
    first.reconcile_json().unwrap();
    assert_eq!(first.list(&TaskFilter::default()).unwrap().len(), 1);
}

#[test]
fn open_does_not_wait_for_a_writer_when_schema_is_ready() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    // First open: creates the schema and runs the process's one import.
    TaskStore::open(&home).unwrap();
    let db_path = home.join("state/tasks.db");
    let writer = rusqlite::Connection::open(&db_path).unwrap();
    writer.busy_timeout(Duration::from_millis(5000)).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let opened = {
        let home = home.clone();
        let start = Instant::now();
        let handle = thread::spawn(move || TaskStore::open(&home).map(|_| ()));
        let result = handle.join().unwrap();
        (result, start.elapsed())
    };
    writer.execute_batch("ROLLBACK").unwrap();
    let (result, elapsed) = opened;
    result.unwrap();
    assert!(
        elapsed < Duration::from_secs(1),
        "open took {elapsed:?} while a writer held an IMMEDIATE transaction"
    );
}

#[test]
fn opening_an_unrelated_home_is_not_blocked_by_a_busy_import() {
    // Seed home A elsewhere and copy its database and a newer JSON copy in,
    // so the open below is this process's first open of A: its import runs,
    // and the external writer makes it wait on SQLite's busy timeout.
    let seed = tempfile::tempdir().unwrap();
    let mut seed_store = TaskStore::open(seed.path()).unwrap();
    seed_store.insert(&task(), 1000.0).unwrap();
    // As a TypeScript release leaves it: never versioned, so A imports once.
    seed_store
        .connection()
        .unwrap()
        .execute_batch("PRAGMA user_version=0")
        .unwrap();
    drop(seed_store);
    let dir = tempfile::tempdir().unwrap();
    let home_a = dir.path().join("a");
    fs::create_dir_all(home_a.join("state")).unwrap();
    fs::create_dir_all(home_a.join("tasks")).unwrap();
    fs::copy(
        seed.path().join("state/tasks.db"),
        home_a.join("state/tasks.db"),
    )
    .unwrap();
    let mut newer = task();
    newer["rev"] = json!(5);
    fs::write(
        home_a.join(format!("tasks/{ID}.json")),
        serde_json::to_vec(&newer).unwrap(),
    )
    .unwrap();
    let mut blocker = rusqlite::Connection::open(home_a.join("state/tasks.db")).unwrap();
    blocker.busy_timeout(Duration::from_millis(5000)).unwrap();
    let hold = blocker
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    // First open of A in this process: its JSON import waits for the writer.
    let waiting = {
        let home = home_a.clone();
        thread::spawn(move || {
            TaskStore::open(&home)
                .map(|mut store| store.read(ID).unwrap().map(|task| task["rev"].clone()))
        })
    };
    // Let the import reach its transaction, then exercise an unrelated home:
    // open it and write to it, each of which touches the signature memory.
    // Holding the process-global mutex across the busy wait would stall both.
    thread::sleep(Duration::from_millis(300));
    let start = Instant::now();
    let mut other = TaskStore::open(dir.path().join("b")).unwrap();
    other.insert(&task(), 1000.0).unwrap();
    let elapsed = start.elapsed();
    // The unrelated home was never delayed by the waiting import.
    assert!(
        elapsed < Duration::from_secs(1),
        "open and write of an unrelated home took {elapsed:?} while another \
         import waited on a busy writer"
    );
    // The waiter completes normally once the writer releases.
    hold.rollback().unwrap();
    drop(blocker);
    let imported = waiting.join().unwrap().unwrap();
    assert_eq!(imported, Some(json!(5)));
}

#[test]
fn a_second_open_never_imports_json_again() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let mut first = TaskStore::open(&home).unwrap();
    first.insert(&task(), 1000.0).unwrap();
    // A newer revision written straight to disk (an older binary's JSON-only write).
    let mut newer = task();
    newer["rev"] = json!(5);
    newer["unknown"] = json!("second-open");
    fs::create_dir_all(home.join("tasks")).unwrap();
    fs::write(
        home.join(format!("tasks/{ID}.json")),
        serde_json::to_vec(&newer).unwrap(),
    )
    .unwrap();
    let mut second = TaskStore::open(&home).unwrap();
    assert_eq!(second.read(ID).unwrap().unwrap()["rev"], 1);
    assert_eq!(second.reconcile_json().unwrap(), 1);
    assert_eq!(second.read(ID).unwrap().unwrap()["rev"], 5);
    assert_eq!(second.read(ID).unwrap().unwrap()["unknown"], "second-open");
}

#[test]
fn importing_copies_the_rows_already_hold_changes_no_row() {
    // A home a TypeScript release wrote: each row records its copy's mtime.
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    fs::create_dir_all(home.join("tasks")).unwrap();
    fs::write(
        home.join(format!("tasks/{ID}.json")),
        serde_json::to_vec(&task()).unwrap(),
    )
    .unwrap();
    {
        let mut store = TaskStore::open(&home).unwrap();
        store
            .connection()
            .unwrap()
            .execute_batch("PRAGMA user_version=0")
            .unwrap();
        // A TypeScript release never wrote the Rust import marker.
        fs::remove_file(home.join(pacer_store::JSON_IMPORT_MARKER)).unwrap();
    }
    let changes_before: i64 = rusqlite::Connection::open(home.join("state/tasks.db"))
        .unwrap()
        .query_row("SELECT count(*) FROM task_changes", [], |r| r.get(0))
        .unwrap();
    let mut store = TaskStore::open(&home).unwrap();
    let changes_after: i64 = store
        .connection()
        .unwrap()
        .query_row("SELECT count(*) FROM task_changes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(changes_after, changes_before);
    assert_eq!(store.reconcile_json().unwrap(), 0);
    assert_eq!(store.read(ID).unwrap().unwrap()["rev"], 1);
}

#[test]
fn failed_first_import_is_retried_on_the_next_open() {
    // A database this process has never opened (a new inode) that already
    // holds the task at revision 1, plus a newer JSON-only revision on disk.
    let seed = tempfile::tempdir().unwrap();
    let mut source = TaskStore::open(seed.path()).unwrap();
    source.insert(&task(), 1000.0).unwrap();
    source
        .connection()
        .unwrap()
        .execute_batch("PRAGMA user_version=0")
        .unwrap();
    drop(source);
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    fs::create_dir_all(home.join("state")).unwrap();
    fs::create_dir_all(home.join("tasks")).unwrap();
    fs::copy(
        seed.path().join("state/tasks.db"),
        home.join("state/tasks.db"),
    )
    .unwrap();
    let mut newer = task();
    newer["rev"] = json!(5);
    fs::write(
        home.join(format!("tasks/{ID}.json")),
        serde_json::to_vec(&newer).unwrap(),
    )
    .unwrap();
    // The first open's import meets a writer that holds the database past the
    // busy timeout, as during the TypeScript core's own startup import.
    let mut blocker = rusqlite::Connection::open(home.join("state/tasks.db")).unwrap();
    let hold = blocker
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let failed = TaskStore::open(&home);
    hold.rollback().unwrap();
    assert!(failed.is_err());
    // The failed import was not recorded, so the next open imports revision 5.
    let mut store = TaskStore::open(&home).unwrap();
    assert_eq!(store.read(ID).unwrap().unwrap()["rev"], 5);
}

#[test]
fn json_written_after_the_import_is_not_read_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    TaskStore::open(&home).unwrap();
    fs::create_dir_all(home.join("tasks")).unwrap();
    fs::write(
        home.join(format!("tasks/{ID}.json")),
        serde_json::to_vec(&task()).unwrap(),
    )
    .unwrap();
    let mut store = TaskStore::open(&home).unwrap();
    assert!(store.read(ID).unwrap().is_none());
}

/// A replaced `tasks.db` (new inode, no import recorded) is refused while the
/// import marker says the import ran: the frozen JSON is never re-imported
/// implicitly. A home with no marker (a TypeScript release's) still imports.
#[test]
fn open_after_inode_change_refuses_to_rebuild_from_json() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    TaskStore::open(&home).unwrap();
    // A JSON-only task, written directly (no SQL row at all yet).
    fs::create_dir_all(home.join("tasks")).unwrap();
    fs::write(
        home.join("tasks/new.tmp"),
        serde_json::to_vec(&task()).unwrap(),
    )
    .unwrap();
    fs::rename(
        home.join("tasks/new.tmp"),
        home.join(format!("tasks/{ID}.json")),
    )
    .unwrap();
    // Replace state/tasks.db with a fresh file (new inode), as a reset or
    // restore would while this process is alive.
    fs::remove_file(home.join("state/tasks.db")).unwrap();
    let _ = fs::remove_file(home.join("state/tasks.db-wal"));
    let _ = fs::remove_file(home.join("state/tasks.db-shm"));
    assert!(matches!(
        TaskStore::open(&home).err().unwrap(),
        StoreError::ImportRecoveryRequired
    ));
    fs::remove_file(home.join(pacer_store::JSON_IMPORT_MARKER)).unwrap();
    let mut reopened = TaskStore::open(&home).unwrap();
    assert_eq!(reopened.read(ID).unwrap().unwrap()["rev"], 1);
}

#[test]
fn open_creates_change_log_objects() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    let count: i64 = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name IN ('task_changes','task_changes_insert','task_changes_update')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 3);
    // The insert trigger logs a real change.
    store.insert(&task(), 1000.0).unwrap();
    let seq_after_insert: i64 = store
        .connection()
        .unwrap()
        .query_row("SELECT max(seq) FROM task_changes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(seq_after_insert, 1);
    // A real update (state change) logs a second row; a no-op does not.
    store
        .update(ID, 1, 1000.0, |v| v["state"] = json!("running"))
        .unwrap();
    let rows_after_update: i64 = store
        .connection()
        .unwrap()
        .query_row("SELECT count(*) FROM task_changes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows_after_update, 2);
    store
        .update(ID, 2, 1000.0, |v| v["state"] = json!("running"))
        .unwrap();
    let rows_after_noop: i64 = store
        .connection()
        .unwrap()
        .query_row("SELECT count(*) FROM task_changes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows_after_noop, 2);
}

#[test]
fn old_schema_without_change_log_gets_it_added_on_open() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("state")).unwrap();
    fs::create_dir_all(dir.path().join("tasks")).unwrap();
    let old = rusqlite::Connection::open(dir.path().join("state/tasks.db")).unwrap();
    old.execute_batch("CREATE TABLE tasks(id TEXT PRIMARY KEY, rev INTEGER, state TEXT, created_at REAL, updated_at REAL, settled_at REAL, repo TEXT, record TEXT NOT NULL, json_mtime REAL, archived INTEGER NOT NULL DEFAULT 0); CREATE INDEX tasks_state ON tasks(state); CREATE INDEX tasks_updated_at ON tasks(updated_at); CREATE INDEX tasks_created_at ON tasks(created_at); CREATE INDEX tasks_retention ON tasks(archived, settled_at); CREATE TABLE task_first_settle(task_id TEXT PRIMARY KEY, at REAL NOT NULL);").unwrap();
    let mut existing = task();
    existing["rev"] = json!(3);
    existing["state"] = json!("done");
    let record = serde_json::to_string(&existing).unwrap();
    old.execute(
        "INSERT INTO tasks(id,rev,state,created_at,updated_at,settled_at,repo,record,json_mtime,archived) VALUES(?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![ID, 3_i64, "done", 1000.0, 1000.0, 1000.0, "/tmp/repo", record, 1234.0, 0_i64],
    )
    .unwrap();
    drop(old);
    let mut store = TaskStore::open(dir.path()).unwrap();
    let count: i64 = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name IN ('task_changes','task_changes_insert','task_changes_update')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 3);
    let (rev, record, json_mtime): (i64, String, f64) = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT rev, record, json_mtime FROM tasks WHERE id=?",
            [ID],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(rev, 3);
    assert_eq!(record, serde_json::to_string(&existing).unwrap());
    assert_eq!(json_mtime, 1234.0);
}

#[test]
fn retention_predicate_matches_terminal_review_remote_and_paths() {
    let mut t = task();
    t["state"] = json!("done");
    t["settledAt"] = json!(1100.0);
    t["review"] = json!({"at":1100.0});
    assert!(retention_eligible(&t, 1, 100_000.0));
    for review in [json!(false), json!(null), json!(0), json!("")] {
        t["review"] = review;
        assert!(!retention_eligible(&t, 1, 100_000.0));
    }
    t["review"] = json!({"at":1100.0});
    assert!(!retention_eligible(&t, 0, 100_000.0));
    t["run"] = json!({"remoteWorktree":"/remote/worktree"});
    assert!(!retention_eligible(&t, 1, 100_000.0));
    t["run"] = json!({"mode":"new","workdir":"/"});
    assert!(!retention_eligible(&t, 1, 100_000.0));
}

#[test]
fn retention_rejects_days_above_typescript_safe_integer_limit() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    assert!(matches!(
        store.prune(9_007_199_254_740_992, true, 100_000.0),
        Err(StoreError::InvalidRecord)
    ));
}

#[test]
fn old_schema_migrates_and_replaced_database_reopens() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("state")).unwrap();
    let old = rusqlite::Connection::open(dir.path().join("state/tasks.db")).unwrap();
    old.execute_batch("CREATE TABLE tasks(id TEXT PRIMARY KEY, rev INTEGER, state TEXT, created_at REAL, updated_at REAL, settled_at REAL, repo TEXT, record TEXT NOT NULL)").unwrap();
    drop(old);
    let mut store = TaskStore::open(dir.path()).unwrap();
    store.insert(&task(), 1000.0).unwrap();
    let first = store.version().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut replacement = TaskStore::open(other.path()).unwrap();
    replacement.insert(&task(), 1000.0).unwrap();
    drop(replacement);
    fs::rename(dir.path().join("state"), dir.path().join("old-state")).unwrap();
    fs::rename(other.path().join("state"), dir.path().join("state")).unwrap();
    assert_eq!(store.read(ID).unwrap().unwrap()["rev"], 1);
    assert_ne!(store.version().unwrap(), first);
}

#[test]
fn import_rejects_each_invalid_record_branch_and_defaults_missing_revision() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    fs::create_dir_all(dir.path().join("tasks")).unwrap();
    let variants: Vec<Value> = vec![
        json!({"id":"wrong"}),
        {
            let mut v = task();
            v["createdAt"] = json!("bad");
            v
        },
        {
            let mut v = task();
            v["attempts"] = json!(null);
            v
        },
        {
            let mut v = task();
            v["attempts"] = json!([{"startedAt":"bad","endedAt":2}]);
            v
        },
        {
            let mut v = task();
            v["attempts"] = json!([{"startedAt":1,"endedAt":"bad"}]);
            v
        },
        {
            let mut v = task();
            v["state"] = json!("unknown");
            v
        },
        {
            let mut v = task();
            v["brief"]["repo"] = json!(null);
            v
        },
        {
            let mut v = task();
            v["rev"] = json!(0);
            v
        },
        {
            let mut v = task();
            v["rev"] = json!(1.5);
            v
        },
    ];
    for (index, mut value) in variants.into_iter().enumerate() {
        let id = format!("t-20261101-184223-{:04x}", index + 1);
        if index != 0 {
            value["id"] = json!(id);
        }
        let temp = dir.path().join(format!("tasks/{id}.tmp"));
        fs::write(&temp, serde_json::to_vec(&value).unwrap()).unwrap();
        fs::rename(temp, dir.path().join(format!("tasks/{id}.json"))).unwrap();
        // Opens import only once; reconcile explicitly to exercise each
        // invalid-record rejection branch.
        store.reconcile_json().unwrap();
        assert!(
            store.read(&id).unwrap().is_none(),
            "invalid variant {index}"
        );
    }
    let id = "t-20261101-184223-000a";
    let mut valid = task();
    valid["id"] = json!(id);
    valid.as_object_mut().unwrap().remove("rev");
    let temp = dir.path().join("tasks/default.tmp");
    fs::write(&temp, serde_json::to_vec(&valid).unwrap()).unwrap();
    fs::rename(temp, dir.path().join(format!("tasks/{id}.json"))).unwrap();
    store.reconcile_json().unwrap();
    assert_eq!(store.read(id).unwrap().unwrap()["rev"], 1);
}

#[test]
fn archive_restore_round_trip_collision_and_private_modes() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    let mut settled = task();
    settled["state"] = json!("done");
    settled["settledAt"] = json!(1100.0);
    settled["review"] = json!({"at":1100.0});
    store.insert(&settled, 1100.0).unwrap();
    fs::create_dir_all(dir.path().join("tasks")).unwrap();
    let log = dir.path().join(format!("tasks/{ID}.log"));
    let note = dir.path().join(format!("tasks/{ID}.md"));
    fs::write(&log, b"log text\nlog text\n").unwrap();
    fs::write(&note, b"notes").unwrap();

    let dry = store.prune(1, true, 100_000.0).unwrap();
    assert_eq!(dry.tasks.len(), 1);
    assert!(log.exists());
    assert_eq!(store.read(ID).unwrap().unwrap()["rev"], 1);

    let result = store.prune(1, false, 100_000.0).unwrap();
    assert_eq!(result.tasks.len(), 1);
    let archive = &result.tasks[0].archive_path;
    assert!(!log.exists());
    assert!(!note.exists());
    assert!(archive.join(format!("{ID}.log.gz")).exists());
    // No JSON copy is written into the archive (A5).
    assert!(!archive.join(format!("{ID}.json")).exists());
    assert_eq!(store.read(ID).unwrap().unwrap()["archived"], true);
    assert!(store.list(&TaskFilter::default()).unwrap().is_empty());
    assert_eq!(
        store
            .list(&TaskFilter {
                all: true,
                ..Default::default()
            })
            .unwrap()
            .len(),
        1
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [
            archive.clone(),
            archive.join(format!("{ID}.log.gz")),
            archive.join(format!("{ID}.md")),
        ] {
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode,
                if path.is_dir() { 0o700 } else { 0o600 },
                "{}",
                path.display()
            );
        }
    }

    fs::write(&note, b"collision").unwrap();
    assert!(matches!(
        store.restore(ID, 100_001.0),
        Err(StoreError::Conflict)
    ));
    assert_eq!(fs::read(&note).unwrap(), b"collision");
    assert!(archive.join(format!("{ID}.log.gz")).exists());
    fs::remove_file(&note).unwrap();
    fs::write(archive.join("unrelated"), b"keep").unwrap();
    let restored = store.restore(ID, 100_002.0).unwrap();
    assert_eq!(restored["rev"], 3);
    assert!(restored.get("archived").is_none());
    assert_eq!(fs::read(&log).unwrap(), b"log text\nlog text\n");
    assert_eq!(fs::read(&note).unwrap(), b"notes");
    assert_eq!(fs::read(archive.join("unrelated")).unwrap(), b"keep");
    assert_eq!(store.restore(ID, 100_003.0).unwrap()["rev"], 3);
}

#[test]
fn retention_keeps_live_worktree_and_rejects_archive_collision() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    let mut settled = task();
    settled["state"] = json!("done");
    settled["settledAt"] = json!(1100.0);
    settled["dismissed"] = json!(true);
    settled["worktree"] = json!(dir.path().to_str().unwrap());
    store.insert(&settled, 1100.0).unwrap();
    assert!(store.prune(1, false, 100_000.0).unwrap().tasks.is_empty());
    store
        .update(ID, 1, 2000.0, |v| {
            v.as_object_mut().unwrap().remove("worktree");
        })
        .unwrap();
    let archive = dir.path().join(format!("archive/1970-01/{ID}"));
    fs::create_dir_all(&archive).unwrap();
    assert!(matches!(
        store.prune(1, false, 100_000.0),
        Err(StoreError::Conflict)
    ));
    assert!(!dir.path().join(format!("tasks/{ID}.json")).exists());
    assert_eq!(store.read(ID).unwrap().unwrap()["archived"], Value::Null);
}

#[test]
fn failed_sql_commit_after_archive_rename_keeps_both_copies() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    let mut settled = task();
    settled["state"] = json!("done");
    settled["settledAt"] = json!(1100.0);
    settled["dismissed"] = json!(true);
    store.insert(&settled, 1100.0).unwrap();
    fs::create_dir_all(dir.path().join("tasks")).unwrap();
    let log = dir.path().join(format!("tasks/{ID}.log"));
    fs::write(&log, b"survives failure").unwrap();
    store.connection().unwrap().execute_batch("CREATE TRIGGER block_archive BEFORE UPDATE ON tasks BEGIN SELECT RAISE(ABORT, 'injected failure'); END;").unwrap();
    assert!(matches!(
        store.prune(1, false, 100_000.0),
        Err(StoreError::Sql(_))
    ));
    let archive = dir.path().join(format!("archive/1970-01/{ID}"));
    assert_eq!(fs::read(&log).unwrap(), b"survives failure");
    assert!(archive.join(format!("{ID}.log.gz")).exists());
    assert_eq!(store.read(ID).unwrap().unwrap()["archived"], Value::Null);
    // The next prune adopts the identical archive copy and commits.
    store
        .connection()
        .unwrap()
        .execute_batch("DROP TRIGGER block_archive")
        .unwrap();
    let again = store.prune(1, false, 100_001.0).unwrap();
    assert_eq!(again.tasks.len(), 1);
    assert!(!log.exists());
    assert_eq!(store.read(ID).unwrap().unwrap()["archived"], true);
    let mut text = String::new();
    std::io::Read::read_to_string(
        &mut flate2::read::GzDecoder::new(
            fs::File::open(archive.join(format!("{ID}.log.gz"))).unwrap(),
        ),
        &mut text,
    )
    .unwrap();
    assert_eq!(text, "survives failure");
}

#[test]
fn a_stale_archive_copy_that_differs_still_blocks_prune() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    let mut settled = task();
    settled["state"] = json!("done");
    settled["settledAt"] = json!(1100.0);
    settled["dismissed"] = json!(true);
    store.insert(&settled, 1100.0).unwrap();
    fs::create_dir_all(dir.path().join("tasks")).unwrap();
    let log = dir.path().join(format!("tasks/{ID}.log"));
    fs::write(&log, b"current").unwrap();
    let archive = dir.path().join(format!("archive/1970-01/{ID}"));
    fs::create_dir_all(&archive).unwrap();
    fs::write(archive.join(format!("{ID}.log.gz")), b"not the same").unwrap();
    assert!(matches!(
        store.prune(1, false, 100_000.0),
        Err(StoreError::Conflict)
    ));
    assert_eq!(fs::read(&log).unwrap(), b"current");
}

#[test]
fn retention_lock_contention_is_a_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    fs::create_dir_all(dir.path().join("orca")).unwrap();
    fs::write(dir.path().join("orca/task-retention.lock"), b"").unwrap();
    match store.prune(1, false, 100_000.0) {
        Err(StoreError::Admission(message)) => {
            assert_eq!(message, "task retention is already running");
        }
        other => panic!("expected retention busy, got {other:?}"),
    }
    match store.restore(ID, 100_000.0) {
        Err(StoreError::Admission(message)) => {
            assert_eq!(message, "task retention is already running");
        }
        other => panic!("expected retention busy, got {other:?}"),
    }
}

#[test]
fn failed_sql_commit_during_restore_keeps_archive_and_restored_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    let mut settled = task();
    settled["state"] = json!("done");
    settled["settledAt"] = json!(1100.0);
    settled["dismissed"] = json!(true);
    store.insert(&settled, 1100.0).unwrap();
    fs::create_dir_all(dir.path().join("tasks")).unwrap();
    let log = dir.path().join(format!("tasks/{ID}.log"));
    fs::write(&log, b"restore failure data").unwrap();
    let result = store.prune(1, false, 100_000.0).unwrap();
    let archive = &result.tasks[0].archive_path;
    store.connection().unwrap().execute_batch("CREATE TRIGGER block_restore BEFORE UPDATE ON tasks BEGIN SELECT RAISE(ABORT, 'injected failure'); END;").unwrap();
    assert!(matches!(
        store.restore(ID, 100_001.0),
        Err(StoreError::Sql(_))
    ));
    assert_eq!(fs::read(&log).unwrap(), b"restore failure data");
    assert!(archive.join(format!("{ID}.log.gz")).exists());
    let raw = rusqlite::Connection::open(dir.path().join("state/tasks.db")).unwrap();
    let record: String = raw
        .query_row("SELECT record FROM tasks WHERE id=?", [ID], |r| r.get(0))
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&record).unwrap()["archived"],
        true
    );
    raw.execute_batch("DROP TRIGGER block_restore").unwrap();
    // SQLite is the only record: the failed commit leaves the task archived,
    // with both the restored files and the archive kept. No JSON stands in.
    assert_eq!(store.read(ID).unwrap().unwrap()["archived"], true);
    assert!(!dir.path().join(format!("tasks/{ID}.json")).exists());
    // The next restore adopts the identical restored file and commits.
    let restored = store.restore(ID, 100_002.0).unwrap();
    assert_eq!(restored["archived"], Value::Null);
    assert_eq!(fs::read(&log).unwrap(), b"restore failure data");
    assert!(!archive.exists());
    // A restored file that differs from the archive is never overwritten.
    let result = store.prune(1, false, 100_003.0).unwrap();
    assert_eq!(result.tasks.len(), 1);
    fs::write(&log, b"someone else's file").unwrap();
    assert!(matches!(
        store.restore(ID, 100_004.0),
        Err(StoreError::Conflict)
    ));
    assert_eq!(fs::read(&log).unwrap(), b"someone else's file");
}

#[test]
fn retention_pages_past_twenty_five_and_rejects_negative_days() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    assert!(matches!(
        store.prune(-1, true, 100_000.0),
        Err(StoreError::InvalidRecord)
    ));
    assert!(store.prune(0, false, 100_000.0).unwrap().tasks.is_empty());
    for index in 0..27 {
        let mut settled = task();
        settled["id"] = json!(format!("t-20261101-184223-{index:04x}"));
        settled["state"] = json!("done");
        settled["settledAt"] = json!(1100.0);
        settled["dismissed"] = json!(true);
        store.insert(&settled, 1100.0).unwrap();
    }
    let dry = store.prune(1, true, 100_000.0).unwrap();
    assert_eq!(dry.tasks.len(), 27);
    assert_eq!(store.list(&TaskFilter::default()).unwrap().len(), 27);
}

#[test]
fn change_log_trigger_accepts_rows_with_missing_columns() {
    let dir = tempfile::tempdir().unwrap();
    drop(TaskStore::open(dir.path()).unwrap());
    // Older binaries could bind NaN (stored as NULL); the trigger must not reject the write.
    let db = rusqlite::Connection::open(dir.path().join("state/tasks.db")).unwrap();
    db.execute(
        "INSERT INTO tasks (id, rev, state, created_at, updated_at, record) VALUES ('t-20261101-120000-0bad', NULL, NULL, 5.0, NULL, '{}')",
        [],
    )
    .unwrap();
    let at: f64 = db
        .query_row(
            "SELECT at FROM task_changes WHERE task_id = 't-20261101-120000-0bad'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(at, 5.0);
}

#[test]
fn a_typescript_archive_restored_natively_prunes_again_and_keeps_its_json() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    let mut settled = task();
    settled["state"] = json!("done");
    settled["settledAt"] = json!(1100.0);
    settled["review"] = json!({"at":1100.0});
    store.insert(&settled, 1100.0).unwrap();
    fs::create_dir_all(dir.path().join("tasks")).unwrap();
    let log = dir.path().join(format!("tasks/{ID}.log"));
    fs::write(&log, b"log text\n").unwrap();
    let archive = store.prune(1, false, 100_000.0).unwrap().tasks[0]
        .archive_path
        .clone();
    // TypeScript archived a JSON copy next to the artifacts.
    let json_copy = archive.join(format!("{ID}.json"));
    fs::write(&json_copy, b"{\"id\":\"ts copy\"}").unwrap();
    store.restore(ID, 100_001.0).unwrap();
    assert!(log.exists());
    assert_eq!(fs::read(&json_copy).unwrap(), b"{\"id\":\"ts copy\"}");
    // Still eligible: the next prune archives into the same directory.
    let again = store.prune(1, false, 100_002.0).unwrap();
    assert_eq!(again.tasks.len(), 1);
    assert_eq!(again.tasks[0].archive_path, archive);
    assert!(!log.exists());
    assert!(archive.join(format!("{ID}.log.gz")).exists());
    assert_eq!(fs::read(&json_copy).unwrap(), b"{\"id\":\"ts copy\"}");
    assert_eq!(store.read(ID).unwrap().unwrap()["archived"], true);
    // A foreign file in the way is still a conflict.
    store.restore(ID, 100_003.0).unwrap();
    fs::write(archive.join("other"), b"x").unwrap();
    assert!(store.prune(1, false, 100_004.0).is_err());
    assert!(log.exists());
}

/// A prune into an archive that keeps TypeScript's `<id>.json` which crashed
/// after moving some of its files is completed by the next prune, not stalled
/// as a conflict; a moved copy that differs from its source still conflicts.
#[test]
fn a_prune_that_crashed_part_way_into_a_json_archive_is_completed() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    let mut settled = task();
    settled["state"] = json!("done");
    settled["settledAt"] = json!(1100.0);
    settled["review"] = json!({"at":1100.0});
    store.insert(&settled, 1100.0).unwrap();
    fs::create_dir_all(dir.path().join("tasks")).unwrap();
    let log = dir.path().join(format!("tasks/{ID}.log"));
    let result = dir.path().join(format!("tasks/{ID}.result.json"));
    fs::write(&log, b"log text\n").unwrap();
    fs::write(&result, b"{\"ok\":true}").unwrap();
    let archive = store.prune(1, false, 100_000.0).unwrap().tasks[0]
        .archive_path
        .clone();
    let json_copy = archive.join(format!("{ID}.json"));
    fs::write(&json_copy, b"{\"id\":\"ts copy\"}").unwrap();
    store.restore(ID, 100_001.0).unwrap();
    // The crashed prune moved the result copy in, then died before the log.
    fs::copy(&result, archive.join(format!("{ID}.result.json"))).unwrap();
    let again = store.prune(1, false, 100_002.0).unwrap();
    assert_eq!(again.tasks.len(), 1);
    assert!(!log.exists() && !result.exists());
    assert!(archive.join(format!("{ID}.log.gz")).exists());
    assert_eq!(
        fs::read(archive.join(format!("{ID}.result.json"))).unwrap(),
        b"{\"ok\":true}"
    );
    assert_eq!(fs::read(&json_copy).unwrap(), b"{\"id\":\"ts copy\"}");
    // A leftover that differs from its source is a conflict.
    store.restore(ID, 100_003.0).unwrap();
    fs::write(archive.join(format!("{ID}.result.json")), b"other").unwrap();
    assert!(store.prune(1, false, 100_004.0).is_err());
    assert!(log.exists() && result.exists());
}

/// The log stream's reader refuses a lost database after the import the same
/// way the store does, instead of answering "no such task".
#[test]
fn the_log_reader_refuses_a_lost_database_after_the_import() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    fs::create_dir_all(home.join("tasks")).unwrap();
    fs::write(
        home.join(format!("tasks/{ID}.json")),
        serde_json::to_vec(&task()).unwrap(),
    )
    .unwrap();
    drop(TaskStore::open(home).unwrap());
    let reader = pacer_store::TaskLogReader::open(home).unwrap();
    assert!(reader.read(ID).unwrap().is_some());
    for name in ["tasks.db", "tasks.db-wal", "tasks.db-shm"] {
        let _ = fs::remove_file(home.join("state").join(name));
    }
    assert!(matches!(
        reader.read(ID).unwrap_err(),
        StoreError::ImportRecoveryRequired
    ));
    assert!(matches!(
        pacer_store::TaskLogReader::open(home)
            .unwrap()
            .read(ID)
            .unwrap_err(),
        StoreError::ImportRecoveryRequired
    ));
}
