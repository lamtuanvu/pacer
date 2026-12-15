#![allow(clippy::unwrap_used)]
use super::*;
use pacer_store::TaskStore;
use serde_json::json;
const ID: &str = "t-20261101-184223-ea3b";

#[tokio::test]
async fn follows_bounded_chunks_and_emits_done_after_drain() {
    let home = tempfile::tempdir().unwrap();
    let run = home.path().join("run");
    std::fs::create_dir(&run).unwrap();
    std::fs::write(run.join("stdout"), "first\n").unwrap();
    let mut store = TaskStore::open(home.path()).unwrap();
    store.insert(&json!({"id":ID,"rev":1,"state":"running","createdAt":1000.0,"brief":{"repo":"/tmp/repo"},"attempts":[],"run":{"dir":run}}), 1000.0).unwrap();
    let ctx = Ctx::with(
        home.path().into(),
        home.path().into(),
        Default::default(),
        1000.0,
    );
    let mut offsets = Offsets::default();
    let mut frames = VecDeque::new();
    let reader = ctx.pacer_home.clone();
    assert!(
        !drain(&reader, ID, &mut offsets, &mut frames, 4)
            .await
            .unwrap()
    );
    assert_eq!(
        frames.pop_front().unwrap(),
        "event: log\ndata: {\"stdout\":\"first\\n\",\"stderr\":\"\"}\n\n"
    );
    std::fs::write(run.join("stdout"), "first\nsecond\n").unwrap();
    std::fs::write(run.join("exit"), "0").unwrap();
    assert!(
        drain(&reader, ID, &mut offsets, &mut frames, 4)
            .await
            .unwrap()
    );
    assert!(frames.pop_front().unwrap().contains("second\\n"));
    assert_eq!(frames.pop_front().unwrap(), "event: done\ndata: {}\n\n");
}

#[tokio::test]
async fn completed_log_drains_before_first_response_finishes() {
    let home = tempfile::tempdir().unwrap();
    let run = home.path().join("run");
    std::fs::create_dir(&run).unwrap();
    std::fs::write(run.join("stdout"), "finished\n").unwrap();
    let mut store = TaskStore::open(home.path()).unwrap();
    store.insert(&json!({"id":ID,"rev":1,"state":"done","createdAt":1000.0,"brief":{"repo":"/tmp/repo"},"attempts":[],"run":{"dir":run}}), 1000.0).unwrap();
    let ctx = Ctx::with(
        home.path().into(),
        home.path().into(),
        Default::default(),
        1000.0,
    );
    let response = follow(ctx, ID.to_owned()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = tokio::time::timeout(
        Duration::from_millis(500),
        axum::body::to_bytes(response.into_body(), 4096),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        String::from_utf8(bytes.to_vec()).unwrap(),
        ": connected\n\nevent: log\ndata: {\"stdout\":\"finished\\n\",\"stderr\":\"\"}\n\nevent: done\ndata: {}\n\n"
    );
}
