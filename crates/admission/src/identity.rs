//! Process identity (pid, boot session, start time) used to tell a live lease
//! holder from a dead or reused pid. Mirrors `src/update/desktop/process-identity.ts`.
use crate::state::Identity;

/// Identity of the calling process, or `None` when the platform cannot say.
pub(crate) fn own_process_identity() -> Option<Identity> {
    process_identity(std::process::id())
}

/// Result of looking a pid up. `Unavailable` means the lookup itself failed
/// (for example the boot session query), which proves nothing about the process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Probe {
    Found(Identity),
    Gone,
    Unavailable,
}

#[cfg(target_os = "macos")]
fn boot_session() -> Option<String> {
    use std::sync::Mutex;
    // Only a successful lookup is cached; a failure is retried on the next call.
    static BOOT: Mutex<Option<String>> = Mutex::new(None);
    let mut cached = BOOT.lock().ok()?;
    if cached.is_none() {
        *cached = query_boot_session();
    }
    cached.clone()
}

#[cfg(target_os = "macos")]
fn query_boot_session() -> Option<String> {
    let output = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.bootsessionuuid"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?;
    let value = value.trim();
    let valid = value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        });
    valid.then(|| value.to_owned())
}

/// Public process metadata for `pid`; never reads environments or credentials.
#[cfg(target_os = "macos")]
pub(crate) fn probe_pid(pid: u32) -> Probe {
    probe_with(pid, boot_session)
}

#[cfg(target_os = "macos")]
fn probe_with(pid: u32, boot: impl FnOnce() -> Option<String>) -> Probe {
    use libproc::{bsd_info::BSDInfo, proc_pid::pidinfo};
    let Ok(raw) = i32::try_from(pid) else {
        return Probe::Gone;
    };
    if pid == 0 {
        return Probe::Gone;
    }
    let Ok(info) = pidinfo::<BSDInfo>(raw, 0) else {
        return Probe::Gone;
    };
    if info.pbi_pid != pid || info.pbi_status == 5 {
        return Probe::Gone;
    }
    if info.pbi_start_tvsec == 0 || info.pbi_start_tvusec >= 1_000_000 {
        return Probe::Unavailable;
    }
    let Some(boot) = boot() else {
        return Probe::Unavailable;
    };
    let birth = format!("{}:{}", info.pbi_start_tvsec, info.pbi_start_tvusec);
    Probe::Found(Identity {
        pid: u64::from(pid),
        boot_id: boot.encode_utf16().collect(),
        birth: birth.encode_utf16().collect(),
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn probe_pid(pid: u32) -> Probe {
    probe_with(pid, || {
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        let boot = boot.trim();
        (!boot.is_empty()).then(|| boot.to_owned())
    })
}

#[cfg(target_os = "linux")]
fn probe_with(pid: u32, boot: impl FnOnce() -> Option<String>) -> Probe {
    if pid == 0 {
        return Probe::Gone;
    }
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return Probe::Gone;
    };
    let birth = stat
        .rfind(')')
        .and_then(|i| stat.get(i + 2..))
        .and_then(|rest| rest.split(' ').nth(19));
    let Some(birth) = birth.filter(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit()))
    else {
        return Probe::Unavailable;
    };
    let Some(boot) = boot() else {
        return Probe::Unavailable;
    };
    Probe::Found(Identity {
        pid: u64::from(pid),
        boot_id: boot.encode_utf16().collect(),
        birth: birth.encode_utf16().collect(),
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn probe_pid(_pid: u32) -> Probe {
    Probe::Unavailable
}

/// Identity of `pid` when the lookup succeeds.
pub(crate) fn process_identity(pid: u32) -> Option<Identity> {
    match probe_pid(pid) {
        Probe::Found(identity) => Some(identity),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) fn probe_with_boot(pid: u32, boot: impl FnOnce() -> Option<String>) -> Probe {
    probe_with(pid, boot)
}

/// True when both identities name the same process incarnation.
pub(crate) fn same_process(a: &Identity, b: &Identity) -> bool {
    a.pid == b.pid && a.boot_id == b.boot_id && a.birth == b.birth
}
