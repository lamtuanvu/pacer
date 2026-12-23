#![allow(clippy::unwrap_used)]
use pacer_lifecycle::dismiss_task;
use pacer_store::{StoreError, TaskStore};
use serde_json::json;

/// The writer holds the task's lock while the dismiss waits for it.
#[test]
fn a_write_in_between_refuses_only_a_named_revision() {
    for named in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = TaskStore::open(dir.path()).unwrap();
        let id = "t-20261106-000000-abcd".to_owned();
        let task = json!({"id": id, "rev": 1, "brief": {"goal": "Dismiss me", "repo": "/repo"},
            "state": "failed", "createdAt": 10.0, "attempts": []});
        store.insert(&task, 10.0).unwrap();
        let (waiter, path) = (id.clone(), dir.path().to_path_buf());
        let dismissed = store
            .with_task_lock(&id, |locked| -> Result<_, StoreError> {
                let waiting = std::thread::spawn(move || {
                    let mut store = TaskStore::open(&path).unwrap();
                    dismiss_task(&mut store, &waiter, named.then_some(1.0), 11.0)
                });
                // Long enough for it to have looked at the task and reached the lock.
                std::thread::sleep(std::time::Duration::from_millis(500));
                locked.update(1, 10.5, |t| t["resolutionCheckedAt"] = json!(10.5))?;
                Ok(waiting)
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(dismissed.is_err(), named, "{dismissed:?}");
        let task = store.read(&id).unwrap().unwrap();
        assert_eq!(task["dismissed"] == true, !named);
        assert_eq!(task["resolutionCheckedAt"], 10.5);
    }
}
