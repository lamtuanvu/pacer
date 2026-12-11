//! Pure rules of the update record (`src/update/desktop/policy.ts`): request replay and
//! receipts, the restart request and its cancellation, stale candidates and the public status.
use crate::record::{
    Action, Phase, Receipt, UpdateRecord, assert_identifier, conflict, fingerprint,
};
use crate::validate::MAX_SAFE;
use pacer_desktop_native::adapter::{Installation, Ownership};
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Value, json};

/// One public request: the installation, a caller-chosen request id and the revision it saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub installation_id: String,
    pub request_id: String,
    pub expect_revision: u64,
}

/// Seconds between scheduled checks (`UPDATE_CACHE_S`).
pub const CHECK_INTERVAL_S: f64 = 86_400.0;

/// `checkDue`: never checked, a clock that went back, or a day since the last check.
pub fn check_due(checked_at: Option<f64>, now: f64) -> bool {
    checked_at.is_none_or(|at| now < at || now - at >= CHECK_INTERVAL_S)
}

pub fn version_cmp(a: &str, b: &str) -> i32 {
    pacer_update::compare_versions(a, b)
}

/// `replayRequest`: the receipt of an earlier identical request, checked before the revision
/// (a retried request normally carries its old revision). A reused id with other input is a
/// conflict; a new request must name the current revision.
pub fn replay(
    record: &UpdateRecord,
    request: &Request,
    action: Action,
    parameters: &[(&str, Value)],
) -> Result<Option<Receipt>, CoreError> {
    assert_identifier(&request.installation_id)?;
    assert_identifier(&request.request_id)?;
    if request.expect_revision > MAX_SAFE {
        return Err(CoreError::new(
            Code::InvalidInput,
            "Invalid desktop update revision",
        ));
    }
    if record.installation_id != request.installation_id {
        return Err(conflict("Desktop update conflict: installation changed"));
    }
    if let Some(receipt) = record
        .request_history
        .iter()
        .find(|r| r.request_id == request.request_id)
    {
        if receipt.action != action || receipt.fingerprint != fingerprint(parameters) {
            return Err(conflict(
                "Desktop update conflict: request ID was already used for different input",
            ));
        }
        return Ok(Some(receipt.clone()));
    }
    if record.revision != request.expect_revision {
        return Err(conflict("Desktop update conflict: revision changed")
            .hint("Read the current status and retry."));
    }
    Ok(None)
}

/// `rememberRequest`: appends the receipt (bound to the record's transaction) before the write.
pub fn remember(
    record: UpdateRecord,
    request: &Request,
    action: Action,
    parameters: &[(&str, Value)],
) -> Result<UpdateRecord, CoreError> {
    if replay(&record, request, action, parameters)?.is_some() {
        return Ok(record);
    }
    let mut next = record;
    next.request_history.push(Receipt {
        request_id: request.request_id.clone(),
        action,
        fingerprint: fingerprint(parameters),
        transaction_id: next.transaction_id.clone(),
    });
    Ok(next)
}

/// `requestRestart`: moves a fully downloaded `ready` record of exactly `version` to `waiting`
/// with a fresh transaction, bound to the requesting desktop client and this boot. A replayed
/// request returns the record unchanged while its permission still holds.
pub fn request_restart(
    record: &UpdateRecord,
    request: &Request,
    version: &str,
    client_id: &str,
    boot_id: &str,
) -> Result<UpdateRecord, CoreError> {
    assert_identifier(client_id)?;
    assert_identifier(boot_id)?;
    let parameters = [
        ("version", Value::String(version.into())),
        ("clientId", Value::String(client_id.into())),
    ];
    if let Some(receipt) = replay(record, request, Action::Restart, &parameters)? {
        if record.transaction_id != receipt.transaction_id
            || record.request_id.as_deref() != Some(request.request_id.as_str())
            || record.requester_boot_id.as_deref() != Some(boot_id)
            || record.requested_by.as_deref() != Some(client_id)
        {
            return Err(
                conflict("Desktop update conflict: restart permission expired")
                    .hint("Use a new request ID after reviewing the current candidate."),
            );
        }
        return Ok(record.clone());
    }
    if record.phase != Phase::Ready
        || record.candidate.as_ref().map(|c| c.version.as_str()) != Some(version)
        || !record.downloaded()
    {
        return Err(
            conflict("Desktop update conflict: the approved candidate is not ready")
                .hint("Read the current status before requesting restart."),
        );
    }
    let mut waiting = record.clone();
    waiting.phase = Phase::Waiting;
    waiting.transaction_id = Some(uuid::Uuid::new_v4().to_string());
    waiting.request_id = Some(request.request_id.clone());
    waiting.requested_by = Some(client_id.into());
    waiting.requester_boot_id = Some(boot_id.into());
    waiting.error = None;
    remember(waiting, request, Action::Restart, &parameters)
}

/// `cancelRestart`: `waiting` back to `ready`; only before the reservation.
pub fn cancel_restart(record: &UpdateRecord) -> Result<UpdateRecord, CoreError> {
    if record.phase == Phase::Ready && record.request_id.is_none() {
        return Ok(record.clone());
    }
    if record.phase != Phase::Waiting {
        return Err(
            conflict("Desktop update conflict: cancellation is unavailable")
                .hint("Installation cannot be cancelled after reservation."),
        );
    }
    let mut next = record.clone();
    next.phase = Phase::Ready;
    next.request_id = None;
    next.requested_by = None;
    next.requester_boot_id = None;
    next.blockers.clear();
    Ok(next)
}

/// Phases whose candidate is still owned by their own work (`CANDIDATE_IN_USE`).
fn candidate_in_use(phase: Phase) -> bool {
    !matches!(
        phase,
        Phase::Idle | Phase::Ready | Phase::Error | Phase::Restored
    )
}

/// `reconcileStaleCandidate`: a candidate no newer than the installed version was installed by
/// another path; it and its error are cleared. `None` when nothing changes.
pub fn reconcile_stale_candidate(
    installation: &Installation,
    record: &UpdateRecord,
) -> Option<UpdateRecord> {
    let candidate = record.candidate.as_ref()?;
    if version_cmp(&candidate.version, &installation.version) > 0
        || candidate_in_use(record.phase)
        // A transaction id still names a reservation that reconciliation must release first.
        || record.transaction_id.is_some()
    {
        return None;
    }
    let mut next = record.clone();
    next.phase = Phase::Idle;
    next.candidate = None;
    next.error = None;
    next.checked_at = None;
    next.downloaded_bytes = 0;
    next.total_bytes = None;
    Some(next)
}

fn ownership(o: Ownership) -> &'static str {
    match o {
        Ownership::Managed => "managed",
        Ownership::Attached => "attached",
    }
}

/// `updateStatus`: the public status of a record. It never includes the request history,
/// the requester or the candidate's private fields.
pub fn status(installation: &Installation, record: &UpdateRecord) -> Result<Value, CoreError> {
    if installation.id != record.installation_id {
        return Err(conflict("Desktop update conflict: installation changed"));
    }
    let masked = reconcile_stale_candidate(installation, record);
    let value = masked.as_ref().unwrap_or(record);
    let mut actions: Vec<&str> = Vec::new();
    match value.phase {
        Phase::Idle | Phase::Complete => {
            actions.push("check");
            if value
                .candidate
                .as_ref()
                .is_some_and(|c| c.version != installation.version)
            {
                actions.push("download");
            }
        }
        Phase::Ready => {
            actions.push("check");
            if value.downloaded() {
                actions.push("restart");
            }
        }
        Phase::Checking | Phase::Downloading | Phase::Waiting => actions.push("cancel"),
        Phase::Error | Phase::Restored => {
            actions.extend(["check", "retry"]);
            if value.candidate.is_some() {
                actions.push("download");
            }
        }
        _ => {}
    }
    if !value.phase.open_transaction() {
        actions.push("configure");
    }
    if installation.ownership == Ownership::Attached
        && matches!(
            value.phase,
            Phase::Idle | Phase::Ready | Phase::Complete | Phase::Error | Phase::Restored
        )
    {
        actions.push("adopt");
    }
    let error = value.error.as_ref().map(|e| {
        let mut error = json!({"code": e.code, "message": e.message});
        if let Some(hint) = &e.hint {
            error["hint"] = json!(hint);
        }
        error
    });
    let checked_at = value.checked_at.map_or(Value::Null, |n| {
        serde_json::to_value(JsNumber(n)).unwrap_or(Value::Null)
    });
    Ok(json!({
        "installationId": value.installation_id,
        "revision": value.revision,
        "phase": value.phase.name(),
        "transactionId": value.transaction_id,
        "autoDownload": value.auto_download,
        "checkedAt": checked_at,
        "blockers": value.blockers,
        "downloadedBytes": value.downloaded_bytes,
        "totalBytes": value.total_bytes,
        "error": error,
        "current": installation.version,
        "target": value.candidate.as_ref().map(|c| c.version.clone()),
        "releaseNotes": value.candidate.as_ref().map(|c| c.notes.clone()),
        "ownership": ownership(installation.ownership),
        "actions": actions,
    }))
}

/// A number as `JSON.stringify` writes it.
struct JsNumber(f64);
impl serde::Serialize for JsNumber {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if self.0.fract() == 0.0 && self.0.abs() < 9.0e15 {
            s.serialize_i64(self.0 as i64)
        } else {
            s.serialize_f64(self.0)
        }
    }
}

#[cfg(test)]
#[path = "tests/policy.rs"]
mod tests;
