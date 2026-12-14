#![allow(clippy::unwrap_used)]
use pacer_admission::{Blocker, BlockerKind, WorkLease, begin_blocker};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
};

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("pacer-work-lease-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
        Self(p)
    }
    fn state(&self) -> Value {
        let db =
            rusqlite::Connection::open(self.0.join("desktop-updates/admission.sqlite")).unwrap();
        let s: String = db
            .query_row("SELECT state FROM admission WHERE id=1", [], |r| r.get(0))
            .unwrap();
        serde_json::from_str(&s).unwrap()
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn lease_uses_ts_schema_and_requires_exact_dispatch_terminal_closure_proof() {
    let home = Home::new();
    let lease = WorkLease::begin(&home.0, "task", "Orca task").unwrap();
    lease
        .bind_orca("dispatch", Some("terminal"), Some("incarnation"))
        .unwrap();
    let state = home.state();
    assert_eq!(state["schema"], 1);
    assert_eq!(state["leases"][0]["state"], "pending");
    for proof in [
        json!({"ok":false}),
        json!({"ok":true,"result":{"dispatchId":"dispatch","state":"succeeded"}}),
        json!({"ok":true,"result":{"dispatchId":"foreign","state":"released","processAction":"closed_agent_terminal"}}),
        json!({"ok":true,"result":{"dispatchId":"dispatch","state":"released","processAction":"closed_agent_terminal","close":{"handle":"foreign","ptyKilled":true}}}),
    ] {
        assert!(!lease.finish_orca(&proof).unwrap());
        assert_eq!(home.state()["leases"].as_array().unwrap().len(), 1);
    }
    assert!(lease.finish_orca(&json!({"ok":true,"result":{"dispatchId":"dispatch","state":"released","processAction":"closed_agent_terminal","close":{"handle":"terminal","ptyKilled":true}}})).unwrap());
    assert!(home.state()["leases"].as_array().unwrap().is_empty());
    assert_eq!(
        fs::metadata(home.0.join("desktop-updates/admission.sqlite"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn reservation_and_corrupt_state_never_reset_pending_work() {
    let home = Home::new();
    let lease = WorkLease::begin(&home.0, "task", "pending").unwrap();
    let mut state = home.state();
    state["reservation"] = json!("maintenance");
    let db = rusqlite::Connection::open(home.0.join("desktop-updates/admission.sqlite")).unwrap();
    db.execute("UPDATE admission SET state=?", [state.to_string()])
        .unwrap();
    assert!(WorkLease::begin(&home.0, "second", "no").is_err());
    assert_eq!(home.state(), state);
    db.execute("UPDATE admission SET state='bad'", []).unwrap();
    assert!(lease.finish().is_err());
    let raw: String = db
        .query_row("SELECT state FROM admission", [], |r| r.get(0))
        .unwrap();
    assert_eq!(raw, "bad");
}

#[test]
fn coordinator_never_follows_a_foreign_directory_or_state_symlink() {
    let home = Home::new();
    let outside = home.0.join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, home.0.join("desktop-updates")).unwrap();
    assert!(WorkLease::begin(&home.0, "task", "label").is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn explicit_blocker_is_stored_exactly_and_begin_keeps_session() {
    let home = Home::new();
    for kind in [
        BlockerKind::Task,
        BlockerKind::Session,
        BlockerKind::Launch,
        BlockerKind::Operation,
    ] {
        let lease = begin_blocker(
            &home.0,
            Blocker {
                kind,
                id: format!("blocker-{}", kind.as_str()),
                label: "test".into(),
            },
        )
        .unwrap();
        let state = home.state();
        let stored = &state["leases"][0]["blocker"];
        assert_eq!(stored["kind"], kind.as_str());
        assert_eq!(stored["id"], format!("blocker-{}", kind.as_str()));
        lease.finish().unwrap();
    }
    let lease = WorkLease::begin(&home.0, "session-task", "label").unwrap();
    let state = home.state();
    assert_eq!(state["leases"][0]["blocker"]["kind"], "session");
    lease.finish().unwrap();
}

#[test]
fn finish_preserves_unrelated_and_foreign_leases() {
    let home = Home::new();
    let lease1 = WorkLease::begin(&home.0, "task-1", "first").unwrap();
    let lease2 = WorkLease::begin(&home.0, "task-2", "second").unwrap();
    let state = home.state();
    assert_eq!(state["leases"].as_array().unwrap().len(), 2);
    lease1.finish().unwrap();
    let state = home.state();
    let leases = state["leases"].as_array().unwrap();
    assert_eq!(leases.len(), 1);
    assert_eq!(leases[0]["id"], lease2.id());
    let mut state = home.state();
    state["leases"].as_array_mut().unwrap().push(json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "blocker": {"kind": "task", "id": "foreign", "label": "foreign"},
        "owner": "different-owner",
        "process": null,
        "state": "pending",
    }));
    let db = rusqlite::Connection::open(home.0.join("desktop-updates/admission.sqlite")).unwrap();
    db.execute("UPDATE admission SET state=?", [state.to_string()])
        .unwrap();
    assert_eq!(home.state()["leases"].as_array().unwrap().len(), 2);
}

#[test]
fn typed_projection_strips_unknown_members_and_preserves_lone_surrogates_exactly() {
    let home = Home::new();
    // Initialize the admission DB, then overwrite the row with unknown members
    // and a lone surrogate (\u{d800}) in the label. A successful native write
    // must strip the unknown members but preserve the exact lone-surrogate units.
    let _init = WorkLease::begin(&home.0, "init", "init").unwrap();
    let lease_id = uuid::Uuid::new_v4().to_string();
    let seed = format!(
        r#"{{"schema":1,"reservation":null,"__unk_root":42,"leases":[
            {{"id":"{lease_id}","blocker":{{"kind":"session","id":"x","label":"\ud800","__unk_b":true}},"owner":"{lease_id}","process":null,"state":"pending","__unk_lease":7}}
        ]}}"#
    );
    let db = rusqlite::Connection::open(home.0.join("desktop-updates/admission.sqlite")).unwrap();
    db.execute("UPDATE admission SET state=?", [seed]).unwrap();
    // A no-op normalizing write (absent nonce) rewrites the row (§7.3).
    let absent = "ffffffff-ffff-ffff-ffff-ffffffffffff".to_string();
    WorkLease::complete_remote(&home.0, &absent, "a", "/r")
        .unwrap_or_else(|e| panic!("complete_remote err: {e:?}"));
    let raw: String = db
        .query_row("SELECT state FROM admission", [], |r| r.get(0))
        .unwrap();
    // Unknown members are stripped (checked as raw text — the row carries a lone
    // surrogate Rust serde cannot re-parse, per A4 D-BYTES-1 byte equality).
    assert!(!raw.contains("__unk_root"));
    assert!(!raw.contains("__unk_lease"));
    assert!(!raw.contains("__unk_b"));
    // The lone surrogate is preserved exactly as the \ud800 escape.
    assert!(raw.contains("\\ud800"));
    assert!(raw.contains("\"state\":\"pending\""));
}

#[test]
fn native_writes_keep_survivor_class_and_reservation_flag_in_shape_order() {
    let home = Home::new();
    let _init = WorkLease::begin(&home.0, "init", "init").unwrap();
    let survivor = uuid::Uuid::new_v4().to_string();
    let seed = format!(
        r#"{{"schema":1,"reservation":"tx","leases":[{{"id":"{survivor}","blocker":{{"kind":"task","id":"t","label":"Task t"}},"owner":"{survivor}","process":{{"pid":4242,"bootId":"b","birth":"1:2"}},"state":"active","runDir":"/r","class":"survivor"}}],"survivors":true}}"#
    );
    let db = rusqlite::Connection::open(home.0.join("desktop-updates/admission.sqlite")).unwrap();
    db.execute("UPDATE admission SET state=?", [seed.clone()])
        .unwrap();
    let absent = "ffffffff-ffff-ffff-ffff-ffffffffffff".to_string();
    WorkLease::complete_remote(&home.0, &absent, "a", "/r").unwrap();
    let raw: String = db
        .query_row("SELECT state FROM admission", [], |r| r.get(0))
        .unwrap();
    // Byte-identical to TypeScript's JSON.stringify of the parsed row.
    assert_eq!(raw, seed);
    // New native work never starts while the reservation is held.
    assert!(WorkLease::begin(&home.0, "late", "late").is_err());
    // Anything but the exact literals is invalid state, as in the zod schema.
    for bad in [
        r#""class":"other""#.to_string(),
        r#""survivors":false"#.to_string(),
    ] {
        let text = if bad.contains("class") {
            seed.replace(r#""class":"survivor""#, &bad)
        } else {
            seed.replace(r#""survivors":true"#, &bad)
        };
        db.execute("UPDATE admission SET state=?", [text]).unwrap();
        assert!(WorkLease::complete_remote(&home.0, &absent, "a", "/r").is_err());
    }
}

#[test]
fn resume_claim_and_attach_run_evidence_follow_ts_admission_rules() {
    let home = Home::new();
    let _init = WorkLease::begin(&home.0, "init", "init").unwrap();
    let foreign_owner = "11111111-2222-4333-8444-555555555555";
    let pending_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    let active_foreign_id = "bbbbbbbb-cccc-4ddd-8eee-ffffffffffff";
    let seed = json!({
        "schema": 1,
        "reservation": null,
        "leases": [
            {
                "id": pending_id,
                "blocker": {"kind": "session", "id": "b1", "label": "Executor session"},
                "owner": foreign_owner,
                "process": {"pid": 999999, "bootId": "old-boot", "birth": "1:2"},
                "state": "pending"
            },
            {
                "id": active_foreign_id,
                "blocker": {"kind": "session", "id": "b2", "label": "Active foreign"},
                "owner": foreign_owner,
                "process": {"pid": 999998, "bootId": "old-boot", "birth": "1:3"},
                "state": "active"
            }
        ]
    });
    let db = rusqlite::Connection::open(home.0.join("desktop-updates/admission.sqlite")).unwrap();
    db.execute("UPDATE admission SET state=?", [seed.to_string()])
        .unwrap();

    let missing = WorkLease::resume(&home.0, "cccccccc-dddd-4eee-8fff-000000000000");
    assert!(missing.claim().is_err());

    let foreign = WorkLease::resume(&home.0, active_foreign_id);
    assert!(foreign.claim().is_err());
    assert!(foreign.attach_run_evidence(&home.0.join("nope")).is_err());

    let claimed = WorkLease::resume(&home.0, pending_id);
    assert!(claimed.claim().unwrap());
    assert!(!claimed.claim().unwrap());

    let run_dir = home.0.join("runs/task-1/1");
    claimed.attach_run_evidence(&run_dir).unwrap();

    let state = home.state();
    let lease = state["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == pending_id)
        .unwrap();
    assert_eq!(lease["state"], "active");
    assert_ne!(lease["owner"], foreign_owner);
    assert_eq!(lease["runDir"], run_dir.to_string_lossy().as_ref());
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        assert_eq!(lease["process"]["pid"], u64::from(std::process::id()));
        assert!(!lease["process"]["bootId"].as_str().unwrap().is_empty());
        assert!(!lease["process"]["birth"].as_str().unwrap().is_empty());
    }

    let mut reserved = home.state();
    reserved["reservation"] = json!("maint-1");
    db.execute("UPDATE admission SET state=?", [reserved.to_string()])
        .unwrap();
    assert!(claimed.claim().is_err());

    reserved["reservation"] = Value::Null;
    db.execute("UPDATE admission SET state=?", [reserved.to_string()])
        .unwrap();
    claimed.finish().unwrap();
    assert_eq!(home.state()["leases"].as_array().unwrap().len(), 1);
    assert_eq!(home.state()["leases"][0]["id"], active_foreign_id);
}

#[test]
fn reconciliation_fence_blocks_begin_and_claim_like_ts() {
    let home = Home::new();
    let _init = WorkLease::begin(&home.0, "init", "init").unwrap();
    let pending_id = "11111111-1111-4111-8111-111111111111";
    let seed = json!({
        "schema": 1,
        "reservation": null,
        "leases": [{
            "id": pending_id,
            "blocker": {"kind": "session", "id": "b1", "label": "Pending"},
            "owner": "22222222-2222-4222-8222-222222222222",
            "process": null,
            "state": "pending"
        }]
    });
    let db = rusqlite::Connection::open(home.0.join("desktop-updates/admission.sqlite")).unwrap();
    db.execute("UPDATE admission SET state=?", [seed.to_string()])
        .unwrap();
    db.execute_batch(
        "CREATE TABLE reconciliation_fence (id INTEGER PRIMARY KEY CHECK (id = 1), epoch INTEGER NOT NULL, transaction_id TEXT, pid INTEGER, boot_id TEXT, birth TEXT);
         INSERT INTO reconciliation_fence (id, epoch, transaction_id, pid, boot_id, birth) VALUES (1, 1, 'tx-fence-1', 4242, 'boot-1', '100:0');
         PRAGMA user_version = 1;",
    )
    .unwrap();

    let begin_err = WorkLease::begin(&home.0, "new-work", "blocked")
        .err()
        .unwrap();
    assert!(
        begin_err
            .to_string()
            .contains("Desktop update maintenance is reserved"),
        "unexpected begin error: {begin_err:?}"
    );
    let pending = WorkLease::resume(&home.0, pending_id);
    let claim_err = pending.claim().unwrap_err();
    assert!(
        claim_err
            .to_string()
            .contains("Desktop update maintenance is reserved"),
        "unexpected claim error: {claim_err:?}"
    );
    assert_eq!(home.state()["leases"][0]["state"], "pending");

    // Releasing the fence transaction re-enables both begin and claim.
    db.execute_batch(
        "UPDATE reconciliation_fence SET epoch = 2, transaction_id = NULL, pid = NULL, boot_id = NULL, birth = NULL WHERE id = 1;",
    )
    .unwrap();
    assert!(pending.claim().unwrap());
    let created = WorkLease::begin(&home.0, "after-release", "allowed").unwrap();
    created.finish().unwrap();

    // Corrupt fence row (transaction_id set without owner identity) fails closed.
    db.execute_batch(
        "UPDATE reconciliation_fence SET epoch = 3, transaction_id = 'bad-tx', pid = NULL, boot_id = NULL, birth = NULL WHERE id = 1;",
    )
    .unwrap();
    assert!(WorkLease::begin(&home.0, "corrupt-fence", "no").is_err());
    assert!(pending.claim().is_err());

    // Unversioned reconciliation_fence table (user_version = 0) fails closed too.
    db.execute_batch("PRAGMA user_version = 0;").unwrap();
    assert!(WorkLease::begin(&home.0, "unversioned-fence", "no").is_err());
}

#[test]
fn mark_survivor_sets_class_survivor_only_for_owned_local_process_lease() {
    let home = Home::new();

    // Owned claimed local lease receives class = "survivor" when process identity exists.
    let local = WorkLease::begin(&home.0, "local-1", "Executor session").unwrap();
    assert!(local.claim().unwrap());
    local.mark_survivor().unwrap();
    let state = home.state();
    let row = state["leases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"] == local.id())
        .unwrap();
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        assert_eq!(row["class"], "survivor");
    }

    // Remote and Orca leases stay non-survivor even after mark_survivor.
    let remote = WorkLease::begin(&home.0, "remote-1", "Remote session").unwrap();
    assert!(remote.claim().unwrap());
    remote.attach_remote("/tmp/run", "box", "/r").unwrap();
    remote.mark_survivor().unwrap();

    let orca = WorkLease::begin(&home.0, "orca-1", "Orca session").unwrap();
    assert!(orca.claim().unwrap());
    orca.bind_orca("d1", None, None).unwrap();
    orca.mark_survivor().unwrap();

    let state = home.state();
    for id in [remote.id(), orca.id()] {
        let row = state["leases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["id"] == id)
            .unwrap();
        assert!(row.get("class").is_none());
    }
    local.finish().unwrap();
    remote.finish().unwrap();
    orca.finish().unwrap();
}

#[test]
fn operation_blocker_begin_and_claim() {
    let home = Home::new();
    let lease = begin_blocker(
        &home.0,
        Blocker {
            kind: BlockerKind::Operation,
            id: uuid::Uuid::new_v4().to_string(),
            label: "Opening terminal".into(),
        },
    )
    .unwrap();
    assert!(lease.claim().unwrap());
    lease.finish().unwrap();
}

#[test]
fn mark_launch_started_and_finish_unlaunched_follow_typescript_rules() {
    let home = Home::new();
    let lease = WorkLease::begin(&home.0, "session-block", "Sign in").unwrap();
    lease.mark_launch_started().unwrap();
    let state = home.state();
    assert_eq!(state["leases"][0]["launched"], true);
    assert_eq!(state["leases"].as_array().unwrap().len(), 1);

    let pending = WorkLease::begin(&home.0, "session-2", "Other").unwrap();
    pending.finish_unlaunched().unwrap();
    assert_eq!(home.state()["leases"].as_array().unwrap().len(), 1);

    lease.mark_launch_started().unwrap();
    lease.finish_unlaunched().unwrap();
    assert_eq!(home.state()["leases"].as_array().unwrap().len(), 1);
    lease.finish().unwrap();
    assert!(home.state()["leases"].as_array().unwrap().is_empty());
}

#[test]
fn only_the_original_launcher_can_release_its_exact_failed_host_lease() {
    let home = Home::new();
    let dir = home.0.join("run");
    std::fs::create_dir_all(&dir).unwrap();
    let lease = WorkLease::begin(&home.0, "failed-launch", "fixture").unwrap();
    lease.attach_run_evidence(&dir).unwrap();
    lease.claim().unwrap();
    let mut state = home.state();
    state["leases"][0]["owner"] = json!(uuid::Uuid::new_v4().to_string());
    let db = rusqlite::Connection::open(home.0.join("desktop-updates/admission.sqlite")).unwrap();
    db.execute("UPDATE admission SET state=?", [state.to_string()])
        .unwrap();
    assert!(lease.finish().is_err());
    assert!(
        WorkLease::resume(&home.0, lease.id())
            .finish_failed_launch(&dir, std::process::id())
            .is_err()
    );
    assert!(
        lease
            .finish_failed_launch(&home.0.join("another-run"), std::process::id())
            .is_err()
    );
    assert!(
        lease
            .finish_failed_launch(&dir, std::process::id() + 1)
            .is_err()
    );
    assert_eq!(pacer_admission::lease_count(&home.0).unwrap(), 1);
    lease
        .finish_failed_launch(&dir, std::process::id())
        .unwrap();
    assert_eq!(pacer_admission::lease_count(&home.0).unwrap(), 0);
}
