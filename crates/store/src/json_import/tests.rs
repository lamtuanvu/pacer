#![allow(clippy::unwrap_used)]
use super::*;
use std::os::unix::fs::PermissionsExt;

fn record(n: usize, rev: i64, state: &str) -> Value {
    json!({"id": id(n), "rev": rev, "state": state, "createdAt": 1793295701,
        "brief": {"repo": "/tmp/repo"}, "attempts": []})
}
fn id(n: usize) -> String {
    format!("t-20261029-100000-{n:04x}")
}
fn put(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>, SystemTime)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            } else {
                let meta = entry.metadata().unwrap();
                out.push((
                    entry.path(),
                    fs::read(entry.path()).unwrap(),
                    meta.modified().unwrap(),
                ));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn imports_once_records_the_marker_and_never_touches_json() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    put(
        &h.join(format!("tasks/{}.json", id(1))),
        &record(1, 1, "queued"),
    );
    put(
        &h.join(format!("tasks/{}.json", id(2))),
        &record(2, 2, "done"),
    );
    put(&h.join(format!("archive/2026-10/{0}/{0}.json", id(3))), &{
        let mut t = record(3, 4, "done");
        t["archived"] = json!(true);
        t
    });
    fs::write(h.join(format!("tasks/{}.json", id(4))), b"{not json").unwrap();
    fs::write(h.join("tasks/notes.json"), b"{}").unwrap();
    let (tasks, archive) = (snapshot(&h.join("tasks")), snapshot(&h.join("archive")));

    let mut store = TaskStore::open(h).unwrap();
    for n in 1..=3 {
        assert!(store.read(&id(n)).unwrap().is_some(), "{n}");
    }
    assert!(store.read(&id(4)).unwrap().is_none());
    let marker = marker(h).unwrap();
    assert_eq!(marker["files"], 4);
    assert_eq!(marker["imported"], 3);
    assert_eq!(marker["corrupt"], json!([format!("tasks/{}.json", id(4))]));
    let mode = fs::metadata(h.join(MARKER)).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    // Later writes and opens never write, rename or delete JSON.
    store
        .update(&id(1), 1, 2000.0, |t| t["state"] = json!("running"))
        .unwrap();
    store.create(&record(9, 1, "queued"), 2000.0).unwrap();
    drop(store);
    drop(TaskStore::open(h).unwrap());
    assert_eq!(snapshot(&h.join("tasks")), tasks);
    assert_eq!(snapshot(&h.join("archive")), archive);
    assert!(!h.join(format!("tasks/{}.json", id(9))).exists());
}

fn remove_database(h: &Path) {
    for name in ["tasks.db", "tasks.db-wal", "tasks.db-shm"] {
        let _ = fs::remove_file(h.join("state").join(name));
    }
}
fn rows(h: &Path) -> i64 {
    rusqlite::Connection::open(h.join("state/tasks.db"))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))
        .unwrap()
}

/// A lost database (or one that does not record the import) while the marker
/// exists is refused, never rebuilt from the JSON frozen at the cutover: the
/// rebuild would bring the finished task 1 back as queued.
#[test]
fn a_lost_database_is_refused_and_never_rebuilt_from_json() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    put(
        &h.join(format!("tasks/{}.json", id(1))),
        &record(1, 1, "queued"),
    );
    {
        let mut store = TaskStore::open(h).unwrap();
        store
            .update(&id(1), 1, 2000.0, |t| t["state"] = json!("running"))
            .unwrap();
        store
            .update(&id(1), 2, 2001.0, |t| t["state"] = json!("done"))
            .unwrap();
    }
    let first = fs::read(h.join(MARKER)).unwrap();
    remove_database(h);
    let error = TaskStore::open(h).err().unwrap();
    assert!(
        matches!(error, StoreError::ImportRecoveryRequired),
        "{error}"
    );
    // The message names the backup restore and the shipped `pacer store recover`, never the
    // crate's internal test binary.
    assert!(
        !error.to_string().contains("pacer-store-recover"),
        "{error}"
    );
    assert!(error.to_string().contains("backup"), "{error}");
    assert!(
        error.to_string().contains("`pacer store recover`"),
        "{error}"
    );
    // Every later open refuses too, and nothing was imported.
    assert!(matches!(
        TaskStore::open(h).err().unwrap(),
        StoreError::ImportRecoveryRequired
    ));
    assert_eq!(rows(h), 0);
    assert_eq!(fs::read(h.join(MARKER)).unwrap(), first);
    // A database whose version was reset is refused the same way.
    rusqlite::Connection::open(h.join("state/tasks.db"))
        .unwrap()
        .execute_batch("PRAGMA user_version=1")
        .unwrap();
    drop(TaskStore::open(h).unwrap());
    rusqlite::Connection::open(h.join("state/tasks.db"))
        .unwrap()
        .execute_batch("PRAGMA user_version=0")
        .unwrap();
    assert!(matches!(
        TaskStore::open(h).err().unwrap(),
        StoreError::ImportRecoveryRequired
    ));
}

/// A running store that sees its database replaced reopens it, and the
/// reopen refuses instead of importing.
#[test]
fn a_running_store_refuses_a_replacement_without_the_import() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    put(
        &h.join(format!("tasks/{}.json", id(1))),
        &record(1, 1, "queued"),
    );
    let mut store = TaskStore::open(h).unwrap();
    assert!(store.read(&id(1)).unwrap().is_some());
    fs::rename(h.join("state/tasks.db"), h.join("state/tasks.db.aside")).unwrap();
    let _ = fs::remove_file(h.join("state/tasks.db-wal"));
    let _ = fs::remove_file(h.join("state/tasks.db-shm"));
    assert!(matches!(
        store.read(&id(1)).err().unwrap(),
        StoreError::ImportRecoveryRequired
    ));
    assert!(matches!(
        store
            .update(&id(1), 1, 3000.0, |t| t["state"] = json!("running"))
            .err()
            .unwrap(),
        StoreError::ImportRecoveryRequired
    ));
    assert_eq!(rows(h), 0);
}

/// The explicit recovery imports the frozen copies with queued and running
/// tasks stopped, records itself in its own file, keeps the import marker and
/// refuses a database that already records the import.
#[test]
fn recovery_stops_live_tasks_writes_its_own_marker_and_runs_once() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    put(
        &h.join(format!("tasks/{}.json", id(1))),
        &record(1, 1, "queued"),
    );
    put(
        &h.join(format!("tasks/{}.json", id(2))),
        &record(2, 3, "running"),
    );
    put(&h.join(format!("tasks/{}.json", id(3))), &{
        let mut t = record(3, 2, "done");
        t["settledAt"] = json!(1793295800);
        t
    });
    drop(TaskStore::open(h).unwrap());
    let first = fs::read(h.join(MARKER)).unwrap();
    remove_database(h);
    assert!(TaskStore::open(h).is_err());

    let report = recover(h, 1793300000.5).unwrap();
    assert_eq!((report.files, report.imported, report.rows), (3, 3, 3));
    assert_eq!(report.stopped, 2);
    assert_eq!(fs::read(h.join(MARKER)).unwrap(), first);
    let name = format!("{RECOVERY_PREFIX}1793300000500.json");
    let written: Value = serde_json::from_slice(&fs::read(h.join(&name)).unwrap()).unwrap();
    assert_eq!(written["rows"], 3);
    assert_eq!(written["stopped"], 2);
    assert_eq!(written["recoveredAt"], 1793300000.5);
    let mode = fs::metadata(h.join(&name)).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    let mut store = TaskStore::open(h).unwrap();
    for (n, was) in [(1, "queued"), (2, "running")] {
        let task = store.read(&id(n)).unwrap().unwrap();
        assert_eq!(task["state"], "stopped", "{n}");
        assert_eq!(
            task["recoveredFromJson"],
            json!({"at": 1793300000.5, "state": was})
        );
        assert_eq!(task["settledAt"], 1793300000.5);
    }
    let done = store.read(&id(3)).unwrap().unwrap();
    assert_eq!(done["state"], "done");
    assert_eq!(done["settledAt"], 1793295800);
    assert!(done.get("recoveredFromJson").is_none());
    assert!(store.list_live().unwrap().is_empty());
    drop(store);
    assert!(recover(h, 1793300001.0).is_err());
    assert!(
        !h.join(format!("{RECOVERY_PREFIX}1793300001000.json"))
            .exists()
    );
}

/// Whole numbers import as integers, byte for byte what JavaScript's
/// `JSON.stringify(JSON.parse(input))` writes (expected bytes generated with
/// bun, see `tests/fixtures/js-numbers.json`).
#[test]
fn imported_numbers_match_javascript_bytes() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/js-numbers.json")).unwrap();
    let input = fixture["input"].as_str().unwrap();
    let text = format!(
        r#"{{"id":"{}","rev":1,"state":"queued","createdAt":1793295701,"brief":{{"repo":"/tmp/repo"}},"attempts":[],"numbers":{input}}}"#,
        id(1)
    );
    let (task, _) = parse(&id(1), text.as_bytes(), 1.0).unwrap().unwrap();
    assert_eq!(
        serde_json::to_string(&task["numbers"]).unwrap(),
        fixture["expected"].as_str().unwrap()
    );
}

/// A running task imported from JSON reads back with integer pids and
/// timestamps, not `600.0`.
#[test]
fn an_imported_running_task_keeps_integer_pids_and_timestamps() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    fs::create_dir_all(h.join("tasks")).unwrap();
    fs::write(
        h.join(format!("tasks/{}.json", id(1))),
        format!(
            r#"{{"id":"{}","rev":2,"state":"running","createdAt":1793295701,"startedAt":1793295702.5,"timeoutSec":600,"run":{{"pid":4242,"startedAt":1793295702}},"runnerPid":4243,"brief":{{"repo":"/tmp/repo"}},"attempts":[]}}"#,
            id(1)
        ),
    )
    .unwrap();
    let mut store = TaskStore::open(h).unwrap();
    let task = store.read(&id(1)).unwrap().unwrap();
    assert_eq!(task["run"]["pid"].as_i64(), Some(4242));
    assert_eq!(task["runnerPid"].as_i64(), Some(4243));
    assert_eq!(task["createdAt"].as_i64(), Some(1793295701));
    assert_eq!(task["timeoutSec"].as_i64(), Some(600));
    assert_eq!(task["run"]["startedAt"].as_i64(), Some(1793295702));
    assert_eq!(task["startedAt"].as_f64(), Some(1793295702.5));
    let stored: String = store
        .connection()
        .unwrap()
        .query_row("SELECT record FROM tasks", [], |r| r.get(0))
        .unwrap();
    assert!(stored.contains(r#""pid":4242,"#), "{stored}");
    assert!(stored.contains(r#""timeoutSec":600,"#), "{stored}");
}

/// A symlink to a regular copy is read as TypeScript's statSync would, and a
/// copy with invalid UTF-8 is read with replacement characters.
#[test]
fn a_symlinked_copy_and_invalid_utf8_are_imported() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    put(&h.join("elsewhere.json"), &record(1, 1, "queued"));
    fs::create_dir_all(h.join("tasks")).unwrap();
    std::os::unix::fs::symlink(
        h.join("elsewhere.json"),
        h.join(format!("tasks/{}.json", id(1))),
    )
    .unwrap();
    let mut bytes = format!(r#"{{"id":"{}","rev":1,"state":"done","createdAt":1793295701,"brief":{{"repo":"/tmp/repo"}},"attempts":[],"title":"caf"#, id(2)).into_bytes();
    bytes.extend_from_slice(b"\xff\"}");
    fs::write(h.join(format!("tasks/{}.json", id(2))), bytes).unwrap();
    let mut store = TaskStore::open(h).unwrap();
    assert!(store.read(&id(1)).unwrap().is_some());
    assert_eq!(store.read(&id(2)).unwrap().unwrap()["title"], "caf\u{fffd}");
    assert_eq!(marker(h).unwrap()["corrupt"], json!([]));
}

#[test]
fn a_second_open_changes_nothing_even_when_json_changes() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let path = h.join(format!("tasks/{}.json", id(1)));
    put(&path, &record(1, 1, "queued"));
    drop(TaskStore::open(h).unwrap());
    let first = fs::read(h.join(MARKER)).unwrap();
    put(&path, &record(1, 5, "failed"));
    let mut store = TaskStore::open(h).unwrap();
    assert_eq!(store.read(&id(1)).unwrap().unwrap()["state"], "queued");
    assert_eq!(fs::read(h.join(MARKER)).unwrap(), first);
}

#[test]
fn higher_rev_wins_and_newer_mtime_breaks_ties() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    // The database already holds rev 3 of task 1 and rev 2 of task 2 (a TS release wrote them).
    {
        let mut store = TaskStore::open(h).unwrap();
        store.insert(&record(1, 3, "running"), 1.0).unwrap();
        store.insert(&record(2, 2, "running"), 1.0).unwrap();
        store.insert(&record(5, 2, "running"), 1.0).unwrap();
        fs::remove_file(h.join(MARKER)).unwrap();
        // As a TypeScript release leaves it: never versioned.
        store
            .connection()
            .unwrap()
            .execute_batch("PRAGMA user_version=0")
            .unwrap();
    }
    put(
        &h.join(format!("tasks/{}.json", id(1))),
        &record(1, 2, "queued"),
    ); // older: ignored
    put(
        &h.join(format!("tasks/{}.json", id(2))),
        &record(2, 4, "done"),
    ); // newer in JSON: wins
    put(
        &h.join(format!("tasks/{}.json", id(5))),
        &record(5, 2, "failed"),
    ); // tie, row has no mtime: wins
    // The same task in tasks/ and archive/: the higher rev wins wherever it is.
    put(
        &h.join(format!("tasks/{}.json", id(6))),
        &record(6, 2, "done"),
    );
    put(&h.join(format!("archive/2026-10/{0}/{0}.json", id(6))), &{
        let mut t = record(6, 3, "done");
        t["archived"] = json!(true);
        t
    });
    let mut store = TaskStore::open(h).unwrap();
    assert_eq!(store.read(&id(1)).unwrap().unwrap()["rev"], 3);
    assert_eq!(store.read(&id(2)).unwrap().unwrap()["state"], "done");
    assert_eq!(store.read(&id(5)).unwrap().unwrap()["state"], "failed");
    let six = store.read(&id(6)).unwrap().unwrap();
    assert_eq!(
        (six["rev"].as_i64(), six["archived"].as_bool()),
        (Some(3), Some(true))
    );
    // Re-running the pass is idempotent.
    assert_eq!(store.reconcile_json().unwrap(), 0);
}

#[test]
fn a_fresh_home_imports_nothing_and_creates_no_tasks_directory() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    assert!(candidates(h).unwrap().is_empty());
    drop(TaskStore::open(h).unwrap());
    assert!(!h.join("tasks").exists());
    assert_eq!(marker(h).unwrap()["files"], 0);
    let version: i64 = TaskStore::open(h)
        .unwrap()
        .connection()
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
}

#[test]
fn an_interrupted_import_is_completed_by_the_next_open() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    for n in 0..150 {
        put(
            &h.join(format!("tasks/{}.json", id(n))),
            &record(n, 1 + (n % 3) as i64, "queued"),
        );
    }
    // The first two batches commit, then the process dies before the version
    // and the marker are written.
    {
        let mut store = TaskStore::open(h).unwrap();
        fs::remove_file(h.join(MARKER)).unwrap();
        let db = store.connection().unwrap();
        db.execute_batch(
            "DELETE FROM tasks WHERE id >= 't-20261029-100000-0080'; PRAGMA user_version=0",
        )
        .unwrap();
    }
    assert!(marker(h).is_none());
    let mut store = TaskStore::open(h).unwrap();
    let rows: i64 = store
        .connection()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 150);
    assert!(marker(h).is_some());
}

/// An I/O error (here `tasks` is a file, so listing it fails with ENOTDIR;
/// CI runs as root, so permission bits cannot produce one) fails the open
/// and leaves `user_version` at 0: the next open imports everything.
#[test]
fn an_io_error_fails_the_open_and_the_next_open_imports() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    put(
        &h.join(format!("archive/2026-10/{0}/{0}.json", id(2))),
        &record(2, 1, "done"),
    );
    fs::write(h.join("tasks"), b"not a directory").unwrap();
    assert!(TaskStore::open(h).is_err());
    assert!(marker(h).is_none());
    let version: i64 = rusqlite::Connection::open(h.join("state/tasks.db"))
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 0);
    fs::remove_file(h.join("tasks")).unwrap();
    put(
        &h.join(format!("tasks/{}.json", id(1))),
        &record(1, 1, "queued"),
    );
    let mut store = TaskStore::open(h).unwrap();
    assert!(store.read(&id(1)).unwrap().is_some());
    assert!(store.read(&id(2)).unwrap().is_some());
    assert_eq!(marker(h).unwrap()["imported"], 2);
}

/// Copies that are not regular files (a directory or a dangling symlink where
/// a file is expected) are reported as corrupt, not imported, and the import
/// still completes.
#[test]
fn a_directory_or_dangling_symlink_copy_is_reported_and_skipped() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    fs::create_dir_all(h.join(format!("tasks/{}.json", id(1)))).unwrap();
    std::os::unix::fs::symlink(h.join("missing"), h.join(format!("tasks/{}.json", id(2)))).unwrap();
    put(
        &h.join(format!("tasks/{}.json", id(3))),
        &record(3, 1, "queued"),
    );
    let mut store = TaskStore::open(h).unwrap();
    assert!(store.read(&id(3)).unwrap().is_some());
    let marker = marker(h).unwrap();
    assert_eq!(marker["imported"], 1);
    assert_eq!(marker["corrupt"].as_array().unwrap().len(), 2);
}

#[test]
fn the_crash_seam_exists_only_with_the_test_seams_feature() {
    assert_eq!(CRASH_SEAM, cfg!(feature = "test-seams"));
}

fn user_version(h: &Path) -> i64 {
    rusqlite::Connection::open(h.join("state/tasks.db"))
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

/// R1: the database already holds live rows at a revision equal to or higher
/// than their JSON copies (a backup from before the cutover, or a database
/// whose `user_version` was lost), and one live row has no copy at all. The
/// revision guard keeps those rows, so the recovery stops them itself:
/// nothing stays queued or running.
#[test]
fn recovery_stops_live_rows_that_outrank_their_json() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    // The JSON frozen at the cutover.
    put(
        &h.join(format!("tasks/{}.json", id(1))),
        &record(1, 2, "running"),
    );
    put(
        &h.join(format!("tasks/{}.json", id(2))),
        &record(2, 3, "queued"),
    );
    put(
        &h.join(format!("tasks/{}.json", id(3))),
        &record(3, 1, "queued"),
    );
    drop(TaskStore::open(h).unwrap());
    assert!(marker(h).is_some());
    // The database as a pre-cutover backup leaves it: live rows at a higher
    // (task 1) or equal (task 2) revision than the JSON, one live row with no
    // copy (task 4), one row the JSON outranks (task 3), and `user_version=0`.
    {
        let mut store = TaskStore::open(h).unwrap();
        store
            .update(&id(1), 2, 2000.0, |t| t["title"] = json!("later"))
            .unwrap();
        store.insert(&record(4, 5, "running"), 2000.0).unwrap();
        store
            .connection()
            .unwrap()
            .execute_batch(&format!(
                "UPDATE tasks SET rev=0 WHERE id='{}'; PRAGMA user_version=0",
                id(3)
            ))
            .unwrap();
    }
    assert_eq!(user_version(h), 0);
    assert!(matches!(
        TaskStore::open(h).err().unwrap(),
        StoreError::ImportRecoveryRequired
    ));

    let report = recover(h, 1793300000.5).unwrap();
    // Task 3 is imported (and stopped); tasks 1, 2 and 4 are stopped in place.
    assert_eq!((report.imported, report.rows, report.stopped), (1, 4, 4));
    let name = format!("{RECOVERY_PREFIX}1793300000500.json");
    let written: Value = serde_json::from_slice(&fs::read(h.join(&name)).unwrap()).unwrap();
    assert_eq!(written["stopped"], 4);
    assert_eq!(user_version(h), SCHEMA_VERSION);

    let mut store = TaskStore::open(h).unwrap();
    assert!(store.list_live().unwrap().is_empty());
    let live: i64 = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE state IN ('queued','running')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(live, 0);
    for (n, rev, was) in [(1, 4, "running"), (2, 4, "queued"), (4, 6, "running")] {
        let task = store.read(&id(n)).unwrap().unwrap();
        assert_eq!(task["state"], "stopped", "{n}");
        assert_eq!(task["rev"], rev, "{n}: the stop bumps the revision");
        assert_eq!(
            task["recoveredFromJson"],
            json!({"at": 1793300000.5, "state": was}),
            "{n}"
        );
        assert_eq!(task["settledAt"], 1793300000.5, "{n}");
        let (column, settled): (String, f64) = store
            .connection()
            .unwrap()
            .query_row(
                "SELECT t.state, f.at FROM tasks t JOIN task_first_settle f ON f.task_id=t.id WHERE t.id=?",
                [id(n)],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((column.as_str(), settled), ("stopped", 1793300000.5));
    }
    assert_eq!(store.read(&id(1)).unwrap().unwrap()["title"], "later");
    let three = store.read(&id(3)).unwrap().unwrap();
    assert_eq!(three["state"], "stopped");
}

/// The recovery refuses while a service's store owner holds the home, and a
/// store owner cannot start while a recovery runs.
#[test]
fn recovery_refuses_while_a_store_owner_holds_the_home() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    put(
        &h.join(format!("tasks/{}.json", id(1))),
        &record(1, 1, "running"),
    );
    let owner = crate::StoreOwner::open(h).unwrap();
    remove_database(h);
    let error = recover(h, 1793300000.5).err().unwrap();
    assert!(
        error.to_string().contains("holds state/tasks.lock"),
        "{error}"
    );
    // Nothing was imported or recorded.
    assert_eq!(user_version(h), 0);
    assert!(fs::read_dir(h.join("state")).unwrap().all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("json-recovery-")
    }));
    drop(owner);

    let lease = recovery_lease(h).unwrap();
    let error = crate::StoreOwner::open(h).err().unwrap();
    assert!(error.to_string().contains("recovery"), "{error}");
    drop(lease);

    let report = recover(h, 1793300000.5).unwrap();
    assert_eq!((report.rows, report.stopped), (1, 1));
    drop(crate::StoreOwner::open(h).unwrap());
}

/// A marker that is missing while the database records the import (its write
/// failed, or it was lost) is written again by the next open, so a later loss
/// of the database is still refused rather than re-imported.
#[test]
fn a_missing_marker_is_written_again_by_the_next_open() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    put(
        &h.join(format!("tasks/{}.json", id(1))),
        &record(1, 1, "queued"),
    );
    drop(TaskStore::open(h).unwrap());
    fs::remove_file(h.join(MARKER)).unwrap();
    drop(TaskStore::open(h).unwrap());
    let restored = marker(h).unwrap();
    assert_eq!(restored["restored"], true);
    assert_eq!(restored["rows"], 1);
    let mode = fs::metadata(h.join(MARKER)).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    remove_database(h);
    assert!(matches!(
        TaskStore::open(h).err().unwrap(),
        StoreError::ImportRecoveryRequired
    ));
}

/// `user_version` is committed by the finishing import pass itself, also when
/// there is nothing to import, and a plain reconcile pass leaves it.
#[test]
fn the_finishing_pass_commits_the_version_itself() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let mut db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE tasks (id TEXT PRIMARY KEY, rev INTEGER, state TEXT, created_at REAL, updated_at REAL, settled_at REAL NULL, repo TEXT NULL, record TEXT NOT NULL, json_mtime REAL, archived INTEGER NOT NULL DEFAULT 0); CREATE TABLE task_first_settle(task_id TEXT PRIMARY KEY, at REAL NOT NULL);").unwrap();
    let version = |db: &rusqlite::Connection| -> i64 {
        db.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    };
    run(&mut db, h).unwrap();
    assert_eq!(version(&db), 0);
    run_with(&mut db, h, None, true).unwrap();
    assert_eq!(version(&db), SCHEMA_VERSION);
    db.execute_batch("PRAGMA user_version=0").unwrap();
    for n in 0..70 {
        put(
            &h.join(format!("tasks/{}.json", id(n))),
            &record(n, 1, "queued"),
        );
    }
    let report = run_with(&mut db, h, None, true).unwrap();
    assert_eq!((report.imported, version(&db)), (70, SCHEMA_VERSION));
}

/// A row whose `state` column disagrees with its record: the recovery repairs the
/// column from the record (stopping what the record says is live, leaving what it
/// says is settled), and a record with no state is refused naming the task.
#[test]
fn recovery_repairs_a_state_column_that_disagrees_with_its_record() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    put(
        &h.join(format!("tasks/{}.json", id(1))),
        &record(1, 1, "done"),
    );
    put(
        &h.join(format!("tasks/{}.json", id(2))),
        &record(2, 1, "running"),
    );
    drop(TaskStore::open(h).unwrap());
    {
        let mut store = TaskStore::open(h).unwrap();
        // Task 1: column says live, record says done. Task 2: column says done, record says running.
        store
            .connection()
            .unwrap()
            .execute_batch(&format!(
                "UPDATE tasks SET state='running' WHERE id='{}'; UPDATE tasks SET state='done' WHERE id='{}'; PRAGMA user_version=0",
                id(1),
                id(2)
            ))
            .unwrap();
    }
    let report = recover(h, 1793300000.5).unwrap();
    assert_eq!(report.stopped, 1, "only the record's live task is stopped");
    let mut repaired = report.repaired.clone();
    repaired.sort();
    assert_eq!(repaired, [id(1), id(2)], "the repaired tasks are reported");
    let written: Value = serde_json::from_slice(
        &fs::read(h.join(format!("{RECOVERY_PREFIX}1793300000500.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(written["repaired"].as_array().unwrap().len(), 2);
    let mut store = TaskStore::open(h).unwrap();
    assert_eq!(store.read(&id(1)).unwrap().unwrap()["state"], "done");
    assert_eq!(store.read(&id(2)).unwrap().unwrap()["state"], "stopped");
    let columns: Vec<String> = store
        .connection()
        .unwrap()
        .prepare("SELECT state FROM tasks ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(columns, ["done", "stopped"]);
}

#[test]
fn recovery_names_the_task_whose_record_has_no_state() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    put(
        &h.join(format!("tasks/{}.json", id(1))),
        &record(1, 1, "running"),
    );
    drop(TaskStore::open(h).unwrap());
    {
        let mut store = TaskStore::open(h).unwrap();
        store
            .connection()
            .unwrap()
            .execute_batch(
                "UPDATE tasks SET record=json_remove(record,'$.state'); PRAGMA user_version=0",
            )
            .unwrap();
    }
    let error = recover(h, 1793300000.5).err().unwrap();
    assert!(error.to_string().contains(&id(1)), "{error}");
}

/// `tasks.db` and `tasks.lock` are opened without following a symlink and must be
/// regular files.
#[test]
fn a_symlinked_task_database_is_refused_and_its_target_untouched() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    fs::create_dir_all(h.join("state")).unwrap();
    let target = h.join("elsewhere.db");
    fs::write(&target, b"not touched").unwrap();
    std::os::unix::fs::symlink(&target, h.join("state/tasks.db")).unwrap();
    let error = TaskStore::open(h).err().unwrap();
    assert!(error.to_string().contains("symbolic link"), "{error}");
    assert_eq!(fs::read(&target).unwrap(), b"not touched");
}

#[test]
fn a_symlinked_task_lock_is_refused_by_the_owner_and_the_recovery() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    fs::create_dir_all(h.join("state")).unwrap();
    let target = h.join("elsewhere.lock");
    fs::write(&target, b"").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
    std::os::unix::fs::symlink(&target, h.join(OWNER_LOCK)).unwrap();
    let error = owner_lease(h).err().unwrap();
    assert!(error.to_string().contains("symbolic link"), "{error}");
    let error = recovery_lease(h).err().unwrap();
    assert!(error.to_string().contains("symbolic link"), "{error}");
    let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o644,
        "the target's mode was changed through the link"
    );
}

#[test]
fn a_task_database_that_is_not_a_regular_file_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    fs::create_dir_all(h.join("state/tasks.db")).unwrap();
    assert!(TaskStore::open(h).is_err());
}

/// A record state that is not a known state (or not a string) is refused naming the task, never
/// copied into the column.
#[test]
fn recovery_refuses_to_copy_an_unknown_or_non_string_record_state() {
    for bad in ["\"bogus\"", "7", "null", "[\"running\"]"] {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        put(
            &h.join(format!("tasks/{}.json", id(1))),
            &record(1, 1, "running"),
        );
        drop(TaskStore::open(h).unwrap());
        {
            let mut store = TaskStore::open(h).unwrap();
            store
                .connection()
                .unwrap()
                .execute_batch(&format!(
                    "UPDATE tasks SET record=json_set(record,'$.state',json('{bad}')); PRAGMA user_version=0"
                ))
                .unwrap();
        }
        let error = recover(h, 1793300000.5).err().unwrap();
        assert!(error.to_string().contains(&id(1)), "{bad}: {error}");
        let column: String = TaskStore::open_with(h, false)
            .unwrap()
            .connection()
            .unwrap()
            .query_row("SELECT state FROM tasks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(column, "running", "{bad}: the column must not be rewritten");
    }
}

#[test]
fn a_fifo_in_place_of_the_task_database_or_lock_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    fs::create_dir_all(h.join("state")).unwrap();
    for name in ["tasks.db", "tasks.lock"] {
        let path = h.join("state").join(name);
        let made = std::process::Command::new("mkfifo").arg(&path).status();
        assert!(made.unwrap().success());
    }
    // Opening a FIFO for writing with no reader must neither block nor succeed.
    let error = TaskStore::open(h).err().unwrap();
    assert!(!error.to_string().is_empty());
    assert!(owner_lease(h).is_err());
    assert!(recovery_lease(h).is_err());
}
