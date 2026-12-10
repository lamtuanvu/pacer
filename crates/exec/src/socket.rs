//! Binding the control socket, and checking who connects (SEC-7).

use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

/// Bind `path`. A fresh path binds. An existing path is replaced only when it
/// is a socket we own and nothing answers on it (`ECONNREFUSED`): a stale
/// socket left by a killed wrapper. A live one, or anything that is not our
/// socket, is an error.
pub fn bind_fresh(path: &Path) -> io::Result<UnixListener> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
        Ok(meta) => {
            if !meta.file_type().is_socket() || meta.uid() != nix::unistd::geteuid().as_raw() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "refusing to replace a path that is not our socket",
                ));
            }
            match UnixStream::connect(path) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        "a live wrapper owns this socket",
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(path)?;
                }
                Err(e) => return Err(e),
            }
        }
    }
    UnixListener::bind(path)
}

/// The effective uid of the peer that connected to `stream`.
#[cfg(target_vendor = "apple")]
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    nix::unistd::getpeereid(stream)
        .map(|(uid, _)| uid.as_raw())
        .map_err(io::Error::from)
}

#[cfg(target_os = "linux")]
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    nix::sys::socket::getsockopt(stream, nix::sys::socket::sockopt::PeerCredentials)
        .map(|c| c.uid())
        .map_err(io::Error::from)
}

/// Only our own uid may talk to the wrapper.
pub fn peer_allowed(peer: u32, me: u32) -> bool {
    peer == me
}

pub fn peer_is_us(stream: &UnixStream) -> bool {
    peer_uid(stream).is_ok_and(|p| peer_allowed(p, nix::unistd::geteuid().as_raw()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn another_uid_is_not_allowed() {
        assert!(peer_allowed(501, 501));
        assert!(!peer_allowed(502, 501));
        assert!(!peer_allowed(0, 501));
    }

    #[test]
    fn a_connected_peer_in_this_process_is_us() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s");
        let listener = bind_fresh(&path).unwrap();
        let _client = UnixStream::connect(&path).unwrap();
        let (server_side, _) = listener.accept().unwrap();
        assert!(peer_is_us(&server_side));
    }

    #[test]
    fn a_stale_socket_is_replaced_and_a_live_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s");
        let first = bind_fresh(&path).unwrap();
        // Live: refused.
        assert_eq!(
            bind_fresh(&path).unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        // Stale: the listener is gone but the file stays.
        drop(first);
        assert!(path.exists());
        // A process spawned by a parallel test on macOS can hold the listener
        // for a few ms (std sets close-on-exec after socket(), not atomically).
        let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            match bind_fresh(&path) {
                Ok(_) => break,
                Err(e)
                    if e.kind() == io::ErrorKind::AddrInUse && std::time::Instant::now() < end =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => panic!("a stale socket is replaced: {e}"),
            }
        }
    }

    #[test]
    fn a_regular_file_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s");
        std::fs::write(&path, b"x").unwrap();
        assert!(bind_fresh(&path).is_err());
        assert!(path.exists());
    }
}
