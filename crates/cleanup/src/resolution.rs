//! R57: a partial or failed task whose changes are already on its base, or whose worktree is
//! gone, becomes `resolved`. Checked at most every 60 s per task.
use crate::{
    auto::auto_clean_task,
    chain::{id, state, truthy},
};
use pacer_foundation::Ctx;
use pacer_repos::git_read_unmarked;
use pacer_store::TaskStore;
use serde_json::{Value, json};
use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use std::{collections::HashMap, fs, io, path::Path, sync::Mutex, time::Duration};

const READ: Duration = Duration::from_secs(2);
const EVERY_S: f64 = 60.0;

fn exists(path: &str) -> io::Result<bool> {
    match fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(20) => Ok(false),
        Err(e) => Err(e),
    }
}

/// One git read that must succeed: the stdout, or `Err` on a failure or a timeout.
fn git(dir: &str, args: &[&str]) -> Result<String, ()> {
    match git_read_unmarked(dir, args, READ) {
        Some((0, out)) => Ok(out),
        _ => Err(()),
    }
}

/// The blob id git would give `bytes`.
fn blob_hash(format: &str, bytes: &[u8]) -> String {
    let header = format!("blob {}\0", bytes.len());
    let hex = |digest: &[u8]| {
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    if format == "sha256" {
        hex(&Sha256::new()
            .chain_update(header)
            .chain_update(bytes)
            .finalize())
    } else {
        hex(&Sha1::new()
            .chain_update(header)
            .chain_update(bytes)
            .finalize())
    }
}

/// Compares committed and untracked bytes with the base tip. A failed or timed-out read never
/// resolves work.
fn compare_worktree(ctx: &Ctx, t: &Value) -> Result<Option<String>, ()> {
    let Some(worktree) = t
        .pointer("/result/worktree")
        .filter(|v| truthy(Some(v)))
        .or_else(|| t.get("worktree").filter(|v| truthy(Some(v))))
        .and_then(Value::as_str)
    else {
        return Ok(None);
    };
    if !exists(worktree).map_err(|_| ())? {
        return Ok(Some("worktree removed".to_owned()));
    }
    if t.pointer("/placement/mode").and_then(Value::as_str) == Some("current") {
        return Ok(None);
    }
    let repo = t
        .pointer("/brief/repo")
        .and_then(Value::as_str)
        .unwrap_or("");
    let worker = fs::canonicalize(worktree).map_err(|_| ())?;
    if worker == fs::canonicalize(repo).map_err(|_| ())? {
        return Ok(None);
    }
    let root = git(worktree, &["rev-parse", "--show-toplevel"])?
        .trim()
        .to_owned();
    let configured = || {
        pacer_config::strategy::load_strategy(&ctx.pacer_home)
            .ok()
            .and_then(|s| {
                s.pointer("/execution/base_branch")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
    };
    let base = match t
        .get("baseBranch")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        Some(base) => base.to_owned(),
        None => match configured() {
            Some(base) => base,
            None => git(repo, &["symbolic-ref", "--short", "HEAD"])?
                .trim()
                .to_owned(),
        },
    };
    let tip = git(
        &root,
        &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
    )?
    .trim()
    .to_owned();
    let ancestor = git(&root, &["merge-base", "HEAD", &tip])?.trim().to_owned();
    let mut paths: Vec<String> = Vec::new();
    for out in [
        git(&root, &["diff", "--name-only", "-z", &ancestor, "--"])?,
        git(&root, &["ls-files", "--others", "--exclude-standard", "-z"])?,
    ] {
        for path in out.split('\0').filter(|p| !p.is_empty()) {
            if !paths.iter().any(|seen| seen == path) {
                paths.push(path.to_owned());
            }
        }
    }
    if paths.is_empty() {
        return Ok(None);
    }
    let format = git(&root, &["rev-parse", "--show-object-format"])?
        .trim()
        .to_owned();
    if !["sha1", "sha256"].contains(&format.as_str()) {
        return Ok(None);
    }
    for path in &paths {
        let tree = git(&root, &["ls-tree", "-z", &tip, "--", path])?;
        let expected = tree.split_once(" blob ").and_then(|(mode, rest)| {
            let (hash, _) = rest.split_once('\t')?;
            (mode.bytes().all(|b| b.is_ascii_digit())
                && !hash.is_empty()
                && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .then(|| hash.to_owned())
        });
        if !tree.is_empty() && expected.is_none() {
            return Ok(None);
        }
        let file = Path::new(&root).join(path);
        if !file.exists() {
            if expected.is_some() {
                return Ok(None);
            }
            continue;
        }
        let Some(expected) = expected else {
            return Ok(None);
        };
        let bytes = fs::read(&file).map_err(|_| ())?;
        if blob_hash(&format, &bytes) != expected {
            return Ok(None);
        }
    }
    Ok(Some(format!("already on {base}")))
}

/// `resolutionReason`: why this task counts as resolved, or `None`.
pub fn resolution_reason(ctx: &Ctx, t: &Value) -> Option<String> {
    if truthy(t.get("review")) {
        return Some("reviewed".to_owned());
    }
    compare_worktree(ctx, t).ok().flatten()
}

/// Remembers when each task was last compared, so a task is checked at most every 60 s.
#[derive(Default)]
pub struct Resolver {
    checked: Mutex<HashMap<String, f64>>,
}

impl Resolver {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolves the task when it can be, then cleans its worktree. Returns the record as it
    /// stands afterwards.
    pub fn resolve_task(&self, ctx: &Ctx, t: &Value) -> Value {
        if truthy(t.get("resolved")) || !["partial", "failed"].contains(&state(t)) {
            return t.clone();
        }
        let key = format!("{}/{}", ctx.pacer_home.display(), id(t));
        {
            let mut checked = self.checked.lock().unwrap_or_else(|e| e.into_inner());
            let last = checked.get(&key).copied();
            if !truthy(t.get("review"))
                && last.is_some_and(|last| ctx.now >= last && ctx.now - last < EVERY_S)
            {
                return t.clone();
            }
            checked.insert(key, ctx.now);
        }
        let reason = resolution_reason(ctx, t);
        let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
            return t.clone();
        };
        let Ok(Some(current)) = store.read(id(t)) else {
            return t.clone();
        };
        let resolved = if truthy(current.get("review")) {
            Some("reviewed".to_owned())
        } else if truthy(current.get("resolved")) {
            None
        } else if ["partial", "failed"].contains(&state(&current)) {
            reason
        } else {
            None
        };
        let Some(resolved) =
            resolved.filter(|r| current.get("resolved").and_then(Value::as_str) != Some(r))
        else {
            return current;
        };
        let updated = store
            .update_current(id(t), ctx.now, |task| {
                task["resolved"] = json!(resolved);
                Ok(())
            })
            .unwrap_or(current);
        if !truthy(t.get("resolved")) {
            auto_clean_task(ctx, id(t));
        }
        updated
    }
}
