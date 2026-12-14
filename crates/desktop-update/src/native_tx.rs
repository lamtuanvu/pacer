//! The service's read-only view of the helper's native transaction records, and the one record
//! the service writes there, its grant (`src/update/desktop/native-record.ts`).
//!
//! `$PACER_HOME/desktop-updates/native/<installation>/<transaction>/` holds `prepared.json`
//! (the immutable manifest: binding, target, candidate and the old desktop and service),
//! `journal.json` (the helper's journal, whose `manifestSha256` binds it to the manifest) and,
//! once the service authorised the install, `service-grant.json`. The helper is the sole
//! journal writer. Every read is bounded, private and link-free (`pacer_desktop_native::journal`).
use crate::record::{self, Phase, Receipt, UpdateRecord, restart_fingerprint};
use crate::validate::{hash, identifier};
use pacer_desktop_native::adapter::{
    AdapterCommand, Binding, Candidate, Command, Installation, Ownership, install_authorization,
    parse_command,
};
use pacer_desktop_native::validate::only_keys;
use pacer_desktop_native::{IDENTIFIERS, ProcessIdentity, journal};
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Map, Value, json};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub fn denied() -> CoreError {
    CoreError::new(
        Code::NotAllowed,
        "Native transaction authority could not be verified",
    )
    .hint("Retain the transaction for authenticated recovery.")
}

const STATES: [&str; 9] = [
    "preparing",
    "prepared",
    "authorized",
    "installing",
    "verifying",
    "restoring",
    "committed",
    "restored",
    "recovery-failed",
];

/// One verified transaction.
#[derive(Clone, Debug)]
pub struct NativeTx {
    pub dir: PathBuf,
    pub digest: String,
    pub manifest: Value,
    pub binding: Binding,
    pub candidate: Candidate,
    pub target: Installation,
    pub journal: Value,
    pub authorization: Option<Value>,
    pub record: UpdateRecord,
    pub receipt: Receipt,
}

impl NativeTx {
    pub fn state(&self) -> &str {
        self.journal["state"].as_str().unwrap_or_default()
    }
    pub fn steps(&self) -> &[Value] {
        self.journal["steps"].as_array().map_or(&[], Vec::as_slice)
    }
    pub fn native_session_id(&self) -> &str {
        self.manifest["nativeSessionId"]
            .as_str()
            .unwrap_or_default()
    }
    pub fn old_service_executable(&self) -> &str {
        self.manifest["oldServiceExecutable"]
            .as_str()
            .unwrap_or_default()
    }
    pub fn old_service_version(&self) -> &str {
        self.manifest["oldServiceVersion"]
            .as_str()
            .unwrap_or_default()
    }
    /// The proof of the outcome the journal reached (`verificationProof` once committed,
    /// `restorationProof` otherwise).
    pub fn proof(&self) -> Option<&Value> {
        let key = if self.state() == "committed" {
            "verificationProof"
        } else {
            "restorationProof"
        };
        self.journal.get(key).filter(|v| !v.is_null())
    }
}

/// A process incarnation in the strict shape of `nativeProcessSchema`.
pub fn process(value: &Value) -> bool {
    only_keys(value, &["pid", "bootId", "birth"])
        && serde_json::from_value::<ProcessIdentity>(value.clone())
            .is_ok_and(|p| p.pid > 0 && !p.boot_id.is_empty() && !p.birth.is_empty())
}

/// `readinessProofSchema`.
pub fn readiness_proof(value: &Value) -> bool {
    let keys = [
        "installationId",
        "transactionId",
        "desktop",
        "nativeSessionId",
        "desktopVersion",
        "service",
        "serviceVersion",
        "protocol",
        "desktopSignedIn",
        "validStateRead",
    ];
    only_keys(value, &keys)
        && keys.iter().all(|k| value.get(*k).is_some())
        && ["installationId", "transactionId", "nativeSessionId"]
            .iter()
            .all(|k| value[*k].as_str().is_some_and(identifier))
        && process(&value["desktop"])
        && process(&value["service"])
        && value["desktopVersion"].is_string()
        && value["serviceVersion"].is_string()
        && value["protocol"] == json!(3)
        && value["desktopSignedIn"] == json!(true)
        && value["validStateRead"] == json!(true)
}

fn executable_path(value: &Value) -> bool {
    value.as_str().is_some_and(|p| {
        !p.is_empty()
            && p.starts_with('/')
            && !p.contains('\0')
            && !p.split('/').any(|part| part == "." || part == "..")
    })
}

fn manifest_valid(m: &Value) -> bool {
    m["schema"] == json!(1)
        && m["nativeSessionId"].as_str().is_some_and(identifier)
        && m["requesterBootId"].as_str().is_some_and(|s| !s.is_empty())
        && process(&m["oldDesktop"])
        && process(&m["oldService"])
        && executable_path(&m["oldServiceExecutable"])
        && m["oldServiceVersion"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
        && m["oldServiceProtocol"] == json!(3)
        && m["oldAdmissionProtocol"] == json!(1)
        && m["oldStateCompatible"] == json!(true)
}

fn proof_or_null(value: Option<&Value>) -> bool {
    value.is_some_and(|v| v.is_null() || readiness_proof(v))
}

fn journal_valid(j: &Value) -> bool {
    let steps = j["steps"].as_array();
    j["schema"] == json!(1)
        && j["revision"].as_u64().is_some()
        && j["manifestSha256"].as_str().is_some_and(hash)
        && j["state"].as_str().is_some_and(|s| STATES.contains(&s))
        && j.get("authorization").is_some()
        && steps.is_some_and(|steps| {
            steps.iter().all(|s| {
                s["action"].is_object()
                    && s["intentRevision"].as_u64().is_some()
                    && s["intentBootId"].is_string()
                    && s.get("evidence").is_some()
            })
        })
        && proof_or_null(j.get("verificationProof"))
        && proof_or_null(j.get("restorationProof"))
        && j.get("unchangedOriginal").is_none_or(|u| {
            u.is_null()
                || (only_keys(u, &["sha256", "observedAt"])
                    && u["sha256"].as_str().is_some_and(hash)
                    && only_keys(&u["observedAt"], &["bootId", "millis"])
                    && u["observedAt"]["bootId"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                    && u["observedAt"]["millis"].as_u64().is_some())
        })
}

/// `launchEvidence`: `{kind: "launched", launch: {...}}`; returns the launch.
pub fn launch_evidence(value: &Value) -> Option<&Value> {
    let launch = &value["launch"];
    let keys = [
        "role",
        "release",
        "launchId",
        "process",
        "nativeSessionId",
        "version",
    ];
    let ok = only_keys(value, &["kind", "launch"])
        && value["kind"] == json!("launched")
        && only_keys(launch, &keys)
        && matches!(launch["role"].as_str(), Some("desktop" | "service"))
        && matches!(launch["release"].as_str(), Some("old" | "candidate"))
        && launch["launchId"].as_str().is_some_and(hash)
        && process(&launch["process"])
        && launch["nativeSessionId"].as_str().is_some_and(identifier)
        && launch["version"].is_string();
    ok.then_some(launch)
}

fn parse_json(bytes: &[u8]) -> Result<Value, CoreError> {
    serde_json::from_slice(bytes).map_err(|_| denied())
}

fn canonical(path: &Path) -> Result<PathBuf, CoreError> {
    path.canonicalize().map_err(|_| denied())
}

/// `readNativeTransaction`.
pub fn read(
    home: &Path,
    installation_id: &str,
    transaction_id: &str,
) -> Result<NativeTx, CoreError> {
    read_record(home, installation_id, transaction_id, false)
}

/// `readNativeCleanup`: the immutable receipt and grant survive a later transaction.
pub fn read_cleanup(
    home: &Path,
    installation_id: &str,
    transaction_id: &str,
) -> Result<NativeTx, CoreError> {
    let tx = read_record(home, installation_id, transaction_id, true)?;
    if !matches!(tx.state(), "committed" | "restored") {
        return Err(denied());
    }
    if tx.authorization.is_none() {
        let sha = tx.manifest["oldBundleBackup"]["sha256"]
            .as_str()
            .filter(|s| hash(s));
        let unchanged = tx.journal["unchangedOriginal"]["sha256"].as_str();
        let allowed = [
            "prepare-backup",
            "arm-recovery",
            "release-reservation",
            "retire-recovery",
        ];
        if tx.state() != "restored"
            || sha.is_none()
            || unchanged != sha
            || tx.steps().iter().any(|s| {
                !s["action"]["kind"]
                    .as_str()
                    .is_some_and(|k| allowed.contains(&k))
            })
        {
            return Err(denied());
        }
    }
    Ok(tx)
}

fn read_record(
    home: &Path,
    installation_id: &str,
    transaction_id: &str,
    cleanup: bool,
) -> Result<NativeTx, CoreError> {
    let dir =
        journal::transaction_dir(home, installation_id, transaction_id).map_err(|_| denied())?;
    let (bytes, digest) = journal::read_record(&dir, "prepared.json").map_err(|_| denied())?;
    let manifest = parse_json(&bytes)?;
    if !manifest_valid(&manifest) {
        return Err(denied());
    }
    let mut object: Map<String, Value> = manifest["binding"]
        .as_object()
        .cloned()
        .ok_or_else(denied)?;
    object.insert("command".into(), json!("install"));
    object.insert("target".into(), manifest["target"].clone());
    object.insert("candidate".into(), manifest["candidate"].clone());
    let AdapterCommand { binding, command } =
        parse_command(&Value::Object(object), &IDENTIFIERS).ok_or_else(denied)?;
    let Command::Install { candidate, target } = command else {
        return Err(denied());
    };
    if binding.installation_id != installation_id
        || binding.transaction_id.as_deref() != Some(transaction_id)
        || target.id != installation_id
        || canonical(Path::new(&target.pacer_home))? != canonical(home)?
    {
        return Err(denied());
    }
    let (journal_bytes, _) = journal::read_record(&dir, "journal.json").map_err(|_| denied())?;
    let journal = parse_json(&journal_bytes)?;
    let paired_cli = Path::new(&target.app_path).join("Contents/Resources/pacer");
    if !journal_valid(&journal)
        || journal["manifestSha256"].as_str() != Some(digest.as_str())
        || (target.ownership == Ownership::Managed
            && manifest["oldServiceExecutable"].as_str() != paired_cli.to_str())
    {
        return Err(denied());
    }
    let record = record::read(home, installation_id).map_err(|_| denied())?;
    let receipt = record
        .request_history
        .iter()
        .find(|r| {
            r.action == record::Action::Restart
                && r.transaction_id.as_deref() == Some(transaction_id)
                && (cleanup
                    || record.requested_by.as_deref().is_none_or(|client| {
                        r.fingerprint == restart_fingerprint(&candidate.version, client)
                    }))
        })
        .cloned()
        .ok_or_else(denied)?;
    if (!cleanup
        && (record.transaction_id.as_deref() != Some(transaction_id)
            || record.candidate.as_ref() != Some(&candidate)))
        || binding.revision > record.revision
        || (!cleanup && record.phase == Phase::Reserved && binding.revision != record.revision)
    {
        return Err(denied());
    }
    let mut authorization = None;
    if !journal["authorization"].is_null() {
        let expected =
            install_authorization(&binding, transaction_id, &digest).ok_or_else(denied)?;
        if journal["authorization"] != expected {
            return Err(denied());
        }
        let (grant_bytes, _) =
            journal::read_record(&dir, "service-grant.json").map_err(|_| denied())?;
        let grant = parse_json(&grant_bytes)?;
        let keys = [
            "schema",
            "authorization",
            "requestId",
            "fingerprint",
            "nativeSessionId",
        ];
        if !only_keys(&grant, &keys)
            || grant["schema"] != json!(1)
            || grant["authorization"] != expected
            || grant["requestId"].as_str() != Some(receipt.request_id.as_str())
            || grant["fingerprint"].as_str() != Some(receipt.fingerprint.as_str())
            || grant["nativeSessionId"] != manifest["nativeSessionId"]
        {
            return Err(denied());
        }
        authorization = Some(expected);
    }
    let state = journal["state"].as_str().unwrap_or_default();
    if authorization.is_none()
        && !(matches!(state, "preparing" | "prepared") || (cleanup && state == "restored"))
    {
        return Err(denied());
    }
    let tx = NativeTx {
        dir,
        digest,
        manifest,
        binding,
        candidate,
        target,
        journal,
        authorization,
        record,
        receipt,
    };
    check_unready_stops(&tx)?;
    Ok(tx)
}

/// A `stop-unready-candidate-service` step is allowed only after an authorised managed
/// install launched a candidate service that never became ready, on the same boot, after
/// every prerequisite completed, and only once.
fn check_unready_stops(tx: &NativeTx) -> Result<(), CoreError> {
    let steps = tx.steps();
    let complete = json!({"kind": "complete"});
    for (index, step) in steps.iter().enumerate() {
        if step["action"]["kind"] != json!("stop-unready-candidate-service") {
            continue;
        }
        let action = &step["action"];
        if !only_keys(action, &["kind", "launchId"])
            || !action["launchId"].as_str().is_some_and(hash)
        {
            return Err(denied());
        }
        let boot = step["intentBootId"].as_str().unwrap_or_default();
        if tx.authorization.is_none()
            || tx.target.ownership != Ownership::Managed
            || !matches!(tx.state(), "restoring" | "restored" | "recovery-failed")
            || boot.is_empty()
            || step["intentRevision"].as_u64() > tx.journal["revision"].as_u64()
            || (!step["evidence"].is_null() && step["evidence"] != complete)
        {
            return Err(denied());
        }
        let launch = json!({"kind":"launch","role":"service","release":"candidate","launchId":action["launchId"]});
        let Some(launch_index) = steps
            .iter()
            .position(|s| s["intentBootId"].as_str() == Some(boot) && s["action"] == launch)
        else {
            return Err(denied());
        };
        if launch_index >= index
            || !steps[launch_index]["evidence"].is_null()
            || steps.iter().any(|s| {
                s["action"]["kind"] == json!("launch")
                    && s["action"]["role"] == json!("desktop")
                    && s["action"]["release"] == json!("candidate")
            })
        {
            return Err(denied());
        }
        let prerequisites = [
            json!({"kind":"suppress-lifecycle"}),
            json!({"kind":"stop","role":"desktop","process":tx.manifest["oldDesktop"]}),
            json!({"kind":"stop","role":"service","process":tx.manifest["oldService"]}),
            json!({"kind":"install-candidate"}),
            json!({"kind":"switch-registration"}),
        ];
        for prerequisite in prerequisites {
            if !steps[..launch_index]
                .iter()
                .any(|s| s["action"] == prerequisite && s["evidence"] == complete)
            {
                return Err(denied());
            }
        }
        if steps[..index].iter().any(|s| s["action"] == *action) {
            return Err(denied());
        }
    }
    Ok(())
}

/// `verifyNativeLaunch`: a desktop the helper launched presents a ticket naming a launch
/// intent of an authorised transaction, on the desktop's boot, for the expected version and
/// service.
pub fn verify_launch(
    home: &Path,
    ticket: &Value,
    desktop: &ProcessIdentity,
) -> Result<NativeTx, CoreError> {
    let installation_id = ticket["installationId"].as_str().ok_or_else(denied)?;
    let transaction_id = ticket["transactionId"].as_str().ok_or_else(denied)?;
    let launch_id = ticket["launchId"].as_str().ok_or_else(denied)?;
    let tx = read(home, installation_id, transaction_id)?;
    if tx.authorization.is_none() {
        return Err(denied());
    }
    let intent = tx
        .steps()
        .iter()
        .find(|s| {
            s["action"]["kind"] == json!("launch")
                && s["action"]["role"] == json!("desktop")
                && s["action"]["launchId"].as_str() == Some(launch_id)
        })
        .ok_or_else(denied)?;
    let release = intent["action"]["release"].as_str().unwrap_or_default();
    if ticket["nonce"].as_str() != Some(launch_id)
        || intent["intentBootId"].as_str() != Some(desktop.boot_id.as_str())
        || !matches!(release, "old" | "candidate")
    {
        return Err(denied());
    }
    let version = if release == "candidate" {
        tx.candidate.version.clone()
    } else {
        tx.target.version.clone()
    };
    if ticket["desktopVersion"].as_str() != Some(version.as_str()) {
        return Err(denied());
    }
    if !intent["evidence"].is_null() {
        let evidence = launch_evidence(&intent["evidence"]).ok_or_else(denied)?;
        if evidence["launchId"].as_str() != Some(launch_id)
            || evidence["role"] != json!("desktop")
            || evidence["release"].as_str() != Some(release)
            || evidence["process"] != json!(desktop)
            || evidence["nativeSessionId"] != ticket["nativeSessionId"]
            || evidence["version"].as_str() != Some(version.as_str())
        {
            return Err(denied());
        }
    }
    let service_launch = tx
        .steps()
        .iter()
        .filter_map(|s| launch_evidence(&s["evidence"]))
        .find(|l| l["role"] == json!("service") && l["release"].as_str() == Some(release));
    let (service, service_version) = if tx.target.ownership == Ownership::Attached {
        (
            Some(tx.manifest["oldService"].clone()),
            tx.old_service_version().to_owned(),
        )
    } else {
        (service_launch.map(|l| l["process"].clone()), version)
    };
    if service.as_ref() != Some(&ticket["service"])
        || ticket["serviceVersion"].as_str() != Some(service_version.as_str())
    {
        return Err(denied());
    }
    Ok(tx)
}

/// `grantNativeTransaction`: the service's immutable continuation receipt, written once
/// (create-exclusive 0600, fsync, hard-linked into place, directory fsync) before the helper
/// may continue. An existing identical grant is accepted; any other is refused.
pub fn grant(tx: &NativeTx) -> Result<(), CoreError> {
    if tx.record.phase != Phase::Reserved
        || tx.authorization.is_some()
        || tx.state() != "prepared"
        || tx.record.requested_by.is_none()
    {
        return Err(denied());
    }
    let transaction_id = tx.binding.transaction_id.as_deref().ok_or_else(denied)?;
    let authorization =
        install_authorization(&tx.binding, transaction_id, &tx.digest).ok_or_else(denied)?;
    let value = json!({
        "schema": 1,
        "authorization": authorization,
        "requestId": tx.receipt.request_id,
        "fingerprint": tx.receipt.fingerprint,
        "nativeSessionId": tx.manifest["nativeSessionId"],
    });
    let path = tx.dir.join("service-grant.json");
    let temporary = tx
        .dir
        .join(format!(".service-grant-{}", uuid::Uuid::new_v4()));
    let bytes = serde_json::to_vec(&value).map_err(|_| denied())?;
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_all()
        });
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
        return Err(denied());
    }
    let linked = std::fs::hard_link(&temporary, &path);
    let _ = std::fs::remove_file(&temporary);
    if let Err(error) = linked {
        let same = error.kind() == std::io::ErrorKind::AlreadyExists
            && journal::read_record(&tx.dir, "service-grant.json")
                .ok()
                .and_then(|(b, _)| serde_json::from_slice::<Value>(&b).ok())
                .is_some_and(|existing| existing == value);
        if !same {
            return Err(denied());
        }
    }
    std::fs::File::open(&tx.dir)
        .and_then(|d| d.sync_all())
        .map_err(|_| denied())?;
    Ok(())
}

/// A service launch the helper recorded for this process (`discoverServiceLaunch`).
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceLaunch {
    pub installation_id: String,
    pub transaction_id: String,
    pub evidence: Value,
}

/// Finds the launch intent that started this service, if a managed install did, before any
/// work is scheduled. No environment launch id is trusted.
pub fn discover_service_launch(
    home: &Path,
    executable: &str,
    version: &str,
    process: &ProcessIdentity,
) -> Result<Option<ServiceLaunch>, CoreError> {
    let mut found = None;
    for id in record::stored_ids(home) {
        let record = record::read(home, &id).map_err(|_| denied())?;
        let Some(transaction_id) = record.transaction_id.clone() else {
            continue;
        };
        if !record.phase.open_transaction() {
            continue;
        }
        let tx = read(home, &id, &transaction_id)?;
        if tx.authorization.is_none() || tx.target.ownership != Ownership::Managed {
            continue;
        }
        let Some(step) = tx.steps().iter().rev().find(|s| {
            s["action"]["kind"] == json!("launch") && s["action"]["role"] == json!("service")
        }) else {
            continue;
        };
        // launchd may restart a managed service after a reboot: no stale launch evidence.
        if step["intentBootId"].as_str() != Some(process.boot_id.as_str()) {
            continue;
        }
        let release = step["action"]["release"].as_str().unwrap_or_default();
        let launch_id = step["action"]["launchId"]
            .as_str()
            .filter(|s| hash(s))
            .ok_or_else(denied)?;
        let (expected_executable, expected_version) = match release {
            "old" => (
                tx.old_service_executable().to_owned(),
                tx.old_service_version().to_owned(),
            ),
            "candidate" => (
                Path::new(&tx.target.app_path)
                    .join("Contents/Resources/pacer")
                    .to_string_lossy()
                    .into_owned(),
                tx.candidate.version.clone(),
            ),
            _ => return Err(denied()),
        };
        if executable != expected_executable || version != expected_version {
            return Err(denied());
        }
        let evidence = json!({
            "role": "service",
            "release": release,
            "launchId": launch_id,
            "process": process,
            "nativeSessionId": launch_id,
            "version": version,
        });
        if !step["evidence"].is_null() && launch_evidence(&step["evidence"]) != Some(&evidence) {
            return Err(denied());
        }
        if found.is_some() {
            return Err(denied());
        }
        found = Some(ServiceLaunch {
            installation_id: id,
            transaction_id,
            evidence,
        });
    }
    Ok(found)
}

#[cfg(test)]
#[path = "tests/native_tx.rs"]
mod tests;
