//! The one place that spawns a process with a controlled descriptor table.
//!
//! The workspace forbids `unsafe`, so there is no `fork`/`pre_exec`. Everything
//! goes through `posix_spawn` (nix): file actions map the descriptors, the
//! `SETSID` flag (A3) or `SETPGROUP` puts the child in its own session or
//! group, and a signal-default/empty-mask attribute resets what the spawner
//! blocked. No `chdir` action exists, so a spawned program changes directory
//! itself (the wrapper does not; `_attempt-exec` uses `Command::current_dir`).

use crate::error::{Result, invalid};
use nix::spawn::{PosixSpawnAttr, PosixSpawnFileActions, PosixSpawnFlags, posix_spawn};
use nix::sys::signal::{SigSet, Signal};
use nix::unistd::Pid;
use std::ffi::{CString, OsStr};
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// `POSIX_SPAWN_SETSID`: libc defines it for Linux only; Darwin's `<spawn.h>`
/// value is 0x0400. It is the one flag nix does not name.
#[cfg(target_os = "linux")]
const SETSID: nix::libc::c_int = nix::libc::POSIX_SPAWN_SETSID as nix::libc::c_int;
#[cfg(target_vendor = "apple")]
const SETSID: nix::libc::c_int = 0x0400;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Isolation {
    /// A new session (and so a new process group, no controlling terminal).
    Session,
    /// A new process group led by the child.
    Group,
}

pub struct Spawn<'a> {
    pub exe: &'a Path,
    /// `argv[0]` first.
    pub argv: &'a [String],
    pub env: &'a [(String, String)],
    /// `(source, target)`: the child gets `source` as descriptor `target`.
    /// Sources must be above 3 so no action overwrites a later source; use
    /// [`high`]. Every other descriptor is closed on exec (Rust opens all of
    /// its own with `CLOEXEC`).
    pub fds: &'a [(BorrowedFd<'a>, RawFd)],
    pub isolation: Isolation,
}

/// Move a descriptor above 3, so it can be a `posix_spawn` source.
pub fn high(fd: impl Into<OwnedFd>) -> std::io::Result<OwnedFd> {
    let mut fd: OwnedFd = fd.into();
    let mut spares = Vec::new();
    while fd.as_raw_fd() <= 3 {
        let next = fd.try_clone()?;
        spares.push(fd);
        fd = next;
    }
    Ok(fd)
}

fn c(bytes: impl Into<Vec<u8>>) -> Result<CString> {
    CString::new(bytes).map_err(|_| invalid("a NUL byte in an argument or the environment"))
}

/// Descriptors above 2 that are open right now (from `/proc/self/fd`) and are
/// not spawn targets. The directory handle used for the listing is gone by the
/// time each entry is re-checked, so it is never named.
#[cfg(target_os = "linux")]
fn inherited_fds(spec: &Spawn<'_>) -> Vec<RawFd> {
    let listed: Vec<RawFd> = std::fs::read_dir("/proc/self/fd")
        .map(|dir| {
            dir.flatten()
                .filter_map(|e| e.file_name().to_str()?.parse::<RawFd>().ok())
                .collect()
        })
        .unwrap_or_default();
    listed
        .into_iter()
        .filter(|fd| *fd > 2 && !spec.fds.iter().any(|(_, t)| t == fd))
        .filter(|fd| Path::new(&format!("/proc/self/fd/{fd}")).exists())
        .collect()
}

pub fn spawn(spec: &Spawn<'_>) -> Result<Pid> {
    let mut actions = PosixSpawnFileActions::init()?;
    for (src, target) in spec.fds {
        if src.as_raw_fd() <= 3 {
            return Err(invalid("a spawn source descriptor must be above 3"));
        }
        actions.add_dup2(src.as_raw_fd(), *target)?;
    }
    // Linux has no close-everything flag: close every other inherited
    // descriptor explicitly (N2). Sources are closed here too, once duplicated.
    #[cfg(target_os = "linux")]
    for fd in inherited_fds(spec) {
        actions.add_close(fd)?;
    }
    let mut attr = PosixSpawnAttr::init()?;
    let mut default = SigSet::empty();
    for sig in [
        Signal::SIGPIPE,
        Signal::SIGHUP,
        Signal::SIGINT,
        Signal::SIGQUIT,
        Signal::SIGTERM,
    ] {
        default.add(sig);
    }
    attr.set_sigdefault(&default)?;
    attr.set_sigmask(&SigSet::empty())?;
    let mut flags =
        PosixSpawnFlags::POSIX_SPAWN_SETSIGDEF | PosixSpawnFlags::POSIX_SPAWN_SETSIGMASK;
    // Darwin: close every descriptor not named by a file action, so nothing a
    // concurrent thread opened a moment ago (Rust sets close-on-exec after
    // `socket()` there, not atomically) can leak into the child. Linux sets
    // it atomically with SOCK_CLOEXEC/O_CLOEXEC, so it needs no equivalent.
    #[cfg(target_vendor = "apple")]
    {
        flags |= PosixSpawnFlags::from_bits_retain(nix::libc::POSIX_SPAWN_CLOEXEC_DEFAULT);
    }
    match spec.isolation {
        Isolation::Session => flags |= PosixSpawnFlags::from_bits_retain(SETSID),
        Isolation::Group => {
            flags |= PosixSpawnFlags::POSIX_SPAWN_SETPGROUP;
            attr.set_pgroup(Pid::from_raw(0))?;
        }
    }
    attr.set_flags(flags)?;
    let exe = c(spec.exe.as_os_str().as_bytes())?;
    let argv = spec
        .argv
        .iter()
        .map(|a| c(a.as_bytes()))
        .collect::<Result<Vec<_>>>()?;
    let env = spec
        .env
        .iter()
        .map(|(k, v)| c(format!("{k}={v}")))
        .collect::<Result<Vec<_>>>()?;
    Ok(posix_spawn(exe.as_c_str(), &actions, &attr, &argv, &env)?)
}

/// `/dev/null` opened read-write.
pub fn dev_null() -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(OsStr::new("/dev/null"))
}
