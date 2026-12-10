//! The update lease: one reservation per desktop update transaction. It is
//! granted only while no work lease exists and refused while one does, and work
//! leases are refused while it is held (see `begin_blocker`). The two sides
//! exclude each other inside one SQLite transaction on the same row.
use crate::{
    error::AdmissionError,
    liveness::local_lease_process_dead,
    state::{AdmissionState, Units},
    store::{inspect, mutate},
    work::Blocker,
};
use std::path::Path;

/// Result of a reservation attempt. `blockers` is empty exactly when `reserved`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub reserved: bool,
    pub blockers: Vec<Blocker>,
}

/// A durable work lease holder, for coverage reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HolderIdentity {
    pub pid: u64,
    pub boot_id: String,
    pub birth: String,
}

/// `assertIdentifier` in `src/update/desktop/types.ts`.
fn check_identifier(value: &str) -> Result<(), AdmissionError> {
    let bytes = value.as_bytes();
    let valid = (1..=128).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-');
    valid
        .then_some(())
        .ok_or(AdmissionError::Invalid("desktop update identifier"))
}

fn units(text: &str) -> Units {
    text.encode_utf16().collect()
}

fn prune_dead(state: &mut AdmissionState) {
    state
        .leases
        .retain(|lease| !local_lease_process_dead(lease));
}

fn public_blocker(lease: &crate::state::Lease) -> Blocker {
    Blocker {
        kind: lease.blocker.kind,
        id: String::from_utf16_lossy(&lease.blocker.id),
        label: String::from_utf16_lossy(&lease.blocker.label),
    }
}

/// Reserves the swap for `transaction_id` when nothing is running. Dead local
/// leases are pruned first, so a crashed holder (kill -9) stops blocking;
/// a pending lease of a live parent still blocks. `external` carries blockers
/// the caller derives from stored tasks, runs and operations.
///
/// Survivor leases (ADR 2026-11-25) are not honoured: every lease blocks.
pub fn reserve_idle(
    home: &Path,
    transaction_id: &str,
    external: &[Blocker],
) -> Result<Reservation, AdmissionError> {
    check_identifier(transaction_id)?;
    mutate(home, |state, fence_reserved| {
        prune_dead(state);
        if fence_reserved {
            return Err(AdmissionError::Reserved);
        }
        if state
            .reservation
            .as_deref()
            .is_some_and(|held| !crate::state::same(held, transaction_id))
        {
            return Err(AdmissionError::Conflict);
        }
        let blockers: Vec<Blocker> = state
            .leases
            .iter()
            .map(public_blocker)
            .chain(external.iter().cloned())
            .collect();
        if !blockers.is_empty() {
            return Ok(Reservation {
                reserved: false,
                blockers,
            });
        }
        state.reservation = Some(units(transaction_id));
        state.survivors = false;
        Ok(Reservation {
            reserved: true,
            blockers: Vec::new(),
        })
    })
}

/// Releases the reservation. A different holder's reservation is a conflict;
/// releasing when none is held is a no-op.
pub fn release_reservation(home: &Path, transaction_id: &str) -> Result<(), AdmissionError> {
    check_identifier(transaction_id)?;
    mutate(home, |state, _| {
        if state
            .reservation
            .as_deref()
            .is_some_and(|held| !crate::state::same(held, transaction_id))
        {
            return Err(AdmissionError::Conflict);
        }
        state.reservation = None;
        state.survivors = false;
        Ok(())
    })
}

/// Read-only authority check; never creates the database or a lease.
pub fn has_reservation(home: &Path, transaction_id: &str) -> Result<bool, AdmissionError> {
    check_identifier(transaction_id)?;
    Ok(inspect(home, |state, _| {
        Ok(state
            .reservation
            .as_deref()
            .is_some_and(|held| crate::state::same(held, transaction_id)))
    })?
    .unwrap_or(false))
}

/// True while any reservation or reconciliation fence is held. Unreadable
/// evidence counts as held.
pub fn admission_reserved(home: &Path) -> bool {
    match inspect(
        home,
        |state, fence| Ok(fence || state.reservation.is_some()),
    ) {
        Ok(held) => held.unwrap_or(false),
        Err(_) => true,
    }
}

/// Prunes leases whose local process is gone (crash recovery), keeping every
/// ambiguous lease, and returns the identities of the survivors.
pub fn enrolled_work_processes(home: &Path) -> Result<Vec<HolderIdentity>, AdmissionError> {
    mutate(home, |state, _| {
        prune_dead(state);
        Ok(state
            .leases
            .iter()
            .filter_map(|lease| lease.process.as_ref())
            .map(|p| HolderIdentity {
                pid: p.pid,
                boot_id: String::from_utf16_lossy(&p.boot_id),
                birth: String::from_utf16_lossy(&p.birth),
            })
            .collect())
    })
}

/// Prunes dead local leases and finished runs without changing anything else.
pub fn reconcile(home: &Path) -> Result<(), AdmissionError> {
    mutate(home, |state, _| {
        prune_dead(state);
        Ok(())
    })
}

/// Releases leases bound to an Orca terminal the caller proved dead. A lease
/// bound to a different incarnation stays. Returns the number released.
pub fn release_orca_terminal(
    home: &Path,
    terminal: &str,
    incarnation: Option<&str>,
) -> Result<usize, AdmissionError> {
    mutate(home, |state, _| {
        let before = state.leases.len();
        state.leases.retain(|lease| {
            let Some(orca) = &lease.orca else {
                return true;
            };
            let same_terminal = orca
                .terminal
                .as_deref()
                .is_some_and(|t| crate::state::same(t, terminal));
            if !same_terminal {
                return true;
            }
            orca.incarnation_id
                .as_deref()
                .is_some_and(|held| incarnation.is_none_or(|i| !crate::state::same(held, i)))
        });
        Ok(before - state.leases.len())
    })
}

/// Number of leases currently recorded (read-only; for diagnostics and tests).
pub fn lease_count(home: &Path) -> Result<usize, AdmissionError> {
    Ok(inspect(home, |state, _| Ok(state.leases.len()))?.unwrap_or(0))
}

/// The ids of the tasks that hold a `task` lease, for the supervise pass.
pub fn task_lease_ids(home: &Path) -> Result<Vec<String>, AdmissionError> {
    Ok(inspect(home, |state, _| {
        Ok(state
            .leases
            .iter()
            .filter(|l| l.blocker.kind == crate::BlockerKind::Task)
            .map(|l| String::from_utf16_lossy(&l.blocker.id))
            .collect())
    })?
    .unwrap_or_default())
}

/// Drops every `task` lease of `task_id`: the caller has proved the task is over. Returns how
/// many it dropped.
pub fn release_task_leases(home: &Path, task_id: &str) -> Result<usize, AdmissionError> {
    mutate(home, |state, _| {
        let before = state.leases.len();
        state.leases.retain(|l| {
            l.blocker.kind != crate::BlockerKind::Task
                || String::from_utf16_lossy(&l.blocker.id) != task_id
        });
        Ok(before - state.leases.len())
    })
}
