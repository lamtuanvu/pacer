//! Who owns a running turn: the process id together with that process's start identity, so a turn is never held
//! by a pid alone (a pid is recycled; a dead service's pid can name some other process). The identity is opaque
//! text: `<pbi_start_tvsec>:<pbi_start_tvusec>` on macOS, `<boot id>:<start ticks>` on Linux.
use pacer_store::assistant::turns::Owner;

/// What a lookup of a process found.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Lookup {
    /// It runs, and started at this identity.
    Started(String),
    /// Provably gone: no such process, or a zombie.
    Gone,
    /// The platform would not say (no permission, an unreadable or unexpected record).
    Unknown,
}

/// This process as a turn's owner, or none when the platform cannot say (its turns are then judged by age alone).
pub fn own() -> Option<Owner> {
    let pid = std::process::id();
    match start_of(pid) {
        Lookup::Started(start) => Some(Owner {
            pid: i64::from(pid),
            start,
        }),
        _ => None,
    }
}

/// Whether the owner `pid` started at `start` may still run: false only when it is provably gone (no such process,
/// a zombie, or another process with a different start). A lookup that fails for any other reason (a sandbox that
/// denies it, say) proves nothing, so the turn keeps its slot and only the age rule can settle it.
pub fn alive(pid: i64, start: &str) -> bool {
    let Some(pid) = u32::try_from(pid).ok().filter(|p| *p > 0) else {
        return false;
    };
    judge(&start_of(pid), start)
}

fn judge(found: &Lookup, start: &str) -> bool {
    match found {
        Lookup::Started(now) => now == start,
        Lookup::Gone => false,
        Lookup::Unknown => true,
    }
}

#[cfg(target_os = "macos")]
fn start_of(pid: u32) -> Lookup {
    use libproc::{bsd_info::BSDInfo, proc_pid::pidinfo};
    let Ok(raw) = i32::try_from(pid) else {
        return Lookup::Gone;
    };
    match pidinfo::<BSDInfo>(raw, 0) {
        // A zombie (SZOMB) has exited: it owns nothing.
        Ok(info) if info.pbi_pid != pid || info.pbi_status == 5 => Lookup::Gone,
        Ok(info) if info.pbi_start_tvsec == 0 => Lookup::Unknown,
        Ok(info) => Lookup::Started(format!(
            "{}:{}",
            info.pbi_start_tvsec, info.pbi_start_tvusec
        )),
        // The info call failed: only "no such process" from a signal probe says gone.
        Err(_) => match nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None) {
            Err(nix::errno::Errno::ESRCH) => Lookup::Gone,
            _ => Lookup::Unknown,
        },
    }
}

#[cfg(target_os = "linux")]
fn start_of(pid: u32) -> Lookup {
    let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Lookup::Gone,
        Err(_) => return Lookup::Unknown,
    };
    let Some(rest) = stat.rfind(')').and_then(|at| stat.get(at + 2..)) else {
        return Lookup::Unknown;
    };
    let mut fields = rest.split(' ');
    // Field 3 is the state; a zombie owns nothing. Field 22 is the start time in ticks since boot.
    match fields.next() {
        Some("Z") => return Lookup::Gone,
        None => return Lookup::Unknown,
        _ => {}
    }
    let Some(ticks) = fields
        .nth(18)
        .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
    else {
        return Lookup::Unknown;
    };
    match std::fs::read_to_string("/proc/sys/kernel/random/boot_id") {
        Ok(boot) => Lookup::Started(format!("{}:{ticks}", boot.trim())),
        Err(_) => Lookup::Unknown,
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn start_of(_pid: u32) -> Lookup {
    Lookup::Unknown
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn this_process_is_its_own_live_owner_and_a_wrong_start_is_not() {
        let me = own().unwrap();
        assert!(alive(me.pid, &me.start));
        assert!(!alive(me.pid, "0:0"));
        assert!(!alive(0, &me.start));
        assert!(!alive(-1, &me.start));
    }

    #[test]
    fn a_reaped_child_is_gone() {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let pid = child.id();
        let start = start_of(pid);
        child.wait().unwrap();
        if let Lookup::Started(start) = start {
            assert!(!alive(i64::from(pid), &start));
        }
    }

    #[test]
    fn only_a_definite_answer_says_gone_and_an_unknown_lookup_keeps_the_owner() {
        assert!(judge(&Lookup::Started("1:2".into()), "1:2"));
        assert!(!judge(&Lookup::Started("1:3".into()), "1:2"));
        assert!(!judge(&Lookup::Gone, "1:2"));
        // A denied or unreadable lookup proves nothing: the age rule decides.
        assert!(judge(&Lookup::Unknown, "1:2"));
    }
}
