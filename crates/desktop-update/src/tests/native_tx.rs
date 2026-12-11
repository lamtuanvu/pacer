#![allow(clippy::unwrap_used)]
use super::*;
use crate::policy::{Request, request_restart};
use crate::record::tests::{candidate, home};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

const ID: &str = "inst-1";

struct Tx {
    home: tempfile::TempDir,
    dir: PathBuf,
    binding: Binding,
}

fn target(home: &Path) -> Installation {
    Installation {
        id: ID.into(),
        app_path: "/Applications/Fixture.app".into(),
        bundle_id: IDENTIFIERS.app.into(),
        owner_uid: 501,
        arch: candidate("1.1.0").arch,
        pacer_home: home.canonicalize().unwrap().to_string_lossy().into_owned(),
        port: 8787,
        service_label: "label".into(),
        ownership: Ownership::Managed,
        version: "1.0.0".into(),
    }
}

fn private_file(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// A reserved record and the prepared transaction a helper would have written for it.
fn prepared() -> Tx {
    let home = home();
    let mut ready = UpdateRecord::initial(ID);
    ready.phase = Phase::Ready;
    ready.candidate = Some(candidate("1.1.0"));
    ready.total_bytes = Some(10);
    ready.downloaded_bytes = 10;
    let ready = record::write(home.path(), &ready, 0).unwrap();
    let request = Request {
        installation_id: ID.into(),
        request_id: "restart-1".into(),
        expect_revision: ready.revision,
    };
    let mut waiting = request_restart(&ready, &request, "1.1.0", "client-1", "boot-1").unwrap();
    waiting.phase = Phase::Reserved;
    let reserved = record::write(home.path(), &waiting, waiting.revision).unwrap();
    let tx = reserved.transaction_id.clone().unwrap();
    let mut dir = home.path().canonicalize().unwrap();
    for part in ["desktop-updates", "native", ID, tx.as_str()] {
        dir.push(part);
        let _ = fs::DirBuilder::new().mode(0o700).create(&dir);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let binding = Binding::fresh(ID, Some(&tx), reserved.revision).unwrap();
    let process = |pid: u32| json!({"pid": pid, "bootId": "boot-1", "birth": "1"});
    let manifest = json!({
        "schema": 1,
        "binding": binding,
        "target": target(home.path()),
        "candidate": candidate("1.1.0"),
        "nativeSessionId": "session-1",
        "requesterBootId": "boot-1",
        "oldDesktop": process(10),
        "oldService": process(11),
        "oldServiceExecutable": "/Applications/Fixture.app/Contents/Resources/pacer",
        "oldServiceVersion": "1.0.0",
        "oldServiceProtocol": 3,
        "oldAdmissionProtocol": 1,
        "oldStateCompatible": true,
        "recoveryJob": {"helper": {"relativePath": "pacer-update-helper", "sha256": "c".repeat(64)}},
    });
    let bytes = serde_json::to_vec(&manifest).unwrap();
    private_file(&dir.join("prepared.json"), &bytes);
    let tx = Tx { home, dir, binding };
    tx.journal("prepared", Value::Null);
    tx
}

impl Tx {
    fn digest(&self) -> String {
        journal::read_record(&self.dir, "prepared.json").unwrap().1
    }
    fn journal(&self, state: &str, authorization: Value) {
        let journal = json!({
            "schema": 1,
            "revision": 0,
            "manifestSha256": self.digest(),
            "state": state,
            "authorization": authorization,
            "steps": [],
            "verificationProof": null,
            "restorationProof": null,
        });
        let path = self.dir.join("journal.json");
        let _ = fs::remove_file(&path);
        private_file(&path, &serde_json::to_vec(&journal).unwrap());
    }
    fn tx_id(&self) -> String {
        self.binding.transaction_id.clone().unwrap()
    }
    fn read(&self) -> Result<NativeTx, CoreError> {
        read(self.home.path(), ID, &self.tx_id())
    }
}

#[test]
fn a_prepared_transaction_reads_back_bound_to_its_manifest_and_record() {
    let tx = prepared();
    let read = tx.read().unwrap();
    assert_eq!(read.binding, tx.binding);
    assert_eq!(read.digest, tx.digest());
    assert!(read.authorization.is_none());
    assert_eq!(read.state(), "prepared");
}

#[test]
fn the_grant_is_written_once_and_authorises_the_journal() {
    let tx = prepared();
    grant(&tx.read().unwrap()).unwrap();
    let path = tx.dir.join("service-grant.json");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // An identical second grant is accepted; nothing else may replace it.
    grant(&tx.read().unwrap()).unwrap();
    let authorization = install_authorization(&tx.binding, &tx.tx_id(), &tx.digest()).unwrap();
    tx.journal("authorized", authorization.clone());
    let read = tx.read().unwrap();
    assert_eq!(read.authorization, Some(authorization));
    // A granted transaction cannot be granted again.
    assert!(grant(&read).is_err());
}

#[test]
fn a_journal_for_another_manifest_or_a_forged_authorisation_is_denied() {
    let tx = prepared();
    let mut journal: Value =
        serde_json::from_slice(&fs::read(tx.dir.join("journal.json")).unwrap()).unwrap();
    journal["manifestSha256"] = json!("d".repeat(64));
    fs::remove_file(tx.dir.join("journal.json")).unwrap();
    private_file(
        &tx.dir.join("journal.json"),
        &serde_json::to_vec(&journal).unwrap(),
    );
    assert_eq!(tx.read().unwrap_err().code, Code::NotAllowed);
    // An authorisation without the service's grant is not one.
    let authorization = install_authorization(&tx.binding, &tx.tx_id(), &tx.digest()).unwrap();
    tx.journal("authorized", authorization);
    assert!(tx.read().is_err());
}

#[test]
fn shared_files_open_directories_and_traversal_ids_are_denied() {
    let tx = prepared();
    fs::set_permissions(
        tx.dir.join("prepared.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert!(tx.read().is_err());
    fs::set_permissions(
        tx.dir.join("prepared.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert!(tx.read().is_ok());
    fs::set_permissions(&tx.dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(tx.read().is_err());
    for (installation, transaction) in [("../inst-1", "tx"), (ID, "../x"), (ID, "a/b")] {
        assert!(read(tx.home.path(), installation, transaction).is_err());
    }
}

#[test]
fn cleanup_needs_a_terminal_journal_and_an_unauthorised_one_needs_the_unchanged_original() {
    let tx = prepared();
    assert!(read_cleanup(tx.home.path(), ID, &tx.tx_id()).is_err());
    tx.journal("restored", Value::Null);
    // No backup proof: an unauthorised restore is not a cleanup authority.
    assert!(read_cleanup(tx.home.path(), ID, &tx.tx_id()).is_err());
}

#[test]
fn proofs_and_launch_evidence_are_strict() {
    let proof = json!({
        "installationId": ID, "transactionId": "tx", "desktop": {"pid": 1, "bootId": "b", "birth": "1"},
        "nativeSessionId": "s", "desktopVersion": "1.1.0", "service": {"pid": 2, "bootId": "b", "birth": "1"},
        "serviceVersion": "1.1.0", "protocol": 3, "desktopSignedIn": true, "validStateRead": true,
    });
    assert!(readiness_proof(&proof));
    let mut extra = proof.clone();
    extra["more"] = json!(1);
    assert!(!readiness_proof(&extra));
    let mut unsigned = proof;
    unsigned["desktopSignedIn"] = json!(false);
    assert!(!readiness_proof(&unsigned));
    assert!(launch_evidence(&json!({"kind": "launched", "launch": {}})).is_none());
}
