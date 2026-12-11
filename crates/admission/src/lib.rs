//! The single owner of `desktop-updates/admission.sqlite`: work leases and the
//! update reservation. The file and its row schema are read by the desktop
//! helper and the TypeScript service, so the on-disk format is fixed; this crate
//! only decides who may write it and when.
//!
//! The writer API, used by the S1 drain and supervision, sessions, terminals and workflows:
//!
//! - [`begin_work`] records what is about to run as a `pending` lease; [`claim`] makes it
//!   `active` for the process that runs it; [`finish`] removes it once the work ended. Both
//!   are refused while an update reservation or reconciliation fence is held.
//! - [`reserve`] takes the update reservation for one transaction, only while no lease and no
//!   stored or external blocker exists (D2 as TypeScript decides it); [`release`] gives it
//!   back.
//! - Expiry is by process identity, not by clock: a lease whose local holder is
//!   gone (different boot, missing run directory, dead or reused pid) is pruned
//!   by the next transaction; a pending lease of a live parent is never reclaimed
//!   by age.
//! - One SQLite `BEGIN IMMEDIATE` transaction over a stable, private (0600,
//!   non-symlink) inode serialises every writer across processes.
mod blockers;
mod error;
mod identity;
mod liveness;
mod state;
mod store;
mod update;
mod work;

pub use blockers::{recorded_stop_pending, stored_blockers, stored_blockers_at, system_boot_time};
pub use error::AdmissionError;
pub use update::{
    HolderIdentity, Reservation, admission_reserved, enrolled_work_processes, has_reservation,
    lease_count, reconcile, release, release_orca_terminal, reserve,
};
pub use work::{Blocker, BlockerKind, WorkLease, begin_work, claim, finish};

/// Runs `action` inside the desktop coordinator transaction without changing admission state
/// (`withDesktopCoordinator`): the desktop update record's compare-and-swap writes serialise
/// with every admission writer. Refused while a desktop service adoption is pending.
pub fn coordinate<T>(
    home: &std::path::Path,
    action: impl FnOnce() -> T,
) -> Result<T, AdmissionError> {
    store::coordinate(home, action)
}

/// Public identity of `pid` as `(pid, bootId, birth)`, the incarnation the desktop helper and
/// the native channel compare (`src/update/desktop/process-identity.ts`). `None` when the
/// lookup fails, which proves nothing about the process.
pub fn process_identity(pid: u32) -> Option<(u64, String, String)> {
    identity::process_identity(pid).map(|id| {
        (
            id.pid,
            String::from_utf16_lossy(&id.boot_id),
            String::from_utf16_lossy(&id.birth),
        )
    })
}

/// Raw, bounded adoption table rows. Semantics belong to desktop-update (layer 7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdoptionRow {
    pub installation_id: String,
    pub body: String,
    pub history: String,
}

/// Run an adoption read or write under the same private coordinator as work admission.
/// The callback must perform no native effects and must validate every row it consumes.
pub fn adoptions<T>(
    home: &std::path::Path,
    write: bool,
    action: impl FnOnce(&mut Vec<AdoptionRow>) -> Result<T, AdmissionError>,
) -> Result<T, AdmissionError> {
    store::adoptions(home, write, action)
}
