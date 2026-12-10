//! Crash-safe expiry. A local lease holder cannot outlive its machine boot, its
//! run directory or its process, so a lease whose evidence says otherwise is
//! dead and is pruned. Remote and Orca leases need positive completion evidence
//! and are never pruned here. Mirrors `localLeaseProcessDead` in admission.ts.
use crate::{
    identity::{own_process_identity, process_identity, same_process},
    state::Lease,
};
use std::{fs, path::Path};

/// True when the run directory holds a numeric `exit` receipt.
pub(crate) fn run_finished(dir: &Path) -> bool {
    fs::read_to_string(dir.join("exit"))
        .map(|text| {
            let text = text.trim();
            !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
        })
        .unwrap_or(false)
}

/// A run directory's `child` or `pid` file names a process alive on `boot_id`.
fn run_dir_has_live_local_process(dir: &Path, boot_id: &[u16]) -> bool {
    ["child", "pid"].iter().any(|name| {
        let Ok(text) = fs::read_to_string(dir.join(name)) else {
            return false;
        };
        let Ok(pid) = text.trim().parse::<u64>() else {
            return false;
        };
        if pid <= 1 || pid > 9_007_199_254_740_991 {
            return false;
        }
        u32::try_from(pid)
            .ok()
            .and_then(process_identity)
            .is_some_and(|live| live.boot_id == boot_id)
    })
}

/// True when the lease's recorded local process cannot still be that incarnation.
pub(crate) fn local_lease_process_dead(lease: &Lease) -> bool {
    let Some(process) = &lease.process else {
        return false;
    };
    if lease.remote.is_some() || lease.orca.is_some() {
        return false;
    }
    // Local processes, including detached children, never survive a reboot.
    if let Some(own) = own_process_identity()
        && own.boot_id != process.boot_id
    {
        return true;
    }
    let live = u32::try_from(process.pid).ok().and_then(process_identity);
    if let Some(dir) = lease.run_dir_path() {
        if !dir.exists() {
            return true;
        }
        if !run_finished(&dir) {
            if live.as_ref().is_some_and(|l| same_process(l, process)) {
                return false;
            }
            return !run_dir_has_live_local_process(&dir, &process.boot_id);
        }
    }
    match live {
        None => true,
        Some(live) => live.boot_id != process.boot_id || !same_process(&live, process),
    }
}
