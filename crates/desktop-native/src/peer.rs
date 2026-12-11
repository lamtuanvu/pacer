//! Who is on the other end of a native channel (`DarwinAuthority.verifyPeer` in
//! `src/update/desktop/native-os.ts`; the helper's own check is `ota/trust.rs`).
//!
//! A peer is accepted only when its uid is ours, its process incarnation is readable before
//! and after the code check and did not change, and its code satisfies the requirement pinned
//! for its role. The code check itself sits behind [`CodeIdentity`]: the signed build pins the
//! Developer ID Team through the Security framework; tests pin executable paths.
use crate::ProcessIdentity;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

/// The code role a peer or file must satisfy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Desktop,
    Cli,
    Helper,
}

/// Kernel credentials of a connected unix socket peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerCredentials {
    pub pid: u32,
    pub uid: u32,
    /// The macOS audit token (`LOCAL_PEERTOKEN`): the code check binds to it, not to the pid.
    pub audit_token: Option<[u32; 8]>,
}

/// Reads the peer's credentials from the kernel. On macOS the pid and effective uid come from
/// the audit token; elsewhere from `SO_PEERCRED`.
pub fn peer_credentials(stream: &UnixStream) -> std::io::Result<PeerCredentials> {
    #[cfg(target_os = "macos")]
    {
        use nix::sys::socket::{getsockopt, sockopt::LocalPeerToken};
        let token = getsockopt(stream, LocalPeerToken).map_err(std::io::Error::from)?;
        let val = token.val;
        Ok(PeerCredentials {
            pid: val[5],
            uid: val[1],
            audit_token: Some(val),
        })
    }
    #[cfg(target_os = "linux")]
    {
        use nix::sys::socket::{getsockopt, sockopt::PeerCredentials as Cred};
        let cred = getsockopt(stream, Cred).map_err(std::io::Error::from)?;
        Ok(PeerCredentials {
            pid: u32::try_from(cred.pid()).map_err(|_| std::io::Error::other("peer pid"))?,
            uid: cred.uid(),
            audit_token: None,
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = stream;
        Err(std::io::Error::other("native peer credentials unavailable"))
    }
}

/// Public process metadata: never environments or credentials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessDetails {
    pub identity: ProcessIdentity,
    pub uid: u32,
    pub parent_pid: u32,
    /// Canonical executable path.
    pub executable: PathBuf,
}

/// Metadata of a live, non-zombie process, or `None`.
pub fn process_details(pid: u32) -> Option<ProcessDetails> {
    let identity = ProcessIdentity::of(pid)?;
    let (uid, parent_pid, executable) = platform_details(pid)?;
    let executable = executable.canonicalize().ok()?;
    Some(ProcessDetails {
        identity,
        uid,
        parent_pid,
        executable,
    })
}

#[cfg(target_os = "macos")]
fn platform_details(pid: u32) -> Option<(u32, u32, PathBuf)> {
    use libproc::{
        bsd_info::BSDInfo,
        proc_pid::{pidinfo, pidpath},
    };
    let raw = i32::try_from(pid).ok().filter(|p| *p > 0)?;
    let info = pidinfo::<BSDInfo>(raw, 0).ok()?;
    if info.pbi_pid != pid || info.pbi_status == 5 {
        return None;
    }
    let path = pidpath(raw).ok()?;
    Some((info.pbi_uid, info.pbi_ppid, PathBuf::from(path)))
}

#[cfg(target_os = "linux")]
fn platform_details(pid: u32) -> Option<(u32, u32, PathBuf)> {
    if pid == 0 {
        return None;
    }
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let value = |key: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|n| n.parse::<u32>().ok())
    };
    if status
        .lines()
        .any(|l| l.starts_with("State:") && l.contains('Z'))
    {
        return None;
    }
    let uid = value("Uid:")?;
    let parent = value("PPid:")?;
    let executable = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    Some((uid, parent, executable))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn platform_details(_pid: u32) -> Option<(u32, u32, PathBuf)> {
    None
}

/// The code-signing seam. Implementations must fail closed.
pub trait CodeIdentity: Send + Sync {
    /// Static check of the file or bundle at `path` against the role's pinned requirement.
    fn check_static(&self, path: &Path, role: Role) -> bool;
    /// Dynamic check of a running process: through its audit token when one is given,
    /// otherwise its pid (the caller re-reads the incarnation around this call).
    fn check_process(
        &self,
        process: &ProcessDetails,
        audit_token: Option<&[u32; 8]>,
        role: Role,
    ) -> bool;
}

/// A peer that passed every check, at the moment of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedPeer {
    pub process: ProcessIdentity,
    pub executable: PathBuf,
    pub role: Role,
}

/// A refusal reason for the log: fixed text, never peer-supplied data.
pub type Reason = &'static str;

pub fn own_uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

/// Verifies a socket peer for `role`. With `expected`, the peer must still be that exact
/// incarnation (a reused pid fails here).
pub fn verify_peer(
    code: &dyn CodeIdentity,
    credentials: &PeerCredentials,
    role: Role,
    expected: Option<&ProcessIdentity>,
) -> Result<VerifiedPeer, Reason> {
    if credentials.uid != own_uid() {
        return Err("uid");
    }
    let before = process_details(credentials.pid).ok_or("process")?;
    if before.uid != own_uid() {
        return Err("uid");
    }
    if expected.is_some_and(|expected| *expected != before.identity) {
        return Err("process incarnation");
    }
    if !code.check_process(&before, credentials.audit_token.as_ref(), role) {
        return Err("code requirement");
    }
    let after = process_details(credentials.pid).ok_or("process")?;
    if after != before {
        return Err("process incarnation");
    }
    Ok(VerifiedPeer {
        process: before.identity,
        executable: before.executable,
        role,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Pins(PathBuf);
    impl CodeIdentity for Pins {
        fn check_static(&self, path: &Path, _role: Role) -> bool {
            path == self.0
        }
        fn check_process(
            &self,
            process: &ProcessDetails,
            _token: Option<&[u32; 8]>,
            role: Role,
        ) -> bool {
            role == Role::Helper && process.executable == self.0
        }
    }

    fn own_exe() -> PathBuf {
        std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .unwrap_or_default()
    }

    #[test]
    fn a_connected_peer_reports_our_pid_and_uid() {
        let (a, _b) = UnixStream::pair().unwrap_or_else(|_| unreachable!());
        let creds = peer_credentials(&a).unwrap_or(PeerCredentials {
            pid: 0,
            uid: u32::MAX,
            audit_token: None,
        });
        assert_eq!(creds.pid, std::process::id());
        assert_eq!(creds.uid, own_uid());
        assert_eq!(creds.audit_token.is_some(), cfg!(target_os = "macos"));
    }

    #[test]
    fn verification_needs_uid_role_requirement_and_the_same_incarnation() {
        let (a, _b) = UnixStream::pair().unwrap_or_else(|_| unreachable!());
        let creds = peer_credentials(&a).unwrap_or(PeerCredentials {
            pid: 0,
            uid: 0,
            audit_token: None,
        });
        let pins = Pins(own_exe());
        let peer = verify_peer(&pins, &creds, Role::Helper, None);
        assert!(peer.is_ok());
        let own = ProcessIdentity::own();
        assert!(verify_peer(&pins, &creds, Role::Helper, own.as_ref()).is_ok());
        assert_eq!(
            verify_peer(&pins, &creds, Role::Desktop, None).err(),
            Some("code requirement")
        );
        let foreign = Pins(PathBuf::from("/usr/bin/true"));
        assert_eq!(
            verify_peer(&foreign, &creds, Role::Helper, None).err(),
            Some("code requirement")
        );
        let other = creds.uid.wrapping_add(1);
        let wrong_uid = PeerCredentials {
            uid: other,
            ..creds
        };
        assert_eq!(
            verify_peer(&pins, &wrong_uid, Role::Helper, None).err(),
            Some("uid")
        );
        let reused = own.map(|o| ProcessIdentity {
            birth: "0:0".into(),
            ..o
        });
        assert_eq!(
            verify_peer(&pins, &creds, Role::Helper, reused.as_ref()).err(),
            Some("process incarnation")
        );
    }
}
