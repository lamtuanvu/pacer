//! The private snapshot store behind `agent.undo`: the pre-connect content of every file one
//! connect changed, under `$PACER_HOME/undo/<key>/` (directories 0700, files 0600). The manifest
//! keeps only metadata. As `src/install/undo-store.ts`; sizes count UTF-16 units as there.
use crate::fsio::Fs;
use crate::fsx::{js_len, sha256_hex};
use crate::record::{SnapshotFile, UndoSnapshot};
use pacer_foundation::api::{Code, CoreError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Total before-image size one connect may snapshot. Beyond this there is no undo.
pub const UNDO_CAP: usize = 2 * 1024 * 1024;
/// How long a snapshot lives after its connect.
pub const UNDO_RETENTION_S: i64 = 7 * 86_400;
pub const UNDO_MISMATCH: &str =
    "the saved copies don't match this repair; reconnect to repair again";
const UNDO_HINT: &str = "Reconnect the agent from Diagnostics to repair it again.";

pub struct SnapshotChange<'a> {
    pub path: &'a str,
    pub before: Option<&'a str>,
    pub mode: Option<u32>,
    pub after: Option<&'a str>,
}

#[derive(Serialize, Deserialize)]
struct EntryMeta {
    name: String,
    size: usize,
    mode: u32,
}

#[derive(Serialize, Deserialize)]
struct StoreMeta {
    schema: u32,
    #[serde(deserialize_with = "crate::record::secs")]
    at: i64,
    revision: String,
    files: BTreeMap<String, EntryMeta>,
}

fn root(fs: &Fs) -> PathBuf {
    fs.pacer_home().join("undo")
}

fn sanitize(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || ".#_=-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn key_dir(fs: &Fs, key: &str) -> PathBuf {
    root(fs).join(sanitize(key))
}

fn read_meta(fs: &Fs, key: &str) -> Option<StoreMeta> {
    read_meta_at(fs, &key_dir(fs, key))
}

fn read_meta_at(fs: &Fs, dir: &Path) -> Option<StoreMeta> {
    serde_json::from_str(&fs.read_text(&dir.join("meta.json")).ok()??).ok()
}

pub fn total_bytes(changed: &[SnapshotChange]) -> usize {
    changed.iter().map(|f| f.before.map_or(0, js_len)).sum()
}

/// A deterministic revision for a connect's snapshot when the consent named none.
pub fn snapshot_revision(at: i64, changed: &[SnapshotChange]) -> String {
    let files: Vec<_> = changed
        .iter()
        .map(|f| {
            json!([
                f.path,
                f.before.map(|t| sha256_hex(t.as_bytes())),
                f.after.map(|t| sha256_hex(t.as_bytes()))
            ])
        })
        .collect();
    sha256_hex(pacer_js_json::stringify(&json!({"at": at, "files": files})).as_bytes())
}

fn io_err(path: &Path, e: std::io::Error) -> CoreError {
    CoreError::new(Code::Internal, format!("{}: {e}", path.display()))
}

fn ensure_private(fs: &Fs, dir: &Path) -> Result<(), CoreError> {
    fs.private_dir(dir)
}

/// A staged snapshot: written to a temp directory, swapped into place after the manifest commits.
pub struct Staged {
    pub snapshot: UndoSnapshot,
    pub dir: PathBuf,
}

/// Returns `None` above the size cap.
pub fn stage(
    fs: &Fs,
    key: &str,
    changed: &[SnapshotChange],
    revision: Option<&str>,
    at: i64,
) -> Result<Option<Staged>, CoreError> {
    if total_bytes(changed) > UNDO_CAP {
        return Ok(None);
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    ensure_private(fs, &root(fs))?;
    let dir = root(fs).join(format!(
        "staging-{}-{}-{}",
        sanitize(key),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    ensure_private(fs, &dir)?;
    let revision = revision.map_or_else(|| snapshot_revision(at, changed), str::to_string);
    let mut meta = StoreMeta {
        schema: 1,
        at,
        revision: revision.clone(),
        files: BTreeMap::new(),
    };
    let mut files = Vec::new();
    let mut index = 0;
    for f in changed {
        let after_hash = f.after.map(|t| sha256_hex(t.as_bytes()));
        match f.before {
            Some(before) => {
                let name = format!("f-{index}");
                index += 1;
                fs.write(&dir.join(&name), before, Some(0o600))?;
                meta.files.insert(
                    f.path.to_string(),
                    EntryMeta {
                        name: name.clone(),
                        size: js_len(before),
                        mode: f.mode.unwrap_or(0o600),
                    },
                );
                files.push(SnapshotFile {
                    path: f.path.to_string(),
                    before_hash: Some(sha256_hex(before.as_bytes())),
                    size: Some(js_len(before)),
                    after_hash,
                    copy: Some(name),
                });
            }
            None => files.push(SnapshotFile {
                path: f.path.to_string(),
                before_hash: None,
                size: None,
                after_hash,
                copy: None,
            }),
        }
    }
    let text =
        serde_json::to_string(&meta).map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    fs.write(&dir.join("meta.json"), &text, Some(0o600))?;
    Ok(Some(Staged {
        snapshot: UndoSnapshot {
            at,
            revision,
            size: total_bytes(changed),
            files,
        },
        dir,
    }))
}

/// Move a staged snapshot into the live key directory, replacing the previous one, and prune.
pub fn commit_staged(fs: &Fs, key: &str, staged: &Path, now: i64) -> Result<(), CoreError> {
    let dir = key_dir(fs, key);
    fs.guard()
        .check_tree(&dir, "replace an undo snapshot")
        .map_err(|e| CoreError::new(Code::CapabilityDenied, e.to_string()))?;
    let _ = fs::remove_dir_all(&dir);
    fs::rename(staged, &dir).map_err(|e| io_err(&dir, e))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| io_err(&dir, e))?;
    prune(fs, key, now);
    Ok(())
}

pub fn discard_staged(staged: &Path) {
    let _ = fs::remove_dir_all(staged);
}

pub fn clear(fs: &Fs, key: &str) {
    let _ = fs::remove_dir_all(key_dir(fs, key));
}

pub struct Expect<'a> {
    pub revision: &'a str,
    pub before_hash: Option<&'a str>,
    pub size: Option<usize>,
}

fn mismatch() -> CoreError {
    CoreError::new(Code::Conflict, UNDO_MISMATCH).hint(UNDO_HINT)
}

/// One before-copy, verified against the snapshot's metadata so undo never restores a copy the
/// consent did not cover.
pub fn read_copy(
    fs: &Fs,
    key: &str,
    path: &str,
    expect: &Expect,
) -> Result<Option<(String, u32)>, CoreError> {
    let Some(meta) = read_meta(fs, key) else {
        return Ok(None);
    };
    if meta.revision != expect.revision {
        return Err(mismatch());
    }
    let Some(entry) = meta.files.get(path) else {
        return Ok(None);
    };
    let Some(text) = fs.read_text(&key_dir(fs, key).join(&entry.name))? else {
        return Ok(None);
    };
    if expect
        .before_hash
        .is_some_and(|h| sha256_hex(text.as_bytes()) != h)
        || expect.size.is_some_and(|s| js_len(&text) != s)
    {
        return Err(mismatch());
    }
    Ok(Some((text, entry.mode)))
}

/// Remove snapshots older than the retention window by their recorded time. A directory whose
/// metadata cannot be read (a format this code does not know, or an abandoned `staging-*`) goes
/// once its own modification time is older than the window, so private copies never outlive it.
pub fn prune(fs: &Fs, keep: &str, now: i64) {
    let Ok(read) = fs::read_dir(root(fs)) else {
        return;
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == keep {
            continue;
        }
        match read_meta_at(fs, &entry.path()) {
            Some(m) if now - m.at > UNDO_RETENTION_S => {
                let _ = fs::remove_dir_all(entry.path());
            }
            Some(_) => {}
            None => {
                let stale = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age.as_secs() as i64 > UNDO_RETENTION_S);
                if stale {
                    let _ = fs::remove_dir_all(entry.path());
                } else {
                    eprintln!(
                        "pacer: undo snapshot {name} has unreadable metadata; kept until it is older than the retention window"
                    );
                }
            }
        }
    }
}
