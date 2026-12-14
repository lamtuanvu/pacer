#![allow(clippy::unwrap_used)]
//! `coordinate`: the desktop update record's writes run inside the coordinator transaction and
//! are refused while a desktop service adoption is pending.
use pacer_admission::{AdmissionError, coordinate, reserve};
use std::os::unix::fs::PermissionsExt;

fn home() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn adoption(home: &std::path::Path, phase: &str) {
    let db = rusqlite::Connection::open(home.join("desktop-updates/admission.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS desktop_adoptions (id TEXT PRIMARY KEY, body TEXT)",
    )
    .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO desktop_adoptions (id, body) VALUES ('a', ?)",
        [serde_json::json!({ "phase": phase }).to_string()],
    )
    .unwrap();
}

#[test]
fn coordinate_runs_the_action_without_changing_admission_state() {
    let home = home();
    assert_eq!(coordinate(home.path(), || 7).unwrap(), 7);
    let reservation = reserve(home.path(), "tx-1", &[]).unwrap();
    assert!(reservation.reserved);
    assert_eq!(coordinate(home.path(), || "ok").unwrap(), "ok");
    // The reservation survives a coordinated write.
    assert!(pacer_admission::has_reservation(home.path(), "tx-1").unwrap());
    let mode = std::fs::metadata(home.path().join("desktop-updates"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn a_pending_adoption_refuses_coordination_and_a_finished_one_does_not() {
    let home = home();
    coordinate(home.path(), || ()).unwrap();
    adoption(home.path(), "reserved");
    let ran = std::cell::Cell::new(false);
    assert!(matches!(
        coordinate(home.path(), || ran.set(true)),
        Err(AdmissionError::AdoptionPending)
    ));
    assert!(!ran.get());
    adoption(home.path(), "committed");
    assert!(coordinate(home.path(), || ()).is_ok());
    adoption(home.path(), "not json phase");
    // Unreadable or unknown phases are pending: fail closed.
    let db =
        rusqlite::Connection::open(home.path().join("desktop-updates/admission.sqlite")).unwrap();
    db.execute("UPDATE desktop_adoptions SET body='{' WHERE id='a'", [])
        .unwrap();
    assert!(matches!(
        coordinate(home.path(), || ()),
        Err(AdmissionError::AdoptionPending)
    ));
}
