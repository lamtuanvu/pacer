//! Secure workspace file reads (`src/session/files.ts`, `src/session/openat.ts`).
#![allow(clippy::result_large_err)]
use pacer_foundation::Ctx;
use pacer_foundation::api::{Code, CoreError};
use pacer_js_json::quoted::utf16;
use pacer_sessions::operations::{FileReference, file_reference};
use pacer_store::{TaskStore, is_task_id};
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Component, Path};

const MAX_FILE_BYTES: u64 = 512 * 1024;

fn js_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn inside(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    rel.components().all(|c| c != Component::ParentDir)
}

/// True when `root` is within one pacer task worktree,
/// `<state>/worktrees/<repo>-<8 hex>/<task id>` (`insideTaskWorktree` in `src/session/files.ts`);
/// the per-repo and worktrees directories never qualify.
fn inside_task_worktree(ctx: &Ctx, state: &Path, root: &Path) -> bool {
    let worktrees = state.join("worktrees");
    let task_worktrees = ctx.pacer_home.join("worktrees");
    let Ok(info) = std::fs::symlink_metadata(&task_worktrees) else {
        return false;
    };
    if !info.is_dir() || std::fs::canonicalize(&task_worktrees).ok().as_deref() != Some(&worktrees)
    {
        return false;
    }
    if !inside(&worktrees, root) {
        return false;
    }
    let Ok(rel) = root.strip_prefix(&worktrees) else {
        return false;
    };
    let mut parts = rel.components();
    let Some(tag) = parts.next().and_then(|c| c.as_os_str().to_str()) else {
        return false;
    };
    let Some(task) = parts.next().and_then(|c| c.as_os_str().to_str()) else {
        return false;
    };
    let bytes = tag.as_bytes();
    bytes.len() >= 9
        && bytes[bytes.len() - 9] == b'-'
        && bytes[bytes.len() - 8..]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
        && is_task_id(task)
}

fn unavailable() -> CoreError {
    CoreError::new(
        Code::NotAllowed,
        "File is unavailable or cannot be previewed",
    )
}

#[cfg(unix)]
fn read_workspace_file(
    root: &Path,
    components: &[&str],
    denied: Option<(u64, u64)>,
    expected_root: (u64, u64),
) -> Result<(Vec<u8>, u64, String), CoreError> {
    use nix::fcntl::{OFlag, openat};
    use nix::sys::stat::{Mode, fstat};
    use std::os::fd::OwnedFd;
    if components.is_empty()
        || components
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == ".." || p.contains('/') || p.contains('\0'))
    {
        return Err(CoreError::new(
            Code::NotAllowed,
            "File is unavailable or cannot be previewed",
        ));
    }
    let mut dir = OwnedFd::from(
        std::fs::File::open(root)
            .map_err(|_| CoreError::new(Code::NotFound, "Session workspace is unavailable"))?,
    );
    let opened = fstat(&dir).map_err(|_| {
        CoreError::new(
            Code::NotAllowed,
            "File is unavailable or cannot be previewed",
        )
    })?;
    if opened.st_mode & nix::libc::S_IFMT != nix::libc::S_IFDIR
        || (opened.st_dev as u64, opened.st_ino as u64) != expected_root
    {
        return Err(CoreError::new(
            Code::NotAllowed,
            "File is unavailable or cannot be previewed",
        ));
    }
    if let Some((dev, ino)) = denied
        && (opened.st_dev as u64, opened.st_ino as u64) == (dev, ino)
    {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Private Pacer state cannot be previewed",
        ));
    }
    for (index, part) in components.iter().enumerate() {
        let last = index + 1 == components.len();
        let mut oflags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
        if !last {
            oflags |= OFlag::O_DIRECTORY;
        } else {
            oflags |= OFlag::O_NONBLOCK;
        }
        let fd = openat(&dir, *part, oflags, Mode::empty()).map_err(|_| {
            CoreError::new(
                Code::NotAllowed,
                "File is unavailable or cannot be previewed",
            )
        })?;
        let info = fstat(&fd).map_err(|_| {
            CoreError::new(
                Code::NotAllowed,
                "File is unavailable or cannot be previewed",
            )
        })?;
        if last {
            // Only a regular file: a FIFO, socket, device or directory is refused before any read.
            if info.st_mode & nix::libc::S_IFMT != nix::libc::S_IFREG {
                return Err(unavailable());
            }
            if info.st_size as u64 > MAX_FILE_BYTES {
                return Err(CoreError::new(
                    Code::TooLarge,
                    "File is too large to preview",
                ));
            }
            let mut file = std::fs::File::from(fd);
            let mut bytes = vec![0u8; info.st_size as usize];
            file.read_exact(&mut bytes).map_err(|_| unavailable())?;
            let after = fstat(&file).map_err(|_| unavailable())?;
            if after.st_size != info.st_size
                || (after.st_mtime, after.st_mtime_nsec) != (info.st_mtime, info.st_mtime_nsec)
            {
                // "File changed while reading" in TypeScript, reported as unavailable.
                return Err(unavailable());
            }
            let modified = format!("{}:{}:{}", info.st_ino, info.st_size, info.st_mtime);
            return Ok((bytes, info.st_size as u64, modified));
        }
        if info.st_mode & nix::libc::S_IFDIR == 0 {
            return Err(CoreError::new(
                Code::NotAllowed,
                "File is unavailable or cannot be previewed",
            ));
        }
        if let Some((dev, ino)) = denied
            && (info.st_dev as u64, info.st_ino as u64) == (dev, ino)
        {
            return Err(CoreError::new(
                Code::NotAllowed,
                "Private Pacer state cannot be previewed",
            ));
        }
        dir = fd;
    }
    Err(CoreError::new(
        Code::NotAllowed,
        "File is unavailable or cannot be previewed",
    ))
}

#[cfg(not(unix))]
fn read_workspace_file(
    _root: &Path,
    _components: &[&str],
    _denied: Option<(u64, u64)>,
    _expected_root: (u64, u64),
) -> Result<(Vec<u8>, u64, String), CoreError> {
    Err(CoreError::new(
        Code::NotAllowed,
        "File is unavailable or cannot be previewed",
    ))
}

pub fn read_session_file(
    ctx: &Ctx,
    id: &str,
    attempt: f64,
    reference: &str,
) -> Result<Value, CoreError> {
    if !is_task_id(id) {
        return Err(CoreError::new(Code::UnknownTask, "Session not found"));
    }
    let mut store = TaskStore::open(&ctx.pacer_home)
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    let Some(task) = store
        .read(id)
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
    else {
        return Err(CoreError::new(Code::UnknownTask, "Session not found"));
    };
    let run = task.get("run");
    if !js_truthy(run) {
        return Err(CoreError::new(
            Code::Conflict,
            "This session attempt has changed; refresh it",
        ));
    }
    if run.and_then(|r| r.get("attempt")).and_then(Value::as_f64) != Some(attempt) {
        return Err(CoreError::new(
            Code::Conflict,
            "This session attempt has changed; refresh it",
        ));
    }
    if js_truthy(run.and_then(|r| r.get("host")))
        || task.get("backend").and_then(Value::as_str) == Some("orca")
    {
        return Err(CoreError::new(
            Code::NotAllowed,
            "This session's files are not available here",
        ));
    }
    let units = utf16(reference);
    let FileReference { name, line, column } = file_reference(&units).map_err(|error| {
        CoreError::new(
            Code::InvalidInput,
            match error {
                pacer_sessions::operations::ReferenceError::Location => "Invalid file location",
                pacer_sessions::operations::ReferenceError::Reference => "Invalid file reference",
            },
        )
    })?;
    let name = String::from_utf16_lossy(name);
    let root = run
        .and_then(|r| r.get("workdir"))
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::new(Code::NotFound, "Session workspace is unavailable"))?;
    let root = std::fs::canonicalize(root)
        .map_err(|_| CoreError::new(Code::NotFound, "Session workspace is unavailable"))?;
    #[cfg(unix)]
    let root_meta = {
        use std::os::unix::fs::MetadataExt;
        let m = root
            .metadata()
            .map_err(|_| CoreError::new(Code::NotFound, "Session workspace is unavailable"))?;
        (m.dev(), m.ino())
    };
    let absolute = root.join(&name);
    if !inside(&root, &absolute) || absolute == root {
        return Err(CoreError::new(
            Code::NotAllowed,
            "File is outside the session workspace",
        ));
    }
    let mut denied = None;
    if let Ok(state) = std::fs::canonicalize(&ctx.pacer_home) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let Ok(m) = state.metadata() {
                denied = Some((m.dev(), m.ino()));
            }
        }
        let own = inside_task_worktree(ctx, &state, &root);
        let is_private = |target: &Path| inside(&state, target) && !(own && inside(&root, target));
        if is_private(&absolute) {
            return Err(CoreError::new(
                Code::NotAllowed,
                "Private Pacer state cannot be previewed",
            ));
        }
        if let Ok(real) = std::fs::canonicalize(&absolute)
            && is_private(&real)
        {
            return Err(CoreError::new(
                Code::NotAllowed,
                "Private Pacer state cannot be previewed",
            ));
        }
    }
    let rel = absolute
        .strip_prefix(&root)
        .map_err(|_| CoreError::new(Code::NotAllowed, "File is outside the session workspace"))?
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let components: Vec<&str> = rel.iter().map(String::as_str).collect();
    let (bytes, size, modified) = read_workspace_file(&root, &components, denied, root_meta)
        .map_err(|error| {
            if absolute.exists() {
                error
            } else {
                CoreError::new(
                    Code::NotFound,
                    "File no longer exists in this session workspace",
                )
            }
        })?;
    if bytes.contains(&0) {
        return Err(CoreError::new(
            Code::InvalidInput,
            "Binary files cannot be previewed",
        ));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| CoreError::new(Code::InvalidInput, "File is not UTF-8 text"))?;
    let path = rel.join("/");
    let kind = if Path::new(&path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
    {
        "markdown"
    } else if Path::new(&path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"))
    {
        "html"
    } else {
        "code"
    };
    let mut out = json!({
        "path": path,
        "kind": kind,
        "text": text,
        "size": size,
        "modified": modified,
    });
    if let Some(line) = line {
        out["line"] = json!(line);
    }
    if let Some(column) = column {
        out["column"] = json!(column);
    }
    Ok(out)
}
