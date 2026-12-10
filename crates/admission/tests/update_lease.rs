#![allow(clippy::unwrap_used)]
use pacer_admission::{
    AdmissionError, Blocker, BlockerKind, WorkLease, admission_reserved, begin_blocker,
    enrolled_work_processes, has_reservation, lease_count, release_orca_terminal,
    release_reservation, reserve_idle,
};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc, thread};

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("pacer-admission-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        Self(p)
    }
    fn db(&self) -> PathBuf {
        self.0.join("desktop-updates/admission.sqlite")
    }
    fn state(&self) -> Value {
        let db = rusqlite::Connection::open(self.db()).unwrap();
        let s: String = db
            .query_row("SELECT state FROM admission WHERE id=1", [], |r| r.get(0))
            .unwrap();
        serde_json::from_str(&s).unwrap()
    }
    fn write_state(&self, state: &Value) {
        rusqlite::Connection::open(self.db())
            .unwrap()
            .execute(
                "UPDATE admission SET state=? WHERE id=1",
                [state.to_string()],
            )
            .unwrap();
    }
    /// A database as the TypeScript service creates it (no Rust involvement).
    fn ts_fixture(&self, state: &Value) {
        let dir = self.0.join("desktop-updates");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let db = rusqlite::Connection::open(self.db()).unwrap();
        db.execute_batch(
            "CREATE TABLE admission (id INTEGER PRIMARY KEY CHECK (id = 1), state TEXT NOT NULL)",
        )
        .unwrap();
        db.execute(
            "INSERT INTO admission (id, state) VALUES (1, ?)",
            [state.to_string()],
        )
        .unwrap();
        drop(db);
        fs::set_permissions(self.db(), fs::Permissions::from_mode(0o600)).unwrap();
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn task(id: &str) -> Blocker {
    Blocker {
        kind: BlockerKind::Task,
        id: id.into(),
        label: format!("Task {id}"),
    }
}

fn own_identity_json() -> Value {
    let (pid, boot, birth) = WorkLease::current_process_identity().unwrap();
    json!({"pid": pid, "bootId": boot, "birth": birth})
}

/// A pid that is certainly not running: a child that has been reaped.
fn dead_pid() -> u64 {
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = u64::from(child.id());
    child.wait().unwrap();
    pid
}

#[test]
fn two_acquirers_both_get_distinct_leases() {
    let home = Arc::new(Home::new());
    let handles: Vec<_> = (0..6)
        .map(|i| {
            let home = Arc::clone(&home);
            thread::spawn(move || {
                begin_blocker(&home.0, task(&format!("t{i}")))
                    .unwrap()
                    .id()
                    .to_owned()
            })
        })
        .collect();
    let mut ids: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 6);
    assert_eq!(lease_count(&home.0).unwrap(), 6);
    assert_eq!(home.state()["leases"].as_array().unwrap().len(), 6);
}

#[test]
fn two_reservers_exactly_one_wins() {
    let home = Arc::new(Home::new());
    begin_blocker(&home.0, task("seed"))
        .unwrap()
        .finish()
        .unwrap();
    let handles: Vec<_> = ["tx-a", "tx-b"]
        .into_iter()
        .map(|tx| {
            let home = Arc::clone(&home);
            thread::spawn(move || reserve_idle(&home.0, tx, &[]))
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let won = results
        .iter()
        .filter(|r| matches!(r, Ok(x) if x.reserved))
        .count();
    let conflicts = results
        .iter()
        .filter(|r| matches!(r, Err(AdmissionError::Conflict)))
        .count();
    assert_eq!((won, conflicts), (1, 1));
    let holder = home.state()["reservation"].as_str().unwrap().to_owned();
    assert!(has_reservation(&home.0, &holder).unwrap());
}

#[test]
fn reservation_is_idempotent_for_its_own_transaction() {
    let home = Home::new();
    assert!(reserve_idle(&home.0, "tx-1", &[]).unwrap().reserved);
    assert!(reserve_idle(&home.0, "tx-1", &[]).unwrap().reserved);
    assert!(admission_reserved(&home.0));
    assert!(!has_reservation(&home.0, "tx-2").unwrap());
    assert_eq!(
        release_reservation(&home.0, "tx-2"),
        Err(AdmissionError::Conflict)
    );
    release_reservation(&home.0, "tx-1").unwrap();
    assert!(!admission_reserved(&home.0));
    release_reservation(&home.0, "tx-1").unwrap();
}

#[test]
fn update_and_work_exclude_each_other() {
    let home = Home::new();
    let lease = begin_blocker(&home.0, task("a")).unwrap();
    let denied = reserve_idle(&home.0, "tx-1", &[]).unwrap();
    assert!(!denied.reserved);
    assert_eq!(denied.blockers, vec![task("a")]);
    assert!(home.state()["reservation"].is_null());
    lease.finish().unwrap();

    let external = reserve_idle(&home.0, "tx-1", &[task("stored")]).unwrap();
    assert!(!external.reserved);
    assert_eq!(external.blockers, vec![task("stored")]);

    assert!(reserve_idle(&home.0, "tx-1", &[]).unwrap().reserved);
    assert_eq!(
        begin_blocker(&home.0, task("b")).err(),
        Some(AdmissionError::Reserved)
    );
    assert_eq!(lease_count(&home.0).unwrap(), 0);
    release_reservation(&home.0, "tx-1").unwrap();
    let after = begin_blocker(&home.0, task("b")).unwrap();
    assert!(after.claim().unwrap());
}

#[test]
fn claim_is_refused_while_reserved() {
    let home = Home::new();
    let lease = begin_blocker(&home.0, task("a")).unwrap();
    let state = home.state();
    // A foreign reservation on a state that still holds a lease must not let work claim.
    let mut forged = state;
    forged["reservation"] = json!("tx-x");
    home.write_state(&forged);
    assert_eq!(lease.claim().err(), Some(AdmissionError::Reserved));
}

#[test]
fn reserve_validates_identifier() {
    let home = Home::new();
    for bad in ["", "-x", "a b", "a/b", &"x".repeat(129)] {
        assert!(matches!(
            reserve_idle(&home.0, bad, &[]),
            Err(AdmissionError::Invalid(_))
        ));
    }
    assert!(
        reserve_idle(&home.0, &"x".repeat(128), &[])
            .unwrap()
            .reserved
    );
}

fn lease_json(id: &str, process: Value, state: &str, extra: Value) -> Value {
    let mut lease = json!({
        "id": id,
        "blocker": {"kind": "task", "id": id, "label": "L"},
        "owner": uuid::Uuid::new_v4().to_string(),
        "process": process,
        "state": state,
    });
    for (k, v) in extra.as_object().unwrap() {
        lease[k] = v.clone();
    }
    lease
}

fn fixture_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[test]
fn crashed_holder_lease_expires_and_live_holder_blocks() {
    let home = Home::new();
    let (live, dead, reused, rebooted) = (fixture_id(), fixture_id(), fixture_id(), fixture_id());
    let own = own_identity_json();
    let mut gone = own.clone();
    gone["pid"] = json!(dead_pid());
    let mut reuse = own.clone();
    reuse["birth"] = json!("1:1");
    let mut other_boot = own.clone();
    other_boot["bootId"] = json!("00000000-0000-4000-8000-000000000000");
    home.ts_fixture(&json!({"schema":1,"reservation":null,"leases":[
        lease_json(&live, own, "active", json!({})),
        lease_json(&dead, gone, "active", json!({})),
        lease_json(&reused, reuse, "active", json!({})),
        lease_json(&rebooted, other_boot, "active", json!({})),
    ]}));
    let outcome = reserve_idle(&home.0, "tx-1", &[]).unwrap();
    assert!(!outcome.reserved);
    assert_eq!(outcome.blockers.len(), 1);
    assert_eq!(outcome.blockers[0].id, live);
    let ids: Vec<String> = home.state()["leases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, vec![live]);
}

#[test]
fn pending_lease_without_identity_is_never_reclaimed() {
    let home = Home::new();
    home.ts_fixture(&json!({"schema":1,"reservation":null,"leases":[
        lease_json(&fixture_id(), Value::Null, "pending", json!({})),
    ]}));
    assert!(!reserve_idle(&home.0, "tx-1", &[]).unwrap().reserved);
    assert!(!reserve_idle(&home.0, "tx-1", &[]).unwrap().reserved);
    assert_eq!(lease_count(&home.0).unwrap(), 1);
}

#[test]
fn begin_records_owner_identity_so_a_crashed_holder_expires() {
    let home = Home::new();
    let lease = begin_blocker(&home.0, task("a")).unwrap();
    let mut state = home.state();
    assert_eq!(
        state["leases"][0]["process"]["pid"],
        u64::from(std::process::id())
    );
    // The live parent keeps its pending lease.
    assert!(!reserve_idle(&home.0, "tx-1", &[]).unwrap().reserved);
    // The holder dies before claiming.
    state["leases"][0]["process"]["pid"] = json!(dead_pid());
    home.write_state(&state);
    assert!(reserve_idle(&home.0, "tx-1", &[]).unwrap().reserved);
    drop(lease);
}

#[test]
fn contention_is_busy_not_denied() {
    let home = Home::new();
    begin_blocker(&home.0, task("a")).unwrap();
    let hold = rusqlite::Connection::open(home.db()).unwrap();
    hold.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(
        reserve_idle(&home.0, "tx-1", &[]),
        Err(AdmissionError::Busy)
    );
    hold.execute_batch("ROLLBACK").unwrap();
    assert!(!reserve_idle(&home.0, "tx-1", &[]).unwrap().reserved);
}

#[test]
fn missing_home_is_created_recursively_and_hard_links_are_refused() {
    let home = Home::new();
    let nested = home.0.join("a/b/pacer-home");
    let lease = begin_blocker(&nested, task("a")).unwrap();
    let db = nested.join("desktop-updates/admission.sqlite");
    assert_eq!(
        fs::metadata(&db).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::hard_link(&db, home.0.join("alias")).unwrap();
    assert!(lease.claim().is_err());
    fs::remove_file(home.0.join("alias")).unwrap();
    assert!(lease.claim().is_ok());
}

#[test]
fn lease_whose_run_dir_vanished_or_finished_expires() {
    let home = Home::new();
    let own = own_identity_json();
    let (missing, finished, running) = (fixture_id(), fixture_id(), fixture_id());
    let finished_dir = home.0.join("run-finished");
    fs::create_dir(&finished_dir).unwrap();
    fs::write(finished_dir.join("exit"), "0\n").unwrap();
    fs::write(
        finished_dir.join("admission.complete"),
        format!("{finished}\n"),
    )
    .unwrap();
    let running_dir = home.0.join("run-running");
    fs::create_dir(&running_dir).unwrap();
    home.ts_fixture(&json!({"schema":1,"reservation":null,"leases":[
        lease_json(&missing, own.clone(), "active", json!({"runDir": home.0.join("nope")})),
        lease_json(&finished, own.clone(), "active", json!({"runDir": finished_dir})),
        lease_json(&running, own, "active", json!({"runDir": running_dir})),
    ]}));
    let outcome = reserve_idle(&home.0, "tx-1", &[]).unwrap();
    assert_eq!(outcome.blockers.len(), 1);
    assert_eq!(outcome.blockers[0].id, running);
}

#[test]
fn dead_owner_with_live_run_child_keeps_the_lease() {
    let home = Home::new();
    let own = own_identity_json();
    let mut gone = own.clone();
    gone["pid"] = json!(dead_pid());
    let id = fixture_id();
    let dir = home.0.join("run");
    fs::create_dir(&dir).unwrap();
    // The run directory names this (live) test process as the child.
    fs::write(dir.join("child"), std::process::id().to_string()).unwrap();
    home.ts_fixture(&json!({"schema":1,"reservation":null,"leases":[
        lease_json(&id, gone, "active", json!({"runDir": dir})),
    ]}));
    assert!(!reserve_idle(&home.0, "tx-1", &[]).unwrap().reserved);
    fs::remove_file(dir.join("child")).unwrap();
    assert!(reserve_idle(&home.0, "tx-1", &[]).unwrap().reserved);
}

#[test]
fn orca_and_remote_leases_are_never_pruned_by_liveness() {
    let home = Home::new();
    let mut gone = own_identity_json();
    gone["pid"] = json!(dead_pid());
    let (orca, remote) = (fixture_id(), fixture_id());
    home.ts_fixture(&json!({"schema":1,"reservation":null,"leases":[
        lease_json(&orca, gone.clone(), "active", json!({"orca": {"dispatchId":"d","terminal":"t1","incarnationId":"i1"}})),
        lease_json(&remote, gone, "active", json!({"remote": {"host":"h","dir":"/r"}})),
    ]}));
    assert_eq!(
        reserve_idle(&home.0, "tx-1", &[]).unwrap().blockers.len(),
        2
    );
    assert_eq!(
        release_orca_terminal(&home.0, "t1", Some("other")).unwrap(),
        0
    );
    assert_eq!(release_orca_terminal(&home.0, "t1", Some("i1")).unwrap(), 1);
    assert_eq!(lease_count(&home.0).unwrap(), 1);
}

#[test]
fn enrolled_processes_report_only_live_holders() {
    let home = Home::new();
    let own = own_identity_json();
    let mut gone = own.clone();
    gone["pid"] = json!(dead_pid());
    home.ts_fixture(&json!({"schema":1,"reservation":null,"leases":[
        lease_json(&fixture_id(), own, "active", json!({})),
        lease_json(&fixture_id(), gone, "active", json!({})),
    ]}));
    let holders = enrolled_work_processes(&home.0).unwrap();
    assert_eq!(holders.len(), 1);
    assert_eq!(holders[0].pid, u64::from(std::process::id()));
}

#[test]
fn reads_a_typescript_written_database_and_keeps_its_shape() {
    let home = Home::new();
    let id = fixture_id();
    let own = own_identity_json();
    // Unknown top-level member and `class: survivor` as shipped TypeScript wrote them.
    home.ts_fixture(
        &json!({"schema":1,"reservation":"transaction-one","leases":[
        lease_json(&id, own, "active", json!({"class":"survivor","launched":true})),
    ],"survivors":true,"future":{"x":1}}),
    );
    assert!(has_reservation(&home.0, "transaction-one").unwrap());
    assert!(!has_reservation(&home.0, "other").unwrap());
    assert!(admission_reserved(&home.0));
    assert_eq!(
        begin_blocker(&home.0, task("a")).err(),
        Some(AdmissionError::Reserved)
    );
    assert_eq!(
        reserve_idle(&home.0, "other", &[]),
        Err(AdmissionError::Conflict)
    );
    release_reservation(&home.0, "transaction-one").unwrap();
    let state = home.state();
    assert_eq!(state["schema"], 1);
    assert!(state["reservation"].is_null());
    assert!(state.get("survivors").is_none());
    assert!(state.get("future").is_none());
    assert_eq!(state["leases"][0]["class"], "survivor");
    assert_eq!(
        fs::metadata(home.db()).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn rust_written_database_has_the_ts_schema_and_modes() {
    let home = Home::new();
    let lease = begin_blocker(&home.0, task("a")).unwrap();
    lease.claim().unwrap();
    let db = rusqlite::Connection::open(home.db()).unwrap();
    let sql: String = db
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='admission'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        sql,
        "CREATE TABLE admission (id INTEGER PRIMARY KEY CHECK (id = 1), state TEXT NOT NULL)"
    );
    let tables: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tables, 1);
    let mode = fs::metadata(home.db()).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let mode = fs::metadata(home.0.join("desktop-updates"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);
    let state = home.state();
    assert_eq!(state["leases"][0]["state"], "active");
    assert_eq!(
        state["leases"][0]["process"]["pid"],
        u64::from(std::process::id())
    );
    lease.finish().unwrap();
}

#[test]
fn read_only_checks_do_not_create_the_database() {
    let home = Home::new();
    assert!(!has_reservation(&home.0, "tx").unwrap());
    assert!(!admission_reserved(&home.0));
    assert_eq!(lease_count(&home.0).unwrap(), 0);
    assert!(!home.0.join("desktop-updates").exists());
}
