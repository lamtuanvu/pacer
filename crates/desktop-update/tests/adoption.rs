#![allow(clippy::unwrap_used)]
mod support;
use pacer_desktop_native::adapter::{Binding, install_authorization};
use pacer_desktop_update::{
    adopt::{native, store},
    deps::{Admission, Gate},
    record,
};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, sync::atomic::Ordering};
use support::*;

#[test]
fn wrong_native_confirmation_paths_refuse_without_creating_a_transaction() {
    for kind in ["replacement", "same", "relative", "target", "session"] {
        let w = World::new();
        {
            let mut a = w.native.source.lock().unwrap();
            match kind {
                "replacement" => a.new_service_executable.push_str("-wrong"),
                "same" => a.old_service_executable = a.new_service_executable.clone(),
                "relative" => a.old_service_executable = "bin/pacer".into(),
                "target" => a.target.id = "other".into(),
                _ => a.native_session_id = "other".into(),
            }
        }
        assert!(w.runtime.adopt(&w.request("adopt", 0)).is_err(), "{kind}");
        assert!(store::list(w.home.path()).unwrap().is_empty());
        assert!(w.manager.calls.lock().unwrap().is_empty());
    }
}

#[test]
fn cancellation_before_reservation_is_replayable_and_touches_no_registration() {
    let w = World::new();
    let before = fs::read(&w.manager.registration).unwrap();
    let owner = fs::read(&w.manager.owner).unwrap();
    let r = w.begin();
    let request = w.request("cancel", r.revision);
    let cancelled = w.runtime.cancel(&request).unwrap();
    assert_eq!(cancelled.phase, "cancelled");
    assert_eq!(w.runtime.cancel(&request).unwrap(), cancelled);
    w.tick();
    assert_eq!(fs::read(&w.manager.registration).unwrap(), before);
    assert_eq!(fs::read(&w.manager.owner).unwrap(), owner);
    assert!(w.helper.requests.lock().unwrap().is_empty());
    assert!(!pacer_admission::has_reservation(w.home.path(), &r.transaction_id).unwrap());
}

#[test]
fn a_reserved_transaction_cannot_be_cancelled_or_overlapped_by_an_update() {
    let w = World::new();
    let r = w.reserved();
    assert!(w.runtime.cancel(&w.request("cancel", r.revision)).is_err());
    assert!(record::write(w.home.path(), &record::UpdateRecord::initial(ID), 0).is_err());
    assert!(w.runtime.adopt(&w.request("another", 0)).is_err());
    assert!(pacer_admission::has_reservation(w.home.path(), &r.transaction_id).unwrap());
}

#[test]
fn a_prepared_manifest_and_private_idempotent_grant_round_trip() {
    let w = World::new();
    let r = w.reserved();
    let b = Binding::fresh(ID, Some(&r.transaction_id), r.revision).unwrap();
    let tx = w.helper.prepare(&r, &b);
    native::grant(&tx).unwrap();
    native::grant(&tx).unwrap();
    let grant = tx.dir.join("service-adoption-grant.json");
    assert_eq!(
        fs::metadata(&grant).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let mut j = tx.journal.clone();
    j["state"] = json!("authorized");
    j["authorization"] = install_authorization(&b, &r.transaction_id, &tx.digest).unwrap();
    w.helper.persist(&r, &j);
    let read = native::read(w.home.path(), ID, &r.transaction_id, false).unwrap();
    assert_eq!(read.authorization, Some(j["authorization"].clone()));
    assert!(native::grant(&read).is_err());
}

#[test]
fn forged_or_unbound_helper_records_never_authorize() {
    for mutation in [
        "digest", "grant", "source", "revision", "path", "extra", "mode", "symlink",
    ] {
        let w = World::new();
        let r = w.reserved();
        let b = Binding::fresh(ID, Some(&r.transaction_id), r.revision).unwrap();
        let tx = w.helper.prepare(&r, &b);
        let manifest_path = tx.dir.join("adoption-prepared.json");
        let mut manifest = tx.manifest.clone();
        let mut j = tx.journal.clone();
        match mutation {
            "digest" => j["manifestSha256"] = json!("f".repeat(64)),
            "grant" => {
                j["state"] = json!("authorized");
                j["authorization"] =
                    install_authorization(&b, &r.transaction_id, &tx.digest).unwrap();
            }
            "source" => manifest["source"]["oldServiceExecutable"] = json!("/wrong/pacer"),
            "revision" => manifest["binding"]["revision"] = json!(r.revision + 1),
            "path" => manifest["oldRegistration"]["relativePath"] = json!("../escape"),
            "extra" => {
                manifest["unexpected"] = json!(true);
            }
            "mode" => {
                fs::set_permissions(&manifest_path, fs::Permissions::from_mode(0o644)).unwrap()
            }
            _ => {
                fs::remove_file(&manifest_path).unwrap();
                std::os::unix::fs::symlink(tx.dir.join("adoption-journal.json"), &manifest_path)
                    .unwrap();
            }
        }
        if !matches!(mutation, "mode" | "symlink") {
            private(&manifest_path, &serde_json::to_vec(&manifest).unwrap());
            if matches!(mutation, "source" | "revision" | "path" | "extra") {
                j["manifestSha256"] = json!(
                    pacer_desktop_native::journal::read_record(&tx.dir, "adoption-prepared.json")
                        .unwrap()
                        .1
                );
            }
            w.helper.persist(&r, &j);
        }
        assert!(
            native::read(w.home.path(), ID, &r.transaction_id, false).is_err(),
            "{mutation}"
        );
    }
}

#[test]
fn corrupt_grant_cannot_be_replaced_and_traversal_ids_fail_closed() {
    let w = World::new();
    let r = w.reserved();
    let b = Binding::fresh(ID, Some(&r.transaction_id), r.revision).unwrap();
    let tx = w.helper.prepare(&r, &b);
    private(&tx.dir.join("service-adoption-grant.json"), b"{}");
    assert!(native::grant(&tx).is_err());
    assert_eq!(
        value(&tx.dir.join("service-adoption-grant.json")),
        json!({})
    );
    for (id, tx) in [
        ("../bad", r.transaction_id.as_str()),
        (ID, "../bad"),
        (ID, "a/b"),
    ] {
        assert!(native::read(w.home.path(), id, tx, false).is_err());
    }
}

#[test]
fn reconnect_launch_proof_requires_the_exact_service_incarnation_and_intent() {
    let w = World::new();
    w.begin();
    w.tick();
    let r = w.record();
    let tx = native::read(w.home.path(), ID, &r.transaction_id, true).unwrap();
    let plan = native::reconnect(&tx);
    let source = &r.authority;
    let service = w.manager.process.lock().unwrap().clone();
    assert!(
        native::verify_launch(
            w.home.path(),
            &plan,
            &source.desktop,
            &service,
            std::path::Path::new(&source.new_service_executable),
            "1.0.0"
        )
        .is_ok()
    );
    let mut wrong = service.clone();
    wrong.birth = "reused-pid".into();
    assert!(
        native::verify_launch(
            w.home.path(),
            &plan,
            &source.desktop,
            &wrong,
            std::path::Path::new(&source.new_service_executable),
            "1.0.0"
        )
        .is_err()
    );
    let mut wrong = plan.clone();
    wrong["managed"]["nonce"] = json!("c".repeat(64));
    assert!(
        native::verify_launch(
            w.home.path(),
            &wrong,
            &source.desktop,
            &service,
            std::path::Path::new(&source.new_service_executable),
            "1.0.0"
        )
        .is_err()
    );
}

#[test]
fn an_unproven_outcome_retains_the_reservation_for_recovery() {
    let w = World::new();
    w.native.deny_proof.store(true, Ordering::SeqCst);
    let r = w.begin();
    w.tick();
    assert_eq!(w.record().phase, "recovery-failed");
    assert!(pacer_admission::has_reservation(w.home.path(), &r.transaction_id).unwrap());
}

#[test]
fn restart_cancels_waiting_but_recovers_an_uncertain_handoff_with_the_reservation_held() {
    let mut w = World::new();
    w.begin();
    w.restart();
    assert_eq!(w.record().phase, "cancelled");
    let w = World::new();
    w.helper.crash.store(true, Ordering::SeqCst);
    let r = w.begin();
    w.tick();
    assert_eq!(w.record().phase, "recovery-failed");
    assert!(pacer_admission::has_reservation(w.home.path(), &r.transaction_id).unwrap());
    w.tick();
    assert_eq!(w.record().phase, "restored");
    assert_eq!(
        *w.helper.requests.lock().unwrap(),
        ["adopt", "recover-adoption"]
    );
}

#[test]
fn replay_survives_ownership_id_change_and_native_session_disconnection() {
    let w = World::new();
    let r = w.begin();
    w.tick();
    assert_eq!(w.record().phase, "committed");
    w.native.sessions.lock().unwrap().clear();
    assert_eq!(
        w.runtime
            .adopt(&w.request("adopt", 0))
            .unwrap()
            .transaction_id,
        r.transaction_id
    );
    assert!(w.runtime.adopt(&w.request("adopt", 1)).is_err());
}

#[test]
fn read_only_snapshots_do_not_create_state_or_block_an_immediate_writer() {
    let w = World::new();
    assert!(store::list(w.home.path()).unwrap().is_empty());
    assert!(!w.home.path().join("desktop-updates").exists());
    let r = w.begin();
    let db =
        rusqlite::Connection::open(w.home.path().join("desktop-updates/admission.sqlite")).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(store::read(w.home.path(), ID).unwrap().unwrap(), r);
    db.execute_batch("ROLLBACK").unwrap();
    assert!(
        Admission(w.home.path().into())
            .reserve(&r.transaction_id)
            .unwrap()
            .0
    );
}

#[test]
fn stale_revisions_compete_without_changing_the_winning_transaction() {
    let w = World::new();
    let first = w.begin();
    assert!(store::change(w.home.path(), &first, "reserved", json!({})).is_ok());
    assert!(store::change(w.home.path(), &first, "cancelled", json!({})).is_err());
    assert_eq!(w.record().phase, "reserved");
    let _type_check: Value = json!(w.record());
}

#[test]
fn successful_adoption_and_failed_job_restoration_use_the_helper_transaction() {
    for fail in [false, true] {
        let w = World::new();
        let owner = fs::read(&w.manager.owner).unwrap();
        let attempts = fs::read(&w.attempts).unwrap();
        let original = value(&w.manager.registration);
        w.manager.fail_new.store(fail, Ordering::SeqCst);
        let r = w.begin();
        w.tick();
        assert_eq!(
            w.record().phase,
            if fail { "restored" } else { "committed" }
        );
        let registration = value(&w.manager.registration);
        assert_eq!(
            registration["argv"][0],
            if fail {
                r.authority.old_service_executable.as_str()
            } else {
                r.authority.new_service_executable.as_str()
            }
        );
        assert_eq!(registration["env"], original["env"]);
        if fail {
            assert_eq!(fs::read(&w.manager.owner).unwrap(), owner);
        } else {
            assert_eq!(value(&w.manager.owner)["owner"], "desktop");
        }
        assert_eq!(fs::read(&w.attempts).unwrap(), attempts);
        assert!(w.manager.healthy.load(Ordering::SeqCst));
        assert!(!pacer_admission::has_reservation(w.home.path(), &r.transaction_id).unwrap());
    }
}

#[test]
fn a_live_launch_lease_delays_adoption_until_the_launch_finishes() {
    let w = World::new();
    let lease = pacer_admission::begin_work(
        w.home.path(),
        pacer_admission::Blocker {
            kind: pacer_admission::BlockerKind::Launch,
            id: "launch-1".into(),
            label: "in flight".into(),
        },
    )
    .unwrap();
    w.begin();
    w.tick();
    assert_eq!(w.record().phase, "waiting");
    assert_eq!(w.record().blockers[0]["kind"], "launch");
    assert!(w.helper.requests.lock().unwrap().is_empty());
    lease.finish_unlaunched().unwrap();
    w.tick();
    assert_eq!(w.record().phase, "committed");
}

#[test]
fn failure_to_persist_authorization_cancels_the_helper_and_retains_the_reservation() {
    let w = World::new();
    w.helper.authorization_fault.store(true, Ordering::SeqCst);
    let r = w.begin();
    w.tick();
    assert_eq!(w.record().phase, "recovery-failed");
    assert!(w.manager.calls.lock().unwrap().is_empty());
    assert!(pacer_admission::has_reservation(w.home.path(), &r.transaction_id).unwrap());
}

#[test]
fn stale_desktop_ownership_reclaims_the_cli_registration_using_adopt() {
    let w = World::new();
    let source = w.native.source.lock().unwrap().clone();
    private(&w.manager.owner,&serde_json::to_vec(&json!({"schema":1,"owner":"desktop","executable":source.new_service_executable,"at":1})).unwrap());
    w.begin();
    w.tick();
    assert_eq!(w.record().phase, "committed");
    assert_eq!(*w.helper.requests.lock().unwrap(), ["adopt"]);
    assert_eq!(
        value(&w.manager.registration)["argv"][0],
        source.new_service_executable
    );
}

#[test]
fn a_disconnected_desktop_cancels_the_active_helper_before_handoff() {
    let w = World::new();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    *w.helper.pause.lock().unwrap() = Some((started_tx, resume_rx));
    let r = w.begin();
    w.runtime.tick().unwrap();
    started_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    w.native.sessions.lock().unwrap().clear();
    w.runtime.tick().unwrap();
    resume_tx.send(()).unwrap();
    assert!(w.runtime.settled(std::time::Duration::from_secs(10)));
    assert_eq!(w.record().phase, "cancelled");
    assert!(w.manager.calls.lock().unwrap().is_empty());
    assert!(!pacer_admission::has_reservation(w.home.path(), &r.transaction_id).unwrap());
}

#[test]
fn replacement_session_does_not_mask_original_session_loss() {
    let w = World::new();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    *w.helper.pause.lock().unwrap() = Some((started_tx, resume_rx));
    let r = w.begin();
    w.runtime.tick().unwrap();
    started_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    {
        let mut sessions = w.native.sessions.lock().unwrap();
        sessions[0].session_id = "replacement".into();
        sessions[0].desktop = process(99);
    }
    w.runtime.tick().unwrap();
    resume_tx.send(()).unwrap();
    assert!(w.runtime.settled(std::time::Duration::from_secs(10)));
    assert_eq!(w.record().phase, "cancelled");
    assert!(w.manager.calls.lock().unwrap().is_empty());
    assert!(!pacer_admission::has_reservation(w.home.path(), &r.transaction_id).unwrap());
}
