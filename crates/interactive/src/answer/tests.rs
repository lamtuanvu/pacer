#![allow(clippy::unwrap_used)]
use super::*;

const ID: &str = "t-20261223-120000-abcd";

fn home() -> (tempfile::TempDir, TaskStore) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    let task = json!({"id": ID, "rev": 1, "state": "running", "createdAt": 1, "attempts": [],
        "brief": {"goal": "g", "repo": "/r"}, "run": {"dir": "/runs/1"},
        "question": {"text": "which?", "at": 2.0}});
    store.insert(&task, 1.0).unwrap();
    (dir, store)
}

/// Reserves an answer to what was read before `change`.
fn after(
    named: bool,
    available: bool,
    change: impl FnOnce(&mut Value),
) -> (Result<Value, Refused>, Value) {
    let (_dir, mut store) = home();
    let seen = store.read(ID).unwrap().unwrap();
    let mut change = Some(change);
    store
        .update_current(ID, 3.0, |t| {
            t["progress"] = json!({"lastOutputAt": 3.0});
            change.take().unwrap()(t);
            Ok(())
        })
        .unwrap();
    let rev = named.then(|| seen["rev"].as_f64().unwrap());
    let reserved = reserve(&mut store, &seen, rev, "left", 4.0, |_| available);
    (reserved, store.read(ID).unwrap().unwrap())
}

#[test]
fn a_tracker_write_after_the_read_does_not_refuse_the_answer() {
    let (reserved, task) = after(false, true, |_| {});
    assert_eq!(reserved.unwrap()["question"]["answer"], "left");
    assert_eq!(task["question"]["answer"], "left");
    assert_eq!(
        task["progress"]["lastOutputAt"], 3.0,
        "the other write is kept"
    );
}

#[test]
fn a_named_revision_another_question_or_run_and_a_second_answer_are_refused() {
    let (refused, task) = after(true, true, |_| {});
    assert!(matches!(refused, Err(Refused::Conflict(why)) if why == "task changed"));
    assert!(task["question"].get("answer").is_none());
    let changes: [fn(&mut Value); 5] = [
        |t| t["question"] = json!({"text": "and now?", "at": 3.0}),
        |t| t["question"]["at"] = json!(3.0),
        |t| t["question"]["answer"] = json!("right"),
        |t| {
            t.as_object_mut().unwrap().remove("question");
        },
        |t| t["run"]["dir"] = json!("/runs/2"),
    ];
    for (n, change) in changes.into_iter().enumerate() {
        let (refused, task) = after(false, true, change);
        assert!(matches!(refused, Err(Refused::NotWaiting)), "{n}");
        assert_ne!(task["question"]["answer"], "left", "{n}");
    }
    // The terminal takes no input any more.
    let (refused, task) = after(false, false, |_| {});
    assert!(matches!(refused, Err(Refused::NotWaiting)));
    assert!(task["question"].get("answer").is_none());
}
