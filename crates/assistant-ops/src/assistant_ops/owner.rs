//! Who owns a running turn: the process id together with that process's start identity, so a turn is never held
//! by a pid alone (a pid is recycled; a dead service's pid can name some other process). The identity is opaque
//! text: `<pbi_start_tvsec>:<pbi_start_tvusec>` on macOS, `<boot id>:<start ticks>` on Linux.
use pacer_store::assistant::turns::Owner;

/// This process as a turn's owner, or none when the platform cannot say (its turns are then judged by age alone).
pub fn own() -> Option<Owner> {
    let pid = std::process::id();
    start_of(pid).map(|start| Owner {
        pid: i64::from(pid),
        start,
    })
}

/// Whether the process `pid` exists and started at `start`. A lookup that fails says it is gone: the turn then
/// waits for nothing, and is settled.
pub fn alive(pid: i64, start: &str) -> bool {
    u32::try_from(pid)
        .ok()
        .filter(|p| *p > 0)
        .and_then(start_of)
        .is_some_and(|now| now == start)
}

#[cfg(target_os = "macos")]
fn start_of(pid: u32) -> Option<String> {
    use libproc::{bsd_info::BSDInfo, proc_pid::pidinfo};
    let info = pidinfo::<BSDInfo>(i32::try_from(pid).ok()?, 0).ok()?;
    // A zombie (SZOMB) has exited: it owns nothing.
    if info.pbi_pid != pid || info.pbi_status == 5 || info.pbi_start_tvsec == 0 {
        return None;
    }
    Some(format!(
        "{}:{}",
        info.pbi_start_tvsec, info.pbi_start_tvusec
    ))
}

#[cfg(target_os = "linux")]
fn start_of(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.get(stat.rfind(')')? + 2..)?;
    let mut fields = rest.split(' ');
    // Field 3 is the state; a zombie owns nothing. Field 22 is the start time in ticks since boot.
    if fields.next()? == "Z" {
        return None;
    }
    let ticks = fields.nth(18)?;
    if ticks.is_empty() || !ticks.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(format!("{}:{ticks}", boot.trim()))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn start_of(_pid: u32) -> Option<String> {
    None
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
        if let Some(start) = start {
            assert!(!alive(i64::from(pid), &start));
        }
    }
}
