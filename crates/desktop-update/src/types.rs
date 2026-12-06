use pacer_foundation::api::error::{Code, CoreError};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq)]
pub struct UpdateRecord(pub Value);

impl UpdateRecord {
    pub fn as_value(&self) -> &Value {
        &self.0
    }
    pub fn into_value(self) -> Value {
        self.0
    }
    pub fn installation_id(&self) -> Option<&str> {
        self.0.get("installationId").and_then(Value::as_str)
    }
    pub fn revision(&self) -> Option<u64> {
        self.0.get("revision").and_then(Value::as_u64)
    }
}

fn invalid(msg: &str) -> CoreError {
    CoreError::new(Code::InvalidInput, msg)
}

fn invalid_state() -> CoreError {
    CoreError::new(Code::InvalidInput, "Invalid desktop update state")
        .hint("Keep the state for diagnosis; do not reset a pending update.")
}

fn is_identifier(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 128 {
        return false;
    }
    let first = bytes[0];
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

pub fn assert_identifier(value: &str) -> Result<(), CoreError> {
    if !is_identifier(value) {
        return Err(invalid("Invalid desktop update identifier"));
    }
    Ok(())
}

fn is_safe_integer_u64(v: &Value) -> Option<u64> {
    let n = v.as_u64()?;
    if n > 9_007_199_254_740_991 {
        return None;
    }
    Some(n)
}

fn is_version(s: &str) -> bool {
    // Matches the repo's version shape loosely: semver-like "X.Y.Z" with optional prerelease/build.
    // Keep it permissive but non-empty and no spaces.
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.iter().any(|b| b.is_ascii_whitespace()) {
        return false;
    }
    // Must start with digit and contain at least two dots for X.Y.Z
    let mut parts = s.split('.');
    let Some(a) = parts.next() else { return false };
    let Some(b) = parts.next() else { return false };
    let Some(c) = parts.next() else { return false };
    if a.is_empty() || b.is_empty() || c.is_empty() {
        return false;
    }
    let a_ok = a.bytes().all(|x| x.is_ascii_digit());
    let b_ok = b.bytes().all(|x| x.is_ascii_digit());
    // c may have prerelease suffix
    let c_num: String = c.chars().take_while(|x| x.is_ascii_digit()).collect();
    a_ok && b_ok && !c_num.is_empty()
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn phase_valid(p: &str) -> bool {
    matches!(
        p,
        "idle"
            | "checking"
            | "downloading"
            | "ready"
            | "waiting"
            | "reserved"
            | "installing"
            | "verifying"
            | "complete"
            | "rolling-back"
            | "restored"
            | "error"
            | "recovery-failed"
    )
}

fn validate_candidate(v: &Value) -> bool {
    let Some(o) = v.as_object() else { return false };
    let Some(version) = o.get("version").and_then(Value::as_str) else {
        return false;
    };
    let Some(arch) = o.get("arch").and_then(Value::as_str) else {
        return false;
    };
    let Some(sha256) = o.get("sha256").and_then(Value::as_str) else {
        return false;
    };
    let Some(signature) = o.get("signature").and_then(Value::as_str) else {
        return false;
    };
    let Some(url) = o.get("url").and_then(Value::as_str) else {
        return false;
    };
    let Some(protocol_majors) = o.get("protocolMajors").and_then(Value::as_array) else {
        return false;
    };
    let Some(rollback_compatible) = o.get("rollbackCompatible").and_then(Value::as_bool) else {
        return false;
    };
    let Some(_notes) = o.get("notes").and_then(Value::as_str) else {
        return false;
    };
    let _ = rollback_compatible;
    if !is_version(version) {
        return false;
    }
    if arch != "aarch64" && arch != "x86_64" {
        return false;
    }
    if !is_sha256(sha256) {
        return false;
    }
    if signature.is_empty() {
        return false;
    }
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return false;
    }
    if protocol_majors.is_empty() {
        return false;
    }
    if !protocol_majors
        .iter()
        .all(|n| is_safe_integer_u64(n).is_some())
    {
        return false;
    }
    true
}

fn validate_receipt(v: &Value) -> bool {
    let Some(o) = v.as_object() else { return false };
    let Some(request_id) = o.get("requestId").and_then(Value::as_str) else {
        return false;
    };
    let Some(action) = o.get("action").and_then(Value::as_str) else {
        return false;
    };
    let Some(fingerprint) = o.get("fingerprint").and_then(Value::as_str) else {
        return false;
    };
    let tx = o.get("transactionId");
    if !is_identifier(request_id) {
        return false;
    }
    if !matches!(
        action,
        "check" | "download" | "restart" | "cancel" | "configure" | "adopt"
    ) {
        return false;
    }
    if !is_sha256(fingerprint) {
        return false;
    }
    match tx {
        Some(Value::Null) => true,
        Some(Value::String(s)) => is_identifier(s),
        _ => false,
    }
}

fn validate_blocker(v: &Value) -> bool {
    let Some(o) = v.as_object() else { return false };
    let Some(kind) = o.get("kind").and_then(Value::as_str) else {
        return false;
    };
    let Some(id) = o.get("id").and_then(Value::as_str) else {
        return false;
    };
    let Some(_label) = o.get("label").and_then(Value::as_str) else {
        return false;
    };
    matches!(kind, "task" | "session" | "launch" | "operation") && !id.is_empty()
}

pub fn parse_update_record(value: &Value) -> Result<UpdateRecord, String> {
    validate_update_record(value).map_err(|e| e.message)
}

fn validate_update_record(value: &Value) -> Result<UpdateRecord, CoreError> {
    let Some(o) = value.as_object() else {
        return Err(invalid_state());
    };
    if o.get("schema").and_then(Value::as_u64) != Some(1) {
        return Err(invalid_state());
    }
    let Some(installation_id) = o.get("installationId").and_then(Value::as_str) else {
        return Err(invalid_state());
    };
    if !is_identifier(installation_id) {
        return Err(invalid_state());
    }
    let Some(revision) = o.get("revision").and_then(Value::as_u64) else {
        return Err(invalid_state());
    };
    if revision > 9_007_199_254_740_991 {
        return Err(invalid_state());
    }
    let Some(phase) = o.get("phase").and_then(Value::as_str) else {
        return Err(invalid_state());
    };
    if !phase_valid(phase) {
        return Err(invalid_state());
    }

    // candidate
    match o.get("candidate") {
        Some(Value::Null) => {}
        Some(v) if validate_candidate(v) => {}
        _ => return Err(invalid_state()),
    }
    // transactionId/requestId/requestedBy/requesterBootId
    for key in [
        "transactionId",
        "requestId",
        "requestedBy",
        "requesterBootId",
    ] {
        match o.get(key) {
            Some(Value::Null) => {}
            Some(Value::String(s)) if is_identifier(s) => {}
            _ => return Err(invalid_state()),
        }
    }
    // autoDownload
    if o.get("autoDownload").and_then(Value::as_bool).is_none() {
        return Err(invalid_state());
    }
    // checkedAt
    match o.get("checkedAt") {
        Some(Value::Null) => {}
        Some(Value::Number(n)) => {
            let Some(f) = n.as_f64() else {
                return Err(invalid_state());
            };
            if !f.is_finite() || f < 0.0 {
                return Err(invalid_state());
            }
        }
        _ => return Err(invalid_state()),
    }
    // blockers
    let Some(blockers) = o.get("blockers").and_then(Value::as_array) else {
        return Err(invalid_state());
    };
    if !blockers.iter().all(validate_blocker) {
        return Err(invalid_state());
    }
    // downloadedBytes / totalBytes
    let Some(downloaded) = o
        .get("downloadedBytes")
        .and_then(|v| is_safe_integer_u64(v))
    else {
        return Err(invalid_state());
    };
    let total = match o.get("totalBytes") {
        Some(Value::Null) => None,
        Some(v) => Some(is_safe_integer_u64(v).ok_or_else(invalid_state)?),
        None => return Err(invalid_state()),
    };
    if let Some(t) = total {
        if downloaded > t {
            return Err(invalid_state());
        }
    }
    // failedVersion
    match o.get("failedVersion") {
        Some(Value::Null) => {}
        Some(Value::String(s)) if is_version(s) => {}
        _ => return Err(invalid_state()),
    }
    // error
    match o.get("error") {
        Some(Value::Null) => {}
        Some(Value::Object(e)) => {
            let Some(code) = e.get("code").and_then(Value::as_str) else {
                return Err(invalid_state());
            };
            if code.is_empty() {
                return Err(invalid_state());
            }
            if e.get("message").and_then(Value::as_str).is_none() {
                return Err(invalid_state());
            }
            if let Some(h) = e.get("hint") {
                if !h.is_string() {
                    return Err(invalid_state());
                }
            }
        }
        _ => return Err(invalid_state()),
    }
    // requestHistory
    let Some(history) = o.get("requestHistory").and_then(Value::as_array) else {
        return Err(invalid_state());
    };
    if !history.iter().all(validate_receipt) {
        return Err(invalid_state());
    }

    // superRefine
    let has_candidate = !matches!(o.get("candidate"), Some(Value::Null));
    let candidate_complete = has_candidate
        && total.is_some()
        && total.unwrap_or(0) > 0
        && downloaded == total.unwrap_or(0);

    let requires_restart_authority = matches!(
        phase,
        "waiting" | "reserved" | "installing" | "verifying" | "rolling-back"
    );
    if (phase == "ready" || requires_restart_authority) && !candidate_complete {
        return Err(invalid_state());
    }
    if requires_restart_authority {
        let tx = o.get("transactionId").and_then(Value::as_str);
        let req_id = o.get("requestId").and_then(Value::as_str);
        let requested_by = o.get("requestedBy").and_then(Value::as_str);
        let requester_boot = o.get("requesterBootId").and_then(Value::as_str);
        let (Some(tx), Some(req_id), Some(requested_by), Some(_requester_boot)) =
            (tx, req_id, requested_by, requester_boot)
        else {
            return Err(invalid_state());
        };
        let receipt = history
            .iter()
            .find(|r| r.get("requestId").and_then(Value::as_str) == Some(req_id));
        let Some(receipt) = receipt else {
            return Err(invalid_state());
        };
        if receipt.get("action").and_then(Value::as_str) != Some("restart") {
            return Err(invalid_state());
        }
        if receipt.get("transactionId").and_then(Value::as_str) != Some(tx) {
            return Err(invalid_state());
        }
        if let Some(candidate) = o.get("candidate").and_then(Value::as_object) {
            let Some(version) = candidate.get("version").and_then(Value::as_str) else {
                return Err(invalid_state());
            };
            let fp =
                request_fingerprint_str_map(&[("version", version), ("clientId", requested_by)]);
            if receipt.get("fingerprint").and_then(Value::as_str) != Some(fp.as_str()) {
                return Err(invalid_state());
            }
        }
    }

    // duplicate request receipt
    let mut ids = std::collections::HashSet::new();
    for r in history {
        let Some(id) = r.get("requestId").and_then(Value::as_str) else {
            return Err(invalid_state());
        };
        if !ids.insert(id.to_string()) {
            return Err(invalid_state());
        }
    }

    Ok(UpdateRecord(value.clone()))
}

pub fn request_fingerprint(request: &Value) -> String {
    // The slice gives (request: &serde_json::Value) -> String.
    // TS takes Record<string, string|boolean> and builds sorted canonical JSON.
    // We accept an object and canonicalize it.
    let Some(obj) = request.as_object() else {
        // fallback: hash JSON of value
        let canonical = serde_json::to_string(request).unwrap_or_else(|_| "null".to_string());
        return sha256_hex(canonical.as_bytes());
    };
    let mut keys: Vec<&String> = obj.keys().collect();
    keys.sort();
    let pairs: Vec<Value> = keys
        .into_iter()
        .map(|k| {
            Value::Array(vec![
                Value::String(k.clone()),
                obj.get(k).cloned().unwrap_or(Value::Null),
            ])
        })
        .collect();
    let canonical =
        serde_json::to_string(&Value::Array(pairs)).unwrap_or_else(|_| "[]".to_string());
    sha256_hex(canonical.as_bytes())
}

fn request_fingerprint_str_map(pairs: &[(&str, &str)]) -> String {
    let mut keys: Vec<(&str, &str)> = pairs.to_vec();
    keys.sort_by(|a, b| a.0.cmp(b.0));
    let arr: Vec<Value> = keys
        .into_iter()
        .map(|(k, v)| {
            Value::Array(vec![
                Value::String(k.to_string()),
                Value::String(v.to_string()),
            ])
        })
        .collect();
    let canonical = serde_json::to_string(&Value::Array(arr)).unwrap_or_else(|_| "[]".to_string());
    sha256_hex(canonical.as_bytes())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let out = hasher.finalize();
    let mut s = String::with_capacity(64);
    for b in out {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
    }
    s
}

pub fn initial_record(installation_id: &str) -> UpdateRecord {
    UpdateRecord(serde_json::json!({
        "schema": 1,
        "installationId": installation_id,
        "revision": 0,
        "phase": "idle",
        "candidate": null,
        "transactionId": null,
        "requestId": null,
        "requestedBy": null,
        "requesterBootId": null,
        "autoDownload": true,
        "checkedAt": null,
        "blockers": [],
        "downloadedBytes": 0,
        "totalBytes": null,
        "failedVersion": null,
        "error": null,
        "requestHistory": []
    }))
}
