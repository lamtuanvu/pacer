//! The directory a task's worktree lives in, checked before anything is deleted.
//!
//! A worktree is `<home>/worktrees/<repo-tag>/<task-id>`. The tag and task directories may not
//! be symlinks. Folders above the worktrees folder may be (a linked home), and the worktrees
//! folder itself may be a symlink (moved to another disk); that is reported so the direct
//! delete refuses it. Every check uses `symlink_metadata`; nothing here follows a link out of
//! the root.
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub const NOT_OWN_WORKTREE: &str = "worktree path is not this task's worktree; not deleted";
pub const WORKTREE_CHANGED: &str = "worktree changed during cleanup; not deleted";
const NOT_A_DIRECTORY: &str = "worktrees folder is not a directory; not deleted";

/// Name prefix of a task worktree moved aside for deletion, directly inside the worktrees folder.
pub const DELETE_PREFIX: &str = ".pacer-delete-";

/// A directory checked by [`verified_task_worktree_root`], identified by device and inode.
#[derive(Debug, Clone)]
pub struct DirId {
    pub path: PathBuf,
    dev: u64,
    ino: u64,
}

#[derive(Debug, Clone)]
pub struct OwnRoot {
    /// `<worktrees>/<tag>/<id>` under the root as configured.
    pub path: PathBuf,
    /// The same directory under the canonical worktrees root.
    pub real: PathBuf,
    pub exists: bool,
    pub symlinked_root: bool,
    /// The three checked directories (root, tag, task), pinned for [`unchanged_dirs`].
    pub ids: Vec<DirId>,
}

#[derive(Debug, Clone)]
pub enum Verified {
    Own(OwnRoot),
    Invalid(&'static str),
}

fn absent(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotFound) || error.raw_os_error() == Some(20)
}

/// `path.normalize(path) === path` for an absolute path: no `.`, `..`, empty or repeated parts.
fn normalized(path: &str) -> bool {
    Path::new(path)
        .components()
        .collect::<PathBuf>()
        .as_os_str()
        == std::ffi::OsStr::new(path)
}

/// This task's own worktree root, or why the recorded path `wt` is not it.
pub fn verified_task_worktree_root(
    worktrees: &Path,
    task_id: &str,
    wt: &str,
) -> io::Result<Verified> {
    let root = worktrees.to_string_lossy().into_owned();
    let Some(rest) = wt.strip_prefix(&format!("{root}/")) else {
        return Ok(Verified::Invalid(NOT_OWN_WORKTREE));
    };
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() < 2
        || parts.iter().any(|p| matches!(*p, "" | "." | ".."))
        || parts[1] != task_id
        || !normalized(wt)
    {
        return Ok(Verified::Invalid(NOT_OWN_WORKTREE));
    }
    let (tag, id) = (parts[0], parts[1]);
    let path = worktrees.join(tag).join(id);
    let gone = |real: PathBuf, symlinked_root: bool| {
        Verified::Own(OwnRoot {
            path: path.clone(),
            real,
            exists: false,
            symlinked_root,
            ids: Vec::new(),
        })
    };
    let mut root_meta = match fs::symlink_metadata(worktrees) {
        Ok(meta) => meta,
        Err(e) if absent(&e) => return Ok(gone(path.clone(), false)),
        Err(e) => return Err(e),
    };
    let symlinked_root = root_meta.file_type().is_symlink();
    if symlinked_root {
        root_meta = match fs::metadata(worktrees) {
            Ok(meta) => meta,
            Err(e) if absent(&e) => return Ok(gone(path.clone(), true)),
            Err(e) => return Err(e),
        };
    }
    if !root_meta.is_dir() {
        return Ok(Verified::Invalid(NOT_A_DIRECTORY));
    }
    let canonical = fs::canonicalize(worktrees)?;
    let tag_dir = canonical.join(tag);
    let real = tag_dir.join(id);
    let mut ids = vec![DirId {
        path: canonical,
        dev: root_meta.dev(),
        ino: root_meta.ino(),
    }];
    for dir in [&tag_dir, &real] {
        let meta = match fs::symlink_metadata(dir) {
            Ok(meta) => meta,
            Err(e) if absent(&e) => return Ok(gone(real.clone(), symlinked_root)),
            Err(e) => return Err(e),
        };
        if meta.file_type().is_symlink()
            || !meta.is_dir()
            || fs::canonicalize(dir).ok().as_deref() != Some(dir.as_path())
        {
            return Ok(Verified::Invalid(NOT_OWN_WORKTREE));
        }
        ids.push(DirId {
            path: dir.clone(),
            dev: meta.dev(),
            ino: meta.ino(),
        });
    }
    Ok(Verified::Own(OwnRoot {
        path,
        real,
        exists: true,
        symlinked_root,
        ids,
    }))
}

/// True when `path` is still the same real directory as `d`.
pub fn same_dir(path: &Path, d: &DirId) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| {
        !m.file_type().is_symlink() && m.is_dir() && m.dev() == d.dev && m.ino() == d.ino
    })
}

/// True when every directory is still the same real directory that was checked.
pub fn unchanged_dirs(ids: &[DirId]) -> bool {
    ids.iter().all(|d| same_dir(&d.path, d))
}

fn random_hex() -> String {
    use io::Read;
    let mut bytes = [0u8; 8];
    let filled = fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !filled {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        bytes = (nanos as u64 ^ u64::from(std::process::id())).to_le_bytes();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Renames the verified task directory to a fresh name directly in the canonical worktrees
/// root, then checks the renamed path is still that directory and the root unchanged. Returns
/// the renamed path, or `None` after moving it back (its original path was free) or leaving it
/// in place (anything else).
pub fn move_aside(ids: &[DirId], id: &str) -> Option<PathBuf> {
    let [root, _, task] = ids else {
        return None;
    };
    let aside = root
        .path
        .join(format!("{DELETE_PREFIX}{id}-{}", random_hex()));
    fs::rename(&task.path, &aside).ok()?;
    if fs::canonicalize(&aside).ok().as_deref() == Some(aside.as_path())
        && same_dir(&aside, task)
        && same_dir(&root.path, root)
    {
        return Some(aside);
    }
    // Never overwrite: move it back only when nothing took the original path.
    if matches!(fs::symlink_metadata(&task.path), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        let _ = fs::rename(&aside, &task.path);
    }
    None
}

/// Deletes a directory moved aside by [`move_aside`]. The standard library removes the tree
/// without following symlinks; the identity is re-checked first.
pub fn delete_aside(aside: &Path, task: &DirId) -> io::Result<()> {
    if !same_dir(aside, task) {
        return Err(io::Error::other(WORKTREE_CHANGED));
    }
    fs::remove_dir_all(aside)
}

/// Folders moved aside by an earlier forced clean that stopped before deleting them: reported,
/// never deleted.
pub fn leftover_deletes(worktrees: &Path) -> Vec<(String, String)> {
    let Ok(entries) = fs::read_dir(worktrees) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(DELETE_PREFIX))
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|n| {
            let reason = format!(
                "unfinished forced cleanup; not deleted, remove {}/{n} by hand",
                worktrees.display()
            );
            (n, reason)
        })
        .collect()
}

/// Bytes under `path` by `symlink_metadata`, never following a link (FIX19). Stops at 2 million
/// entries so a runaway tree cannot hold the sweep.
pub fn tree_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    let mut seen = 0u32;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            seen += 1;
            if seen > 2_000_000 {
                return total;
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    total
}
