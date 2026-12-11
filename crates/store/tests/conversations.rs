#![allow(clippy::unwrap_used)]
use pacer_store::{TaskStore, attachments, conversations};
use serde_json::json;

#[test]
fn request_collision_rolls_back_the_task_and_attachment_claims() {
    let root = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(root.path()).unwrap();
    let draft = attachments::create_draft(&mut store, 1000.0).unwrap();
    let task = json!({"id":"t-20261211-010203-1234","rev":1,"state":"queued","createdAt":1000.0,"attempts":[],
        "brief":{"repo":root.path()},"interactionMode":"conversation","sessionDraftId":draft,"requestId":"same"});
    conversations::create(&mut store, &task, "payload", &[], 1000.0).unwrap();
    assert_eq!(
        conversations::request(&mut store, "same").unwrap().unwrap(),
        ("payload".into(), "t-20261211-010203-1234".into())
    );
    let draft2 = attachments::create_draft(&mut store, 1000.0).unwrap();
    let mut second = task.clone();
    second["id"] = json!("t-20261211-010203-5678");
    second["sessionDraftId"] = json!(draft2);
    assert!(conversations::create(&mut store, &second, "different", &[], 1000.0).is_err());
    assert!(store.read("t-20261211-010203-5678").unwrap().is_none());
    // A failed task transaction did not claim the other draft.
    attachments::claim(&mut store, &draft2, "another-task", &[], 1000.0).unwrap();
}
