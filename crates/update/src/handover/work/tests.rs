use super::*;
use std::os::unix::fs::PermissionsExt;

fn ctx(home: &Path) -> Ctx {
    Ctx::with(home.into(), home.into(), Default::default(), 1_000.0)
}

fn seed(home: &Path, task: Value) {
    TaskStore::open(home).unwrap().insert(&task, 1.0).unwrap();
}

fn running(id: &str, extra: Value) -> Value {
    let mut t = json!({"id": id, "rev": 1, "brief": {"repo": "/r", "goal": "g"},
        "state": "running", "createdAt": 1.0, "attempts": []});
    t.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    t
}

#[test]
fn an_empty_home_has_no_work_and_creates_nothing() {
    let home = tempfile::tempdir().unwrap();
    let work = running_work(&ctx(home.path()), "1.2.3");
    assert_eq!(
        work.to_json(),
        json!({"pacer": "1.2.3", "tasks": [], "sessions": [], "counts": {"tasks": 0,
            "sessions": 0, "older_runners": 0, "older_sessions": 0, "reopen_to_update": 0}})
    );
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
fn native_typescript_era_and_preparing_tasks_report_their_runner() {
    let home = tempfile::tempdir().unwrap();
    let legacy = home.path().join("runs/t-20261211-000000-0002/1");
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("run.sh"), "").unwrap();
    let native = home.path().join("runs/t-20261211-000000-0001/1");
    fs::create_dir_all(&native).unwrap();
    fs::write(native.join("launch.json"), "{}").unwrap();
    seed(
        home.path(),
        running(
            "t-20261211-000000-0001",
            json!({"runnerPacer": "1.2.3", "run": {"dir": native, "attempt": 1, "pid": 5}}),
        ),
    );
    seed(
        home.path(),
        running(
            "t-20261211-000000-0002",
            json!({"run": {"dir": legacy, "attempt": 1}}),
        ),
    );
    seed(
        home.path(),
        running(
            "t-20261211-000000-0003",
            json!({"runnerPid": 7, "runnerPacer": "1.1.0"}),
        ),
    );
    seed(home.path(), running("t-20261211-000000-0004", json!({})));
    seed(
        home.path(),
        running("t-20261211-000000-0005", json!({"kind": "workflow-root"})),
    );
    let work = running_work(&ctx(home.path()), "1.2.3");
    let mut rows: Vec<_> = work
        .tasks
        .iter()
        .map(|t| {
            (
                t.task_id.as_str(),
                t.runner_pacer.as_deref(),
                t.older,
                t.finish_on_old_code,
            )
        })
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        vec![
            ("t-20261211-000000-0001", Some("1.2.3"), false, false),
            ("t-20261211-000000-0002", None, true, true),
            ("t-20261211-000000-0003", Some("1.1.0"), true, true),
            ("t-20261211-000000-0004", Some("1.2.3"), false, false),
        ]
    );
    let json = work.to_json();
    assert_eq!(json["counts"]["older_runners"], 2);
    assert!(!json.to_string().contains(home.path().to_str().unwrap()));
}

#[test]
fn a_waiting_question_with_a_live_worker_is_work_and_an_answered_one_is_not() {
    let home = tempfile::tempdir().unwrap();
    let mut asked = running(
        "t-20261211-000000-0001",
        json!({"live": {"worker": "w"}, "question": {"text": "?", "at": 1}}),
    );
    asked["state"] = json!("needs_input");
    let mut answered = asked.clone();
    answered["id"] = json!("t-20261211-000000-0002");
    answered["question"]["answer"] = json!("yes");
    seed(home.path(), asked);
    seed(home.path(), answered);
    let work = running_work(&ctx(home.path()), "1.2.3");
    assert_eq!(work.tasks.len(), 1);
    assert_eq!(work.tasks[0].task_id, "t-20261211-000000-0001");
}

#[test]
fn a_live_terminal_host_reports_its_version() {
    let home = tempfile::tempdir().unwrap();
    let id = "0b7e6a52-6a3e-4b8e-9d4c-1f2e3d4c5b6a";
    let dir = home.path().join("terminals").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("record.json"),
        json!({"id": id, "state": "running", "createdAt": 1}).to_string(),
    )
    .unwrap();
    // A live host: `read_run` checks that the pid runs this directory's `run.sh`.
    // Its own process group, so the drop guard ends the script and its `sleep` together.
    struct Host(std::process::Child);
    impl Drop for Host {
        fn drop(&mut self) {
            let group = nix::unistd::Pid::from_raw(-(self.0.id() as i32));
            let _ = nix::sys::signal::kill(group, nix::sys::signal::Signal::SIGKILL);
            let _ = self.0.wait();
        }
    }
    fs::write(dir.join("run.sh"), "sleep 60\ntrue\n").unwrap();
    let host = Host(
        std::os::unix::process::CommandExt::process_group(
            &mut std::process::Command::new("/bin/sh"),
            0,
        )
        .arg(dir.join("run.sh"))
        .spawn()
        .unwrap(),
    );
    fs::write(dir.join("pid"), host.0.id().to_string()).unwrap();
    fs::write(
        dir.join("session.version"),
        json!({"pacer": "1.1.0", "versions": [1, 2]}).to_string(),
    )
    .unwrap();
    let work = running_work(&ctx(home.path()), "1.2.3");
    assert_eq!(
        work.sessions,
        vec![RunningSession {
            kind: "terminal",
            id: id.into(),
            pacer: Some("1.1.0".into()),
            older: true,
            reopen_to_update: false,
        }]
    );
    fs::write(dir.join("exit"), "0").unwrap();
    assert!(running_work(&ctx(home.path()), "1.2.3").sessions.is_empty());
}

#[test]
fn open_desktop_transactions_are_detected_conservatively() {
    let home = tempfile::tempdir().unwrap();
    assert!(!desktop_transaction_open(home.path()));
    let dir = home.path().join("desktop-updates");
    fs::create_dir(&dir).unwrap();
    let record = dir.join("install-1.json");
    let write = |phase: &str| {
        fs::write(&record, json!({"phase": phase}).to_string()).unwrap();
        fs::set_permissions(&record, fs::Permissions::from_mode(0o600)).unwrap();
    };
    write("idle");
    assert!(!desktop_transaction_open(home.path()));
    write("installing");
    assert!(desktop_transaction_open(home.path()));
    write("idle");
    fs::set_permissions(&record, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(desktop_transaction_open(home.path()));
    fs::write(&record, "{").unwrap();
    fs::set_permissions(&record, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(desktop_transaction_open(home.path()));
    // admission.sqlite and other names are not update records.
    fs::remove_file(&record).unwrap();
    fs::write(dir.join("admission.sqlite"), "").unwrap();
    fs::write(dir.join(".hidden.json"), "{").unwrap();
    assert!(!desktop_transaction_open(home.path()));
}
