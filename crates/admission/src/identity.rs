//! Process identity (pid, boot session, start time) used to tell a live lease
//! holder from a dead or reused pid. Mirrors `src/update/desktop/process-identity.ts`.
use crate::state::Identity;

/// Identity of the calling process, or `None` when the platform cannot say.
pub(crate) fn own_process_identity() -> Option<Identity> {
    process_identity(std::process::id())
}

#[cfg(target_os = "macos")]
fn boot_session() -> Option<&'static str> {
    use std::sync::OnceLock;
    static BOOT: OnceLock<Option<String>> = OnceLock::new();
    BOOT.get_or_init(|| {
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
    })
    .as_deref()
}

/// Public process metadata for `pid`; never reads environments or credentials.
#[cfg(target_os = "macos")]
pub(crate) fn process_identity(pid: u32) -> Option<Identity> {
    use libproc::{bsd_info::BSDInfo, proc_pid::pidinfo};
    if pid == 0 {
        return None;
    }
    let raw = i32::try_from(pid).ok()?;
    let info: BSDInfo = pidinfo(raw, 0).ok()?;
    if info.pbi_pid != pid
        || info.pbi_status == 5
        || info.pbi_start_tvsec == 0
        || info.pbi_start_tvusec >= 1_000_000
    {
        return None;
    }
    let boot = boot_session()?;
    let birth = format!("{}:{}", info.pbi_start_tvsec, info.pbi_start_tvusec);
    Some(Identity {
        pid: u64::from(pid),
        boot_id: boot.encode_utf16().collect(),
        birth: birth.encode_utf16().collect(),
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn process_identity(pid: u32) -> Option<Identity> {
    if pid == 0 {
        return None;
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rfind(')')?.checked_add(2)?;
    let birth = stat.get(after_comm..)?.split(' ').nth(19)?;
    if birth.is_empty() || !birth.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let boot = boot.trim();
    if boot.is_empty() {
        return None;
    }
    Some(Identity {
        pid: u64::from(pid),
        boot_id: boot.encode_utf16().collect(),
        birth: birth.encode_utf16().collect(),
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_identity(_pid: u32) -> Option<Identity> {
    None
}

/// True when both identities name the same process incarnation.
pub(crate) fn same_process(a: &Identity, b: &Identity) -> bool {
    a.pid == b.pid && a.boot_id == b.boot_id && a.birth == b.birth
}
