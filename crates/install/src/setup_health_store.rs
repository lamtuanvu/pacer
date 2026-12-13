//! Persisted setup health pass and required marker, ported from setup-health-store.ts.
#![allow(clippy::result_large_err)]
use pacer_foundation::api::{Code, CoreError};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};
fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}
fn io_error(error: impl std::fmt::Display) -> CoreError {
    invalid(error.to_string())
}
/// `checkParents` of `src/install/atomic.ts`: no redirected parent, apart from the macOS root aliases.
fn check_parents(path: &Path) -> Result<(), String> {
    for parent in path.ancestors().skip(1) {
        if parent.parent().is_none() {
            break;
        }
        match fs::symlink_metadata(parent) {
            Ok(meta)
                if meta.file_type().is_symlink()
                    && !["/var", "/tmp", "/etc"].contains(&parent.to_string_lossy().as_ref()) =>
            {
                return Err(format!(
                    "unsafe integration directory: {}",
                    parent.display()
                ));
            }
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error.to_string());
            }
            _ => {}
        }
    }
    Ok(())
}

/// `readInstallFile`: only a missing file is `None`.
pub fn read_install_file(path: &Path) -> Result<Option<String>, String> {
    check_parents(path)?;
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
        Ok(meta) if !meta.is_file() => {
            return Err(format!("unsafe integration file: {}", path.display()));
        }
        Ok(_) => {}
    }
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// `JSON.stringify(value, null, 2)`.
pub fn pretty(value: &Value, depth: usize, out: &mut String) {
    let pad = "  ".repeat(depth + 1);
    let close = "  ".repeat(depth);
    match value {
        Value::Array(items) if !items.is_empty() => {
            out.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                out.push_str(if index == 0 { "" } else { ",\n" });
                out.push_str(&pad);
                pretty(item, depth + 1, out);
            }
            out.push_str(&format!("\n{close}]"));
        }
        Value::Object(map) if !map.is_empty() => {
            out.push_str("{\n");
            for (index, (key, item)) in map.iter().enumerate() {
                out.push_str(if index == 0 { "" } else { ",\n" });
                out.push_str(&pad);
                out.push_str(&pacer_js_json::stringify(&Value::String(key.clone())));
                out.push_str(": ");
                pretty(item, depth + 1, out);
            }
            out.push_str(&format!("\n{close}}}"));
        }
        other => out.push_str(&pacer_js_json::stringify(other)),
    }
}

/// `writeInstallFile` with owner mode 0600: unlike the private JSON store, it leaves the
/// mode of an existing parent directory alone. When no `owner_mode` is given it mirrors
/// TypeScript: keep an existing file's owner bits, else 0600.
pub fn write_install_file(
    path: &Path,
    text: &str,
    owner_mode: Option<u32>,
) -> Result<(), CoreError> {
    use std::io::Write;
    let exists = read_install_file(path).map_err(invalid)?.is_some();
    let mode = owner_mode
        .or_else(|| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                exists.then(|| {
                    fs::symlink_metadata(path)
                        .map(|meta| meta.mode() & 0o700)
                        .unwrap_or(0o600)
                })
            }
            #[cfg(not(unix))]
            {
                let _ = exists;
                None
            }
        })
        .unwrap_or(0o600);
    let parent = path.parent().unwrap_or(Path::new("."));
    let mut folder = fs::DirBuilder::new();
    folder.recursive(true);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        folder.mode(0o700);
        options.mode(mode);
    }
    folder.create(parent).map_err(io_error)?;
    let nonce = hex::encode(rand::random::<[u8; 16]>());
    let tmp = PathBuf::from(format!("{}.pacer-{nonce}.tmp", path.display()));
    let written = options
        .open(&tmp)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written.map_err(io_error)
}

/// The stored fingerprint of a well-formed `setup-health.json`; anything else is no pass.
pub fn parse_last_pass(text: &str) -> Option<Value> {
    let data: Value = serde_json::from_str(text).ok()?;
    let schema_one = |value: &Value| value["schema"].as_f64() == Some(1.0);
    if !data.is_object() || !schema_one(&data) {
        return None;
    }
    if !matches!(
        data["trigger"].as_str(),
        Some("startup" | "update" | "manual")
    ) || !matches!(
        data["outcome"].as_str(),
        Some("ok" | "warnings" | "hard_fail")
    ) || data.get("durationSeconds").is_some_and(|d| !d.is_number())
    {
        return None;
    }
    let print = data.get("fingerprint").filter(|print| schema_one(print))?;
    let verdict = |id: &str| {
        matches!(
            print["stepVerdicts"][id].as_str(),
            Some(
                "waiting"
                    | "running"
                    | "passed"
                    | "skipped"
                    | "needs_attention"
                    | "failed"
                    | "timed_out"
                    | "not_checked"
            )
        )
    };
    let valid = print["appVersion"].is_string()
        && print["serviceVersion"].is_string()
        && print["attentionCount"].is_number()
        && print["checkedAt"].is_number()
        && print["integrationHashes"]
            .as_object()
            .is_some_and(|hashes| hashes.values().all(Value::is_string))
        && [
            "service",
            "detect_agents",
            "integrations",
            "usage_eligibility",
            "notifications",
            "ready",
        ]
        .into_iter()
        .all(verdict);
    valid.then(|| print.clone())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn private_atomic_pass_refuses_symlinks_and_bad_schema() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("setup-health.json");
        write_install_file(&path, "{}\n", Some(0o600)).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(parse_last_pass(&read_install_file(&path).unwrap().unwrap()).is_none());
        let other = dir.path().join("other");
        fs::write(&other, "unchanged").unwrap();
        fs::remove_file(&path).unwrap();
        symlink(&other, &path).unwrap();
        assert!(write_install_file(&path, "replaced", Some(0o600)).is_err());
        assert_eq!(fs::read_to_string(other).unwrap(), "unchanged");
    }
}
