//! One-time cleanup for the single-binary cutover. Persistent TS data needs no rewrite.
use crate::{
    guard::Guard,
    service::{Failure, Setup},
};
use std::{collections::HashMap, fs, path::Path};

/// Called only by a core-off CLI before serving or refreshing integrations. Version smoke
/// probes stay read-only. A bundled CLI leaves its signed resources to the desktop updater.
pub fn first_start(env: &HashMap<String, String>, exe: &Path) -> Result<(), String> {
    if env.get("PACER_ROLE").is_some_and(|r| r == "executor") {
        return Ok(());
    }
    let setup = Setup::from_env(env, exe)?;
    // A checkout, an arbitrary copied executable and an app bundle never own this sibling.
    if fs::canonicalize(exe).ok() != fs::canonicalize(&setup.roots.cli).ok() {
        return Ok(());
    }
    let svc = setup.service();
    svc.migrate_registration().map_err(|e| e.to_string())?;
    remove_core(&setup.guard, &setup.roots.bin_dir.join("pacer-core"))
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn remove_core(guard: &Guard, core: &Path) -> Result<(), Failure> {
    guard
        .check_path(core, "remove the retired companion")
        .map_err(|e| Failure::NotAllowed(e.to_string()))?;
    match fs::symlink_metadata(core) {
        // Never follow a leftover link, remove a directory, or execute the companion.
        Ok(meta) if meta.is_file() => {
            fs::remove_file(core)?;
            eprintln!("pacer: removed retired pacer-core companion");
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
