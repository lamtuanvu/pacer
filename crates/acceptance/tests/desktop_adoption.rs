#![allow(clippy::unwrap_used)]
//! S4.13 core-off transaction acceptance at the public runtime/helper seam. The service
//! runtime and admission/record/grant/reconnect validators are real; the helper, native peer
//! verifier and service manager are recording fakes. No OS job or process is launched here.
//! These are NOT signed desktop/OS manager end-to-end evidence (that surface is UNVERIFIED).
#[path = "../../desktop-update/tests/support/mod.rs"]
mod support;
use pacer_desktop_update::adopt::{self, store};
use serde_json::json;
use std::{fs, sync::atomic::Ordering};
use support::*;

#[test]
fn cli_owned_registration_adopts_only_after_idle_and_preserves_running_attempts() {
    let w = World::new();
    let attempts = fs::read(&w.attempts).unwrap();
    let original = value(&w.manager.registration);
    let lease = pacer_admission::begin_work(
        w.home.path(),
        pacer_admission::Blocker {
            kind: pacer_admission::BlockerKind::Launch,
            id: "launch-1".into(),
            label: "launch in flight".into(),
        },
    )
    .unwrap();
    let r = w.begin();
    w.tick();
    assert_eq!(w.record().phase, "waiting");
    assert!(w.manager.calls.lock().unwrap().is_empty());
    lease.finish_unlaunched().unwrap();
    w.tick();
    assert_eq!(w.record().phase, "committed");
    assert_eq!(
        w.record().resulting_installation_id.as_deref(),
        Some(MANAGED)
    );
    let registration = value(&w.manager.registration);
    assert_eq!(registration["argv"][0], r.authority.new_service_executable);
    assert_eq!(registration["env"], original["env"]);
    assert_eq!(
        registration["argv"].as_array().unwrap()[1..],
        original["argv"].as_array().unwrap()[1..]
    );
    assert_eq!(value(&w.manager.owner)["owner"], "desktop");
    assert_eq!(fs::read(&w.attempts).unwrap(), attempts);
    assert!(w.manager.healthy.load(Ordering::SeqCst));
    assert_eq!(
        *w.manager.calls.lock().unwrap(),
        [
            format!("switch:{}", r.authority.new_service_executable),
            "launch:managed".into()
        ]
    );
    assert!(!pacer_admission::has_reservation(w.home.path(), &r.transaction_id).unwrap());
}

#[test]
fn wrong_native_confirmation_path_refuses_without_manager_effects() {
    let w = World::new();
    let registration = fs::read(&w.manager.registration).unwrap();
    let owner = fs::read(&w.manager.owner).unwrap();
    w.native
        .source
        .lock()
        .unwrap()
        .new_service_executable
        .push_str("-wrong");
    assert!(w.runtime.adopt(&w.request("adopt", 0)).is_err());
    assert!(store::list(w.home.path()).unwrap().is_empty());
    assert_eq!(fs::read(&w.manager.registration).unwrap(), registration);
    assert_eq!(fs::read(&w.manager.owner).unwrap(), owner);
    assert!(w.manager.calls.lock().unwrap().is_empty());
}

#[test]
fn a_failed_new_job_restores_old_registration_job_and_owner() {
    let w = World::new();
    let registration = fs::read(&w.manager.registration).unwrap();
    let owner = fs::read(&w.manager.owner).unwrap();
    w.manager.fail_new.store(true, Ordering::SeqCst);
    let r = w.begin();
    w.tick();
    assert_eq!(w.record().phase, "restored");
    assert_eq!(fs::read(&w.manager.registration).unwrap(), registration);
    assert_eq!(fs::read(&w.manager.owner).unwrap(), owner);
    assert!(w.manager.healthy.load(Ordering::SeqCst));
    assert_eq!(
        *w.manager.calls.lock().unwrap(),
        [
            format!("switch:{}", r.authority.new_service_executable),
            "launch:managed".into(),
            format!("switch:{}", r.authority.old_service_executable),
            "launch:original".into()
        ]
    );
    assert!(!pacer_admission::has_reservation(w.home.path(), &r.transaction_id).unwrap());
}

#[test]
fn adopt_cancel_before_reservation_changes_no_registration_job_or_owner() {
    let w = World::new();
    let registration = fs::read(&w.manager.registration).unwrap();
    let owner = fs::read(&w.manager.owner).unwrap();
    let r = w.begin();
    w.runtime.cancel(&w.request("cancel", r.revision)).unwrap();
    w.tick();
    assert_eq!(w.record().phase, "cancelled");
    assert_eq!(fs::read(&w.manager.registration).unwrap(), registration);
    assert_eq!(fs::read(&w.manager.owner).unwrap(), owner);
    assert!(w.manager.calls.lock().unwrap().is_empty());
    assert!(w.helper.requests.lock().unwrap().is_empty());
}

#[test]
fn a_crash_after_the_registration_swap_recovers_a_complete_original_registration() {
    let mut w = World::new();
    let old = fs::read(&w.manager.registration).unwrap();
    let owner = fs::read(&w.manager.owner).unwrap();
    w.helper.crash.store(true, Ordering::SeqCst);
    let r = w.begin();
    w.tick();
    assert_eq!(w.record().phase, "recovery-failed");
    // The seam stops after an atomic full registration write, before launching its job.
    assert_eq!(
        value(&w.manager.registration)["argv"][0],
        r.authority.new_service_executable
    );
    assert!(pacer_admission::has_reservation(w.home.path(), &r.transaction_id).unwrap());
    w.restart();
    w.tick();
    assert_eq!(w.record().phase, "restored");
    assert_eq!(fs::read(&w.manager.registration).unwrap(), old);
    assert_eq!(fs::read(&w.manager.owner).unwrap(), owner);
    assert!(w.manager.healthy.load(Ordering::SeqCst));
    assert_eq!(
        *w.helper.requests.lock().unwrap(),
        ["adopt", "recover-adoption"]
    );
    assert!(!pacer_admission::has_reservation(w.home.path(), &r.transaction_id).unwrap());
    assert!(adopt::native::read(w.home.path(), ID, &r.transaction_id, true).is_ok());
}

#[test]
fn desktop_owner_reclaims_an_attached_cli_registration_through_the_same_transaction() {
    let w = World::new();
    let source = w.native.source.lock().unwrap().clone();
    // Stale desktop ownership is a reclaim precondition, not another wire request shape.
    private(&w.manager.owner,&serde_json::to_vec(&json!({"schema":1,"owner":"desktop","executable":source.new_service_executable,"at":1})).unwrap());
    let r = w.begin();
    w.tick();
    assert_eq!(w.record().phase, "committed");
    assert_eq!(
        value(&w.manager.registration)["argv"][0],
        source.new_service_executable
    );
    assert_eq!(value(&w.manager.owner)["owner"], "desktop");
    assert_eq!(*w.helper.requests.lock().unwrap(), ["adopt"]);
    assert!(
        w.helper
            .dir(&r)
            .join("service-adoption-grant.json")
            .is_file()
    );
}
