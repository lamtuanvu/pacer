#![allow(clippy::unwrap_used)]
use super::*;
use serde_json::json;
use std::sync::Barrier;

fn task(n: usize, state: &str) -> Value {
    json!({"id": format!("t-20261102-101125-{n:04x}"), "rev": 1, "state": state,
        "createdAt": 1000, "brief": {"repo": "/tmp/repo"}, "attempts": []})
}

#[test]
fn concurrent_writes_are_serialised_and_every_commit_bumps_the_notifier() {
    let home = tempfile::tempdir().unwrap();
    let owner = StoreOwner::open(home.path()).unwrap();
    let start = owner.notifier().seq();
    let barrier = Arc::new(Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|n| {
            let (owner, barrier) = (owner.clone(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                owner.write(move |store| store.create(&task(n, "queued"), 1000.0))
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap().unwrap();
    }
    let count: i64 = owner
        .read(|db| Ok(db.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(count, 8);
    assert!(owner.notifier().seq() >= start + 8);
}

#[test]
fn readers_are_query_only_and_run_in_parallel() {
    let home = tempfile::tempdir().unwrap();
    let owner = StoreOwner::open(home.path()).unwrap();
    let error = owner
        .read(|db| Ok(db.execute("DELETE FROM tasks", [])?))
        .unwrap_err();
    assert!(error.to_string().contains("readonly"), "{error}");
    // All four readers can be held at once.
    let barrier = Arc::new(Barrier::new(READERS));
    let threads: Vec<_> = (0..READERS)
        .map(|_| {
            let (owner, barrier) = (owner.clone(), barrier.clone());
            std::thread::spawn(move || {
                owner
                    .read(|_| {
                        barrier.wait();
                        Ok(())
                    })
                    .unwrap();
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
}

#[test]
fn a_write_from_another_connection_wakes_waiters_through_data_version() {
    let home = tempfile::tempdir().unwrap();
    let owner = StoreOwner::open(home.path()).unwrap();
    let seen = owner.notifier().seq();
    let mut other = TaskStore::open(home.path()).unwrap();
    other.create(&task(1, "queued"), 1000.0).unwrap();
    let now = owner.notifier().wait_after(seen, Duration::from_secs(5));
    assert!(now > seen, "no wake-up for an external commit");
    assert_eq!(
        owner.read_task("t-20261102-101125-0001").unwrap().unwrap()["state"],
        "queued"
    );
}

#[test]
fn a_failed_write_reports_its_error_and_the_writer_keeps_serving() {
    let home = tempfile::tempdir().unwrap();
    let owner = StoreOwner::open(home.path()).unwrap();
    let error = owner
        .write(|store| store.create(&task(2, "done"), 1000.0))
        .unwrap_err();
    assert!(
        matches!(error, StoreError::StateChanged { .. }),
        "{error:?}"
    );
    owner
        .write(|store| store.create(&task(2, "queued"), 1000.0))
        .unwrap();
}

#[test]
fn install_returns_the_same_owner_until_it_is_dropped() {
    let home = tempfile::tempdir().unwrap();
    let first = StoreOwner::install(home.path()).unwrap();
    let second = StoreOwner::install(home.path()).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert!(StoreOwner::installed(home.path()).is_some());
    drop((first, second));
    assert!(StoreOwner::installed(home.path()).is_none());
    assert!(
        read_task(home.path(), "t-20261102-101125-0009")
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_panicking_job_or_read_leaves_the_owner_serving() {
    let home = tempfile::tempdir().unwrap();
    let owner = StoreOwner::open(home.path()).unwrap();
    let error = owner
        .write(|_| -> Result<()> { panic!("job panics") })
        .unwrap_err();
    assert!(error.to_string().contains("writer stopped"), "{error}");
    owner
        .write(|store| store.create(&task(3, "queued"), 1000.0))
        .unwrap();
    for _ in 0..=READERS {
        let owner = owner.clone();
        let _ = std::thread::spawn(move || owner.read(|_| -> Result<()> { panic!("read panics") }))
            .join();
    }
    assert!(owner.read_task("t-20261102-101125-0003").unwrap().is_some());
}

#[test]
fn two_spellings_of_one_home_share_one_owner() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&home, &link).unwrap();
    let first = StoreOwner::install(&home).unwrap();
    for other in [
        link.clone(),
        home.join("."),
        root.path().join("home/../home"),
    ] {
        let second = StoreOwner::install(&other).unwrap();
        assert!(Arc::ptr_eq(&first, &second), "{}", other.display());
        assert!(StoreOwner::installed(&other).is_some());
    }
}

#[test]
fn installs_racing_on_one_home_end_with_one_registered_owner() {
    let home = tempfile::tempdir().unwrap();
    let barrier = Arc::new(Barrier::new(4));
    let owners: Vec<_> = (0..4)
        .map(|_| {
            let (path, barrier) = (home.path().to_path_buf(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                StoreOwner::install(&path).unwrap()
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|t| t.join().unwrap())
        .collect();
    let installed = StoreOwner::installed(home.path()).unwrap();
    assert!(owners.iter().any(|owner| Arc::ptr_eq(owner, &installed)));
}

/// Readers and the writer stop serving once `state/tasks.db` is replaced:
/// neither a restored copy nor a lost database is answered from the old file.
#[test]
fn a_replaced_database_stops_reads_and_writes() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let owner = StoreOwner::open(h).unwrap();
    owner
        .write(|store| store.create(&task(1, "queued"), 1000.0))
        .unwrap();
    let id = task(1, "queued")["id"].as_str().unwrap().to_owned();
    assert!(owner.read_task(&id).unwrap().is_some());
    // A copy restored over the live file (new inode, same contents).
    std::fs::copy(h.join("state/tasks.db"), h.join("state/restored.db")).unwrap();
    std::fs::rename(h.join("state/restored.db"), h.join("state/tasks.db")).unwrap();
    assert!(matches!(
        owner.read_task(&id).unwrap_err(),
        StoreError::DatabaseReplaced
    ));
    assert!(matches!(
        owner
            .write(|store| store.create(&task(2, "queued"), 1000.0))
            .unwrap_err(),
        StoreError::DatabaseReplaced
    ));
    // A deleted database is refused the same way.
    std::fs::remove_file(h.join("state/tasks.db")).unwrap();
    assert!(matches!(
        owner.read_task(&id).unwrap_err(),
        StoreError::DatabaseReplaced
    ));
}
