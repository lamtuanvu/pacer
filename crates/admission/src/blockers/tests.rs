use super::*;
use serde_json::json;

fn home() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn write(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, value.to_string()).unwrap();
}

fn task(id: &str, state: &str, extra: Value) -> Value {
    let mut t = json!({"id": id, "state": state,
        "brief": {"goal": "g", "repo": "r"}, "attempts": []});
    t.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    t
}

#[test]
fn running_and_unqueued_tasks_block_and_bad_records_need_recovery() {
    let h = home();
    let dir = h.path().join("tasks");
    write(
        &dir.join("a.json"),
        &task("a", "running", json!({"title": "A"})),
    );
    write(&dir.join("b.json"), &task("b", "queued", json!({})));
    write(
        &dir.join("c.json"),
        &task(
            "c",
            "queued",
            json!({"queue": {"reason": "no_slot", "since": 1, "position": 1}}),
        ),
    );
    write(&dir.join("d.json"), &task("d", "done", json!({})));
    write(&dir.join("e.json"), &task("other", "running", json!({})));
    fs::write(dir.join("f.json"), "{").unwrap();
    let mut got: Vec<(String, String)> = stored_blockers_at(h.path(), None)
        .unwrap()
        .into_iter()
        .map(|b| (b.id, b.label))
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            ("a".into(), "A".into()),
            ("b".into(), "b".into()),
            ("e".into(), "Task state needs recovery".into()),
            ("f".into(), "Task state needs recovery".into()),
        ]
    );
}

#[test]
fn a_recorded_stop_does_not_block() {
    let h = home();
    write(
        &h.path().join("tasks/a.json"),
        &task(
            "a",
            "running",
            json!({"attempts": [{}], "stopPending": {"attempt": 1}}),
        ),
    );
    assert!(stored_blockers_at(h.path(), None).unwrap().is_empty());
}

#[test]
fn unfinished_runs_block_until_their_receipt_and_workflow_evidence_never_does() {
    let h = home();
    let run = h.path().join("runs/t-1/1");
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("pid"), "999999").unwrap();
    fs::create_dir_all(h.path().join("runs/run_x/evidence")).unwrap();
    fs::write(h.path().join("runs/run_x/evidence/pid"), "1").unwrap();
    let got = stored_blockers_at(h.path(), None).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].kind, BlockerKind::Session);
    assert_eq!(got[0].id, "t-1/1");
    fs::write(run.join("exit"), "0").unwrap();
    assert!(stored_blockers_at(h.path(), None).unwrap().is_empty());
}

#[test]
fn a_run_written_long_before_this_boot_does_not_block() {
    let h = home();
    let run = h.path().join("runs/t-1/1");
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("session.json"), "{}").unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    assert!(
        stored_blockers_at(h.path(), Some(now + 10_000.0))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        stored_blockers_at(h.path(), Some(now - 10_000.0))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_native_run_written_just_before_this_boot_with_its_processes_gone_does_not_block() {
    // N4: within the clock-step margin every recorded pid must be gone; the native
    // wrapper's `child` is a JSON record and is read like R46's lease probe reads it.
    let h = home();
    let run = h.path().join("runs/t-1/1");
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("pid"), "999999").unwrap();
    fs::write(
        run.join("child"),
        r#"{"pid":999998,"pgid":999998,"birth":1,"lstart":"x","at":1}"#,
    )
    .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    // Booted 60 s after the files were written: inside the margin.
    assert!(
        stored_blockers_at(h.path(), Some(now + 60.0))
            .unwrap()
            .is_empty()
    );
    // A live agent named by the record still blocks.
    fs::write(
        run.join("child"),
        format!(r#"{{"pid":{},"birth":1}}"#, std::process::id()),
    )
    .unwrap();
    assert_eq!(
        stored_blockers_at(h.path(), Some(now + 60.0))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn running_jobs_block_and_bad_jobs_need_recovery() {
    let h = home();
    let jobs = h.path().join("state/jobs");
    let job = |id: &str, state: &str| {
        json!({"id": id, "kind": "host.check", "state": state, "pid": 5,
            "startedAt": 1.5, "steps": []})
    };
    write(&jobs.join("j1.json"), &job("j1", "running"));
    write(&jobs.join("j2.json"), &job("j2", "passed"));
    fs::write(jobs.join("j3.json"), "[]").unwrap();
    let mut got: Vec<(String, String)> = stored_blockers_at(h.path(), None)
        .unwrap()
        .into_iter()
        .map(|b| (b.id, b.label))
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            ("j1".into(), "host.check".into()),
            ("j3".into(), "Operation state needs recovery".into()),
        ]
    );
}

#[test]
fn boot_time_is_in_the_past() {
    if let Some(boot) = system_boot_time() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        assert!(boot > 0.0 && boot < now);
    }
}
