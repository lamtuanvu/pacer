#![allow(clippy::unwrap_used)]
use super::*;
use std::time::Duration;

fn setup() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(dir.path()).unwrap().join("pacer");
    fs::create_dir_all(home.join("cache")).unwrap();
    (dir, home)
}

fn cache(home: &Path) -> StateStore {
    StateStore {
        id: "c".into(),
        path: home.join("cache/usage.json"),
        kind: StoreKind::Cache,
        version: None,
        root: None,
    }
}

fn open(home: &Path, stores: &[StateStore], budget: Arc<StagingBudget>) -> UsageState {
    UsageState::prepare(
        home,
        stores,
        budget,
        Instant::now() + Duration::from_secs(30),
    )
    .unwrap()
}

fn stage(s: &mut UsageState, lease: &str, text: &str) {
    s.answer(
        "stageChunk",
        &json!({"lease": lease, "offset": 0, "base64": STANDARD.encode(text)}),
    )
    .unwrap();
}

#[test]
fn a_cache_round_trips_and_is_private() {
    let (_d, home) = setup();
    let mut s = open(&home, &[cache(&home)], StagingBudget::new(1 << 20));
    let b = s.answer("begin", &json!({"store": "c"})).unwrap();
    let lease = b["lease"].as_str().unwrap().to_owned();
    assert_eq!(b["bytes"], 4, "a missing cache is null");
    stage(&mut s, &lease, r#"{"capturedAt":5,"value":{"a":1}}"#);
    assert_eq!(
        s.answer("commit", &json!({"lease": lease})).unwrap(),
        json!({"saved": true})
    );
    let mode = fs::metadata(home.join("cache/usage.json"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    let mut again = open(&home, &[cache(&home)], StagingBudget::new(1 << 20));
    let b = again.answer("begin", &json!({"store": "c"})).unwrap();
    let read = again
        .answer(
            "readChunk",
            &json!({"lease": b["lease"], "offset": 0, "length": b["bytes"]}),
        )
        .unwrap();
    let text =
        String::from_utf8(STANDARD.decode(read["base64"].as_str().unwrap()).unwrap()).unwrap();
    assert!(text.contains("capturedAt"));
}

#[test]
fn bad_commits_and_unissued_stores_are_refused() {
    let (_d, home) = setup();
    let mut s = open(&home, &[cache(&home)], StagingBudget::new(1 << 20));
    assert_eq!(
        s.answer("begin", &json!({"store": "other"}))
            .unwrap_err()
            .code,
        "capability_denied"
    );
    let b = s.answer("begin", &json!({"store": "c"})).unwrap();
    let lease = b["lease"].as_str().unwrap().to_owned();
    assert_eq!(
        s.answer("begin", &json!({"store": "c"})).unwrap_err().code,
        "capability_denied",
        "one lease"
    );
    stage(&mut s, &lease, r#"{"nope":1}"#);
    assert_eq!(
        s.answer("commit", &json!({"lease": lease}))
            .unwrap_err()
            .code,
        "invalid_input"
    );
    assert_eq!(
        s.answer(
            "readChunk",
            &json!({"lease": lease, "offset": 0, "length": 1})
        )
        .unwrap_err()
        .code,
        "capability_denied",
        "closed"
    );
}

#[test]
fn a_link_in_the_path_or_a_swapped_folder_is_refused() {
    let (_d, home) = setup();
    let outside = home.parent().unwrap().join("outside");
    fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, home.join("linked")).unwrap();
    let store = StateStore {
        path: home.join("linked/u.json"),
        ..cache(&home)
    };
    assert!(
        UsageState::prepare(
            &home,
            &[store],
            StagingBudget::new(1 << 20),
            Instant::now() + Duration::from_secs(5)
        )
        .is_err()
    );
    let escape = StateStore {
        path: home.join("../x.json"),
        ..cache(&home)
    };
    assert!(
        UsageState::prepare(
            &home,
            &[escape],
            StagingBudget::new(1 << 20),
            Instant::now() + Duration::from_secs(5)
        )
        .is_err()
    );
    let mut s = open(&home, &[cache(&home)], StagingBudget::new(1 << 20));
    fs::rename(home.join("cache"), home.join("cache-old")).unwrap();
    fs::create_dir(home.join("cache")).unwrap();
    assert_eq!(
        s.answer("begin", &json!({"store": "c"})).unwrap_err().code,
        "capability_denied"
    );
}

#[test]
fn cursors_keep_only_allowed_rollout_logs() {
    let (_d, home) = setup();
    let logs = home.parent().unwrap().join("logs");
    fs::create_dir_all(&logs).unwrap();
    let good = logs.join("rollout-1.jsonl");
    fs::write(&good, "x").unwrap();
    let other = logs.join("notes.txt");
    fs::write(&other, "x").unwrap();
    let store = StateStore {
        id: "k".into(),
        path: home.join("cache/cursors.json"),
        kind: StoreKind::Cursors,
        version: Some(4),
        root: Some(logs.clone()),
    };
    let cursor = json!({"size": 10, "mtime": 1, "inode": 2, "offset": 5, "aggregate": null});
    let mut s = open(
        &home,
        std::slice::from_ref(&store),
        StagingBudget::new(1 << 20),
    );
    let b = s.answer("begin", &json!({"store": "k"})).unwrap();
    let lease = b["lease"].as_str().unwrap().to_owned();
    stage(
        &mut s,
        &lease,
        &json!({"version": 4, "files": {other.to_string_lossy(): cursor}}).to_string(),
    );
    assert_eq!(
        s.answer("commit", &json!({"lease": lease}))
            .unwrap_err()
            .code,
        "capability_denied"
    );
    let mut s = open(&home, &[store], StagingBudget::new(1 << 20));
    let b = s.answer("begin", &json!({"store": "k"})).unwrap();
    let lease = b["lease"].as_str().unwrap().to_owned();
    stage(
        &mut s,
        &lease,
        &json!({"version": 4, "files": {good.to_string_lossy(): cursor}}).to_string(),
    );
    assert_eq!(
        s.answer("commit", &json!({"lease": lease, "dirty": true}))
            .unwrap(),
        json!({"saved": true})
    );
}

#[test]
fn staging_draws_on_the_host_budget() {
    let (_d, home) = setup();
    let budget = StagingBudget::new(100);
    let mut s = open(&home, &[cache(&home)], budget.clone());
    let b = s.answer("begin", &json!({"store": "c"})).unwrap();
    let lease = b["lease"].as_str().unwrap().to_owned();
    let big = STANDARD.encode(vec![b' '; 200]);
    assert_eq!(
        s.answer(
            "stageChunk",
            &json!({"lease": lease, "offset": 0, "base64": big})
        )
        .unwrap_err()
        .code,
        "plugin_unavailable"
    );
    drop(s);
    assert_eq!(budget.used(), 0);
}
