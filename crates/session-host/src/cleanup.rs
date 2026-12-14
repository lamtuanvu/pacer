//! Failed-launch recovery uses durable death evidence, never numeric signals.
use pacer_admission::WorkLease;
use pacer_sessions::{process_evidence::Evidence, version::read_session_version};
use std::{fs, io, path::Path};

pub(crate) fn settle(dir: &Path) -> io::Result<bool> {
    if !dir.join("cleanup-pending.json").exists() {
        return Ok(false);
    }
    let pid = read_pid(dir, "pid")?;
    let saved = read_session_version(dir)
        .and_then(|v| v.identity)
        .filter(|id| id.pid == pid as u64);
    let rebooted = saved.as_ref().is_some_and(|saved| {
        WorkLease::current_process_identity().is_some_and(|own| own.1 != saved.boot_id)
    });
    if !rebooted {
        let Ok(child) = read_pid(dir, "child") else {
            return Ok(false);
        };
        // Same-boot identity changes prove neither PID nor group absence.
        // A reused numeric group keeps this pending, even with dead leaders.
        if !absent(pid)
            || !absent(child)
            || !group_absent(dir, "host")
            || !group_absent(dir, "child")
        {
            return Ok(false);
        }
    }
    // RUST-7 accepted residual: descendants that create their own session can
    // escape both saved groups. Same-boot settlement does not prove their death;
    // a verified boot change does. Never signal numeric identities in recovery.
    // An absent receipt is a failed launch, never an inferred successful stop.
    // Recheck after proving death: the host may have published its real receipt
    // between the caller's first read and our identity observations.
    if !dir.join("exit").exists() {
        pacer_foundation::fsutil::write_private(&dir.join("exit"), b"127")?;
    }
    fs::remove_file(dir.join("cleanup-pending.json"))?;
    Ok(true)
}

fn read_pid(dir: &Path, name: &str) -> io::Result<i32> {
    let pid = fs::read_to_string(dir.join(name))?
        .trim()
        .parse::<i32>()
        .map_err(io::Error::other)?;
    if pid <= 1 {
        return Err(io::Error::other("invalid process PID"));
    }
    Ok(pid)
}

fn absent(pid: i32) -> bool {
    matches!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
        Err(nix::errno::Errno::ESRCH)
    )
}

fn group_absent(dir: &Path, name: &str) -> bool {
    Evidence::load(&dir.join(format!("{name}.identity"))).is_ok_and(|saved| {
        saved.group > 1
            && matches!(
                nix::sys::signal::killpg(nix::unistd::Pid::from_raw(saved.group), None),
                Err(nix::errno::Errno::ESRCH)
            )
    })
}
