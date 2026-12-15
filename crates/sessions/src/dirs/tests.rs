#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use std::collections::HashMap;

fn ctx(home: &Path) -> Ctx {
    Ctx::with(
        home.to_path_buf(),
        home.to_path_buf(),
        HashMap::new(),
        1000.0,
    )
}

fn task_id() -> &'static str {
    "t-20261201-000000-abcd"
}

/// A minimal task record that satisfies `pacer_store`'s `valid()` footer.
fn valid_task(id: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "createdAt": 1000.0,
        "attempts": [],
        "state": "running",
        "brief": { "repo": "acme/demo" },
        "rev": 1,
    })
}

#[test]
fn attach_directory_finds_the_attempt_or_terminal_with_a_recording() {
    let home = tempfile::tempdir().unwrap();
    let c = ctx(home.path());
    let id = task_id();
    let mut store = pacer_store::TaskStore::open(home.path()).unwrap();
    let mut task = valid_task(id);
    task["run"] = serde_json::json!({"attempt": 2});
    store.insert(&task, 1000.0).unwrap();
    let second = home.path().join("runs").join(id).join("2");
    std::fs::create_dir_all(&second).unwrap();
    let none = attach_directory(&c, id, None).unwrap_err();
    assert!(
        none.message.contains("no PTY recording"),
        "{}",
        none.message
    );
    std::fs::write(second.join("session.log"), b"").unwrap();
    assert_eq!(attach_directory(&c, id, None).unwrap(), second);
    let first = home.path().join("runs").join(id).join("1");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::write(first.join("session.ckpt"), b"{}").unwrap();
    assert_eq!(attach_directory(&c, id, Some(1)).unwrap(), first);
    let unknown = attach_directory(&c, "t-20261201-000000-ffff", None).unwrap_err();
    assert_eq!(unknown.code, Code::UnknownTask);

    let terminal = "33333333-3333-4333-8333-333333333333";
    let dir = home.path().join("terminals").join(terminal);
    std::fs::create_dir_all(&dir).unwrap();
    let record = serde_json::json!({"id": terminal, "state": "running"});
    std::fs::write(dir.join("record.json"), record.to_string()).unwrap();
    assert_eq!(attach_directory(&c, terminal, None).unwrap(), dir);
    let closed = serde_json::json!({"id": terminal, "state": "closed"});
    std::fs::write(dir.join("record.json"), closed.to_string()).unwrap();
    assert!(attach_directory(&c, terminal, None).is_err());
}

#[test]
fn session_socket_uses_session_sock_path_when_present() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("session.sock.path"), "/short/path.sock").unwrap();
    assert_eq!(
        session_socket(dir.path()),
        PathBuf::from("/short/path.sock")
    );
}

#[test]
fn session_socket_defaults_to_session_sock() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(session_socket(dir.path()), dir.path().join("session.sock"));
}

#[test]
fn session_socket_trims_whitespace() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("session.sock.path"), "  /a/b.sock \n").unwrap();
    assert_eq!(session_socket(dir.path()), PathBuf::from("/a/b.sock"));
}

#[test]
fn safe_attempt_rejects_non_positive_and_fractional() {
    assert!(!safe_attempt(-1.0));
    assert!(!safe_attempt(0.0));
    assert!(!safe_attempt(1.5));
    assert!(!safe_attempt(f64::INFINITY));
    assert!(!safe_attempt(9_007_199_254_740_992.0));
    assert!(safe_attempt(1.0));
    assert!(safe_attempt(9_007_199_254_740_991.0));
}

#[test]
fn truthy_matches_js_boolean_coercion() {
    assert!(!truthy(None));
    assert!(!truthy(Some(&Value::Null)));
    assert!(!truthy(Some(&Value::Bool(false))));
    assert!(!truthy(Some(&Value::String(String::new()))));
    assert!(!truthy(Some(&Value::Number(0.into()))));
    assert!(truthy(Some(&Value::Bool(true))));
    assert!(truthy(Some(&Value::String("x".into()))));
    assert!(truthy(Some(&Value::Number(1.into()))));
    assert!(truthy(Some(&Value::Array(vec![]))));
}

#[test]
fn valid_terminal_id_requires_36_hex_hyphen_bytes() {
    let good = "12345678-1234-1234-1234-123456789abc";
    assert!(valid_terminal_id(good));
    assert!(!valid_terminal_id(""));
    assert!(!valid_terminal_id("short"));
    assert!(!valid_terminal_id(&format!("{good}z")));
}

#[test]
fn numeric_attempt_dir_picks_the_highest_numeric_subdir() {
    let root = tempfile::tempdir().unwrap();
    for name in ["3", "10", "2", "not-a-number"] {
        std::fs::create_dir_all(root.path().join(name)).unwrap();
    }
    assert_eq!(numeric_attempt_dir(root.path()), Some(10.0));
}

#[test]
fn numeric_attempt_dir_is_none_when_empty() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(numeric_attempt_dir(root.path()), None);
}

#[test]
fn terminal_directory_rejects_non_hex_hyphen_id() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(
        terminal_directory(&ctx(home.path()), "not-an-id").map_err(|_| 0),
        Err(0)
    );
}

#[test]
fn terminal_directory_finds_valid_open_record() {
    let home = tempfile::tempdir().unwrap();
    let id = "12345678-1234-1234-1234-123456789abc";
    let dir = home.path().join("terminals").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let record = serde_json::json!({ "id": id, "state": "open" });
    std::fs::write(dir.join("record.json"), record.to_string()).unwrap();
    assert_eq!(terminal_directory(&ctx(home.path()), id).unwrap(), dir);
}

#[test]
fn terminal_directory_returns_not_found_for_closed_record() {
    let home = tempfile::tempdir().unwrap();
    let id = "12345678-1234-1234-1234-123456789abc";
    let dir = home.path().join("terminals").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let record = serde_json::json!({ "id": id, "state": "closed" });
    std::fs::write(dir.join("record.json"), record.to_string()).unwrap();
    assert!(terminal_directory(&ctx(home.path()), id).is_err());
}

#[test]
fn session_directory_uses_run_dir_alias() {
    let home = tempfile::tempdir().unwrap();
    let run_dir = tempfile::tempdir().unwrap();
    std::fs::write(run_dir.path().join("session.remote-full"), "").unwrap();
    let id = task_id();
    let mut task = valid_task(id);
    task["run"] = serde_json::json!({ "dir": run_dir.path(), "host": "h1" });
    let mut store = pacer_store::TaskStore::open(home.path()).unwrap();
    store.insert(&task, 1000.0).unwrap();
    assert_eq!(
        session_directory(&ctx(home.path()), id).unwrap(),
        Some(run_dir.path().to_path_buf())
    );
}

#[test]
fn session_directory_is_none_without_run_dir_or_attempt() {
    let home = tempfile::tempdir().unwrap();
    let id = task_id();
    let task = valid_task(id);
    let mut store = pacer_store::TaskStore::open(home.path()).unwrap();
    store.insert(&task, 1000.0).unwrap();
    assert_eq!(session_directory(&ctx(home.path()), id).unwrap(), None);
}
