#![allow(clippy::unwrap_used)]
use super::*;
use std::collections::HashMap;

const ID: &str = "22222222-2222-4222-8222-222222222222";

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::with(
        dir.path().into(),
        dir.path().join(".pacer"),
        HashMap::new(),
        1_700_000_000.0,
    )
}

fn record(c: &Ctx, state: &str, rev: u64) {
    use std::os::unix::fs::DirBuilderExt;
    let dir = root(c).join(ID);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    let body = json!({"id": ID, "kind": "shell", "title": "sh", "cwd": "/", "createdAt": 1, "rev": rev, "state": state});
    fs::write(dir.join("record.json"), body.to_string()).unwrap();
}

fn outbox(c: &Ctx) -> Vec<Value> {
    pacer_store::read_outbox_since(c, 0.0)
        .unwrap_or_default()
        .into_iter()
        .map(|entry| entry["envelope"]["data"].clone())
        .collect()
}

#[test]
fn nothing_to_watch_publishes_nothing_and_takes_no_lock() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    assert!(terminal_liveness_events(&c).is_empty());
    assert!(!c.pacer_home.join("orca").exists());
}

#[test]
fn first_sight_publishes_once_then_only_changes_publish() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    record(&c, "running", 1);
    let first = terminal_liveness_events(&c);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["data"]["value"]["live"], false);
    assert_eq!(first[0]["data"]["value"]["exit"], Value::Null);
    assert!(first[0]["data"]["value"].get("hostVersion").is_none());
    assert_eq!(
        read_marker(&c, ID),
        Some(json!({"live": false, "exit": null, "rev": 1}))
    );
    assert!(terminal_liveness_events(&c).is_empty());

    // The shell exits: the exit code is a change.
    fs::write(root(&c).join(ID).join("exit"), "3\n").unwrap();
    let exited = terminal_liveness_events(&c);
    assert_eq!(exited.len(), 1);
    assert_eq!(exited[0]["data"]["value"]["exit"], 3);
    assert!(terminal_liveness_events(&c).is_empty());

    // A rename on another path bumps rev without advancing the marker: the check catches up.
    record(&c, "running", 2);
    assert_eq!(terminal_liveness_events(&c).len(), 1);
    assert_eq!(outbox(&c).len(), 3);
}

#[test]
fn a_closed_terminal_is_announced_as_removed_once() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    record(&c, "running", 1);
    assert_eq!(terminal_liveness_events(&c).len(), 1);
    record(&c, "closed", 2);
    let removed = terminal_liveness_events(&c);
    assert_eq!(
        removed,
        vec![json!({"type": "entity", "data": {"kind": "terminal", "id": ID, "removed": true}})]
    );
    assert_eq!(read_marker(&c, ID), Some(json!({"removed": true})));
    assert!(terminal_liveness_events(&c).is_empty());
    assert!(!has_watched_terminals(&c));
}

#[test]
fn a_busy_registry_lock_skips_the_tick_without_advancing_the_marker() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    record(&c, "running", 1);
    fs::create_dir_all(c.pacer_home.join("orca")).unwrap();
    fs::write(c.pacer_home.join("orca/terminal-registry.lock"), "").unwrap();
    assert!(terminal_liveness_events(&c).is_empty());
    assert_eq!(read_marker(&c, ID), None);
    assert!(outbox(&c).is_empty());
    fs::remove_file(c.pacer_home.join("orca/terminal-registry.lock")).unwrap();
    assert_eq!(terminal_liveness_events(&c).len(), 1);
}

#[test]
fn malformed_markers_and_foreign_directories_are_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    record(&c, "running", 1);
    fs::write(marker_path(&c, ID), "{\"live\":\"yes\"}").unwrap();
    fs::create_dir_all(root(&c).join("not-a-terminal")).unwrap();
    let change = terminal_liveness_changes(&c);
    assert_eq!(change.events.len(), 1);
    assert_eq!(change.markers[0].0, ID);
}
