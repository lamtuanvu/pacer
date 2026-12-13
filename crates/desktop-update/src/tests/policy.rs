#![allow(clippy::unwrap_used)]
use super::*;
use crate::record::tests::candidate;
use pacer_desktop_native::adapter::Arch;

fn installation(version: &str, ownership: Ownership) -> Installation {
    Installation {
        id: "inst-1".into(),
        app_path: "/Applications/pacer.app".into(),
        bundle_id: pacer_desktop_native::IDENTIFIERS.app.into(),
        owner_uid: 501,
        arch: Arch::Aarch64,
        pacer_home: "/home/pacer".into(),
        port: 8787,
        service_label: "label".into(),
        ownership,
        version: version.into(),
    }
}

fn request(id: &str, revision: u64) -> Request {
    Request {
        installation_id: "inst-1".into(),
        request_id: id.into(),
        expect_revision: revision,
    }
}

fn ready() -> UpdateRecord {
    let mut value = UpdateRecord::initial("inst-1");
    value.phase = Phase::Ready;
    value.candidate = Some(candidate("1.1.0"));
    value.total_bytes = Some(5);
    value.downloaded_bytes = 5;
    value
}

#[test]
fn a_replayed_request_answers_its_receipt_and_a_reused_id_with_other_input_conflicts() {
    let value = remember(
        UpdateRecord::initial("inst-1"),
        &request("r1", 0),
        Action::Check,
        &[],
    )
    .unwrap();
    assert!(
        replay(&value, &request("r1", 7), Action::Check, &[])
            .unwrap()
            .is_some()
    );
    let reused = replay(&value, &request("r1", 0), Action::Download, &[]).unwrap_err();
    assert_eq!(reused.code, Code::Conflict);
    let stale = replay(&value, &request("r2", 3), Action::Check, &[]).unwrap_err();
    assert_eq!(stale.code, Code::Conflict);
}

#[test]
fn restart_binds_a_fresh_transaction_to_the_client_and_boot_and_cancel_undoes_it() {
    let waiting = request_restart(&ready(), &request("r1", 0), "1.1.0", "client", "boot").unwrap();
    assert_eq!(waiting.phase, Phase::Waiting);
    assert!(waiting.transaction_id.is_some());
    assert_eq!(waiting.requested_by.as_deref(), Some("client"));
    // The same request again is the same permission.
    assert_eq!(
        request_restart(&waiting, &request("r1", 0), "1.1.0", "client", "boot").unwrap(),
        waiting
    );
    // Another boot or client cannot reuse it.
    assert!(request_restart(&waiting, &request("r1", 0), "1.1.0", "client", "boot2").is_err());
    // Only the displayed, fully downloaded version may restart.
    assert!(request_restart(&ready(), &request("r2", 0), "1.2.0", "client", "boot").is_err());
    let ready_again = cancel_restart(&waiting).unwrap();
    assert_eq!(ready_again.phase, Phase::Ready);
    assert_eq!(ready_again.request_id, None);
    let mut reserved = waiting.clone();
    reserved.phase = Phase::Reserved;
    assert!(cancel_restart(&reserved).is_err());
}

#[test]
fn a_candidate_already_installed_is_stale_unless_its_transaction_is_open() {
    let installed = installation("1.1.0", Ownership::Managed);
    let cleared = reconcile_stale_candidate(&installed, &ready()).unwrap();
    assert_eq!((cleared.phase, cleared.candidate), (Phase::Idle, None));
    let mut named = ready();
    named.transaction_id = Some("tx".into());
    assert!(reconcile_stale_candidate(&installed, &named).is_none());
    assert!(
        reconcile_stale_candidate(&installation("1.0.0", Ownership::Managed), &ready()).is_none()
    );
}

#[test]
fn the_public_status_offers_the_typescript_actions_and_hides_private_fields() {
    let status = status(&installation("1.0.0", Ownership::Managed), &ready()).unwrap();
    assert_eq!(status["actions"], json!(["check", "restart", "configure"]));
    assert_eq!(status["target"], "1.1.0");
    assert!(status.get("requestHistory").is_none());
    assert!(status.get("requestedBy").is_none());
    let attached = super::status(&installation("1.0.0", Ownership::Attached), &ready()).unwrap();
    assert_eq!(
        attached["actions"],
        json!(["check", "restart", "configure", "adopt"])
    );
    let mut failed = UpdateRecord::initial("inst-1");
    failed.phase = Phase::Error;
    let error = super::status(&installation("1.0.0", Ownership::Managed), &failed).unwrap();
    assert_eq!(error["actions"], json!(["check", "retry", "configure"]));
}

#[test]
fn checks_are_due_daily_or_when_the_clock_went_back() {
    assert!(check_due(None, 10.0));
    assert!(!check_due(Some(10.0), 100.0));
    assert!(check_due(Some(10.0), 10.0 + CHECK_INTERVAL_S));
    assert!(check_due(Some(100.0), 10.0));
}
