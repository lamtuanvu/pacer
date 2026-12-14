//! Step artifacts: private blobs, jailed nonblocking reads and transactional metadata.
use crate::{db, model::new_id};
use nix::fcntl::OFlag;
use pacer_foundation::js_semantics::JsTrim;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::defs::internal;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub const FILE_LIMIT: u64 = 10 * 1024 * 1024;
pub const RUN_LIMIT: u64 = 200 * 1024 * 1024;
fn error(code: Code, text: impl Into<String>) -> CoreError {
    CoreError::new(code, text.into())
}
fn unavailable(_: std::io::Error) -> CoreError {
    error(Code::Unavailable, "failed to store artifact")
}
fn private_dir(path: &Path) -> Result<(), CoreError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(unavailable)
}
pub fn valid_id(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix).is_some_and(|s| {
        s.len() == 10
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
    })
}
fn root(ctx: &Ctx, run: &str) -> PathBuf {
    ctx.pacer_home.join("runs").join(run).join("artifacts")
}
pub fn evidence_dir(ctx: &Ctx, run: &str, request: &str) -> Result<PathBuf, CoreError> {
    let hash = format!("{:x}", Sha256::digest(request.as_bytes()));
    let dir = ctx
        .pacer_home
        .join("runs")
        .join(run)
        .join("evidence")
        .join(&hash[..16]);
    private_dir(&dir)?;
    Ok(dir)
}
fn mime(name: &str) -> &'static str {
    match Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "html" | "htm" => "text/html; charset=utf-8",
        "json" => "application/json",
        "md" | "txt" | "log" => "text/plain; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}
fn regular() -> CoreError {
    error(Code::NotAllowed, "artifact source must be a regular file")
}
fn source(
    ctx: &Ctx,
    db: &Connection,
    task: &str,
    run: &str,
    requested: &str,
) -> Result<(File, String), CoreError> {
    if requested.js_trim().is_empty() {
        return Err(error(Code::InvalidInput, "path is required"));
    }
    let outside = || {
        error(
            Code::NotAllowed,
            "path is outside the task worktree and evidence directory",
        )
    };
    if requested.split(['/', '\\']).any(|s| s == "..") {
        return Err(outside());
    }
    let path = std::path::absolute(requested).map_err(unavailable)?;
    let parent = path
        .parent()
        .and_then(|p| fs::canonicalize(p).ok())
        .ok_or_else(|| error(Code::NotFound, "artifact source file not found"))?;
    let evidence = ctx.pacer_home.join("runs").join(run).join("evidence");
    private_dir(&evidence)?;
    let task = db::read_task(db, task)?;
    let worktree = task
        .as_ref()
        .and_then(|t| t["worktree"].as_str())
        .map(PathBuf::from);
    let roots = [worktree, Some(evidence)];
    if !roots
        .iter()
        .flatten()
        .filter_map(|r| fs::canonicalize(r).ok())
        .filter(|r| r.is_dir())
        .any(|r| parent.starts_with(r))
    {
        return Err(outside());
    }
    let name = path
        .file_name()
        .ok_or_else(regular)?
        .to_string_lossy()
        .into_owned();
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(parent.join(&name))
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                error(Code::NotFound, "artifact source file not found")
            } else {
                regular()
            }
        })?;
    let st = file.metadata().map_err(unavailable)?;
    if !st.is_file() {
        return Err(regular());
    }
    if st.len() > FILE_LIMIT {
        return Err(error(
            Code::TooLarge,
            format!("artifact exceeds {FILE_LIMIT} bytes"),
        ));
    }
    Ok((file, name))
}
/// Count every read byte, including files growing after the initial fstat.
fn copy_capped(src: &mut impl Read, dst: &mut impl Write, cap: u64) -> Result<u64, CoreError> {
    let mut buf = [0u8; 64 * 1024];
    let mut copied = 0;
    loop {
        let n = src.read(&mut buf).map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                regular()
            } else {
                unavailable(e)
            }
        })?;
        if n == 0 {
            return Ok(copied);
        }
        copied += n as u64;
        if copied > cap {
            return Err(error(
                Code::TooLarge,
                format!("artifact exceeds {cap} bytes"),
            ));
        }
        dst.write_all(&buf[..n]).map_err(unavailable)?;
    }
}
/// Only stale temps or temps whose writer has died may be reclaimed.
pub fn clean_orphan_tmp(root: &Path, now: f64) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((_, tail)) = name.rsplit_once(".tmp-") else {
            continue;
        };
        let Some((pid, nonce)) = tail.split_once('-') else {
            continue;
        };
        if nonce.is_empty() || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Ok(pid) = pid.parse::<i32>() else {
            continue;
        };
        if pid <= 0 {
            continue;
        }
        let age = fs::symlink_metadata(entry.path())
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|t| now - t.as_secs_f64());
        let alive = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None)
            != Err(nix::errno::Errno::ESRCH);
        if age.is_some_and(|age| age < 600.0) && alive {
            continue;
        }
        let _ = fs::remove_file(entry.path());
    }
}
fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"id":r.get::<_,String>(0)?,"runId":r.get::<_,String>(1)?,"stepId":r.get::<_,String>(2)?,"attempt":r.get::<_,i64>(3)?,"label":r.get::<_,String>(4)?,"name":r.get::<_,String>(5)?,"mime":r.get::<_,String>(6)?,"size":r.get::<_,i64>(7)?,"createdAt":crate::model::num(r.get::<_,f64>(8)?)}),
    )
}
const COLUMNS: &str = "id, run_id, step_id, attempt, label, name, mime, size, created_at";
pub fn list(db: &Connection, run: &str) -> Result<Vec<Value>, CoreError> {
    let mut s = db
        .prepare(&format!(
            "SELECT {COLUMNS} FROM workflow_artifacts WHERE run_id = ? ORDER BY created_at, id"
        ))
        .map_err(internal)?;
    s.query_map([run], row)
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)
}
pub fn exist(db: &Connection, run: &str, ids: &[String]) -> Result<bool, CoreError> {
    for id in ids {
        if !valid_id(id, "art_")
            || !db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM workflow_artifacts WHERE run_id = ? AND id = ?)",
                    params![run, id],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(internal)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}
/// Metadata and opened blob for authenticated HTTP. Never expose the local path.
pub fn get(ctx: &Ctx, run: &str, id: &str) -> Result<(Value, File), CoreError> {
    if !valid_id(run, "run_") || !valid_id(id, "art_") {
        return Err(error(Code::NotFound, "unknown artifact"));
    }
    let db = db::open(ctx)?;
    db::require_run(&db, run)?;
    let meta = db
        .query_row(
            &format!("SELECT {COLUMNS} FROM workflow_artifacts WHERE run_id = ? AND id = ?"),
            params![run, id],
            row,
        )
        .optional()
        .map_err(internal)?
        .ok_or_else(|| error(Code::NotFound, format!("unknown artifact {id}")))?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(root(ctx, run).join(id))
        .map_err(|_| error(Code::NotFound, format!("unknown artifact {id}")))?;
    if !file.metadata().map_err(unavailable)?.is_file() {
        return Err(regular());
    }
    Ok((meta, file))
}
/// Copy outside the DB transaction, then serialize quota and row insertion with rename.
pub fn store(ctx: &Ctx, task: &str, requested: &str, label: &str) -> Result<Value, CoreError> {
    if label.js_trim().is_empty() || label.encode_utf16().count() > 256 {
        return Err(error(Code::InvalidInput, "label must be 1..256 characters"));
    }
    let mut db = db::open(ctx)?;
    let step = db::step_by_task(&db, task)?.ok_or_else(|| {
        error(
            Code::NotFound,
            format!("task {task} is not a workflow step"),
        )
    })?;
    let run = db::require_run(&db, &step.key.run_id)?;
    let (mut src, name) = source(ctx, &db, task, &run.id, requested)?;
    let id = new_id("art_");
    let root = root(ctx, &run.id);
    private_dir(&root)?;
    // Temp ages, like TS Date.now(), must share the filesystem mtime clock.
    clean_orphan_tmp(&root, pacer_foundation::ctx::unix_now());
    let dest = root.join(&id);
    let tmp = root.join(format!(
        "{id}.tmp-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut renamed = false;
    let result = (|| {
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(unavailable)?;
        let copied = copy_capped(&mut src, &mut out, FILE_LIMIT)?;
        drop(out);
        db::immediate(&mut db, |tx| {
            let used: i64 = tx
                .query_row(
                    "SELECT COALESCE(SUM(size),0) FROM workflow_artifacts WHERE run_id = ?",
                    [&run.id],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if used.saturating_add(copied as i64) > RUN_LIMIT as i64 {
                return Err(error(
                    Code::TooLarge,
                    format!("run artifacts would exceed {RUN_LIMIT} bytes"),
                ));
            }
            fs::rename(&tmp, &dest).map_err(unavailable)?;
            renamed = true;
            tx.execute("INSERT INTO workflow_artifacts(id,run_id,step_id,attempt,label,name,mime,size,created_at) VALUES (?,?,?,?,?,?,?,?,?)",params![id,run.id,step.key.step_id,step.key.attempt,label.js_trim(),name,mime(&name),copied as i64,ctx.now]).map_err(internal)?;
            Ok(())
        })?;
        Ok(
            json!({"id":id,"label":label.js_trim(),"name":name,"mime":mime(&name),"size":copied,"stepId":step.key.step_id}),
        )
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
        if renamed {
            let _ = fs::remove_file(&dest);
        }
    }
    result
}

#[cfg(test)]
#[path = "tests/artifacts.rs"]
mod tests;
