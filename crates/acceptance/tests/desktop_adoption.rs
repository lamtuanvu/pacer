#![cfg(feature = "desktop-adoption-fixture")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Real authority, helper pipe, admission and runtime; only process metadata, effect transport
//! and the helper's manager/desktop effects are fakes. No executable is launched.
mod adoption_protocol;
use adoption_protocol::*;
use pacer_desktop_update::{
    adopt::{native, store},
    deps::Native,
};
use serde_json::json;
use std::{fs, sync::atomic::Ordering};

#[test]
fn adoption_waits_for_running_attempt_and_launch_then_uses_real_grant_and_readiness() {
    let w = World::new();
    let task = w.state.context.pacer_home.join("tasks/task.json");
    fs::create_dir_all(task.parent().unwrap()).unwrap();
    let running =
        json!({"id":"task","state":"running","brief":{"goal":"g","repo":"r"},"attempts":[]});
    fs::write(&task, running.to_string()).unwrap();
    let lease = pacer_admission::begin_work(
        &w.state.context.pacer_home,
        pacer_admission::Blocker {
            kind: pacer_admission::BlockerKind::Launch,
            id: "launch".into(),
            label: "launch".into(),
        },
    )
    .unwrap();
    let attempt = pacer_admission::begin_work(
        &w.state.context.pacer_home,
        pacer_admission::Blocker {
            kind: pacer_admission::BlockerKind::Task,
            id: "task#1".into(),
            label: "running attempt".into(),
        },
    )
    .unwrap();
    assert!(attempt.claim().unwrap());
    let r = w.begin();
    w.tick();
    assert_eq!(w.record().phase, "waiting");
    assert!(w.record().blockers.iter().any(|b| b["kind"] == "task"));
    assert!(w.state.calls.lock().unwrap().is_empty());
    assert_eq!(fs::read_to_string(&task).unwrap(), running.to_string());
    let mut done = running;
    done["state"] = json!("done");
    fs::write(&task, done.to_string()).unwrap();
    w.tick();
    assert_eq!(w.record().phase, "waiting");
    assert!(w.state.calls.lock().unwrap().is_empty());
    lease.finish_unlaunched().unwrap();
    w.tick();
    assert_eq!(w.record().phase, "waiting");
    assert!(w.record().blockers.iter().any(|b| b["id"] == "task#1"));
    assert!(w.state.calls.lock().unwrap().is_empty());
    // The real claimed lease remains live until its owner explicitly finishes it.
    assert!(!attempt.claim().unwrap());
    attempt.finish().unwrap();
    w.tick();
    w.assert_terminal("committed", &r);
    assert_eq!(
        *w.state.calls.lock().unwrap(),
        ["switch:managed", "launch:managed"]
    );
    assert_eq!(fs::read_to_string(task).unwrap(), done.to_string());
    assert!(
        w.state
            .protocol
            .lock()
            .unwrap()
            .iter()
            .any(|k| k == "adoption-readiness")
    );
    assert!(
        w.state
            .effects
            .lock()
            .unwrap()
            .iter()
            .any(|(_, k, _)| k == "adoption-reconnect")
    );
}

#[test]
fn failed_managed_job_restores_original_registration_and_owner() {
    let w = World::new();
    w.state.fail_new.store(true, Ordering::SeqCst);
    let owner = fs::read(&w.state.owner).unwrap();
    let r = w.begin();
    w.tick();
    w.assert_terminal("restored", &r);
    assert_eq!(fs::read(&w.state.owner).unwrap(), owner);
    assert_eq!(
        *w.state.calls.lock().unwrap(),
        [
            "switch:managed",
            "launch:managed",
            "switch:original",
            "launch:original"
        ]
    );
}

#[test]
fn cancel_before_reservation_has_no_helper_or_manager_effects() {
    let w = World::new();
    let r = w.begin();
    w.runtime.cancel(&w.request("cancel", r.revision)).unwrap();
    w.tick();
    assert_eq!(w.record().phase, "cancelled");
    assert!(w.state.calls.lock().unwrap().is_empty());
    assert!(w.state.protocol.lock().unwrap().is_empty());
}

#[test]
fn changed_registration_is_refused_by_production_native_authority() {
    let w = World::new();
    let old = fs::read(&w.state.owner).unwrap();
    fs::write(w.state.registration(), b"invalid registration").unwrap();
    assert!(w.runtime.adopt(&w.request("adopt", 0)).is_err());
    assert!(store::list(&w.state.context.pacer_home).unwrap().is_empty());
    assert_eq!(fs::read(&w.state.owner).unwrap(), old);
    assert!(w.state.calls.lock().unwrap().is_empty());
}

#[test]
fn reboot_recovers_from_managed_registration_with_all_fresh_identities() {
    reboot(false);
}
#[test]
fn reboot_recovers_from_already_restored_registration_with_all_fresh_identities() {
    reboot(true);
}
fn reboot(restored: bool) {
    let mut w = World::new();
    w.state.crash.store(true, Ordering::SeqCst);
    let r = w.begin();
    w.tick();
    assert_eq!(w.record().phase, "recovery-failed");
    let previous_helper = w.helper.clone();
    let previous_helper_process = w.state.helper_process.lock().unwrap().clone();
    let previous_authority = w.state.authority();
    let previous = previous_authority.sessions()[0].clone();
    if restored {
        w.state.switch(false);
    }
    w.reboot();
    assert!(!std::sync::Arc::ptr_eq(&previous_helper, &w.helper));
    assert_ne!(
        previous_helper_process,
        *w.state.helper_process.lock().unwrap()
    );
    let authority = w.state.authority();
    assert!(!std::sync::Arc::ptr_eq(&previous_authority, &authority));
    let fresh = authority.sessions()[0].clone();
    assert_ne!(fresh.desktop, previous.desktop);
    assert_ne!(fresh.service, previous.service);
    assert_ne!(fresh.boot_id, previous.boot_id);
    assert_ne!(fresh.session_id, previous.session_id);
    assert_eq!(fresh.installation, r.authority.target);
    authority.reverify(&fresh).unwrap();
    assert!(authority.inspect_adoption(&fresh).is_err());
    w.tick();
    w.assert_terminal("restored", &r);
    let tx = native::read(&w.state.context.pacer_home, &w.id, &r.transaction_id, true).unwrap();
    assert_eq!(tx.journal["recoveryReconnects"][0]["bootId"], "boot-2");
    assert_ne!(
        tx.journal["recoveryReconnects"][0]["desktop"],
        json!(previous.desktop)
    );
    assert!(
        w.state
            .protocol
            .lock()
            .unwrap()
            .iter()
            .any(|k| k == "adoption-recovery-context")
    );
    assert_eq!(w.helper.generation, 2);
}

#[test]
fn forged_readiness_cannot_complete_the_production_outcome() {
    let w = World::new();
    w.state.bad_proof.store(true, Ordering::SeqCst);
    let r = w.begin();
    w.tick();
    assert_eq!(w.record().phase, "recovery-failed");
    assert!(
        pacer_admission::has_reservation(&w.state.context.pacer_home, &r.transaction_id).unwrap()
    );
}

#[test]
fn stale_desktop_owner_reclaims_attached_service_with_the_real_owner_precondition() {
    let w = World::new();
    let r = w.state.set_desktop_owner();
    assert_eq!(r.owner, pacer_install::owner::Owner::Desktop);
    assert!(w.state.cli_owner_refused());
    let r = w.begin();
    w.tick();
    w.assert_terminal("committed", &r);
    assert!(!w.state.bundled_owner_refused());
    assert_eq!(
        *w.state.calls.lock().unwrap(),
        ["switch:managed", "launch:managed"]
    );
}

#[test]
fn prepared_digest_mismatch_refuses_the_real_grant_before_manager_effects() {
    let w = World::new();
    w.state.bad_digest.store(true, Ordering::SeqCst);
    let r = w.begin();
    w.tick();
    assert_eq!(w.record().phase, "cancelled");
    assert!(w.state.calls.lock().unwrap().is_empty());
    assert!(
        !pacer_admission::has_reservation(&w.state.context.pacer_home, &r.transaction_id).unwrap()
    );
}

#[test]
fn reboot_session_reverification_requires_the_durable_grant() {
    let mut w = World::new();
    w.state.crash.store(true, Ordering::SeqCst);
    let r = w.begin();
    w.tick();
    w.reboot();
    let a = w.state.authority();
    let s = a.sessions()[0].clone();
    a.reverify(&s).unwrap();
    let grant = w
        .state
        .context
        .pacer_home
        .join("desktop-updates/native")
        .join(&w.id)
        .join(&r.transaction_id)
        .join("service-adoption-grant.json");
    fs::remove_file(grant).unwrap();
    assert!(a.reverify(&s).is_err());
    let calls = w.state.calls.lock().unwrap().clone();
    assert!(w.runtime.tick().is_err());
    assert_eq!(*w.state.calls.lock().unwrap(), calls);
    assert!(
        pacer_admission::has_reservation(&w.state.context.pacer_home, &r.transaction_id).unwrap()
    );
}
