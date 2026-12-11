//! Candidate-free adoption state and receipts (`adoption-state.ts`, `adoption-store.ts`).
use crate::{
    deps::Session,
    policy::Request,
    record,
    validate::{MAX_SAFE, hash, identifier, version},
};
use pacer_desktop_native::{
    ProcessIdentity,
    adapter::{Installation, Ownership},
};
use pacer_foundation::api::{Code, CoreError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Authority {
    pub target: Installation,
    pub native_session_id: String,
    pub desktop_client_id: String,
    pub boot_id: String,
    pub desktop: ProcessIdentity,
    pub service: ProcessIdentity,
    pub service_version: String,
    pub old_service_executable: String,
    pub new_service_executable: String,
}

pub fn absolute(p: &str) -> bool {
    p.starts_with('/')
        && p.len() <= 4096
        && !p.contains('\0')
        && !p.split('/').any(|p| p == "." || p == "..")
}
impl Authority {
    pub fn valid(&self) -> bool {
        let t = &self.target;
        t.valid(&pacer_desktop_native::IDENTIFIERS)
            && t.ownership == Ownership::Attached
            && absolute(&t.app_path)
            && absolute(&t.pacer_home)
            && identifier(&self.native_session_id)
            && identifier(&self.desktop_client_id)
            && !self.boot_id.is_empty()
            && self.desktop.pid > 0
            && self.service.pid > 0
            && !self.desktop.birth.is_empty()
            && !self.service.birth.is_empty()
            && self.desktop.boot_id == self.boot_id
            && self.service.boot_id == self.boot_id
            && version(&self.service_version)
            && absolute(&self.old_service_executable)
            && absolute(&self.new_service_executable)
            && self.old_service_executable != self.new_service_executable
            && self.new_service_executable == format!("{}/Contents/Resources/pacer", t.app_path)
    }
    pub fn permits(&self, s: &Session) -> bool {
        s.session_id == self.native_session_id
            && s.desktop_client_id == self.desktop_client_id
            && s.boot_id == self.boot_id
            && s.desktop == self.desktop
            && s.service == self.service
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Receipt {
    pub request_id: String,
    pub action: String,
    pub fingerprint: String,
    pub transaction_id: String,
    pub expect_revision: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Record {
    pub schema: u8,
    pub installation_id: String,
    pub revision: u64,
    pub transaction_id: String,
    pub phase: String,
    pub authority: Authority,
    pub resulting_installation_id: Option<String>,
    pub blockers: Vec<Value>,
    pub error: Option<Value>,
    pub receipts: Vec<Receipt>,
}
pub fn conflict() -> CoreError {
    CoreError::new(Code::Conflict, "Desktop service adoption changed")
        .hint("Read the current adoption status and retry with a new request ID.")
}
impl Record {
    pub fn pending(&self) -> bool {
        !matches!(self.phase.as_str(), "committed" | "restored" | "cancelled")
    }
    pub fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        self.schema == 1
            && self.authority.valid()
            && self.installation_id == self.authority.target.id
            && identifier(&self.transaction_id)
            && self.revision <= MAX_SAFE
            && matches!(
                self.phase.as_str(),
                "waiting"
                    | "reserved"
                    | "installing"
                    | "verifying"
                    | "committed"
                    | "restored"
                    | "recovery-failed"
                    | "cancelled"
            )
            && self
                .resulting_installation_id
                .as_deref()
                .is_none_or(identifier)
            && (self.phase != "committed" || self.resulting_installation_id.is_some())
            && !self.receipts.is_empty()
            && self.receipts.len() <= 1024
            && self.receipts.iter().all(|r| {
                identifier(&r.request_id)
                    && ids.insert(&r.request_id)
                    && matches!(r.action.as_str(), "adopt" | "adoptCancel")
                    && hash(&r.fingerprint)
                    && identifier(&r.transaction_id)
                    && r.expect_revision <= MAX_SAFE
            })
            && self.blockers.iter().all(|b| {
                matches!(
                    b["kind"].as_str(),
                    Some("task" | "session" | "launch" | "operation")
                ) && b["id"].is_string()
                    && b["label"].is_string()
            })
            && self
                .error
                .as_ref()
                .is_none_or(|e| e["code"].is_string() && e["message"].is_string())
    }
}
fn parse(text: &str) -> Result<Record, CoreError> {
    let r: Record = serde_json::from_str(text).map_err(|_| conflict())?;
    if !r.valid() {
        return Err(conflict());
    }
    Ok(r)
}
fn history(text: &str) -> Result<Vec<Record>, CoreError> {
    let rows: Vec<Record> = serde_json::from_str(text).map_err(|_| conflict())?;
    if rows.len() > 1024 || rows.iter().any(|r| !r.valid() || r.pending()) {
        return Err(conflict());
    }
    Ok(rows)
}
fn transaction<T>(
    home: &Path,
    write: bool,
    action: impl FnOnce(&mut Vec<pacer_admission::AdoptionRow>) -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    let mut error = None;
    let result = pacer_admission::adoptions(home, write, |rows| {
        let run = || {
            for row in rows.iter() {
                let r = parse(&row.body)?;
                if r.installation_id != row.installation_id {
                    return Err(conflict());
                }
                history(&row.history)?;
            }
            action(rows)
        };
        match run() {
            Ok(t) => Ok(t),
            Err(e) => {
                error = Some(e);
                Err(pacer_admission::AdmissionError::Conflict)
            }
        }
    });
    result.map_err(|_| error.unwrap_or_else(conflict))
}
fn save(rows: &mut Vec<pacer_admission::AdoptionRow>, value: Record) -> Result<Record, CoreError> {
    if !value.valid() {
        return Err(conflict());
    }
    let index = rows
        .iter()
        .position(|r| r.installation_id == value.installation_id);
    let mut prior = Vec::new();
    if let Some(i) = index {
        let old = parse(&rows[i].body)?;
        prior = history(&rows[i].history)?;
        if old.transaction_id != value.transaction_id {
            if old.pending() {
                return Err(conflict());
            }
            prior.push(old);
        }
    }
    if prior.len() > 1024 {
        return Err(conflict());
    }
    let row = pacer_admission::AdoptionRow {
        installation_id: value.installation_id.clone(),
        body: serde_json::to_string(&value).map_err(|_| conflict())?,
        history: serde_json::to_string(&prior).map_err(|_| conflict())?,
    };
    if let Some(i) = index {
        rows[i] = row;
    } else {
        rows.push(row);
    }
    Ok(value)
}
pub fn list(home: &Path) -> Result<Vec<Record>, CoreError> {
    transaction(home, false, |rows| {
        rows.iter().map(|r| parse(&r.body)).collect()
    })
}
pub fn read(home: &Path, id: &str) -> Result<Option<Record>, CoreError> {
    record::assert_identifier(id)?;
    Ok(list(home)?.into_iter().find(|r| r.installation_id == id))
}
pub fn terminal(home: &Path, id: &str, tx: &str) -> Result<Record, CoreError> {
    transaction(home, false, |rows| {
        let row = rows
            .iter()
            .find(|r| r.installation_id == id)
            .ok_or_else(conflict)?;
        let current = parse(&row.body)?;
        let r = replay(row, &current, tx)?;
        if !matches!(r.phase.as_str(), "committed" | "restored") {
            return Err(conflict());
        }
        Ok(r)
    })
}
fn replay(
    row: &pacer_admission::AdoptionRow,
    current: &Record,
    tx: &str,
) -> Result<Record, CoreError> {
    if current.transaction_id == tx {
        return Ok(current.clone());
    }
    history(&row.history)?
        .into_iter()
        .find(|r| r.transaction_id == tx)
        .ok_or_else(conflict)
}
fn request(r: &Request) -> Result<(), CoreError> {
    if !identifier(&r.installation_id) || !identifier(&r.request_id) || r.expect_revision > MAX_SAFE
    {
        return Err(conflict());
    }
    Ok(())
}
pub fn replay_request(home: &Path, r: &Request, action: &str) -> Result<Option<Record>, CoreError> {
    request(r)?;
    transaction(home, false, |rows| {
        let Some(row) = rows
            .iter()
            .find(|row| row.installation_id == r.installation_id)
        else {
            return Ok(None);
        };
        let current = parse(&row.body)?;
        let Some(receipt) = current
            .receipts
            .iter()
            .find(|x| x.request_id == r.request_id)
        else {
            return Ok(None);
        };
        if receipt.action != action || receipt.expect_revision != r.expect_revision {
            return Err(conflict());
        }
        Ok(Some(replay(row, &current, &receipt.transaction_id)?))
    })
}
pub fn begin(home: &Path, r: &Request, authority: Authority) -> Result<Record, CoreError> {
    request(r)?;
    if !authority.valid()
        || authority.target.id != r.installation_id
        || Path::new(&authority.target.pacer_home)
            .canonicalize()
            .map_err(|_| conflict())?
            != home.canonicalize().map_err(|_| conflict())?
    {
        return Err(conflict());
    }
    let fingerprint = record::fingerprint(&[
        ("installationId", json!(authority.target.id)),
        (
            "oldServiceExecutable",
            json!(authority.old_service_executable),
        ),
        (
            "newServiceExecutable",
            json!(authority.new_service_executable),
        ),
        ("expectRevision", json!(r.expect_revision.to_string())),
    ]);
    transaction(home, true, |rows| {
        let old_row = rows
            .iter()
            .find(|row| row.installation_id == r.installation_id);
        let old = old_row.map(|r| parse(&r.body)).transpose()?;
        if let Some(receipt) = old
            .as_ref()
            .and_then(|o| o.receipts.iter().find(|x| x.request_id == r.request_id))
        {
            if receipt.action != "adopt"
                || receipt.fingerprint != fingerprint
                || receipt.expect_revision != r.expect_revision
            {
                return Err(conflict());
            }
            return replay(
                old_row.ok_or_else(conflict)?,
                old.as_ref().ok_or_else(conflict)?,
                &receipt.transaction_id,
            );
        }
        if rows
            .iter()
            .any(|r| parse(&r.body).is_ok_and(|r| r.pending()))
        {
            return Err(conflict());
        }
        let update = record::read(home, &r.installation_id)?;
        if update.revision != r.expect_revision
            || !matches!(
                update.phase,
                record::Phase::Idle
                    | record::Phase::Ready
                    | record::Phase::Complete
                    | record::Phase::Restored
                    | record::Phase::Error
            )
        {
            return Err(conflict());
        }
        let revision = update.revision.max(old.as_ref().map_or(0, |o| o.revision));
        if revision >= MAX_SAFE {
            return Err(conflict());
        }
        let tx = uuid::Uuid::new_v4().to_string();
        let mut receipts = old.map_or(Vec::new(), |o| o.receipts);
        receipts.push(Receipt {
            request_id: r.request_id.clone(),
            action: "adopt".into(),
            fingerprint,
            transaction_id: tx.clone(),
            expect_revision: r.expect_revision,
        });
        save(
            rows,
            Record {
                schema: 1,
                installation_id: r.installation_id.clone(),
                revision: revision + 1,
                transaction_id: tx,
                phase: "waiting".into(),
                authority,
                resulting_installation_id: None,
                blockers: vec![],
                error: None,
                receipts,
            },
        )
    })
}
pub fn cancel(home: &Path, r: &Request) -> Result<Record, CoreError> {
    request(r)?;
    let fingerprint =
        record::fingerprint(&[("expectRevision", json!(r.expect_revision.to_string()))]);
    transaction(home, true, |rows| {
        let row = rows
            .iter()
            .find(|row| row.installation_id == r.installation_id)
            .ok_or_else(conflict)?;
        let mut value = parse(&row.body)?;
        if let Some(receipt) = value.receipts.iter().find(|x| x.request_id == r.request_id) {
            if receipt.action != "adoptCancel"
                || receipt.fingerprint != fingerprint
                || receipt.expect_revision != r.expect_revision
            {
                return Err(conflict());
            }
            return replay(row, &value, &receipt.transaction_id);
        }
        if value.revision != r.expect_revision
            || value.phase != "waiting"
            || value.revision >= MAX_SAFE
        {
            return Err(conflict());
        }
        value.revision += 1;
        value.phase = "cancelled".into();
        value.blockers.clear();
        value.receipts.push(Receipt {
            request_id: r.request_id.clone(),
            action: "adoptCancel".into(),
            fingerprint,
            transaction_id: value.transaction_id.clone(),
            expect_revision: r.expect_revision,
        });
        save(rows, value)
    })
}
pub fn change(
    home: &Path,
    previous: &Record,
    phase: &str,
    patch: Value,
) -> Result<Record, CoreError> {
    transaction(home, true, |rows| {
        let row = rows
            .iter()
            .find(|r| r.installation_id == previous.installation_id)
            .ok_or_else(conflict)?;
        let mut v = parse(&row.body)?;
        let allowed: &[&str] = match v.phase.as_str() {
            "waiting" => &["reserved", "cancelled"],
            "reserved" => &[
                "installing",
                "verifying",
                "restored",
                "cancelled",
                "recovery-failed",
            ],
            "installing" => &["verifying", "restored", "recovery-failed"],
            "verifying" => &["committed", "restored", "recovery-failed"],
            "recovery-failed" => &["verifying", "committed", "restored"],
            _ => &[],
        };
        if v.revision != previous.revision
            || !v.pending()
            || v.revision >= MAX_SAFE
            || (phase != v.phase && !allowed.contains(&phase))
        {
            return Err(conflict());
        }
        if let Some(x) = patch.get("blockers") {
            v.blockers = serde_json::from_value(x.clone()).map_err(|_| conflict())?;
        }
        if let Some(x) = patch.get("error") {
            v.error = if x.is_null() { None } else { Some(x.clone()) };
        }
        if let Some(x) = patch.get("resultingInstallationId") {
            v.resulting_installation_id =
                serde_json::from_value(x.clone()).map_err(|_| conflict())?;
        }
        v.phase = phase.into();
        v.revision += 1;
        save(rows, v)
    })
}
