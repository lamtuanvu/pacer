#![allow(clippy::unwrap_used)]
//! The internal `pacer-store-recover` command.
use std::{fs, process::Command};

fn lose_database(home: &std::path::Path) {
    for name in ["tasks.db", "tasks.db-wal", "tasks.db-shm"] {
        let _ = fs::remove_file(home.join("state").join(name));
    }
}

/// With the marker present but no JSON copy left, the recovery still
/// rebuilds an (empty) database, and says clearly that it found nothing.
#[test]
fn recovery_without_json_warns_that_the_database_is_empty() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    drop(pacer_store::TaskStore::open(h).unwrap());
    assert!(h.join(pacer_store::JSON_IMPORT_MARKER).exists());
    lose_database(h);
    let out = Command::new(env!("CARGO_BIN_EXE_pacer-store-recover"))
        .arg(h)
        .output()
        .unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(stdout.contains("recovered 0 task rows"), "{stdout}");
    assert!(
        stderr.contains("warning")
            && stderr.contains("0 task rows were rebuilt")
            && stderr.contains("state/tasks.db is now empty"),
        "{stderr}"
    );
}

/// A recovery that rebuilt rows prints how many live tasks it stopped and no
/// warning.
#[test]
fn recovery_reports_the_stopped_tasks() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    fs::create_dir_all(h.join("tasks")).unwrap();
    let id = "t-20261029-100000-0001";
    fs::write(
        h.join(format!("tasks/{id}.json")),
        format!(
            r#"{{"id":"{id}","rev":1,"state":"running","createdAt":1793295701,"brief":{{"repo":"/tmp/repo"}},"attempts":[]}}"#
        ),
    )
    .unwrap();
    drop(pacer_store::TaskStore::open(h).unwrap());
    lose_database(h);
    let out = Command::new(env!("CARGO_BIN_EXE_pacer-store-recover"))
        .arg(h)
        .output()
        .unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(
        stdout.contains("recovered 1 task rows") && stdout.contains("stopped 1 queued or running"),
        "{stdout}"
    );
    assert!(!stderr.contains("warning"), "{stderr}");
}
