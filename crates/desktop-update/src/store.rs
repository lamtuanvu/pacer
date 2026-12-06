use crate::types::{UpdateRecord, assert_identifier, initial_record, parse_update_record};
use pacer_desktop_admission::coordinator::with_coordinator;
use pacer_foundation::api::error::{Code, CoreError};
use rusqlite::OptionalExtension;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn conflict(msg: impl Into<String>, hint: impl Into<String>) -> CoreError {
    CoreError::new(Code::Conflict, msg).hint(hint)
}
fn not_allowed(msg: impl Into<String>) -> CoreError {
    CoreError::new(Code::NotAllowed, msg)
}
fn not_allowed_hint(msg: impl Into<String>, hint: impl Into<String>) -> CoreError {
    CoreError::new(Code::NotAllowed, msg).hint(hint)
}
fn invalid(msg: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, msg)
}

fn missing(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound
}
fn uid() -> u32 {
    nix::unistd::Uid::current().as_raw()
}

fn state_directory(home: &Path, create: bool) -> Result<PathBuf, CoreError> {
    let dir = home.join("desktop-updates");
    if create {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(home)
            .map_err(|_| not_allowed_hint("Cannot access desktop update state", "Check the service home's ownership and permissions; retain pending recovery state."))?;
        if let Some(parent) = home.parent() {
            let _ = sync_directory(parent);
        }
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {
                let _ = sync_directory(home);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => {
                return Err(not_allowed_hint(
                    "Cannot access desktop update state",
                    "Check the service home's ownership and permissions; retain pending recovery state.",
                ));
            }
        }
    }
    match fs::symlink_metadata(&dir) {
        Ok(stat) => {
            if stat.file_type().is_symlink()
                || !stat.is_dir()
                || (stat.mode() & 0o077) != 0
                || stat.uid() != uid()
            {
                return Err(not_allowed(
                    "Desktop update directory must be private and owned by the service user",
                ));
            }
        }
        Err(e) if !create && missing(&e) => return Ok(dir),
        Err(_) => {
            return Err(not_allowed_hint(
                "Cannot access desktop update state",
                "Check the service home's ownership and permissions; retain pending recovery state.",
            ));
        }
    }
    Ok(dir)
}

fn sync_directory(dir: &Path) -> Result<(), CoreError> {
    let f = fs::File::open(dir).map_err(|_| state_boundary_error())?;
    f.sync_all().map_err(|_| state_boundary_error())
}

fn state_boundary_error() -> CoreError {
    not_allowed_hint(
        "Cannot access desktop update state",
        "Check the service home's ownership and permissions; retain pending recovery state.",
    )
}

pub fn read_update(home: &Path, installation_id: &str) -> Result<Option<UpdateRecord>, CoreError> {
    assert_identifier(installation_id)?;
    let dir = match state_directory(home, false) {
        Ok(d) => d,
        Err(e) => return Err(e),
    };
    let path = dir.join(format!("{installation_id}.json"));
    let f = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if missing(&e) => return Ok(None),
        Err(_) => {
            return Err(not_allowed_hint(
                "Cannot access desktop update state",
                "Check the service home's ownership and permissions; retain pending recovery state.",
            ));
        }
    };
    let stat = f.metadata().map_err(|_| {
        not_allowed_hint(
            "Cannot access desktop update state",
            "Check the service home's ownership and permissions; retain pending recovery state.",
        )
    })?;
    if !stat.is_file() || (stat.mode() & 0o077) != 0 || stat.uid() != uid() {
        return Err(not_allowed(
            "Desktop update state must be a private regular file",
        ));
    }
    let text =
        std::io::read_to_string(&f).map_err(|_| invalid("Invalid desktop update state JSON"))?;
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|_| invalid("Invalid desktop update state JSON"))?;
    let record = parse_update_record(&value).map_err(|_| {
        CoreError::new(Code::InvalidInput, "Invalid desktop update state")
            .hint("Keep the state for diagnosis; do not reset a pending update.")
    })?;
    if record.installation_id() != Some(installation_id) {
        return Err(invalid("Desktop update installation identity mismatch"));
    }
    Ok(Some(record))
}

fn assert_no_pending_adoption(db: &rusqlite::Transaction<'_>) -> Result<(), CoreError> {
    let exists: bool = db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='desktop_adoptions'",
            [],
            |_| Ok(true),
        )
        .optional()
        .map_err(|_| {
            conflict(
                "Desktop coordination is unavailable",
                "Retry after active coordination finishes; retain recovery state if this persists.",
            )
        })?
        .unwrap_or(false);
    if !exists {
        return Ok(());
    }
    let mut stmt = db
        .prepare("SELECT body FROM desktop_adoptions LIMIT 1025")
        .map_err(|_| {
            conflict(
                "Desktop service adoption changed",
                "Read the current adoption status and retry with a new request ID.",
            )
        })?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|_| {
            conflict(
                "Desktop service adoption changed",
                "Read the current adoption status and retry with a new request ID.",
            )
        })?;
    let mut count = 0usize;
    for row in rows {
        count += 1;
        if count > 1024 {
            return Err(conflict(
                "Desktop service adoption changed",
                "Read the current adoption status and retry with a new request ID.",
            ));
        }
        let body = row.map_err(|_| {
            conflict(
                "Desktop service adoption changed",
                "Read the current adoption status and retry with a new request ID.",
            )
        })?;
        if body.len() > 1_048_576 {
            return Err(conflict(
                "Desktop service adoption changed",
                "Read the current adoption status and retry with a new request ID.",
            ));
        }
        let v: serde_json::Value = serde_json::from_str(&body).map_err(|_| {
            conflict(
                "Desktop service adoption changed",
                "Read the current adoption status and retry with a new request ID.",
            )
        })?;
        let phase = v.get("phase").and_then(|p| p.as_str()).unwrap_or("");
        let pending = !matches!(phase, "committed" | "restored" | "cancelled");
        if pending {
            return Err(
                CoreError::new(Code::Conflict, "Desktop service adoption is pending")
                    .hint("Cancel the waiting adoption or retain its recovery state."),
            );
        }
    }
    Ok(())
}

fn random_name() -> String {
    // simple random suffix; good enough for temp file uniqueness
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{}-{nanos}", std::process::id())
}

pub fn write_update(
    home: &Path,
    record: &UpdateRecord,
    expect_revision: Option<u64>,
) -> Result<(), CoreError> {
    let valid = parse_update_record(record.as_value()).map_err(|_| {
        CoreError::new(Code::InvalidInput, "Invalid desktop update state")
            .hint("Keep the state for diagnosis; do not reset a pending update.")
    })?;
    let installation_id = valid
        .installation_id()
        .ok_or_else(|| invalid("Invalid desktop update state"))?
        .to_string();
    assert_identifier(&installation_id)?;
    let expect = expect_revision.ok_or_else(|| invalid("Invalid desktop update revision"))?;
    if expect > 9_007_199_254_740_991 {
        return Err(invalid("Invalid desktop update revision"));
    }

    with_coordinator(home, |tx| {
        assert_no_pending_adoption(tx).map_err(admission_err_from_core)?;
        let dir = state_directory(home, true).map_err(admission_err_from_core)?;
        // legacy lock refusal
        let lock_path = dir.join(format!("{installation_id}.lock"));
        match fs::symlink_metadata(&lock_path) {
            Ok(_) => {
                return Err(pacer_desktop_admission::AdmissionError::conflict_hint(
                    "Desktop update conflict: installation is locked",
                    "Retain the legacy lock for recovery.",
                ));
            }
            Err(e) if missing(&e) => {}
            Err(_) => {
                return Err(pacer_desktop_admission::AdmissionError::conflict_hint(
                    "Desktop update conflict: installation is locked",
                    "Retain the legacy lock for recovery.",
                ));
            }
        }

        let current = read_update(home, &installation_id)
            .map_err(admission_err_from_core)?
            .unwrap_or_else(|| initial_record(&installation_id));
        let current_rev = current.revision().unwrap_or(0);
        let valid_rev = valid.revision().unwrap_or(0);
        if current_rev != expect || valid_rev != expect || expect == 9_007_199_254_740_991 {
            return Err(pacer_desktop_admission::AdmissionError::conflict_hint(
                "Desktop update conflict: revision changed",
                "Read the current status and retry.",
            ));
        }
        // requestHistory cannot be changed
        let cur_hist = current
            .as_value()
            .get("requestHistory")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let new_hist = valid
            .as_value()
            .get("requestHistory")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for receipt in &cur_hist {
            let rid = receipt.get("requestId").and_then(|v| v.as_str());
            let retained = new_hist
                .iter()
                .find(|item| item.get("requestId").and_then(|v| v.as_str()) == rid);
            let Some(retained) = retained else {
                return Err(pacer_desktop_admission::AdmissionError::conflict(
                    "Desktop update conflict: request history cannot be changed",
                ));
            };
            if retained.get("action") != receipt.get("action")
                || retained.get("fingerprint") != receipt.get("fingerprint")
                || retained.get("transactionId") != receipt.get("transactionId")
            {
                return Err(pacer_desktop_admission::AdmissionError::conflict(
                    "Desktop update conflict: request history cannot be changed",
                ));
            }
        }

        let mut written = valid.as_value().clone();
        if let Some(obj) = written.as_object_mut() {
            obj.insert(
                "revision".to_string(),
                serde_json::Value::Number(serde_json::Number::from(expect + 1)),
            );
        }
        let tmp_name = format!("{installation_id}.{}.tmp", random_name());
        let tmp_path = dir.join(&tmp_name);
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|_| pacer_desktop_admission::AdmissionError::conflict_hint(
                "Desktop coordination is unavailable",
                "Retry after active coordination finishes; retain recovery state if this persists.",
            ))?;
        let bytes = serde_json::to_string(&written).unwrap_or_else(|_| "{}".to_string());
        f.write_all(bytes.as_bytes()).map_err(|_| {
            pacer_desktop_admission::AdmissionError::conflict("Desktop coordination is unavailable")
        })?;
        f.write_all(b"\n").map_err(|_| {
            pacer_desktop_admission::AdmissionError::conflict("Desktop coordination is unavailable")
        })?;
        f.sync_all().map_err(|_| {
            pacer_desktop_admission::AdmissionError::conflict("Desktop coordination is unavailable")
        })?;
        drop(f);
        fs::rename(&tmp_path, dir.join(format!("{installation_id}.json"))).map_err(|_| {
            pacer_desktop_admission::AdmissionError::conflict("Desktop coordination is unavailable")
        })?;
        sync_directory(&dir).map_err(admission_err_from_core)?;
        Ok(())
    })
    .map_err(core_err_from_admission)
}

fn admission_err_from_core(e: CoreError) -> pacer_desktop_admission::AdmissionError {
    match e.code {
        Code::Conflict => {
            if let Some(hint) = e.hint {
                pacer_desktop_admission::AdmissionError::conflict_hint(e.message, hint)
            } else {
                pacer_desktop_admission::AdmissionError::conflict(e.message)
            }
        }
        Code::NotAllowed => pacer_desktop_admission::AdmissionError::not_allowed(e.message),
        Code::InvalidInput => pacer_desktop_admission::AdmissionError::invalid_input(e.message),
        _ => pacer_desktop_admission::AdmissionError::conflict(e.message),
    }
}

fn core_err_from_admission(e: pacer_desktop_admission::AdmissionError) -> CoreError {
    let code = match e.code {
        "conflict" => Code::Conflict,
        "not_allowed" => Code::NotAllowed,
        "invalid_input" => Code::InvalidInput,
        _ => Code::Conflict,
    };
    let mut err = CoreError::new(code, e.message);
    if let Some(hint) = e.hint {
        err = err.hint(hint);
    }
    err
}
