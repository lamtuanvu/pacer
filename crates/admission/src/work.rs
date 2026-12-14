//! Work leases: a process records what it is about to run before it starts,
//! so a desktop update cannot reserve the swap underneath it.
use crate::{
    error::{AdmissionError, denied},
    identity::own_process_identity,
    state::{self, Lease, Orca, Remote, Units, same},
    store::mutate,
};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// Blocker kind matching the TS admission schema exactly
/// (`BlockerKind` in `src/update/desktop/types.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockerKind {
    Task,
    Session,
    Launch,
    Operation,
}

impl BlockerKind {
    /// The exact lowercase string used by the TS `blockerSchema` enum.
    pub fn as_str(self) -> &'static str {
        match self {
            BlockerKind::Task => "task",
            BlockerKind::Session => "session",
            BlockerKind::Launch => "launch",
            BlockerKind::Operation => "operation",
        }
    }
}

/// Blocker input matching the TS `blockerSchema` shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocker {
    pub kind: BlockerKind,
    pub id: String,
    pub label: String,
}

pub(crate) fn process_owner() -> String {
    static OWNER: OnceLock<String> = OnceLock::new();
    OWNER
        .get_or_init(|| uuid::Uuid::new_v4().to_string())
        .clone()
}

impl Blocker {
    pub(crate) fn into_units(self) -> (BlockerKind, Units, Units) {
        (
            self.kind,
            self.id.encode_utf16().collect(),
            self.label.encode_utf16().collect(),
        )
    }
}

/// Begins a new desktop work lease with an explicit blocker (`beginWorkSync`). The lease is
/// persisted as `pending` before any side effect, and refused while an update reservation or a
/// reconciliation fence is held. `WorkLease::begin` delegates here with `BlockerKind::Session`.
pub fn begin_work(home: &Path, blocker: Blocker) -> Result<WorkLease, AdmissionError> {
    if blocker.id.is_empty() {
        return Err(AdmissionError::Invalid("desktop work blocker"));
    }
    let owner = process_owner();
    let lease = uuid::Uuid::new_v4().to_string();
    // Recorded at begin, as the TS does, so a holder that dies before claiming expires.
    let identity = own_process_identity();
    mutate(home, |s, fence_reserved| {
        if s.reservation.is_some() || fence_reserved {
            return Err(AdmissionError::Reserved);
        }
        let (kind, id, label) = blocker.clone().into_units();
        s.leases.push(Lease {
            id: lease.clone(),
            blocker: state::Blocker { kind, id, label },
            owner: owner.clone(),
            process: identity,
            state: state::Phase::Pending,
            run_dir: None,
            remote: None,
            launched: None,
            orca: None,
            survivor: false,
            appended: Vec::new(),
        });
        Ok(())
    })?;
    Ok(WorkLease {
        home: home.into(),
        id: lease,
        owner,
        created_here: true,
    })
}

/// A desktop work lease held by this process incarnation. Its id can be handed to exactly one
/// child, which claims it ([`claim`]) before it starts work.
pub struct WorkLease {
    home: PathBuf,
    id: String,
    owner: String,
    created_here: bool,
}

impl WorkLease {
    /// Begins a desktop work lease with a `session` blocker (the historical
    /// default). Use `begin_work` for the other kinds.
    pub fn begin(home: &Path, id: &str, label: &str) -> Result<Self, AdmissionError> {
        begin_work(
            home,
            Blocker {
                kind: BlockerKind::Session,
                id: id.into(),
                label: label.into(),
            },
        )
    }

    pub fn resume(home: &Path, id: &str) -> Self {
        Self {
            home: home.into(),
            id: id.into(),
            owner: process_owner(),
            created_here: false,
        }
    }

    pub fn claim(&self) -> Result<bool, AdmissionError> {
        let identity = own_process_identity();
        mutate(&self.home, |s, fence_reserved| {
            let Some(pos) = s.leases.iter().position(|l| l.id == self.id) else {
                return Err(denied());
            };
            if s.leases[pos].state == state::Phase::Active && s.leases[pos].owner != self.owner {
                return Err(denied());
            }
            if s.reservation.is_some() || fence_reserved {
                return Err(AdmissionError::Reserved);
            }
            let lease = &mut s.leases[pos];
            let newly_claimed = lease.state != state::Phase::Active;
            lease.owner = self.owner.clone();
            lease.process = identity;
            lease.state = state::Phase::Active;
            Ok(newly_claimed)
        })
    }

    pub fn attach_run_evidence(&self, dir: &Path) -> Result<(), AdmissionError> {
        let run_dir = dir.to_string_lossy();
        mutate(&self.home, |s, _| {
            let lease = s
                .leases
                .iter_mut()
                .find(|l| l.id == self.id && l.owner == self.owner)
                .ok_or_else(denied)?;
            lease.set_run_dir(run_dir.encode_utf16().collect());
            Ok(())
        })
    }

    /// Marks a pending launch as started (`markLaunchStartedSync` in admission.ts).
    pub fn mark_launch_started(&self) -> Result<(), AdmissionError> {
        mutate(&self.home, |s, _| {
            let lease = s
                .leases
                .iter_mut()
                .find(|l| l.id == self.id && l.owner == self.owner)
                .ok_or_else(denied)?;
            if lease.state != state::Phase::Pending {
                return Err(denied());
            }
            lease.set_launched(true);
            Ok(())
        })
    }

    /// Drops a lease only when it is still pending, owned, and not launched
    /// (`finishUnlaunchedWorkSync` in admission.ts).
    pub fn finish_unlaunched(&self) -> Result<(), AdmissionError> {
        mutate(&self.home, |s, _| {
            s.leases.retain(|lease| {
                lease.id != self.id
                    || lease.owner != self.owner
                    || lease.launched == Some(true)
                    || lease.state != state::Phase::Pending
            });
            Ok(())
        })
    }

    pub fn mark_survivor(&self) -> Result<(), AdmissionError> {
        mutate(&self.home, |s, _| {
            if let Some(lease) = s
                .leases
                .iter_mut()
                .find(|l| l.id == self.id && l.owner == self.owner)
                && lease.process.is_some()
                && lease.orca.is_none()
                && lease.remote.is_none()
            {
                lease.survivor = true;
            }
            Ok(())
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn current_process_identity() -> Option<(u64, String, String)> {
        Self::process_identity(std::process::id())
    }

    /// Public birth/boot metadata, identical to the TS session.version identity.
    pub fn process_identity(pid: u32) -> Option<(u64, String, String)> {
        crate::identity::process_identity(pid).map(|id| {
            (
                id.pid,
                String::from_utf16_lossy(&id.boot_id),
                String::from_utf16_lossy(&id.birth),
            )
        })
    }

    pub fn complete_remote(
        home: &Path,
        nonce: &str,
        alias: &str,
        remote: &str,
    ) -> Result<(), AdmissionError> {
        mutate(home, |s, _| {
            let leases = &mut s.leases;
            if leases.iter().any(|l| {
                l.id == nonce
                    && l.remote
                        .as_ref()
                        .is_none_or(|r| !same(&r.host, alias) || !same(&r.dir, remote))
            }) {
                return Err(denied());
            }
            leases.retain(|l| l.id != nonce);
            Ok(())
        })
    }

    pub fn bind_orca(
        &self,
        dispatch: &str,
        terminal: Option<&str>,
        incarnation: Option<&str>,
    ) -> Result<(), AdmissionError> {
        mutate(&self.home, |s, _| {
            let lease = s
                .leases
                .iter_mut()
                .find(|l| l.id == self.id && l.owner == self.owner)
                .ok_or_else(denied)?;
            lease.set_orca(Orca {
                dispatch_id: dispatch.encode_utf16().collect(),
                terminal: terminal.map(|t| t.encode_utf16().collect()),
                incarnation_id: incarnation.map(|i| i.encode_utf16().collect()),
            });
            Ok(())
        })
    }

    pub fn attach_remote(
        &self,
        local: &str,
        alias: &str,
        remote: &str,
    ) -> Result<(), AdmissionError> {
        mutate(&self.home, |s, _| {
            let lease = s
                .leases
                .iter_mut()
                .find(|l| l.id == self.id && l.owner == self.owner)
                .ok_or_else(denied)?;
            lease.set_run_dir(local.encode_utf16().collect());
            lease.set_remote(Remote {
                host: alias.encode_utf16().collect(),
                dir: remote.encode_utf16().collect(),
            });
            Ok(())
        })
    }

    /// Release the exact lease this launcher created after a bounded failed launch.
    /// The host may have claimed it; cleanup remains recorded in the run directory.
    /// A resumed handle cannot release another launcher's live work this way.
    pub fn finish_failed_launch(&self, dir: &Path, host_pid: u32) -> Result<(), AdmissionError> {
        if !self.created_here {
            return Err(denied());
        }
        mutate(&self.home, |s, _| {
            if let Some(lease) = s.leases.iter().find(|lease| lease.id == self.id)
                && (lease.blocker.kind != BlockerKind::Session
                    || lease.run_dir_path().as_deref() != Some(dir)
                    || (lease.owner != self.owner
                        && lease
                            .process
                            .as_ref()
                            .is_none_or(|id| id.pid != u64::from(host_pid))))
            {
                return Err(denied());
            }
            s.leases.retain(|lease| lease.id != self.id);
            Ok(())
        })
    }

    pub fn finish(&self) -> Result<(), AdmissionError> {
        mutate(&self.home, |s, _| {
            let leases = &mut s.leases;
            if leases
                .iter()
                .any(|l| l.id == self.id && l.owner != self.owner)
            {
                return Err(denied());
            }
            leases.retain(|l| l.id != self.id);
            Ok(())
        })
    }

    pub fn finish_orca(&self, reply: &Value) -> Result<bool, AdmissionError> {
        mutate(&self.home, |s, _| {
            let leases = &mut s.leases;
            let Some(position) = leases.iter().position(|l| l.id == self.id) else {
                return Ok(false);
            };
            let valid = leases[position].orca.as_ref().is_some_and(|orca| {
                let r = &reply["result"];
                reply["ok"] == true
                    && r["dispatchId"]
                        .as_str()
                        .is_some_and(|d| same(&orca.dispatch_id, d))
                    && matches!(r["state"].as_str(), Some("stopped" | "released"))
                    && r["processAction"] == "closed_agent_terminal"
                    && closure_proof(r.get("close"), orca.terminal.as_deref())
            });
            if valid {
                leases.retain(|l| l.id != self.id);
            }
            Ok(valid)
        })
    }
}

fn closure_proof(close: Option<&Value>, terminal: Option<&[u16]>) -> bool {
    let Some(close) = close else { return true };
    let falsy = match close {
        Value::Null => true,
        Value::Bool(value) => !value,
        Value::Number(value) => value.as_f64() == Some(0.0),
        Value::String(value) => value.is_empty(),
        Value::Array(_) | Value::Object(_) => false,
    };
    falsy
        || (close
            .get("handle")
            .is_some_and(|handle| match (handle, terminal) {
                (Value::Null, None) => true,
                (Value::String(h), Some(t)) => same(t, h),
                _ => false,
            })
            && close["ptyKilled"] == true)
}

/// Claims the lease `id` for this process before work starts (`claimWorkSync`). True when it
/// was newly claimed; refused while an update reservation is held.
pub fn claim(home: &Path, id: &str) -> Result<bool, AdmissionError> {
    WorkLease::resume(home, id).claim()
}

/// Ends the lease `id` once its work has ended, or before any side effect occurred
/// (`finishWorkSync`). A lease another incarnation owns is refused; a missing lease is done.
pub fn finish(home: &Path, id: &str) -> Result<(), AdmissionError> {
    WorkLease::resume(home, id).finish()
}
