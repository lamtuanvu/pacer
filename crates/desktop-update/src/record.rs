//! The desktop update record: `$PACER_HOME/desktop-updates/<installation>.json`
//! (`src/update/desktop/{types,store}.ts`). The desktop helper reads it
//! (`ota/wire.rs` `UpdateRecord`), so the shape, key order and validation are TypeScript's.
//!
//! Writes are compare-and-swap on `revision` inside the desktop coordinator transaction
//! (`admission.sqlite`, the same lock every admission writer takes): the next revision goes to a
//! fresh `0600` temp file that is fsynced, renamed over the record, and the directory is
//! fsynced. A crash leaves either the old or the new record, never a torn one. The request
//! history is append-only: a write that drops or changes a receipt is a conflict.
use crate::validate::{MAX_SAFE, hash, identifier, version};
use pacer_desktop_native::adapter::{Arch, Candidate};
use pacer_foundation::api::{Code, CoreError};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    Idle,
    Checking,
    Downloading,
    Ready,
    Waiting,
    Reserved,
    Installing,
    Verifying,
    Complete,
    RollingBack,
    Restored,
    Error,
    RecoveryFailed,
}

impl Phase {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "idle" => Self::Idle,
            "checking" => Self::Checking,
            "downloading" => Self::Downloading,
            "ready" => Self::Ready,
            "waiting" => Self::Waiting,
            "reserved" => Self::Reserved,
            "installing" => Self::Installing,
            "verifying" => Self::Verifying,
            "complete" => Self::Complete,
            "rolling-back" => Self::RollingBack,
            "restored" => Self::Restored,
            "error" => Self::Error,
            "recovery-failed" => Self::RecoveryFailed,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Checking => "checking",
            Self::Downloading => "downloading",
            Self::Ready => "ready",
            Self::Waiting => "waiting",
            Self::Reserved => "reserved",
            Self::Installing => "installing",
            Self::Verifying => "verifying",
            Self::Complete => "complete",
            Self::RollingBack => "rolling-back",
            Self::Restored => "restored",
            Self::Error => "error",
            Self::RecoveryFailed => "recovery-failed",
        }
    }

    /// Phases that keep the restart authority of the request that started them.
    pub fn requires_restart_authority(self) -> bool {
        matches!(
            self,
            Self::Waiting | Self::Reserved | Self::Installing | Self::Verifying | Self::RollingBack
        )
    }

    /// A transaction that may still roll back or still holds the reservation
    /// (`OPEN_TRANSACTION_PHASES`); also the phases reconciliation hands to recovery.
    pub fn open_transaction(self) -> bool {
        matches!(
            self,
            Self::Reserved
                | Self::Installing
                | Self::Verifying
                | Self::RollingBack
                | Self::RecoveryFailed
        )
    }

    /// `pendingPhase` in `service.ts`: a restart in flight or an open transaction.
    pub fn pending(self) -> bool {
        self == Self::Waiting || self.open_transaction()
    }

    pub fn network(self) -> bool {
        matches!(self, Self::Checking | Self::Downloading)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Check,
    Download,
    Restart,
    Cancel,
    Configure,
    Adopt,
}

impl Action {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "check" => Self::Check,
            "download" => Self::Download,
            "restart" => Self::Restart,
            "cancel" => Self::Cancel,
            "configure" => Self::Configure,
            "adopt" => Self::Adopt,
            _ => return None,
        })
    }
}

/// One idempotency receipt. Private: never part of the public status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub request_id: String,
    pub action: Action,
    pub fingerprint: String,
    pub transaction_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BlockerKind {
    Task,
    Session,
    Launch,
    Operation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Blocker {
    pub kind: BlockerKind,
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RecordError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl RecordError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            hint: None,
        }
    }
}

/// The persisted record, in TypeScript's key order.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRecord {
    pub schema: u8,
    pub installation_id: String,
    pub revision: u64,
    pub phase: Phase,
    #[serde(serialize_with = "candidate_value")]
    pub candidate: Option<Candidate>,
    pub transaction_id: Option<String>,
    pub request_id: Option<String>,
    pub requested_by: Option<String>,
    pub requester_boot_id: Option<String>,
    pub auto_download: bool,
    #[serde(serialize_with = "js_number")]
    pub checked_at: Option<f64>,
    pub blockers: Vec<Blocker>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub failed_version: Option<String>,
    pub error: Option<RecordError>,
    pub request_history: Vec<Receipt>,
}

/// `JSON.stringify` of a number: integers without a fraction.
#[allow(clippy::ref_option)]
fn js_number<S: Serializer>(value: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(v) if v.fract() == 0.0 && v.abs() < 9.0e15 => s.serialize_i64(*v as i64),
        Some(v) => s.serialize_f64(*v),
        None => s.serialize_none(),
    }
}

/// The candidate in the record's key order (the zod schema's order, as TypeScript writes it).
#[allow(clippy::ref_option)]
fn candidate_value<S: Serializer>(value: &Option<Candidate>, s: S) -> Result<S::Ok, S::Error> {
    value.serialize(s)
}

impl UpdateRecord {
    /// `initialRecord`.
    pub fn initial(installation_id: &str) -> Self {
        Self {
            schema: 1,
            installation_id: installation_id.into(),
            revision: 0,
            phase: Phase::Idle,
            candidate: None,
            transaction_id: None,
            request_id: None,
            requested_by: None,
            requester_boot_id: None,
            auto_download: true,
            checked_at: None,
            blockers: Vec::new(),
            downloaded_bytes: 0,
            total_bytes: None,
            failed_version: None,
            error: None,
            request_history: Vec::new(),
        }
    }

    /// A complete download of the current candidate.
    pub fn downloaded(&self) -> bool {
        self.candidate.is_some()
            && self
                .total_bytes
                .is_some_and(|t| t > 0 && t == self.downloaded_bytes)
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

pub fn invalid_identifier() -> CoreError {
    CoreError::new(Code::InvalidInput, "Invalid desktop update identifier")
}

pub fn conflict(message: &str) -> CoreError {
    CoreError::new(Code::Conflict, message)
}

fn invalid_state() -> CoreError {
    CoreError::new(Code::InvalidInput, "Invalid desktop update state")
        .hint("Keep the state for diagnosis; do not reset a pending update.")
}

fn boundary() -> CoreError {
    CoreError::new(Code::NotAllowed, "Cannot access desktop update state")
        .hint("Check the service home's ownership and permissions; retain pending recovery state.")
}

pub fn assert_identifier(value: &str) -> Result<(), CoreError> {
    if identifier(value) {
        Ok(())
    } else {
        Err(invalid_identifier())
    }
}

/// `requestFingerprint`: SHA-256 of `JSON.stringify` of the parameters as sorted
/// `[key, value]` pairs (sorted by UTF-16 units, as JavaScript and the helper sort them).
pub fn fingerprint(parameters: &[(&str, Value)]) -> String {
    use sha2::{Digest, Sha256};
    let mut pairs: Vec<(&str, &Value)> = parameters.iter().map(|(k, v)| (*k, v)).collect();
    pairs.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
    let canonical = serde_json::to_vec(&pairs).unwrap_or_default();
    format!("{:x}", Sha256::digest(canonical))
}

/// The restart receipt's fingerprint.
pub fn restart_fingerprint(version: &str, client_id: &str) -> String {
    fingerprint(&[
        ("version", Value::String(version.into())),
        ("clientId", Value::String(client_id.into())),
    ])
}

fn int(value: &Value) -> Option<u64> {
    let n = value.as_f64()?;
    (n.fract() == 0.0 && (0.0..=MAX_SAFE as f64).contains(&n)).then_some(n as u64)
}

fn opt<T>(value: &Value, parse: impl Fn(&Value) -> Option<T>) -> Option<Option<T>> {
    if value.is_null() {
        Some(None)
    } else {
        parse(value).map(Some)
    }
}

fn id_value(value: &Value) -> Option<String> {
    value.as_str().filter(|s| identifier(s)).map(str::to_owned)
}

/// The record candidate (`candidateSchema`): unknown keys are ignored, known ones must be valid.
pub fn parse_candidate(value: &Value) -> Option<Candidate> {
    let o = value.as_object()?;
    let text = |k: &str| o.get(k)?.as_str().map(str::to_owned);
    let arch = match o.get("arch")?.as_str()? {
        "aarch64" => Arch::Aarch64,
        "x86_64" => Arch::X86_64,
        _ => return None,
    };
    let majors = o
        .get("protocolMajors")?
        .as_array()?
        .iter()
        .map(int)
        .collect::<Option<Vec<u64>>>()?;
    let candidate = Candidate {
        version: text("version").filter(|v| version(v))?,
        arch,
        sha256: text("sha256").filter(|h| hash(h))?,
        signature: text("signature").filter(|s| !s.is_empty())?,
        url: text("url").filter(|u| url::Url::parse(u).is_ok())?,
        protocol_majors: majors,
        rollback_compatible: o.get("rollbackCompatible")?.as_bool()?,
        notes: text("notes")?,
    };
    (!candidate.protocol_majors.is_empty()).then_some(candidate)
}

fn parse_blocker(value: &Value) -> Option<Blocker> {
    let o = value.as_object()?;
    let kind = match o.get("kind")?.as_str()? {
        "task" => BlockerKind::Task,
        "session" => BlockerKind::Session,
        "launch" => BlockerKind::Launch,
        "operation" => BlockerKind::Operation,
        _ => return None,
    };
    let id = o.get("id")?.as_str().filter(|s| !s.is_empty())?.to_owned();
    let label = o.get("label")?.as_str()?.to_owned();
    Some(Blocker { kind, id, label })
}

fn parse_error(value: &Value) -> Option<RecordError> {
    let o = value.as_object()?;
    let hint = match o.get("hint") {
        None => None,
        Some(h) => Some(h.as_str()?.to_owned()),
    };
    Some(RecordError {
        code: o
            .get("code")?
            .as_str()
            .filter(|s| !s.is_empty())?
            .to_owned(),
        message: o.get("message")?.as_str()?.to_owned(),
        hint,
    })
}

fn parse_receipt(value: &Value) -> Option<Receipt> {
    let o = value.as_object()?;
    Some(Receipt {
        request_id: id_value(o.get("requestId")?)?,
        action: Action::parse(o.get("action")?.as_str()?)?,
        fingerprint: o
            .get("fingerprint")?
            .as_str()
            .filter(|h| hash(h))?
            .to_owned(),
        transaction_id: opt(o.get("transactionId")?, id_value)?,
    })
}

/// `parseUpdateRecord`: additive keys are ignored; an invalid known field or an unsupported
/// schema fails closed.
pub fn parse_record(value: &Value) -> Result<UpdateRecord, CoreError> {
    parse_fields(value).filter(valid).ok_or_else(invalid_state)
}

fn parse_fields(value: &Value) -> Option<UpdateRecord> {
    let o: &Map<String, Value> = value.as_object()?;
    let get = |k: &str| o.get(k);
    if get("schema")?.as_f64()? != 1.0 {
        return None;
    }
    let checked_at = opt(get("checkedAt")?, |v| {
        v.as_f64().filter(|n| n.is_finite() && *n >= 0.0)
    })?;
    Some(UpdateRecord {
        schema: 1,
        installation_id: id_value(get("installationId")?)?,
        revision: int(get("revision")?)?,
        phase: Phase::parse(get("phase")?.as_str()?)?,
        candidate: opt(get("candidate")?, parse_candidate)?,
        transaction_id: opt(get("transactionId")?, id_value)?,
        request_id: opt(get("requestId")?, id_value)?,
        requested_by: opt(get("requestedBy")?, id_value)?,
        requester_boot_id: opt(get("requesterBootId")?, id_value)?,
        auto_download: get("autoDownload")?.as_bool()?,
        checked_at,
        blockers: get("blockers")?
            .as_array()?
            .iter()
            .map(parse_blocker)
            .collect::<Option<_>>()?,
        downloaded_bytes: int(get("downloadedBytes")?)?,
        total_bytes: opt(get("totalBytes")?, int)?,
        failed_version: opt(get("failedVersion")?, |v| {
            v.as_str().filter(|s| version(s)).map(str::to_owned)
        })?,
        error: opt(get("error")?, parse_error)?,
        request_history: get("requestHistory")?
            .as_array()?
            .iter()
            .map(parse_receipt)
            .collect::<Option<_>>()?,
    })
}

/// The `superRefine` rules of `recordSchema`.
fn valid(record: &UpdateRecord) -> bool {
    if record
        .total_bytes
        .is_some_and(|t| record.downloaded_bytes > t)
    {
        return false;
    }
    let authority = record.phase.requires_restart_authority();
    if (record.phase == Phase::Ready || authority) && !record.downloaded() {
        return false;
    }
    if authority {
        let receipt = record
            .request_history
            .iter()
            .find(|r| Some(&r.request_id) == record.request_id.as_ref());
        let (Some(receipt), Some(_), Some(by), Some(_)) = (
            receipt,
            record.transaction_id.as_ref(),
            record.requested_by.as_ref(),
            record.requester_boot_id.as_ref(),
        ) else {
            return false;
        };
        if receipt.action != Action::Restart || receipt.transaction_id != record.transaction_id {
            return false;
        }
        if let Some(candidate) = &record.candidate
            && receipt.fingerprint != restart_fingerprint(&candidate.version, by)
        {
            return false;
        }
    }
    let mut ids = std::collections::HashSet::new();
    record
        .request_history
        .iter()
        .all(|r| ids.insert(r.request_id.as_str()))
}

fn own_uid() -> u32 {
    nix::unistd::Uid::current().as_raw()
}

fn private_dir(path: &Path) -> Result<(), CoreError> {
    let meta = fs::symlink_metadata(path).map_err(|_| boundary())?;
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != own_uid() {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Desktop update directory must be private and owned by the service user",
        ));
    }
    Ok(())
}

fn sync_dir(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}

/// `stateDirectory`: `<home>/desktop-updates`, created `0700` when asked (explicitly, whatever
/// the umask), and always required to be a private directory owned by this user. A missing
/// directory is fine for a read.
pub fn state_dir(home: &Path, create: bool) -> Result<PathBuf, CoreError> {
    let dir = home.join("desktop-updates");
    if create {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(home)
            .map_err(|_| boundary())?;
        if let Some(parent) = home.parent() {
            let _ = sync_dir(parent);
        }
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
                    .map_err(|_| boundary())?;
                sync_dir(home).map_err(|_| boundary())?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(boundary()),
        }
    }
    match fs::symlink_metadata(&dir) {
        Err(e) if !create && e.kind() == std::io::ErrorKind::NotFound => return Ok(dir),
        Err(_) => return Err(boundary()),
        Ok(_) => private_dir(&dir)?,
    }
    Ok(dir)
}

/// `readUpdate`: the record, or the initial record when none exists. The file must be a
/// private regular file owned by this user, opened without following a link.
pub fn read(home: &Path, installation_id: &str) -> Result<UpdateRecord, CoreError> {
    assert_identifier(installation_id)?;
    let dir = state_dir(home, false)?;
    let path = dir.join(format!("{installation_id}.json"));
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(UpdateRecord::initial(installation_id));
        }
        Err(_) => return Err(boundary()),
    };
    let meta = file.metadata().map_err(|_| boundary())?;
    if !meta.is_file() || meta.mode() & 0o077 != 0 || meta.uid() != own_uid() {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Desktop update state must be a private regular file",
        ));
    }
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(|_| boundary())?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| CoreError::new(Code::InvalidInput, "Invalid desktop update state JSON"))?;
    let record = parse_record(&value)?;
    if record.installation_id != installation_id {
        return Err(CoreError::new(
            Code::InvalidInput,
            "Desktop update installation identity mismatch",
        ));
    }
    Ok(record)
}

/// A test seam: runs between the temp file's fsync and its rename, the crash point of a write.
pub(crate) type BeforeRename<'a> = Option<&'a dyn Fn(&Path)>;

/// `writeUpdate`: compare-and-swap on `expect_revision`, under the desktop coordinator.
pub fn write(
    home: &Path,
    next: &UpdateRecord,
    expect_revision: u64,
) -> Result<UpdateRecord, CoreError> {
    write_with(home, next, expect_revision, None)
}

pub(crate) fn write_with(
    home: &Path,
    next: &UpdateRecord,
    expect_revision: u64,
    before_rename: BeforeRename<'_>,
) -> Result<UpdateRecord, CoreError> {
    assert_identifier(&next.installation_id)?;
    // Round-trip through the parser: what is written is exactly what a reader accepts.
    let valid = parse_record(&next.to_value())?;
    if expect_revision > MAX_SAFE {
        return Err(CoreError::new(
            Code::InvalidInput,
            "Invalid desktop update revision",
        ));
    }
    let coordinated = pacer_admission::coordinate(home, || {
        write_locked(home, &valid, expect_revision, before_rename)
    });
    match coordinated {
        Ok(result) => result,
        Err(pacer_admission::AdmissionError::AdoptionPending) => Err(CoreError::new(
            Code::Conflict,
            "Desktop service adoption is pending",
        )
        .hint("Cancel the waiting adoption or retain its recovery state.")),
        Err(_) => Err(
            CoreError::new(Code::Conflict, "Desktop coordination is unavailable").hint(
                "Retry after active coordination finishes; retain recovery state if this persists.",
            ),
        ),
    }
}

fn write_locked(
    home: &Path,
    valid: &UpdateRecord,
    expect_revision: u64,
    before_rename: BeforeRename<'_>,
) -> Result<UpdateRecord, CoreError> {
    let dir = state_dir(home, true)?;
    let id = &valid.installation_id;
    // Legacy orphan locks stay fail-closed; they are never stolen by age.
    match fs::symlink_metadata(dir.join(format!("{id}.lock"))) {
        Ok(_) => {
            return Err(conflict("Desktop update conflict: installation is locked")
                .hint("Retain the legacy lock for recovery."));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(boundary()),
    }
    let current = read(home, id)?;
    if current.revision != expect_revision
        || valid.revision != expect_revision
        || expect_revision == MAX_SAFE
    {
        return Err(conflict("Desktop update conflict: revision changed")
            .hint("Read the current status and retry."));
    }
    for receipt in &current.request_history {
        if !valid.request_history.iter().any(|r| r == receipt) {
            return Err(conflict(
                "Desktop update conflict: request history cannot be changed",
            ));
        }
    }
    let mut written = valid.clone();
    written.revision = expect_revision + 1;
    let temp = dir.join(format!("{id}.{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(&temp)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        let mut bytes = serde_json::to_vec(&written).map_err(std::io::Error::other)?;
        bytes.push(b'\n');
        file.write_all(&bytes)?;
        file.sync_all()?;
        if let Some(hook) = before_rename {
            hook(&temp);
        }
        fs::rename(&temp, dir.join(format!("{id}.json")))?;
        sync_dir(&dir)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
        return Err(boundary());
    }
    Ok(written)
}

/// The record ids stored under `desktop-updates/` that read back valid (`storedInstallationIds`).
pub fn stored_ids(home: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(home.join("desktop-updates")) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".json").map(str::to_owned))
        .filter(|id| identifier(id) && read(home, id).is_ok())
        .collect();
    ids.sort();
    ids
}

/// `desktopTransactionOpen`: any record whose transaction may still roll back. An unreadable
/// record counts as open, so callers that must not act inside the window stay conservative.
pub fn transaction_open(home: &Path) -> bool {
    let entries = match fs::read_dir(home.join("desktop-updates")) {
        Ok(entries) => entries,
        Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
    };
    for entry in entries {
        let Some(name) = entry.ok().and_then(|e| e.file_name().into_string().ok()) else {
            return true;
        };
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        if !identifier(id) {
            continue;
        }
        match read(home, id) {
            Ok(record) if record.phase.open_transaction() => return true,
            Ok(_) => {}
            Err(_) => return true,
        }
    }
    false
}

#[cfg(test)]
#[path = "tests/record.rs"]
pub(crate) mod tests;
