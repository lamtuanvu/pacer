//! Bounded stat-signature cache matching TS. Hashes and parsed indexes, never bytes.
use crate::{files, internal, invalid};
use pacer_foundation::api::{Code, CoreError};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::Metadata,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};
type Key = (PathBuf, String);
type Signature = (u64, u64, u64, i64, i64, i64, i64);
#[derive(Clone)]
pub(crate) struct Summary {
    pub hash: Option<String>,
    pub problem: Option<&'static str>,
    pub index: Option<Result<Value, String>>,
}
struct Entry {
    sig: Signature,
    summary: Summary,
}
static CACHE: LazyLock<Mutex<HashMap<Key, Entry>>> = LazyLock::new(Mutex::default);
#[cfg(test)]
static READS: LazyLock<Mutex<HashMap<Key, usize>>> = LazyLock::new(Mutex::default);
fn signature(m: &Metadata) -> Signature {
    (
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}
pub(crate) fn read(root: &Path, rel: &str) -> Result<(Summary, Option<Vec<u8>>), CoreError> {
    let file = crate::jail::read(&crate::jail::root(root)?, rel)?;
    let meta = file.metadata().map_err(internal)?;
    if !meta.is_file() || meta.nlink() > 1 {
        return Err(invalid("file must be regular and have only one hard link"));
    }
    let sig = signature(&meta);
    let key = (root.to_path_buf(), rel.to_owned());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = cache.get(&key).filter(|e| e.sig == sig) {
        return Ok((entry.summary.clone(), None));
    }
    #[cfg(test)]
    {
        *READS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key.clone())
            .or_default() += 1;
    }
    let bytes = match files::read_file(file, files::BOARD_LIMIT) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.code == Code::TooLarge => None,
        Err(e) => return Err(e),
    };
    let summary = Summary {
        hash: bytes.as_ref().map(|b| files::hash(b)),
        problem: bytes.is_none().then_some("too_large"),
        index: if rel == "canvas.json" {
            bytes
                .as_ref()
                .map(|b| crate::schema::parse(b).map_err(|e| e.message))
        } else {
            None
        },
    };
    if cache.len() >= 20_000 {
        cache.clear();
    }
    cache.insert(
        key,
        Entry {
            sig,
            summary: summary.clone(),
        },
    );
    Ok((summary, bytes))
}
#[cfg(test)]
pub(crate) fn reads(root: &Path, rel: &str) -> usize {
    READS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(root.to_path_buf(), rel.to_owned()))
        .copied()
        .unwrap_or_default()
}
