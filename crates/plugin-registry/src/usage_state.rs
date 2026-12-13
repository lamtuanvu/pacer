//! `usage.state`: the provider cache and account cursor stores a usage reader may lease
//! during one call (S2.14).
//!
//! The host fixes every store (id, path, kind) in the call's seal; the plugin names only an
//! id. Paths lie under the pacer home, with no link on the way, and the folders above them
//! are pinned by identity at issuance and rechecked before each operation. A lease holds a
//! snapshot and a staging buffer in memory (16 MiB each at most, drawn from the host-wide
//! staging budget); a commit replaces the store atomically (mode 0600, folder 0700).
//! One lease per call.

use crate::staging::StagingBudget;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};
use std::{
    fs::{self},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

pub const CHUNK: usize = 256 * 1024;
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_STORES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreKind {
    Cache,
    Cursors,
}

/// One store the host issues to a call.
#[derive(Clone, Debug)]
pub struct StateStore {
    pub id: String,
    pub path: PathBuf,
    pub kind: StoreKind,
    /// Cursor stores only: the file version (4) and the folder the logs lie under.
    pub version: Option<u32>,
    pub root: Option<PathBuf>,
}

#[derive(Debug)]
pub struct StateError {
    pub code: &'static str,
    pub message: String,
}

fn err(code: &'static str, message: impl Into<String>) -> StateError {
    StateError {
        code,
        message: message.into(),
    }
}
fn denied<T>(message: impl Into<String>) -> Result<T, StateError> {
    Err(err("capability_denied", message))
}
fn invalid<T>(message: impl Into<String>) -> Result<T, StateError> {
    Err(err("invalid_input", message))
}

/// `path` is below `root`, spelled with plain names only (a `..` or `.` is never below).
fn within(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|rest| {
        rest.components().next().is_some()
            && rest
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
    })
}

struct Pin {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

struct Lease {
    id: String,
    store: StateStore,
    snapshot: Vec<u8>,
    staged: Vec<u8>,
    reserved: usize,
}

pub struct UsageState {
    pacer_home: PathBuf,
    stores: Vec<StateStore>,
    pins: Vec<Pin>,
    lease: Option<Lease>,
    used: bool,
    budget: Arc<StagingBudget>,
    deadline: Instant,
}

impl Drop for UsageState {
    fn drop(&mut self) {
        self.close();
    }
}

/// A path with no link on the way below `home`; the last piece may be missing.
fn guard(home: &Path, path: &Path) -> Result<(), StateError> {
    if !within(home, path) {
        return denied("usage state path is outside host home");
    }
    let rest = path
        .strip_prefix(home)
        .map_err(|_| err("capability_denied", "path"))?;
    let mut current = home.to_path_buf();
    let count = rest.components().count();
    for (i, piece) in rest.components().enumerate() {
        current.push(piece);
        match fs::symlink_metadata(&current) {
            Ok(m) => {
                if m.file_type().is_symlink() || (i + 1 < count && !m.is_dir()) {
                    return denied("usage state path contains a symlink or non-directory");
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(err("plugin_unavailable", e.to_string())),
        }
    }
    Ok(())
}

fn valid_cursor(value: &Value) -> bool {
    let Some(o) = value.as_object() else {
        return false;
    };
    let num = |k: &str| o.get(k).and_then(Value::as_f64).filter(|n| n.is_finite());
    match (num("size"), num("mtime"), num("inode"), num("offset")) {
        (Some(size), Some(_), Some(_), Some(offset)) => {
            size >= 0.0 && offset >= 0.0 && offset <= size && o.contains_key("aggregate")
        }
        _ => false,
    }
}

/// A cursor path the host will keep: under the store's log root, named like a rollout file,
/// a regular file that is not a link, and still under the real root once resolved.
fn allowed_cursor_path(root: &Path, path: &str) -> bool {
    let path = Path::new(path);
    let name_ok = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"));
    if !within(root, path) || !name_ok {
        return false;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.file_type().is_symlink() {
        return false;
    }
    match (fs::canonicalize(root), fs::canonicalize(path)) {
        (Ok(r), Ok(p)) => p
            .strip_prefix(&r)
            .is_ok_and(|rel| Some(rel) == path.strip_prefix(root).ok()),
        _ => false,
    }
}

/// Read a state file without following a link, at most [`MAX_BYTES`].
fn read_file(path: &Path) -> Result<Option<Vec<u8>>, StateError> {
    let before = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(err("plugin_unavailable", e.to_string())),
    };
    if !before.is_file() || before.file_type().is_symlink() {
        return denied("usage state is not a regular file");
    }
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| err("capability_denied", "usage state cannot be opened"))?;
    let opened = file
        .metadata()
        .map_err(|e| err("plugin_unavailable", e.to_string()))?;
    if opened.dev() != before.dev() || opened.ino() != before.ino() || !opened.is_file() {
        return denied("usage state identity changed during open");
    }
    if opened.len() as usize > MAX_BYTES {
        return Err(err("too_large", "usage state exceeds 16 MiB limit"));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| err("plugin_unavailable", e.to_string()))?;
    if bytes.len() > MAX_BYTES {
        return Err(err("too_large", "usage state exceeds 16 MiB limit"));
    }
    Ok(Some(bytes))
}

/// Replace `path` atomically: a private folder, a 0600 temp file, a rename.
fn replace_file(path: &Path, bytes: &[u8]) -> Result<(), StateError> {
    let io = |e: std::io::Error| err("plugin_unavailable", e.to_string());
    let parent = path
        .parent()
        .ok_or_else(|| err("capability_denied", "path"))?;
    fs::create_dir_all(parent).map_err(io)?;
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(io)?;
    let temp = parent.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temp)
            .map_err(io)?;
        file.write_all(bytes).map_err(io)?;
        file.sync_all().map_err(io)?;
        fs::rename(&temp, path).map_err(io)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

impl UsageState {
    /// Check and pin the issued stores before the plugin is asked anything.
    pub fn prepare(
        pacer_home: &Path,
        stores: &[StateStore],
        budget: Arc<StagingBudget>,
        deadline: Instant,
    ) -> Result<Self, StateError> {
        if stores.len() > MAX_STORES {
            return invalid("too many usage state stores");
        }
        let home = fs::canonicalize(pacer_home)
            .map_err(|_| err("capability_denied", "usage state home is not available"))?;
        let mut pins: Vec<Pin> = Vec::new();
        let mut fixed: Vec<StateStore> = Vec::new();
        for store in stores {
            let id_ok = !store.id.is_empty()
                && store.id.len() <= 64
                && store
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
            if !id_ok || fixed.iter().any(|s| s.id == store.id) {
                return invalid("usage state store ids are 1-64 safe characters and unique");
            }
            if store.kind == StoreKind::Cursors
                && (store.version != Some(4)
                    || store.root.as_ref().is_none_or(|r| !r.is_absolute()))
            {
                return denied("cursor store descriptor is incomplete");
            }
            // Issued paths are spelled under the canonical home, so a link above them is refused.
            let path = if within(&home, &store.path) {
                store.path.clone()
            } else if within(pacer_home, &store.path) {
                home.join(store.path.strip_prefix(pacer_home).unwrap_or(Path::new("")))
            } else {
                return denied("usage state path is outside host home");
            };
            guard(&home, &path)?;
            let mut at = home.clone();
            let parent = path.parent().unwrap_or(&home).to_path_buf();
            let rest = parent
                .strip_prefix(&home)
                .map_err(|_| err("capability_denied", "path"))?;
            let mut chain = vec![at.clone()];
            for piece in rest.components() {
                at.push(piece);
                chain.push(at.clone());
            }
            for p in chain {
                match fs::symlink_metadata(&p) {
                    Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {
                        if !pins.iter().any(|x| x.path == p) {
                            pins.push(Pin {
                                path: p,
                                dev: m.dev(),
                                ino: m.ino(),
                            });
                        }
                    }
                    Ok(_) => return denied("usage state issuance identity is missing or changed"),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(e) => return Err(err("plugin_unavailable", e.to_string())),
                }
            }
            fixed.push(StateStore {
                path,
                ..store.clone()
            });
        }
        Ok(Self {
            pacer_home: home,
            stores: fixed,
            pins,
            lease: None,
            used: false,
            budget,
            deadline,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.stores.is_empty()
    }

    fn validate(&self) -> Result<(), StateError> {
        if Instant::now() >= self.deadline {
            return Err(err("plugin_timeout", "the call's deadline passed"));
        }
        for pin in &self.pins {
            let ok = fs::symlink_metadata(&pin.path)
                .is_ok_and(|m| m.is_dir() && m.dev() == pin.dev && m.ino() == pin.ino);
            if !ok {
                return denied("usage state issuance identity is missing or changed");
            }
        }
        Ok(())
    }

    fn close(&mut self) {
        if let Some(lease) = self.lease.take() {
            self.budget.release_bytes(lease.reserved);
        }
    }

    /// Answer one `capability.usage.state.*` request.
    pub fn answer(&mut self, operation: &str, params: &Value) -> Result<Value, StateError> {
        self.validate()?;
        match operation {
            "begin" => self.begin(params),
            "readChunk" | "stageChunk" | "commit" | "release" => self.leased(operation, params),
            _ => invalid("unknown usage state operation"),
        }
    }

    fn begin(&mut self, params: &Value) -> Result<Value, StateError> {
        if self.lease.is_some() || self.used {
            return denied("owning call already has a usage state lease");
        }
        let id = params["store"].as_str().unwrap_or("");
        let Some(store) = self.stores.iter().find(|s| s.id == id).cloned() else {
            return denied("usage state store is not authorized");
        };
        guard(&self.pacer_home, &store.path)?;
        let (snapshot, extra) = match store.kind {
            StoreKind::Cache => {
                let value = read_file(&store.path)?
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .unwrap_or(Value::Null);
                (
                    serde_json::to_vec(&value).unwrap_or_else(|_| b"null".to_vec()),
                    None,
                )
            }
            StoreKind::Cursors => {
                let files = Self::load_cursors(&store);
                let root = store.root.clone().unwrap_or_default();
                let kept: Map<String, Value> = files
                    .into_iter()
                    .filter(|(p, _)| within(&root, Path::new(p)))
                    .collect();
                (
                    serde_json::to_vec(&json!({"version": 4, "files": kept})).unwrap_or_default(),
                    Some(json!({"version": 4, "dirty": false})),
                )
            }
        };
        if snapshot.len() > MAX_BYTES {
            return Err(err("too_large", "usage state exceeds 16 MiB limit"));
        }
        if !self.budget.try_reserve_bytes(snapshot.len()) {
            return Err(err(
                "plugin_unavailable",
                "too many usage state transfers are in flight",
            ));
        }
        self.used = true;
        let lease = format!("lease-{}", uuid::Uuid::new_v4());
        let mut out = json!({"lease": lease, "bytes": snapshot.len()});
        if let (Some(extra), Some(o)) = (extra, out.as_object_mut()) {
            o.extend(extra.as_object().cloned().unwrap_or_default());
        }
        self.lease = Some(Lease {
            id: lease,
            store,
            reserved: snapshot.len(),
            snapshot,
            staged: Vec::new(),
        });
        Ok(out)
    }

    /// The valid entries of a cursor file; a missing, corrupt or other-version file is empty.
    fn load_cursors(store: &StateStore) -> Map<String, Value> {
        let Ok(Some(bytes)) = read_file(&store.path) else {
            return Map::new();
        };
        let Ok(Value::Object(o)) = serde_json::from_slice::<Value>(&bytes) else {
            return Map::new();
        };
        if o.get("version").and_then(Value::as_u64) != store.version.map(u64::from) {
            return Map::new();
        }
        o.get("files")
            .and_then(Value::as_object)
            .map(|f| {
                f.iter()
                    .filter(|(_, v)| valid_cursor(v))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn leased(&mut self, operation: &str, params: &Value) -> Result<Value, StateError> {
        let id = params["lease"].as_str().unwrap_or("");
        if self.lease.as_ref().is_none_or(|l| l.id != id) {
            return denied("unknown usage state lease");
        }
        match operation {
            "release" => {
                self.close();
                Ok(json!({"ok": true}))
            }
            "commit" => {
                let result = self.commit(params);
                self.close();
                result
            }
            "readChunk" => {
                let lease = self
                    .lease
                    .as_ref()
                    .ok_or_else(|| err("capability_denied", "lease"))?;
                let (offset, length) = (safe(&params["offset"]), safe(&params["length"]));
                match (offset, length) {
                    (Some(o), Some(l)) if l <= CHUNK && o + l <= lease.snapshot.len() => {
                        Ok(json!({"base64": STANDARD.encode(&lease.snapshot[o..o + l])}))
                    }
                    _ => invalid("invalid state read bounds"),
                }
            }
            _ => {
                let offset = safe(&params["offset"]);
                let text = params["base64"].as_str().unwrap_or("");
                let bytes = STANDARD
                    .decode(text)
                    .ok()
                    .filter(|b| STANDARD.encode(b) == text && !b.is_empty() && b.len() <= CHUNK);
                let lease = self
                    .lease
                    .as_mut()
                    .ok_or_else(|| err("capability_denied", "lease"))?;
                let Some(bytes) = bytes else {
                    return invalid("invalid state chunk encoding");
                };
                if offset != Some(lease.staged.len())
                    || lease.staged.len() + bytes.len() > MAX_BYTES
                {
                    return invalid("invalid or noncontiguous state chunk");
                }
                if !self.budget.try_reserve_bytes(bytes.len()) {
                    return Err(err(
                        "plugin_unavailable",
                        "too many usage state transfers are in flight",
                    ));
                }
                lease.reserved += bytes.len();
                lease.staged.extend_from_slice(&bytes);
                Ok(json!({"bytes": lease.staged.len()}))
            }
        }
    }

    fn commit(&mut self, params: &Value) -> Result<Value, StateError> {
        if params.get("dirty").is_some_and(|d| !d.is_boolean()) {
            return invalid("invalid cursor dirty marker");
        }
        let lease = self
            .lease
            .as_ref()
            .ok_or_else(|| err("capability_denied", "lease"))?;
        let store = lease.store.clone();
        if lease.staged.is_empty() {
            return invalid("usage state commit has no staged JSON");
        }
        match store.kind {
            StoreKind::Cache => {
                let value: Value = serde_json::from_slice(&lease.staged)
                    .map_err(|_| err("invalid_input", "invalid provider cache JSON"))?;
                let shape = value.as_object().is_some_and(|o| {
                    o.get("capturedAt")
                        .and_then(Value::as_f64)
                        .is_some_and(f64::is_finite)
                        && o.contains_key("value")
                });
                if !shape {
                    return invalid("invalid provider cache shape");
                }
                self.validate()?;
                guard(&self.pacer_home, &store.path)?;
                let bytes = lease.staged.clone();
                Ok(json!({"saved": replace_file(&store.path, &bytes).is_ok()}))
            }
            StoreKind::Cursors => {
                let projected: Value = serde_json::from_slice(&lease.staged)
                    .map_err(|_| err("invalid_input", "invalid cursor state JSON"))?;
                if projected["version"].as_u64() != Some(4) {
                    return invalid("invalid cursor state version");
                }
                let files = projected["files"]
                    .as_object()
                    .ok_or_else(|| err("invalid_input", "invalid cursor state JSON"))?;
                let root = store.root.clone().unwrap_or_default();
                for (path, cursor) in files {
                    if !valid_cursor(cursor) {
                        return invalid("invalid cursor entry");
                    }
                    if !allowed_cursor_path(&root, path) {
                        return denied("cursor state contains unauthorized log path");
                    }
                }
                let mut state = Self::load_cursors(&store);
                state.retain(|p, _| !within(&root, Path::new(p)));
                state.extend(files.clone());
                self.validate()?;
                guard(&self.pacer_home, &store.path)?;
                let text =
                    serde_json::to_vec(&json!({"version": 4, "files": state})).unwrap_or_default();
                if text.len() > MAX_BYTES {
                    return Ok(json!({"saved": false}));
                }
                Ok(json!({"saved": replace_file(&store.path, &text).is_ok()}))
            }
        }
    }
}

fn safe(value: &Value) -> Option<usize> {
    value
        .as_u64()
        .filter(|n| *n <= (1u64 << 53))
        .map(|n| n as usize)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::time::Duration;

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(dir.path()).unwrap().join("pacer");
        fs::create_dir_all(home.join("cache")).unwrap();
        (dir, home)
    }

    fn cache(home: &Path) -> StateStore {
        StateStore {
            id: "c".into(),
            path: home.join("cache/usage.json"),
            kind: StoreKind::Cache,
            version: None,
            root: None,
        }
    }

    fn open(home: &Path, stores: &[StateStore], budget: Arc<StagingBudget>) -> UsageState {
        UsageState::prepare(
            home,
            stores,
            budget,
            Instant::now() + Duration::from_secs(30),
        )
        .unwrap()
    }

    fn stage(s: &mut UsageState, lease: &str, text: &str) {
        s.answer(
            "stageChunk",
            &json!({"lease": lease, "offset": 0, "base64": STANDARD.encode(text)}),
        )
        .unwrap();
    }

    #[test]
    fn a_cache_round_trips_and_is_private() {
        let (_d, home) = setup();
        let mut s = open(&home, &[cache(&home)], StagingBudget::new(1 << 20));
        let b = s.answer("begin", &json!({"store": "c"})).unwrap();
        let lease = b["lease"].as_str().unwrap().to_owned();
        assert_eq!(b["bytes"], 4, "a missing cache is null");
        stage(&mut s, &lease, r#"{"capturedAt":5,"value":{"a":1}}"#);
        assert_eq!(
            s.answer("commit", &json!({"lease": lease})).unwrap(),
            json!({"saved": true})
        );
        let mode = fs::metadata(home.join("cache/usage.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let mut again = open(&home, &[cache(&home)], StagingBudget::new(1 << 20));
        let b = again.answer("begin", &json!({"store": "c"})).unwrap();
        let read = again
            .answer(
                "readChunk",
                &json!({"lease": b["lease"], "offset": 0, "length": b["bytes"]}),
            )
            .unwrap();
        let text =
            String::from_utf8(STANDARD.decode(read["base64"].as_str().unwrap()).unwrap()).unwrap();
        assert!(text.contains("capturedAt"));
    }

    #[test]
    fn bad_commits_and_unissued_stores_are_refused() {
        let (_d, home) = setup();
        let mut s = open(&home, &[cache(&home)], StagingBudget::new(1 << 20));
        assert_eq!(
            s.answer("begin", &json!({"store": "other"}))
                .unwrap_err()
                .code,
            "capability_denied"
        );
        let b = s.answer("begin", &json!({"store": "c"})).unwrap();
        let lease = b["lease"].as_str().unwrap().to_owned();
        assert_eq!(
            s.answer("begin", &json!({"store": "c"})).unwrap_err().code,
            "capability_denied",
            "one lease"
        );
        stage(&mut s, &lease, r#"{"nope":1}"#);
        assert_eq!(
            s.answer("commit", &json!({"lease": lease}))
                .unwrap_err()
                .code,
            "invalid_input"
        );
        assert_eq!(
            s.answer(
                "readChunk",
                &json!({"lease": lease, "offset": 0, "length": 1})
            )
            .unwrap_err()
            .code,
            "capability_denied",
            "closed"
        );
    }

    #[test]
    fn a_link_in_the_path_or_a_swapped_folder_is_refused() {
        let (_d, home) = setup();
        let outside = home.parent().unwrap().join("outside");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, home.join("linked")).unwrap();
        let store = StateStore {
            path: home.join("linked/u.json"),
            ..cache(&home)
        };
        assert!(
            UsageState::prepare(
                &home,
                &[store],
                StagingBudget::new(1 << 20),
                Instant::now() + Duration::from_secs(5)
            )
            .is_err()
        );
        let escape = StateStore {
            path: home.join("../x.json"),
            ..cache(&home)
        };
        assert!(
            UsageState::prepare(
                &home,
                &[escape],
                StagingBudget::new(1 << 20),
                Instant::now() + Duration::from_secs(5)
            )
            .is_err()
        );
        let mut s = open(&home, &[cache(&home)], StagingBudget::new(1 << 20));
        fs::rename(home.join("cache"), home.join("cache-old")).unwrap();
        fs::create_dir(home.join("cache")).unwrap();
        assert_eq!(
            s.answer("begin", &json!({"store": "c"})).unwrap_err().code,
            "capability_denied"
        );
    }

    #[test]
    fn cursors_keep_only_allowed_rollout_logs() {
        let (_d, home) = setup();
        let logs = home.parent().unwrap().join("logs");
        fs::create_dir_all(&logs).unwrap();
        let good = logs.join("rollout-1.jsonl");
        fs::write(&good, "x").unwrap();
        let other = logs.join("notes.txt");
        fs::write(&other, "x").unwrap();
        let store = StateStore {
            id: "k".into(),
            path: home.join("cache/cursors.json"),
            kind: StoreKind::Cursors,
            version: Some(4),
            root: Some(logs.clone()),
        };
        let cursor = json!({"size": 10, "mtime": 1, "inode": 2, "offset": 5, "aggregate": null});
        let mut s = open(
            &home,
            std::slice::from_ref(&store),
            StagingBudget::new(1 << 20),
        );
        let b = s.answer("begin", &json!({"store": "k"})).unwrap();
        let lease = b["lease"].as_str().unwrap().to_owned();
        stage(
            &mut s,
            &lease,
            &json!({"version": 4, "files": {other.to_string_lossy(): cursor}}).to_string(),
        );
        assert_eq!(
            s.answer("commit", &json!({"lease": lease}))
                .unwrap_err()
                .code,
            "capability_denied"
        );
        let mut s = open(&home, &[store], StagingBudget::new(1 << 20));
        let b = s.answer("begin", &json!({"store": "k"})).unwrap();
        let lease = b["lease"].as_str().unwrap().to_owned();
        stage(
            &mut s,
            &lease,
            &json!({"version": 4, "files": {good.to_string_lossy(): cursor}}).to_string(),
        );
        assert_eq!(
            s.answer("commit", &json!({"lease": lease, "dirty": true}))
                .unwrap(),
            json!({"saved": true})
        );
    }

    #[test]
    fn staging_draws_on_the_host_budget() {
        let (_d, home) = setup();
        let budget = StagingBudget::new(100);
        let mut s = open(&home, &[cache(&home)], budget.clone());
        let b = s.answer("begin", &json!({"store": "c"})).unwrap();
        let lease = b["lease"].as_str().unwrap().to_owned();
        let big = STANDARD.encode(vec![b' '; 200]);
        assert_eq!(
            s.answer(
                "stageChunk",
                &json!({"lease": lease, "offset": 0, "base64": big})
            )
            .unwrap_err()
            .code,
            "plugin_unavailable"
        );
        drop(s);
        assert_eq!(budget.used(), 0);
    }
}
