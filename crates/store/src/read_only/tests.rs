#![allow(clippy::unwrap_used)]
use super::*;
use std::os::unix::fs::PermissionsExt;

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn seed(dir: &Path, journal: &str) -> std::path::PathBuf {
    let path = dir.join("tasks.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(&format!(
        "PRAGMA journal_mode={journal}; CREATE TABLE tasks(id TEXT); INSERT INTO tasks VALUES ('t1');"
    ))
    .unwrap();
    drop(db);
    path
}

fn count(store: &ReadOnlyConnection) -> i64 {
    store
        .db
        .query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn reads_a_cleanly_closed_wal_store_without_creating_files() {
    for writable in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("st?a#te%");
        std::fs::create_dir(&state).unwrap();
        let path = seed(&state, "WAL");
        assert_eq!(files(&state), ["tasks.db"]);
        let mode = if writable { 0o755 } else { 0o555 };
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(mode)).unwrap();
        let store = open_read_only(&path).unwrap().unwrap();
        assert!(store.immutable && store.tables.contains("tasks"));
        assert_eq!(count(&store), 1);
        drop(store);
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(files(&state), ["tasks.db"], "writable: {writable}");
    }
}

/// This process's POSIX locks on `path`, from `/proc/locks`.
///
/// `/proc/locks` is a live `seq_file` and a single pass is not a
/// consistent snapshot: while a parallel `cargo test --workspace` run
/// has other threads adding and removing their locks, one read can
/// transiently omit a lock this process holds (observed on the order of
/// percent of reads under churn). Such transient passes only ever
/// *under-count* a lock that is actually present, so report the maximum
/// count seen across a short sampling window.
#[cfg(target_os = "linux")]
fn held_locks(path: &Path) -> usize {
    use std::os::unix::fs::MetadataExt;
    let inode = std::fs::metadata(path).unwrap().ino().to_string();
    let pid = std::process::id().to_string();
    let read = || {
        std::fs::read_to_string("/proc/locks")
            .unwrap()
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .filter(|f| {
                f.get(4) == Some(&pid.as_str())
                    && f.get(5).and_then(|d| d.rsplit(':').next()) == Some(inode.as_str())
            })
            .count()
    };
    let mut max = 0usize;
    for _ in 0..8 {
        std::thread::sleep(std::time::Duration::from_millis(2));
        max = max.max(read());
    }
    max
}

/// Waits until this process's locks on `path` reach `baseline` again,
/// bounded by `within`. `/proc/locks` can show an in-process transient
/// lock (for example one added by the read-only open just before it is
/// dropped, or a concurrent test's) for a few tens of milliseconds
/// after it is gone. Sampling until the count returns to the writer's
/// baseline proves the writer's lock was never released, instead of
/// checking a single instant that intermittently catches the transient.
#[cfg(target_os = "linux")]
fn locks_settle_to(path: &Path, baseline: usize, within: std::time::Duration) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < within {
        if held_locks(path) == baseline {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    false
}

#[test]
fn reads_a_live_wal_through_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    let path = seed(dir.path(), "WAL");
    let writer = Connection::open(&path).unwrap();
    writer
        .execute_batch("PRAGMA wal_autocheckpoint=0; INSERT INTO tasks VALUES ('t2');")
        .unwrap();
    #[cfg(target_os = "linux")]
    let held = held_locks(&path);
    let store = open_read_only(&path).unwrap().unwrap();
    assert!(!store.immutable);
    assert_eq!(count(&store), 2);
    drop(store);
    // A single /proc/locks read can still see the read-only connection's
    // transient in-process lock a few tens of ms after drop; wait for the
    // count to settle back to the writer's baseline. This still fails if
    // the read-only open actually released the writer's lock (the count
    // then settles at 0), so the behavior it guards is unchanged.
    #[cfg(target_os = "linux")]
    assert!(
        held > 0 && locks_settle_to(&path, held, std::time::Duration::from_millis(500)),
        "the writer's locks were released or a read-only lock was left behind"
    );
}

#[test]
fn a_locked_store_fails_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = seed(dir.path(), "DELETE");
    let writer = Connection::open(&path).unwrap();
    writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let started = std::time::Instant::now();
    assert!(matches!(open_read_only(&path), Err(ReadOnlyError::Read(_))));
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
fn missing_garbage_and_rollback_stores() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tasks.db");
    assert!(open_read_only(&path).unwrap().is_none());
    std::fs::write(&path, "not a database").unwrap();
    assert!(matches!(open_read_only(&path), Err(ReadOnlyError::Read(_))));
    std::fs::remove_file(&path).unwrap();
    let path = seed(dir.path(), "DELETE");
    let store = open_read_only(&path).unwrap().unwrap();
    assert!(!store.immutable);
    assert_eq!(count(&store), 1);
    assert_eq!(files(dir.path()), ["tasks.db"]);
}

#[test]
fn a_symlinked_database_is_refused_not_reported_missing() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real.db");
    rusqlite::Connection::open(&real)
        .unwrap()
        .execute_batch("CREATE TABLE tasks(id)")
        .unwrap();
    assert!(open_read_only(&real).unwrap().is_some());
    let link = dir.path().join("link.db");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(open_read_only(&link).is_err());
    assert!(
        open_read_only(&dir.path().join("none.db"))
            .unwrap()
            .is_none()
    );
}
