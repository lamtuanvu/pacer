//! The single owner of `desktop-updates/admission.sqlite`: work leases and the
//! update reservation. The file and its row schema are read by the desktop
//! helper and the TypeScript service, so the on-disk format is fixed; this crate
//! only decides who may write it and when.
//!
//! - A work lease (`begin_blocker`, `WorkLease`) records what is about to run.
//!   It is refused while an update reservation or reconciliation fence is held.
//! - The update lease (`reserve_idle`, `release_reservation`) is granted only when
//!   no lease and no external blocker exists, and is released by its transaction.
//! - Expiry is by process identity, not by clock: a lease whose local holder is
//!   gone (different boot, missing run directory, dead or reused pid) is pruned
//!   by the next transaction; a pending lease of a live parent is never reclaimed
//!   by age.
//! - One SQLite `BEGIN IMMEDIATE` transaction over a stable, private (0600,
//!   non-symlink) inode serialises every writer across processes.
mod error;
mod identity;
mod liveness;
mod state;
mod store;
mod update;
mod work;

pub use error::AdmissionError;
pub use update::{
    HolderIdentity, Reservation, admission_reserved, enrolled_work_processes, has_reservation,
    lease_count, reconcile, release_orca_terminal, release_reservation, release_task_leases,
    reserve_idle, task_lease_ids,
};
pub use work::{Blocker, BlockerKind, WorkLease, begin_blocker};
