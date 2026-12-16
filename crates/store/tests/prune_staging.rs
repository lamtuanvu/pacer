//! The archive stages outside the store writer and commits one task per writer job.
#![allow(clippy::unwrap_used)]
use pacer_store::{StoreOwner, owner, prune_with};
use serde_json::{Value, json};
use std::{fs, path::Path, sync::mpsc, thread, time::Duration};

const BOUND: Duration = Duration::from_secs(20);

fn id(n: u32) -> String {
    format!("t-20261101-184223-{n:04x}")
}

fn settled(n: u32) -> Value {
    json!({"id":id(n),"rev":1,"state":"done","createdAt":1000.0 + f64::from(n),"settledAt":1100.0,
        "dismissed":true,"brief":{"repo":"/tmp/repo"},"attempts":[]})
}

fn seed(home: &Path, tasks: u32) {
    for n in 0..tasks {
        let task = settled(n);
        owner::write(home, move |store| store.insert(&task, 1100.0)).unwrap();
        fs::create_dir_all(home.join("tasks")).unwrap();
        fs::write(
            home.join(format!("tasks/{}.log", id(n))),
            "line\n".repeat(2000),
        )
        .unwrap();
    }
}

fn live(home: &Path, n: u32) -> bool {
    home.join(format!("tasks/{}.log", id(n))).exists()
}

fn archived(home: &Path, n: u32) -> bool {
    let task = owner::read_task(home, &id(n)).unwrap().unwrap();
    task["archived"] == true
}

fn staging_dirs(home: &Path) -> usize {
    let Ok(months) = fs::read_dir(home.join("archive")) else {
        return 0;
    };
    months
        .flatten()
        .flat_map(|m| fs::read_dir(m.path()).unwrap().flatten())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".staging-"))
        .count()
}

#[test]
fn a_long_prune_does_not_stall_task_writes() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_owned();
    let _owner = StoreOwner::install(&home).unwrap();
    seed(&home, 4);
    let (staged_tx, staged_rx) = mpsc::channel::<String>();
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let prune_home = home.clone();
    let prune = thread::spawn(move || {
        prune_with(&prune_home, 1, false, 100_000.0, &mut |id| {
            // Parked between stage and commit of every task: the prune is "long".
            staged_tx.send(id.to_owned()).unwrap();
            go_rx.recv_timeout(BOUND).unwrap();
        })
    });
    for round in 0..4 {
        staged_rx.recv_timeout(BOUND).unwrap();
        // A task create and a transition both complete while the prune is parked.
        let (done_tx, done_rx) = mpsc::channel();
        let write_home = home.clone();
        thread::spawn(move || {
            let fresh = json!({"id":format!("t-20261201-000000-{round:04x}"),"rev":1,"state":"queued","createdAt":2000.0,"brief":{"repo":"/tmp/repo"},"attempts":[]});
            let made = fresh["id"].as_str().unwrap().to_owned();
            owner::write(&write_home, move |store| {
                store.insert(&fresh, 2000.0)?;
                store.update(&made, 1, 2001.0, |t| t["state"] = json!("running"))
            })
            .unwrap();
            done_tx.send(()).unwrap();
        });
        done_rx
            .recv_timeout(BOUND)
            .unwrap_or_else(|_| panic!("task write stalled behind the prune"));
        go_tx.send(()).unwrap();
    }
    let result = prune.join().unwrap().unwrap();
    assert_eq!(result.tasks.len(), 4);
    assert!((0..4).all(|n| archived(&home, n) && !live(&home, n)));
    assert_eq!(staging_dirs(&home), 0);
}

#[test]
fn a_task_that_changes_between_stage_and_commit_stays_live() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_owned();
    let _owner = StoreOwner::install(&home).unwrap();
    seed(&home, 2);
    let mut touched = false;
    let hook_home = home.clone();
    let result = prune_with(&home, 1, false, 100_000.0, &mut |staged| {
        if touched {
            return;
        }
        touched = true;
        let staged = staged.to_owned();
        // The staged copy exists; the task is then reopened before the commit.
        assert_eq!(staging_dirs(&hook_home), 1);
        owner::write(&hook_home, move |store| {
            store.update(&staged, 1, 3000.0, |t| t["dismissed"] = json!(false))
        })
        .unwrap();
    })
    .unwrap();
    assert_eq!(result.tasks.len(), 1);
    let kept = result.tasks[0].id.clone();
    let other = (0..2).find(|n| id(*n) != kept).unwrap();
    // Exactly one task was archived; the changed one is live with its files and no staged copy.
    assert_eq!(kept, id(1 - other));
    assert!(archived(&home, 1 - other) && !live(&home, 1 - other));
    assert!(!archived(&home, other) && live(&home, other));
    assert_eq!(staging_dirs(&home), 0);
}

#[test]
fn a_task_that_gets_a_live_worktree_between_stage_and_commit_is_not_archived() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_owned();
    let _owner = StoreOwner::install(&home).unwrap();
    seed(&home, 1);
    let hook_home = home.clone();
    let path = home.to_str().unwrap().to_owned();
    let result = prune_with(&home, 1, false, 100_000.0, &mut |staged| {
        let (staged, path) = (staged.to_owned(), path.clone());
        owner::write(&hook_home, move |store| {
            store.update(&staged, 1, 3000.0, |t| t["worktree"] = json!(path))
        })
        .unwrap();
    })
    .unwrap();
    assert!(result.tasks.is_empty());
    assert!(live(&home, 0) && !archived(&home, 0));
    assert_eq!(staging_dirs(&home), 0);
}

#[test]
fn a_staging_directory_left_by_a_crash_does_not_lose_or_double_a_task() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_owned();
    seed(&home, 1);
    // A previous run died after staging: a half-written copy, the task still live.
    let leftover = home.join("archive/1970-01/.staging-99999-0");
    fs::create_dir_all(&leftover).unwrap();
    fs::write(leftover.join(format!("{}.log.gz", id(0))), b"partial").unwrap();
    let result = prune_with(&home, 1, false, 100_000.0, &mut |_| {}).unwrap();
    assert_eq!(result.tasks.len(), 1);
    assert!(archived(&home, 0) && !live(&home, 0));
    let archive = home.join(format!("archive/1970-01/{}", id(0)));
    assert_eq!(fs::read_dir(&archive).unwrap().count(), 1);
    // Restoring brings back the full log, not the partial copy.
    let back = pacer_store::restore_at(&home, &id(0), 100_001.0).unwrap();
    assert!(back.get("archived").is_none());
    assert_eq!(
        fs::read_to_string(home.join(format!("tasks/{}.log", id(0)))).unwrap(),
        "line\n".repeat(2000)
    );
    assert!(!archive.exists());
}

#[test]
fn a_prune_sweeps_the_staging_and_restore_directories_a_crash_left() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_owned();
    seed(&home, 1);
    let staging = home.join("archive/1970-01/.staging-99999-0");
    let restore = home.join("tasks/.restore-99999-0");
    for leftover in [&staging, &restore] {
        fs::create_dir_all(leftover).unwrap();
        fs::write(leftover.join("partial"), b"x").unwrap();
    }
    // Neighbours that are not leftovers: a finished archive, a task file, a similar name.
    let keep_dir = home.join("archive/1970-01/not-a-leftover");
    let keep_file = home.join("tasks/.restore-note");
    fs::create_dir_all(&keep_dir).unwrap();
    fs::write(&keep_file, b"x").unwrap();
    // A dry run deletes nothing.
    prune_with(&home, 1, true, 100_000.0, &mut |_| {}).unwrap();
    assert!(staging.exists() && restore.exists());
    prune_with(&home, 1, false, 100_000.0, &mut |_| {}).unwrap();
    assert!(!staging.exists() && !restore.exists());
    assert!(keep_dir.exists() && keep_file.exists());
    assert!(archived(&home, 0));
}
