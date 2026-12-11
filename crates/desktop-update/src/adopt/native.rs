//! Helper-owned adoption records and authenticated reconnect plans (`native-adoption.ts`).
use super::store::{self, Authority, Receipt, Record};
use crate::{
    native_tx::{denied, process},
    validate::{MAX_SAFE, hash, identifier},
};
use pacer_desktop_native::{
    IDENTIFIERS, ProcessIdentity,
    adapter::{Binding, Command, install_authorization, parse_command},
    journal,
    validate::only_keys,
};
use pacer_foundation::api::CoreError;
use serde_json::{Value, json};
use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct Transaction {
    pub dir: PathBuf,
    pub digest: String,
    pub manifest: Value,
    pub binding: Binding,
    pub journal: Value,
    pub authorization: Option<Value>,
    pub record: Record,
    pub receipt: Receipt,
}
impl Transaction {
    pub fn state(&self) -> &str {
        self.journal["state"].as_str().unwrap_or_default()
    }
    pub fn steps(&self) -> &[Value] {
        self.journal["steps"].as_array().map_or(&[], Vec::as_slice)
    }
    pub fn source(&self) -> &Authority {
        &self.record.authority
    }
    pub fn proof(&self) -> Option<&Value> {
        self.journal
            .get(if self.state() == "committed" {
                "verificationProof"
            } else {
                "restorationProof"
            })
            .filter(|p| !p.is_null())
    }
}
fn strict(v: &Value, keys: &[&str]) -> bool {
    only_keys(v, keys) && keys.iter().all(|k| v.get(*k).is_some())
}
fn integer(v: &Value) -> bool {
    v.as_u64().is_some_and(|i| i <= MAX_SAFE)
}
fn text(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.is_empty())
}
fn hashed(v: &Value) -> bool {
    v.as_str().is_some_and(hash)
}
fn ident(v: &Value) -> bool {
    v.as_str().is_some_and(identifier)
}
fn branch(v: &Value) -> bool {
    matches!(v.as_str(), Some("managed" | "original"))
}
fn stamp(v: &Value) -> bool {
    strict(v, &["bootId", "millis"]) && text(&v["bootId"]) && integer(&v["millis"])
}
fn asset(v: &Value) -> bool {
    strict(v, &["relativePath", "sha256"])
        && v["relativePath"].as_str().is_some_and(|s| {
            !s.is_empty()
                && s.len() <= 128
                && s.as_bytes()[0].is_ascii_alphanumeric()
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
        })
        && hashed(&v["sha256"])
}
fn capability(v: &Value) -> bool {
    strict(
        v,
        &["desktop", "originalLaunchId", "bootId", "nativeSessionId"],
    ) && process(&v["desktop"])
        && hashed(&v["originalLaunchId"])
        && text(&v["bootId"])
        && ident(&v["nativeSessionId"])
        && v["desktop"]["bootId"] == v["bootId"]
}
pub fn readiness(v: &Value) -> bool {
    strict(
        v,
        &[
            "installationId",
            "transactionId",
            "resultingInstallationId",
            "branch",
            "desktop",
            "nativeSessionId",
            "desktopVersion",
            "service",
            "serviceVersion",
            "protocol",
            "desktopSignedIn",
            "validStateRead",
        ],
    ) && [
        "installationId",
        "transactionId",
        "resultingInstallationId",
        "nativeSessionId",
    ]
    .iter()
    .all(|k| ident(&v[*k]))
        && branch(&v["branch"])
        && process(&v["desktop"])
        && process(&v["service"])
        && v["desktopVersion"].is_string()
        && v["serviceVersion"].is_string()
        && v["protocol"] == 3
        && v["desktopSignedIn"] == true
        && v["validStateRead"] == true
}
fn action(v: &Value) -> bool {
    let Some(kind) = v["kind"].as_str() else {
        return false;
    };
    match kind {
        "backup-registration"
        | "arm-recovery"
        | "prepare-reconnect"
        | "suppress-lifecycle"
        | "release-reservation"
        | "retire-recovery" => strict(v, &["kind"]),
        "prepare-recovery-reconnect" => {
            strict(v, &["kind", "capability"]) && capability(&v["capability"])
        }
        "launch-recovery-desktop" => strict(v, &["kind", "launchId"]) && hashed(&v["launchId"]),
        "stop-service" => strict(v, &["kind", "process"]) && process(&v["process"]),
        "switch-registration" => strict(v, &["kind", "branch"]) && branch(&v["branch"]),
        "launch-service" => {
            strict(v, &["kind", "branch", "launchId"])
                && branch(&v["branch"])
                && hashed(&v["launchId"])
        }
        _ => false,
    }
}
fn evidence(v: &Value) -> bool {
    match v["kind"].as_str() {
        Some("complete") => strict(v, &["kind"]),
        Some("desktop-spawned") => strict(v, &["kind", "process"]) && process(&v["process"]),
        Some("launched") => {
            let l = &v["launch"];
            strict(v, &["kind", "branch", "launch"])
                && branch(&v["branch"])
                && strict(
                    l,
                    &[
                        "role",
                        "release",
                        "launchId",
                        "process",
                        "nativeSessionId",
                        "version",
                    ],
                )
                && l["role"] == "service"
                && matches!(l["release"].as_str(), Some("old" | "candidate"))
                && hashed(&l["launchId"])
                && process(&l["process"])
                && ident(&l["nativeSessionId"])
                && l["version"].is_string()
        }
        _ => false,
    }
}
fn valid_manifest(m: &Value) -> bool {
    strict(
        m,
        &[
            "schema",
            "transactionKind",
            "binding",
            "source",
            "request",
            "expectedNewInstallationId",
            "managedLaunchId",
            "originalLaunchId",
            "oldRegistration",
            "newRegistration",
            "recoveryJob",
        ],
    ) && m["schema"] == 1
        && m["transactionKind"] == "adoption"
        && serde_json::from_value::<Authority>(m["source"].clone()).is_ok_and(|a| a.valid())
        && strict(&m["request"], &["requestId", "fingerprint"])
        && ident(&m["request"]["requestId"])
        && hashed(&m["request"]["fingerprint"])
        && ident(&m["expectedNewInstallationId"])
        && hashed(&m["managedLaunchId"])
        && hashed(&m["originalLaunchId"])
        && asset(&m["oldRegistration"])
        && asset(&m["newRegistration"])
        && strict(&m["recoveryJob"], &["label", "helper"])
        && m["recoveryJob"]["label"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 128)
        && asset(&m["recoveryJob"]["helper"])
}
fn valid_journal(j: &Value) -> bool {
    let keys = [
        "schema",
        "transactionKind",
        "revision",
        "manifestSha256",
        "state",
        "authorization",
        "steps",
        "verificationStarted",
        "restorationStarted",
        "restorationHistory",
        "verificationProof",
        "restorationProof",
        "recoveryReconnects",
        "unchangedRegistration",
        "error",
        "restorationCause",
    ];
    only_keys(j, &keys)
        && keys
            .iter()
            .filter(|k| !matches!(**k, "recoveryReconnects" | "restorationCause"))
            .all(|k| j.get(*k).is_some())
        && j["schema"] == 1
        && j["transactionKind"] == "adoption"
        && integer(&j["revision"])
        && hashed(&j["manifestSha256"])
        && matches!(
            j["state"].as_str(),
            Some(
                "preparing"
                    | "prepared"
                    | "authorized"
                    | "switching"
                    | "verifying"
                    | "restoring"
                    | "committed"
                    | "restored"
                    | "recovery-failed"
            )
        )
        && j["steps"].as_array().is_some_and(|a| {
            a.len() <= 1024
                && a.iter().all(|s| {
                    strict(s, &["action", "intentRevision", "intentBootId", "evidence"])
                        && action(&s["action"])
                        && integer(&s["intentRevision"])
                        && text(&s["intentBootId"])
                        && (s["evidence"].is_null() || evidence(&s["evidence"]))
                })
        })
        && ["verificationStarted", "restorationStarted"]
            .iter()
            .all(|k| j[*k].is_null() || stamp(&j[*k]))
        && j["restorationHistory"]
            .as_array()
            .is_some_and(|a| a.len() <= 1024 && a.iter().all(stamp))
        && ["verificationProof", "restorationProof"]
            .iter()
            .all(|k| j[*k].is_null() || readiness(&j[*k]))
        && j.get("recoveryReconnects").is_none_or(|v| {
            v.as_array()
                .is_some_and(|a| a.len() <= 16 && a.iter().all(capability))
        })
        && (j["unchangedRegistration"].is_null()
            || (strict(&j["unchangedRegistration"], &["sha256", "observedAt"])
                && hashed(&j["unchangedRegistration"]["sha256"])
                && stamp(&j["unchangedRegistration"]["observedAt"])))
}
fn read_value(dir: &Path, name: &str) -> Result<(Value, String), CoreError> {
    let (bytes, digest) = journal::read_record(dir, name).map_err(|_| denied())?;
    Ok((
        serde_json::from_slice(&bytes).map_err(|_| denied())?,
        digest,
    ))
}
pub fn read(
    home: &Path,
    id: &str,
    transaction: &str,
    cleanup: bool,
) -> Result<Transaction, CoreError> {
    let dir = journal::transaction_dir(home, id, transaction).map_err(|_| denied())?;
    let (manifest, digest) = read_value(&dir, "adoption-prepared.json")?;
    if !valid_manifest(&manifest) {
        return Err(denied());
    }
    let mut c = manifest["binding"].clone();
    if !c.is_object() {
        return Err(denied());
    }
    c["command"] = json!("adopt");
    c["target"] = manifest["source"]["target"].clone();
    let command = parse_command(&c, &IDENTIFIERS).ok_or_else(denied)?;
    if !matches!(command.command, Command::Adopt { .. })
        || command.binding.installation_id != id
        || command.binding.transaction_id.as_deref() != Some(transaction)
        || manifest["managedLaunchId"] == manifest["originalLaunchId"]
        || manifest["expectedNewInstallationId"] == id
        || manifest["recoveryJob"]["helper"]["relativePath"] != "pacer-update-helper"
    {
        return Err(denied());
    }
    let current = store::read(home, id)?.ok_or_else(denied)?;
    let record = if cleanup && current.transaction_id != transaction {
        store::terminal(home, id, transaction)?
    } else {
        current
    };
    let receipt = record
        .receipts
        .iter()
        .find(|r| r.action == "adopt" && r.transaction_id == transaction)
        .cloned()
        .ok_or_else(denied)?;
    if record.transaction_id != transaction
        || manifest["request"]["requestId"] != receipt.request_id
        || manifest["request"]["fingerprint"] != receipt.fingerprint
        || manifest["source"] != json!(record.authority)
        || command.binding.revision > record.revision
        || (record.phase == "reserved" && command.binding.revision != record.revision)
        || Path::new(&record.authority.target.pacer_home)
            .canonicalize()
            .map_err(|_| denied())?
            != home.canonicalize().map_err(|_| denied())?
    {
        return Err(denied());
    }
    let (journal, _) = read_value(&dir, "adoption-journal.json")?;
    if !valid_journal(&journal) || journal["manifestSha256"] != digest {
        return Err(denied());
    }
    let authorization = journal
        .get("authorization")
        .filter(|v| !v.is_null())
        .cloned();
    if let Some(a) = &authorization {
        let expected =
            install_authorization(&command.binding, transaction, &digest).ok_or_else(denied)?;
        if a != &expected {
            return Err(denied());
        }
        let (grant, _) = read_value(&dir, "service-adoption-grant.json")?;
        if grant
            != json!({"schema":1,"transactionKind":"adoption","authorization":a,"requestId":receipt.request_id,"fingerprint":receipt.fingerprint,"nativeSessionId":record.authority.native_session_id})
        {
            return Err(denied());
        }
    } else if !matches!(journal["state"].as_str(), Some("preparing" | "prepared"))
        && !(cleanup && journal["state"] == "restored")
    {
        return Err(denied());
    }
    if cleanup {
        if !matches!(journal["state"].as_str(), Some("committed" | "restored")) {
            return Err(denied());
        }
        if authorization.is_none()
            && (journal["unchangedRegistration"]["sha256"] != manifest["oldRegistration"]["sha256"]
                || journal["steps"].as_array().is_none_or(|a| {
                    a.iter().any(|s| {
                        !matches!(
                            s["action"]["kind"].as_str(),
                            Some(
                                "backup-registration"
                                    | "arm-recovery"
                                    | "release-reservation"
                                    | "retire-recovery"
                            )
                        )
                    })
                }))
        {
            return Err(denied());
        }
    }
    let tx = Transaction {
        dir,
        digest,
        manifest,
        binding: command.binding,
        journal,
        authorization,
        record,
        receipt,
    };
    validate_steps(&tx)?;
    Ok(tx)
}
fn validate_steps(tx: &Transaction) -> Result<(), CoreError> {
    let m = &tx.manifest;
    let reconnects = tx.journal["recoveryReconnects"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let mut boots = std::collections::HashSet::new();
    for c in reconnects {
        if !boots.insert(c["bootId"].clone().to_string())
            || tx.authorization.is_none()
            || c["bootId"] == m["source"]["bootId"]
            || !tx.steps().iter().any(|s| {
                s["action"]["kind"] == "prepare-recovery-reconnect"
                    && s["intentBootId"] == c["bootId"]
                    && s["action"]["capability"] == *c
            })
            || !tx.steps().iter().any(|s| {
                s["action"]["kind"] == "launch-service"
                    && s["action"]["branch"] == "original"
                    && s["action"]["launchId"] == c["originalLaunchId"]
                    && s["intentBootId"] == c["bootId"]
            })
        {
            return Err(denied());
        }
    }
    for (index, s) in tx.steps().iter().enumerate() {
        let a = &s["action"];
        let e = &s["evidence"];
        let kind = a["kind"].as_str().unwrap_or_default();
        if s["intentRevision"].as_u64() > tx.journal["revision"].as_u64()
            || tx.steps()[..index].iter().any(|p| {
                p["action"] == *a
                    && (!matches!(kind, "suppress-lifecycle" | "switch-registration")
                        || p["intentBootId"] == s["intentBootId"])
            })
        {
            return Err(denied());
        }
        if kind == "launch-service" {
            let managed = a["branch"] == "managed";
            let old_boot = s["intentBootId"] == m["source"]["bootId"];
            let launch = if managed {
                &m["managedLaunchId"]
            } else if old_boot {
                &m["originalLaunchId"]
            } else {
                &a["launchId"]
            };
            if (managed && !old_boot)
                || (!managed
                    && !old_boot
                    && tx
                        .steps()
                        .iter()
                        .filter(|p| {
                            p["action"]["kind"] == "launch-service"
                                && p["action"]["branch"] == "original"
                                && p["intentBootId"] == s["intentBootId"]
                        })
                        .count()
                        != 1)
                || a["launchId"] != *launch
            {
                return Err(denied());
            }
            if !e.is_null()
                && (e["kind"] != "launched"
                    || e["branch"] != a["branch"]
                    || e["launch"]["launchId"] != *launch
                    || e["launch"]["nativeSessionId"] != *launch
                    || e["launch"]["release"] != if managed { "candidate" } else { "old" }
                    || e["launch"]["version"]
                        != if managed {
                            m["source"]["target"]["version"].clone()
                        } else {
                            m["source"]["serviceVersion"].clone()
                        })
            {
                return Err(denied());
            }
        } else if kind == "launch-recovery-desktop" {
            if tx.authorization.is_none()
                || s["intentBootId"] == m["source"]["bootId"]
                || (!e.is_null()
                    && (e["kind"] != "desktop-spawned"
                        || e["process"]["bootId"] != s["intentBootId"]))
            {
                return Err(denied());
            }
        } else if !e.is_null() && e["kind"] != "complete" {
            return Err(denied());
        }
    }
    Ok(())
}
pub fn grant(tx: &Transaction) -> Result<(), CoreError> {
    if tx.record.phase != "reserved" || tx.authorization.is_some() || tx.state() != "prepared" {
        return Err(denied());
    }
    let value = json!({"schema":1,"transactionKind":"adoption","authorization":install_authorization(&tx.binding,&tx.record.transaction_id,&tx.digest),"requestId":tx.receipt.request_id,"fingerprint":tx.receipt.fingerprint,"nativeSessionId":tx.source().native_session_id});
    let temporary = tx
        .dir
        .join(format!(".adoption-grant-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(&temporary)
            .map_err(|_| denied())?;
        f.write_all(
            serde_json::to_string(&value)
                .map_err(|_| denied())?
                .as_bytes(),
        )
        .and_then(|()| f.sync_all())
        .map_err(|_| denied())?;
        match std::fs::hard_link(&temporary, tx.dir.join("service-adoption-grant.json")) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if read_value(&tx.dir, "service-adoption-grant.json")?.0 != value {
                    return Err(denied());
                }
            }
            Err(_) => return Err(denied()),
        }
        std::fs::File::open(&tx.dir)
            .and_then(|f| f.sync_all())
            .map_err(|_| denied())
    })();
    let _ = std::fs::remove_file(&temporary);
    result
}
pub fn reconnect(tx: &Transaction) -> Value {
    let m = &tx.manifest;
    let c = tx.journal["recoveryReconnects"]
        .as_array()
        .and_then(|a| a.last());
    let plan = |branch: &str,
                launch: &Value,
                executable: &Value,
                version: &Value,
                installation: &Value| json!({"branch":branch,"launchId":launch,"nonce":launch,"executable":executable,"version":version,"installationId":installation});
    json!({"schema":1,"kind":"adoption","installationId":tx.binding.installation_id,"transactionId":tx.binding.transaction_id,"nativeSessionId":c.map_or(&m["source"]["nativeSessionId"],|c|&c["nativeSessionId"]),"manifestSha256":tx.digest,"desktop":c.map_or(&m["source"]["desktop"],|c|&c["desktop"]),"recovery":c.is_some(),"managed":if c.is_some(){Value::Null}else{plan("managed",&m["managedLaunchId"],&m["source"]["newServiceExecutable"],&m["source"]["target"]["version"],&m["expectedNewInstallationId"])},"original":plan("original",c.map_or(&m["originalLaunchId"],|c|&c["originalLaunchId"]),&m["source"]["oldServiceExecutable"],&m["source"]["serviceVersion"],&m["source"]["target"]["id"])})
}
/// A fresh service must match a durable launch intent, even before evidence was appended.
pub fn verify_launch(
    home: &Path,
    plan: &Value,
    desktop: &ProcessIdentity,
    service: &ProcessIdentity,
    executable: &Path,
    version: &str,
) -> Result<(Transaction, Value), CoreError> {
    let tx = read(
        home,
        plan["installationId"].as_str().ok_or_else(denied)?,
        plan["transactionId"].as_str().ok_or_else(denied)?,
        false,
    )?;
    if tx.authorization.is_none() || reconnect(&tx) != *plan || plan["desktop"] != json!(desktop) {
        return Err(denied());
    }
    let selected = [&plan["managed"], &plan["original"]]
        .into_iter()
        .find(|p| {
            p.is_object()
                && p["executable"]
                    .as_str()
                    .is_some_and(|e| Path::new(e) == executable)
                && p["version"] == version
        })
        .cloned()
        .ok_or_else(denied)?;
    let step = tx
        .steps()
        .iter()
        .find(|s| {
            s["action"]["kind"] == "launch-service"
                && s["action"]["branch"] == selected["branch"]
                && s["action"]["launchId"] == selected["launchId"]
                && s["intentBootId"] == service.boot_id
        })
        .ok_or_else(denied)?;
    if !step["evidence"].is_null()
        && (step["evidence"]["kind"] != "launched"
            || step["evidence"]["launch"]["process"] != json!(service))
    {
        return Err(denied());
    }
    Ok((tx, selected))
}
