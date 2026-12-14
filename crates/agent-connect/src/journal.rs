//! The install journal: a transaction writes every file's before and after image to
//! `install-transaction.json` first, so a crash at any point rolls back to the before images.
//! As `packages/plugin-sdk/src/install/journal.ts`.
use crate::fsio::Fs;
use crate::fsx::sha256_hex;
use pacer_foundation::api::{Code, CoreError};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingFile {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    #[serde(
        default,
        rename = "beforeMode",
        skip_serializing_if = "Option::is_none"
    )]
    pub before_mode: Option<u32>,
}

#[derive(Debug, Serialize)]
struct Journal<'a> {
    schema: u32,
    files: &'a [PendingFile],
    #[serde(rename = "manifestHash")]
    manifest_hash: String,
}

pub fn journal_path(pacer_home: &Path) -> PathBuf {
    pacer_home.join("install-transaction.json")
}

pub fn manifest_path(pacer_home: &Path) -> PathBuf {
    pacer_home.join("install-manifest.json")
}

fn invalid() -> CoreError {
    CoreError::new(Code::Conflict, "invalid installation recovery journal")
}

fn mode_ok(mode: &Option<u32>) -> bool {
    mode.is_none_or(|m| m & !0o700 == 0)
}

/// Strict parse: exactly the shape the writer produces; a missing or unknown key is refused.
pub fn parse_journal(text: &str) -> Result<(Vec<PendingFile>, String), CoreError> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|_| invalid())?;
    let obj = value.as_object().ok_or_else(invalid)?;
    if obj.len() != 3 || obj.get("schema").and_then(|v| v.as_u64()) != Some(1) {
        return Err(invalid());
    }
    let hash = obj
        .get("manifestHash")
        .and_then(|v| v.as_str())
        .filter(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or_else(invalid)?
        .to_string();
    let mut files = Vec::new();
    for item in obj
        .get("files")
        .and_then(|v| v.as_array())
        .ok_or_else(invalid)?
    {
        let f = item.as_object().ok_or_else(invalid)?;
        let known = ["path", "before", "after", "mode", "beforeMode"];
        if f.keys().any(|k| !known.contains(&k.as_str())) {
            return Err(invalid());
        }
        let text = |key: &str| match f.get(key) {
            Some(serde_json::Value::Null) => Ok(None),
            Some(serde_json::Value::String(s)) => Ok(Some(s.clone())),
            _ => Err(invalid()),
        };
        let mode = |key: &str| match f.get(key) {
            None => Ok(None),
            Some(v) => v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .map(Some)
                .ok_or_else(invalid),
        };
        files.push(PendingFile {
            path: text("path")?.ok_or_else(invalid)?,
            before: text("before")?,
            after: text("after")?,
            mode: mode("mode")?,
            before_mode: mode("beforeMode")?,
        });
    }
    Ok((validate(files)?, hash))
}

fn validate(files: Vec<PendingFile>) -> Result<Vec<PendingFile>, CoreError> {
    let mut seen = HashSet::new();
    for f in &files {
        if f.path.is_empty()
            || f.path.contains('\0')
            || !seen.insert(f.path.clone())
            || !mode_ok(&f.mode)
            || !mode_ok(&f.before_mode)
        {
            return Err(invalid());
        }
    }
    Ok(files)
}

/// Where a crash is injected, for tests: after this many file effects the process dies.
#[cfg(any(test, feature = "test-seams"))]
fn crash_after() -> Option<usize> {
    std::env::var("PACER_TEST_CRASH_AFTER_WRITES")
        .ok()?
        .parse()
        .ok()
}

/// A bounded handshake lets a subprocess test edit a later destination during apply.
#[cfg(any(test, feature = "test-seams"))]
fn pause_after_write(fs: &Fs, count: usize) -> Result<(), CoreError> {
    if std::env::var("PACER_TEST_INSTALL_PAUSE_AFTER_WRITES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        != Some(count)
    {
        return Ok(());
    }
    let ready = fs.pacer_home().join("install-test-paused");
    let resume = fs.pacer_home().join("install-test-resume");
    fs.write(&ready, "paused", None)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while fs.read_text(&resume)?.is_none() {
        if std::time::Instant::now() >= deadline {
            return Err(CoreError::new(
                Code::Internal,
                "install test pause timed out",
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    fs.remove(&ready)?;
    fs.remove(&resume)
}

/// Roll an interrupted transaction back. The caller holds the install lock.
pub fn recover_install(fs: &Fs) -> Result<(), CoreError> {
    let journal = journal_path(fs.pacer_home());
    let Some(text) = fs.read_text(&journal)? else {
        return Ok(());
    };
    let (files, hash) = parse_journal(&text)?;
    // The journal names paths; it confers no authority over them.
    for f in &files {
        fs.confine(Path::new(&f.path))?;
    }
    if let Some(m) = fs.read_text(&manifest_path(fs.pacer_home()))?
        && sha256_hex(m.as_bytes()) == hash
    {
        return fs.remove(&journal);
    }
    // Check every destination before the first rollback effect; never discard a user edit.
    for f in &files {
        let value = fs.read_text(Path::new(&f.path))?;
        if value != f.before && value != f.after {
            return Err(CoreError::new(
                Code::Conflict,
                format!(
                    "integration changed during recovery: {}; reconnect after resolving the conflict",
                    f.path
                ),
            ));
        }
    }
    for f in files.iter().rev() {
        match &f.before {
            None => fs.remove(Path::new(&f.path))?,
            Some(text) => fs.write(Path::new(&f.path), text, f.before_mode)?,
        }
    }
    fs.remove(&journal)
}

/// Apply `files` and the manifest as one transaction. The caller holds the install lock.
pub fn commit_install(fs: &Fs, files: &[PendingFile], manifest: &str) -> Result<(), CoreError> {
    let files = validate(files.to_vec())?;
    let journal = journal_path(fs.pacer_home());
    for f in &files {
        if fs.read_text(Path::new(&f.path))? != f.before {
            return Err(CoreError::new(
                Code::Conflict,
                format!("integration changed while planning: {}", f.path),
            ));
        }
    }
    let record = serde_json::to_string(&Journal {
        schema: 1,
        files: &files,
        manifest_hash: sha256_hex(manifest.as_bytes()),
    })
    .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    fs.write(&journal, &record, None)?;
    let applied = (|| -> Result<(), CoreError> {
        for (n, f) in files.iter().enumerate() {
            let path = Path::new(&f.path);
            if fs.read_text(path)? != f.before {
                return Err(CoreError::new(
                    Code::Conflict,
                    format!("integration changed while applying: {}", f.path),
                ));
            }
            match &f.after {
                None => fs.remove(path)?,
                Some(text) => fs.write(path, text, f.mode)?,
            }
            #[cfg(any(test, feature = "test-seams"))]
            pause_after_write(fs, n + 1)?;
            #[cfg(any(test, feature = "test-seams"))]
            if crash_after() == Some(n + 1) {
                std::process::exit(137);
            }
            #[cfg(not(any(test, feature = "test-seams")))]
            let _ = n;
        }
        fs.write(&manifest_path(fs.pacer_home()), manifest, None)?;
        #[cfg(any(test, feature = "test-seams"))]
        if std::env::var("PACER_TEST_CRASH_AFTER_MANIFEST").as_deref() == Ok("1") {
            std::process::exit(137);
        }
        fs.remove(&journal)
    })();
    if let Err(error) = applied {
        // A recovery failure supersedes the original one and leaves the journal to retry.
        recover_install(fs)?;
        return Err(error);
    }
    Ok(())
}

#[allow(dead_code)]
pub fn journal_files(text: &str) -> Result<Vec<PendingFile>, CoreError> {
    parse_journal(text).map(|(f, _)| f)
}
