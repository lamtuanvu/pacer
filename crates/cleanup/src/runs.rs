//! Run files (`<home>/runs/<task>`): the disposable ones go when the worktree does; each
//! attempt keeps its review evidence (`diff.json`).
use pacer_store::is_task_id;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

fn runs_root(home: &Path, id: &str) -> Option<PathBuf> {
    is_task_id(id).then(|| home.join("runs").join(id))
}

fn remove_entry(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// True when [`clean_task_runs`] would still remove something for this task.
pub fn has_disposable_runs(home: &Path, id: &str) -> bool {
    let Some(root) = runs_root(home, id) else {
        return false;
    };
    let Ok(entries) = fs::read_dir(&root) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|e| {
        let path = e.path();
        let is_dir = fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
        !is_dir
            || !path.join("diff.json").exists()
            || fs::read_dir(&path).is_ok_and(|names| {
                names
                    .filter_map(Result::ok)
                    .any(|n| n.file_name() != "diff.json")
            })
    })
}

/// Removes disposable run files while retaining each attempt's `diff.json`.
pub fn clean_task_runs(home: &Path, id: &str) -> io::Result<()> {
    let Some(root) = runs_root(home, id) else {
        return Ok(());
    };
    if fs::symlink_metadata(&root).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(io::Error::other("run folder is a symlink; not pruned"));
    }
    let Ok(entries) = fs::read_dir(&root) else {
        return Ok(());
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let is_dir = fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
        if is_dir && path.join("diff.json").exists() {
            for name in fs::read_dir(&path)?.filter_map(Result::ok) {
                if name.file_name() != "diff.json" {
                    remove_entry(&name.path())?;
                }
            }
        } else {
            remove_entry(&path)?;
        }
    }
    if fs::read_dir(&root)?.next().is_none() {
        fs::remove_dir(&root)?;
    }
    Ok(())
}
