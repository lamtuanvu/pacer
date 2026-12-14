//! Crash-safe expiry. A local lease holder cannot outlive its machine boot, its
//! run directory or its process, so a lease whose evidence says otherwise is
//! dead and is pruned. Remote and Orca leases need positive completion evidence
//! and are never pruned here. Mirrors `localLeaseProcessDead` in admission.ts.
use crate::{
    identity::{Probe, own_process_identity, probe_pid, same_process},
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

/// A process a run directory file records: a plain number (TypeScript runs and `pid`), or the
/// native wrapper's `child` record, a JSON object `{pid, pgid, birth, lstart, at}` whose `birth`
/// is the agent's start in Unix seconds (from `ps`, whole seconds).
struct Recorded {
    pid: u64,
    birth: Option<i64>,
}

fn recorded(text: &str) -> Option<Recorded> {
    let text = text.trim();
    if let Ok(pid) = text.parse::<u64>() {
        return Some(Recorded { pid, birth: None });
    }
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    Some(Recorded {
        pid: value.get("pid")?.as_u64()?,
        birth: value.get("birth").and_then(serde_json::Value::as_i64),
    })
}

/// The pid a run directory file records (see [`Recorded`]).
pub(crate) fn recorded_pid(text: &str) -> Option<u64> {
    recorded(text).map(|r| r.pid)
}

/// `ps` start times are whole seconds, truncated.
const BIRTH_SLOP_S: i64 = 2;

/// Whether a live process can be the one a record names. Only a record with a birth and a
/// probe whose birth reads as `seconds:micros` (macOS) are compared; anything else (a plain
/// pid, Linux clock ticks) cannot tell and keeps the process, the conservative side for R46.
fn same_birth(recorded: Option<i64>, live: &[u16]) -> bool {
    let Some(recorded) = recorded else {
        return true;
    };
    let live = String::from_utf16_lossy(live);
    let Some(seconds) = live
        .split_once(':')
        .and_then(|(s, _)| s.parse::<i64>().ok())
    else {
        return true;
    };
    let off = (seconds - recorded).abs();
    if off <= BIRTH_SLOP_S {
        return true;
    }
    // The record's birth is `ps` local time read back with the current zone: across a
    // daylight-saving change it is off by whole hours. That cannot tell a reused pid from the
    // agent, so the process is kept.
    let hours = (off + BIRTH_SLOP_S) / 3_600;
    hours > 0 && (off - hours * 3_600).abs() <= BIRTH_SLOP_S
}

/// A run directory's `child` or `pid` file names a process alive on `boot_id`, and, when the
/// record carries a birth, born then: a reused pid does not keep the lease.
/// An unavailable lookup is ambiguous and counts as alive.
fn run_dir_has_live_local_process(
    dir: &Path,
    boot_id: &[u16],
    probe: &dyn Fn(u32) -> Probe,
) -> bool {
    ["child", "pid"].iter().any(|name| {
        let Ok(text) = fs::read_to_string(dir.join(name)) else {
            return false;
        };
        let Some(record) = recorded(&text) else {
            return false;
        };
        if record.pid <= 1 || record.pid > 9_007_199_254_740_991 {
            return false;
        }
        match u32::try_from(record.pid).map(probe) {
            Ok(Probe::Found(live)) => {
                live.boot_id == boot_id && same_birth(record.birth, &live.birth)
            }
            Ok(Probe::Unavailable) => true,
            _ => false,
        }
    })
}

/// True when the lease's recorded local process cannot still be that incarnation.
/// A failed identity lookup is ambiguous: the lease is kept, never pruned.
pub(crate) fn local_lease_process_dead(lease: &Lease) -> bool {
    let own_boot = own_process_identity().map(|own| own.boot_id);
    lease_dead_with(lease, own_boot.as_deref(), &probe_pid)
}

pub(crate) fn lease_dead_with(
    lease: &Lease,
    own_boot: Option<&[u16]>,
    probe: &dyn Fn(u32) -> Probe,
) -> bool {
    let Some(process) = &lease.process else {
        return false;
    };
    if lease.remote.is_some() || lease.orca.is_some() {
        return false;
    }
    // Local processes, including detached children, never survive a reboot.
    if own_boot.is_some_and(|boot| boot != process.boot_id.as_slice()) {
        return true;
    }
    let live = match u32::try_from(process.pid).map(probe) {
        Ok(Probe::Found(live)) => Some(live),
        Ok(Probe::Unavailable) => return false,
        _ => None,
    };
    if let Some(dir) = lease.run_dir_path() {
        if !dir.exists() {
            return true;
        }
        if !run_finished(&dir) {
            if live.as_ref().is_some_and(|l| same_process(l, process)) {
                return false;
            }
            return !run_dir_has_live_local_process(&dir, &process.boot_id, probe);
        }
    }
    match live {
        None => true,
        Some(live) => live.boot_id != process.boot_id || !same_process(&live, process),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::state::{Blocker, Identity, Phase};

    fn lease(boot: &str) -> Lease {
        Lease {
            id: "id".into(),
            blocker: Blocker {
                kind: crate::BlockerKind::Task,
                id: "t".encode_utf16().collect(),
                label: Vec::new(),
            },
            owner: "o".into(),
            process: Some(Identity {
                pid: 4242,
                boot_id: boot.encode_utf16().collect(),
                birth: "1:1".encode_utf16().collect(),
            }),
            state: Phase::Active,
            run_dir: None,
            remote: None,
            launched: None,
            orca: None,
            survivor: false,
            appended: Vec::new(),
        }
    }

    #[test]
    fn failed_identity_lookup_keeps_the_lease() {
        let boot: Vec<u16> = "boot".encode_utf16().collect();
        let l = lease("boot");
        assert!(!lease_dead_with(&l, Some(&boot), &|_| Probe::Unavailable));
        assert!(lease_dead_with(&l, Some(&boot), &|_| Probe::Gone));
    }

    #[test]
    fn failed_lookup_of_run_child_counts_as_alive() {
        let boot: Vec<u16> = "boot".encode_utf16().collect();
        let dir = std::env::temp_dir().join(format!("pacer-live-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("child"), "4243").unwrap();
        let mut l = lease("boot");
        l.run_dir = Some(dir.to_string_lossy().encode_utf16().collect());
        let owner_gone_child_unknown = |pid: u32| {
            if pid == 4242 {
                Probe::Gone
            } else {
                Probe::Unavailable
            }
        };
        assert!(!lease_dead_with(&l, Some(&boot), &owner_gone_child_unknown));
        assert!(lease_dead_with(&l, Some(&boot), &|_| Probe::Gone));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_native_child_record_keeps_the_lease_while_its_agent_lives() {
        // R46: the native wrapper writes `child` as JSON. A dead owner whose agent still runs
        // keeps the lease; once the agent is gone too, the lease expires.
        let boot: Vec<u16> = "boot".encode_utf16().collect();
        let dir = std::env::temp_dir().join(format!("pacer-live-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("pid"), "4244").unwrap();
        std::fs::write(
            dir.join("child"),
            r#"{"pid":4243,"pgid":4243,"birth":1700000000,"lstart":"x","at":1}"#,
        )
        .unwrap();
        let mut l = lease("boot");
        l.run_dir = Some(dir.to_string_lossy().encode_utf16().collect());
        let agent_born = |birth: &'static str| {
            move |pid: u32| {
                if pid == 4243 {
                    Probe::Found(Identity {
                        pid: 4243,
                        boot_id: "boot".encode_utf16().collect(),
                        birth: birth.encode_utf16().collect(),
                    })
                } else {
                    Probe::Gone
                }
            }
        };
        assert!(!lease_dead_with(
            &l,
            Some(&boot),
            &agent_born("1700000000:250000")
        ));
        // N5: a process that reused the agent's pid later is not the agent.
        assert!(lease_dead_with(
            &l,
            Some(&boot),
            &agent_born("1700000600:0")
        ));
        // Off by whole hours (±2 s), as across a daylight-saving change: cannot tell, kept.
        assert!(!lease_dead_with(
            &l,
            Some(&boot),
            &agent_born("1700003601:0")
        ));
        assert!(!lease_dead_with(
            &l,
            Some(&boot),
            &agent_born("1699996400:0")
        ));
        assert!(lease_dead_with(
            &l,
            Some(&boot),
            &agent_born("1700003700:0")
        ));
        // A birth the probe cannot compare (Linux clock ticks) keeps the lease.
        assert!(!lease_dead_with(&l, Some(&boot), &agent_born("123456")));
        assert!(lease_dead_with(&l, Some(&boot), &|_| Probe::Gone));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn failing_boot_lookup_is_unavailable_not_gone() {
        let own = std::process::id();
        assert_eq!(
            crate::identity::probe_with_boot(own, || None),
            Probe::Unavailable
        );
        assert!(matches!(
            crate::identity::probe_with_boot(own, || Some("boot".into())),
            Probe::Found(_)
        ));
    }
}
