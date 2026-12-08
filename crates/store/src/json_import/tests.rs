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

#[test]
fn a_database_moved_aside_is_rebuilt_from_json() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    put(
        &h.join(format!("tasks/{}.json", id(1))),
        &record(1, 1, "queued"),
    );
    drop(TaskStore::open(h).unwrap());
    for name in ["tasks.db", "tasks.db-wal", "tasks.db-shm"] {
        let _ = fs::remove_file(h.join("state").join(name));
    }
    let mut store = TaskStore::open(h).unwrap();
    assert_eq!(store.read(&id(1)).unwrap().unwrap()["state"], "queued");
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
    assert!(!has_candidates(h).unwrap());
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
fn the_crash_seam_exists_only_with_debug_assertions() {
    assert_eq!(CRASH_SEAM, cfg!(debug_assertions));
}
