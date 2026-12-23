#![allow(clippy::unwrap_used)]
//! What happens between two reads is done by the test itself, inside the read it is given.
use super::*;
use crate::checks::invalidate;
use pacer_foundation::lock::{LockOptions, with_lock};

const ID: &str = "t-20261223-120000-abcd";

/// A home with a settled task, and a check pending on it when `pending`.
fn home(pending: bool) -> (tempfile::TempDir, Ctx, TaskStore) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().into(),
        Default::default(),
        5.0,
    );
    let mut store = TaskStore::open(dir.path()).unwrap();
    let task = json!({"id": ID, "rev": 1, "state": "done", "createdAt": 1, "attempts": [],
        "brief": {"goal": "g", "repo": "/r"}, "result": {"status": "done", "acceptance": {"passed": true}}});
    store.insert(&task, 1.0).unwrap();
    if pending {
        start_agent(&ctx, &mut store);
    }
    (dir, ctx, store)
}

/// What starting an agent does to the task: its outcome goes and a check is owed.
fn start_agent(ctx: &Ctx, store: &mut TaskStore) {
    let rev = store.read(ID).unwrap().unwrap()["rev"].as_i64().unwrap();
    invalidate(ctx, store, ID, rev).unwrap();
}

/// The check ends: its outcome and its end are one commit.
fn end_check(store: &mut TaskStore) {
    let rev = store.read(ID).unwrap().unwrap()["rev"].as_i64().unwrap();
    store
        .update_admitted(ID, rev, 6.0, |db, t| {
            db.execute("UPDATE agent_session_checks SET verified=generation", [])
                .map_err(pacer_store::StoreError::Sql)?;
            t["result"]["acceptance"] = json!({"passed": true});
            Ok(())
        })
        .unwrap();
}

fn ended(task: &Value) -> bool {
    task["state"] == "done"
}

fn outcome(task: &Value) -> bool {
    task["result"]["acceptance"]["passed"] == true
}

#[test]
fn a_check_that_ends_right_after_the_read_is_not_missed() {
    let (_dir, ctx, mut store) = home(true);
    let mut reads = 0;
    let (task, over) = read_over(&ctx, ID, ended, || {
        reads += 1;
        let task = store.read(ID);
        if reads == 1 {
            end_check(&mut store);
        }
        task
    })
    .unwrap()
    .unwrap();
    assert!(over && outcome(&task), "{over} {task}");
}

#[test]
fn an_agent_that_starts_between_the_asks_is_waited_for() {
    for before_the_read in [true, false] {
        let (_dir, ctx, mut store) = home(false);
        let mut reads = 0;
        let (task, over) = read_over(&ctx, ID, ended, || {
            reads += 1;
            if reads == 2 && before_the_read {
                start_agent(&ctx, &mut store);
            }
            let task = store.read(ID);
            if reads == 2 && !before_the_read {
                start_agent(&ctx, &mut store);
            }
            task
        })
        .unwrap()
        .unwrap();
        assert!(!over, "{before_the_read} {task}");
    }
}

#[test]
fn a_running_task_and_a_missing_one_are_read_once() {
    let (_dir, ctx, mut store) = home(false);
    let mut reads = 0;
    let running = read_over(
        &ctx,
        ID,
        |_| false,
        || {
            reads += 1;
            store.read(ID)
        },
    );
    assert!(!running.unwrap().unwrap().1);
    let none = read_over(&ctx, ID, ended, || {
        reads += 1;
        Ok::<_, pacer_store::StoreError>(None)
    });
    assert!(none.unwrap().is_none());
    assert_eq!(reads, 2);
}

/// Nothing was added when the stop asked; an agent came before the stop was recorded.
#[tokio::test]
async fn an_agent_added_before_the_stop_was_recorded_ends_with_the_task() {
    for blocking in [false, true] {
        let (_dir, ctx, mut store) = home(false);
        let had_added = held(&ctx, ID).unwrap();
        assert!(!had_added);
        start_agent(&ctx, &mut store);
        if blocking {
            after_stop_blocking(&ctx, ID, had_added).unwrap();
        } else {
            let stopped = after_stop(&ctx, ID, had_added).await.unwrap().unwrap();
            assert_eq!(stopped["state"], "stopped");
        }
        assert!(!held(&ctx, ID).unwrap(), "{blocking}");
        assert_eq!(store.read(ID).unwrap().unwrap()["state"], "stopped");
    }
    // With none, a stop leaves the settled task alone.
    let (_dir, ctx, mut store) = home(false);
    assert!(after_stop(&ctx, ID, false).await.unwrap().is_none());
    assert_eq!(store.read(ID).unwrap().unwrap()["state"], "done");
}

/// A stop and a resume meet: the stop has to wait for the task's lock, and the resume wins it.
#[test]
fn a_task_resumed_while_it_is_stopped_keeps_running() {
    for (state, stays) in [("queued", true), ("running", true), ("partial", false)] {
        let (_dir, ctx, mut store) = home(true);
        let lock = format!("task-{ID}");
        let stopping = with_lock(&ctx, &lock, LockOptions::default(), || {
            let ctx = ctx.clone();
            let stopping = std::thread::spawn(move || settle_as_stopped(&ctx, ID));
            // Long enough for a look taken before the lock.
            std::thread::sleep(std::time::Duration::from_millis(500));
            let db = store.connection().unwrap();
            let sql = "UPDATE tasks SET state=?1, rev=rev+1, record=json_set(record, '$.state', ?1, '$.rev', rev+1)";
            db.execute(sql, [state]).unwrap();
            stopping
        })
        .unwrap();
        let answer = stopping.join().unwrap().unwrap();
        assert_eq!(answer.is_none(), stays, "{state}");
        let now = store.read(ID).unwrap().unwrap();
        assert_eq!(now["state"], if stays { state } else { "stopped" });
    }
}
