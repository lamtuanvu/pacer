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
    let host_gone = rebooted
        || saved.as_ref().is_some_and(|saved| {
            WorkLease::process_identity(pid as u32)
                .is_some_and(|live| live.1 != saved.boot_id || live.2 != saved.birth)
        })
        || gone(dir, "host", pid);
    let child_gone = match read_pid(dir, "child") {
        Ok(pid) => rebooted || gone(dir, "child", pid),
        // Missing child evidence cannot prove that a spawn never happened.
        // A different boot proves every process from that attempt is gone.
        Err(error) => rebooted && error.kind() == io::ErrorKind::NotFound,
    };
    if !host_gone || !child_gone {
        return Ok(false);
    }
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

fn gone(dir: &Path, name: &str, pid: i32) -> bool {
    match Evidence::read(pid) {
        Ok(live) => Evidence::load(&dir.join(format!("{name}.identity")))
            .is_ok_and(|saved| saved.birth != live.birth),
        // A failed metadata query alone proves nothing; require actual absence.
        Err(_) => matches!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
            Err(nix::errno::Errno::ESRCH)
        ),
    }
}
