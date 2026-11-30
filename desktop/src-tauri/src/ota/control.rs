//! Private native control. Public HTTP registration and webview input never grant authority.
use super::{
    native,
    trust::{CodeRole, ReleaseTrust},
    ExpectedReadiness, OtaError, ProcessIdentity, ReadinessObservation, ReadinessProof,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    os::unix::{
        io::{AsRawFd, FromRawFd},
        net::UnixStream,
    },
    path::{Path, PathBuf},
};

#[path = "control_adoption.rs"]
mod adoption;
#[path = "control_deadline.rs"]
mod deadline;
pub use adoption::*;

const MAX_FRAME: usize = 262_144;
const LAUNCH_FD: i32 = 3;
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LaunchTicket {
    pub schema: u32,
    pub installation_id: String,
    pub transaction_id: String,
    pub launch_id: String,
    pub native_session_id: String,
    pub nonce: String,
    pub service: ProcessIdentity,
    pub service_version: String,
    pub desktop_version: String,
    pub protocol: u64,
}
impl LaunchTicket {
    pub fn validate(&self) -> Result<(), OtaError> {
        if self.schema != 1
            || self.protocol != 3
            || !valid_nonce(&self.nonce)
            || self.launch_id != self.nonce
            || [
                &self.installation_id,
                &self.transaction_id,
                &self.launch_id,
                &self.native_session_id,
            ]
            .iter()
            .any(|s| !identifier(s))
            || self.service.pid == 0
            || self.service.birth.is_empty()
            || self.service.boot_id.is_empty()
            || self.desktop_version.is_empty()
            || self.service_version.is_empty()
        {
            return Err(OtaError::Invalid);
        }
        Ok(())
    }
}
fn verify_shutdown_receipt(
    value: &serde_json::Value,
    expected: Option<&str>,
) -> Result<(), OtaError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Receipt {
        schema: u32,
        kind: String,
        effect_id: String,
    }
    let receipt: Receipt = serde_json::from_value(value.clone()).map_err(|_| OtaError::Invalid)?;
    if receipt.schema != 1
        || receipt.kind != "effect-accepted"
        || expected != Some(receipt.effect_id.as_str())
    {
        return Err(OtaError::Identity);
    }
    Ok(())
}
fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
fn valid_nonce(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
pub fn random_nonce() -> Result<String, OtaError> {
    let mut bytes = [0u8; 32];
    if unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) } != 0 {
        return Err(OtaError::Io);
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
pub fn socket_path(home: &Path, port: u16, uid: u32) -> Result<PathBuf, OtaError> {
    let canonical = home.canonicalize().map_err(|_| OtaError::Identity)?;
    let hash = Sha256::digest(format!("{}\n{port}\n{uid}", canonical.display()).as_bytes());
    let key: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    Ok(PathBuf::from(format!(
        "/private/tmp/pacer-native-{uid}/{}.sock",
        &key[..32]
    )))
}
pub fn write_frame<T: Serialize>(stream: &mut UnixStream, value: &T) -> Result<(), OtaError> {
    let bytes = serde_json::to_vec(value).map_err(|_| OtaError::Invalid)?;
    if bytes.is_empty() || bytes.len() > MAX_FRAME {
        return Err(OtaError::Invalid);
    }
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .and_then(|_| stream.write_all(&bytes))
        .map_err(|_| OtaError::Io)
}
pub fn read_frame<T: serde::de::DeserializeOwned>(stream: &mut UnixStream) -> Result<T, OtaError> {
    let mut length = [0u8; 4];
    stream.read_exact(&mut length).map_err(|_| OtaError::Io)?;
    let n = u32::from_be_bytes(length) as usize;
    if n == 0 || n > MAX_FRAME {
        return Err(OtaError::Invalid);
    }
    let mut bytes = vec![0; n];
    stream.read_exact(&mut bytes).map_err(|_| OtaError::Io)?;
    serde_json::from_slice(&bytes).map_err(|_| OtaError::Invalid)
}
fn handshake_closed_or_io(error: std::io::Error) -> OtaError {
    match error.kind() {
        std::io::ErrorKind::UnexpectedEof
        | std::io::ErrorKind::ConnectionReset
        | std::io::ErrorKind::BrokenPipe => OtaError::HandshakeClosed,
        _ => OtaError::Io,
    }
}
/// Read the post-hello `registered` frame; EOF/reset means the service rejected the handshake.
fn read_registered_frame<T: serde::de::DeserializeOwned>(
    stream: &mut UnixStream,
) -> Result<T, OtaError> {
    let mut length = [0u8; 4];
    stream
        .read_exact(&mut length)
        .map_err(handshake_closed_or_io)?;
    let n = u32::from_be_bytes(length) as usize;
    if n == 0 || n > MAX_FRAME {
        return Err(OtaError::Invalid);
    }
    let mut bytes = vec![0; n];
    stream
        .read_exact(&mut bytes)
        .map_err(handshake_closed_or_io)?;
    serde_json::from_slice(&bytes).map_err(|_| OtaError::Invalid)
}
fn read_registered_exact(
    stream: &mut UnixStream,
    mut bytes: &mut [u8],
    until: std::time::Instant,
) -> Result<(), OtaError> {
    while !bytes.is_empty() {
        stream
            .set_read_timeout(Some(deadline::remaining(until)?))
            .map_err(|_| OtaError::Io)?;
        match stream.read(bytes) {
            Ok(0) => return Err(OtaError::HandshakeClosed),
            Ok(count) => bytes = &mut bytes[count..],
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::UnexpectedEof
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::BrokenPipe
                ) =>
            {
                return Err(OtaError::HandshakeClosed);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                deadline::remaining(until)?;
            }
            Err(_) => return Err(OtaError::Io),
        }
    }
    deadline::remaining(until)?;
    Ok(())
}
fn read_registered_frame_until<T: serde::de::DeserializeOwned>(
    stream: &mut UnixStream,
    until: Option<std::time::Instant>,
) -> Result<T, OtaError> {
    let Some(until) = until else {
        return read_registered_frame(stream);
    };
    let mut length = [0u8; 4];
    read_registered_exact(stream, &mut length, until)?;
    let size = u32::from_be_bytes(length) as usize;
    if size == 0 || size > MAX_FRAME {
        return Err(OtaError::Invalid);
    }
    let mut bytes = vec![0; size];
    read_registered_exact(stream, &mut bytes, until)?;
    let value = serde_json::from_slice(&bytes).map_err(|_| OtaError::Invalid)?;
    deadline::remaining(until)?;
    Ok(value)
}
fn write_frame_until<T: Serialize>(
    stream: &mut UnixStream,
    value: &T,
    until: Option<std::time::Instant>,
) -> Result<(), OtaError> {
    let Some(until) = until else {
        return write_frame(stream, value);
    };
    let bytes = serde_json::to_vec(value).map_err(|_| OtaError::Invalid)?;
    if bytes.is_empty() || bytes.len() > MAX_FRAME {
        return Err(OtaError::Invalid);
    }
    deadline::write_all(stream, &(bytes.len() as u32).to_be_bytes(), until)?;
    deadline::write_all(stream, &bytes, until)
}
fn read_frame_until<T: serde::de::DeserializeOwned>(
    stream: &mut UnixStream,
    until: Option<std::time::Instant>,
) -> Result<T, OtaError> {
    let Some(until) = until else {
        return read_frame(stream);
    };
    let mut length = [0u8; 4];
    deadline::read_exact(stream, &mut length, until)?;
    let size = u32::from_be_bytes(length) as usize;
    if size == 0 || size > MAX_FRAME {
        return Err(OtaError::Invalid);
    }
    let mut bytes = vec![0; size];
    deadline::read_exact(stream, &mut bytes, until)?;
    let value = serde_json::from_slice(&bytes).map_err(|_| OtaError::Invalid)?;
    deadline::remaining(until)?;
    Ok(value)
}
#[cfg(target_os = "macos")]
pub fn peer_token(stream: &UnixStream) -> Result<[u8; 32], OtaError> {
    let mut token = [0u8; 32];
    let mut size = 32u32;
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            0,
            6,
            token.as_mut_ptr().cast(),
            &mut size,
        )
    } != 0
        || size != 32
    {
        return Err(OtaError::Identity);
    }
    Ok(token)
}
#[cfg(not(target_os = "macos"))]
pub fn peer_token(_stream: &UnixStream) -> Result<[u8; 32], OtaError> {
    Err(OtaError::Unavailable)
}
fn token_process(token: &[u8; 32]) -> Result<ProcessIdentity, OtaError> {
    let pid = u32::from_ne_bytes(token[20..24].try_into().unwrap());
    native::process_details(pid)
        .map_err(|_| OtaError::Identity)?
        .map(|d| d.identity)
        .ok_or(OtaError::Identity)
}
/// FD3 is capability delivery only. The sender must keep its endpoint open until
/// fresh-channel observation: macOS drops peer credentials when it closes, even
/// with buffered data. Helper authenticates ACK on a FRESH connection.
pub fn read_launch_ticket(trust: &ReleaseTrust) -> Result<Option<LaunchTicket>, OtaError> {
    if unsafe { libc::fcntl(LAUNCH_FD, libc::F_GETFD) } < 0 {
        return Ok(None);
    }
    let duplicate = unsafe { libc::dup(LAUNCH_FD) };
    if duplicate < 0 {
        return Err(OtaError::Io);
    }
    let mut stream = unsafe { UnixStream::from_raw_fd(duplicate) };
    let token = match peer_token(&stream) {
        Ok(t) => t,
        Err(_) => return Ok(None),
    };
    trust.verify_peer(&token_process(&token)?, CodeRole::Helper, &token)?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .map_err(|_| OtaError::Io)?;
    let ticket: LaunchTicket = read_frame(&mut stream)?;
    ticket.validate()?;
    unsafe {
        libc::close(LAUNCH_FD);
    };
    Ok(Some(ticket))
}
/// Called by verified helper before spawning/handing off. Never treat this write
/// or a response on this inherited pair as proof of the candidate desktop PID.
pub fn send_launch_ticket(stream: &mut UnixStream, ticket: &LaunchTicket) -> Result<(), OtaError> {
    ticket.validate()?;
    write_frame(stream, ticket)
}

#[derive(Default)]
pub struct NavigationState {
    ticket: Option<LaunchTicket>,
    generation: u64,
    pending: Option<(String, String)>,
    ready: Option<ReadinessProof>,
}
impl NavigationState {
    pub fn with_ticket(ticket: Option<LaunchTicket>) -> Result<Self, OtaError> {
        if let Some(t) = &ticket {
            t.validate()?;
        }
        Ok(Self {
            ticket,
            ..Self::default()
        })
    }
    pub fn maintenance_active(&self) -> bool {
        self.ticket.is_some()
    }
    pub fn ticket(&self) -> Option<&LaunchTicket> {
        self.ticket.as_ref()
    }
    pub fn begin_navigation(&mut self, origin: &str) -> Result<String, OtaError> {
        let url = url::Url::parse(origin).map_err(|_| OtaError::Identity)?;
        if url.scheme() != "http"
            || url.host_str() != Some("127.0.0.1")
            || url.port().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
            || url.origin().ascii_serialization() != origin
        {
            return Err(OtaError::Identity);
        }
        self.generation = self.generation.checked_add(1).ok_or(OtaError::Invalid)?;
        self.ready = None;
        let nonce = random_nonce()?;
        self.pending = Some((origin.into(), nonce.clone()));
        Ok(nonce)
    }
    pub fn invalidate(&mut self) {
        self.pending = None;
        self.ready = None;
    }
    /// Authenticated service identity and state read must be established in native
    /// code. The webview supplies only its per-navigation nonce and current origin.
    pub fn document_ready(
        &mut self,
        origin: &str,
        nonce: &str,
        desktop: &ProcessIdentity,
        service: &ProcessIdentity,
        session_id: &str,
        desktop_version: &str,
        service_version: &str,
        protocol: u64,
        valid_state_read: bool,
    ) -> Result<Option<ReadinessProof>, OtaError> {
        if self.pending.as_ref() != Some(&(origin.into(), nonce.into())) || !valid_state_read {
            return Err(OtaError::Identity);
        }
        let Some(ticket) = &self.ticket else {
            self.pending = None;
            return Ok(None);
        };
        if service != &ticket.service
            || session_id != ticket.native_session_id
            || desktop_version != ticket.desktop_version
            || service_version != ticket.service_version
            || protocol != ticket.protocol
            || desktop.boot_id != service.boot_id
        {
            return Err(OtaError::Identity);
        }
        let proof = ReadinessProof {
            installation_id: ticket.installation_id.clone(),
            transaction_id: ticket.transaction_id.clone(),
            desktop: desktop.clone(),
            native_session_id: session_id.into(),
            desktop_version: desktop_version.into(),
            service: service.clone(),
            service_version: service_version.into(),
            protocol,
            desktop_signed_in: true,
            valid_state_read: true,
        };
        self.pending = None;
        self.ready = Some(proof.clone());
        Ok(Some(proof))
    }
}
/// Exact matching applies after the control transport has authenticated the peer
/// and bound its proof to the journal's fresh launch nonce and process incarnation.
pub fn match_readiness(
    expected: &ExpectedReadiness,
    proof: ReadinessProof,
) -> ReadinessObservation {
    if proof.installation_id == expected.installation_id
        && proof.transaction_id == expected.transaction_id
        && proof.desktop == expected.desktop.process
        && proof.native_session_id == expected.desktop.native_session_id
        && proof.desktop_version == expected.desktop.version
        && proof.service == expected.service
        && proof.service_version == expected.service_version
        && proof.protocol == expected.protocol
        && proof.desktop_signed_in
        && proof.valid_state_read
    {
        ReadinessObservation::Ready(proof)
    } else {
        ReadinessObservation::Failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_open_reports_a_closed_peer_without_consuming_data() {
        use std::io::{Read, Write};
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        assert!(channel_open(&ours));
        theirs.write_all(b"x").unwrap();
        assert!(channel_open(&ours));
        let mut byte = [0u8; 1];
        (&ours).read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"x");
        drop(theirs);
        assert!(!channel_open(&ours));
    }

    #[test]
    fn registered_frame_eof_is_handshake_closed_not_storage_io() {
        let (mut reader, writer) = UnixStream::pair().unwrap();
        drop(writer);
        assert_eq!(
            read_registered_frame::<serde_json::Value>(&mut reader),
            Err(OtaError::HandshakeClosed)
        );
        assert_eq!(
            OtaError::HandshakeClosed.to_string(),
            "Native update handshake was closed by the service"
        );
        assert_eq!(OtaError::Io.to_string(), "Native update storage failed");
    }

    #[test]
    fn takeover_registration_uses_the_inspection_registration_directory() {
        let home = Path::new("/fixture/home");
        let fixture = Path::new("/fixture/ota/registrations");
        assert_eq!(service_registration_path(home, "com.pacer.live.test.service", Some(fixture)), fixture.join("com.pacer.live.test.service.plist"));
        assert_eq!(service_registration_path(home, "com.pacer.serve", None), home.join("Library/LaunchAgents/com.pacer.serve.plist"));
    }
    #[test]
    fn handshake_retries_only_transient_refusals_within_its_deadline() {
        let later = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut calls = 0;
        let ok = retry_handshake(
            later,
            |_| {},
            || {
                calls += 1;
                if calls < 3 {
                    Err(OtaError::Io)
                } else {
                    Ok(calls)
                }
            },
        );
        assert_eq!((ok, calls), (Ok(3), 3));
        calls = 0;
        let refused: Result<(), _> = retry_handshake(
            later,
            |_| {},
            || {
                calls += 1;
                Err(OtaError::Identity)
            },
        );
        assert_eq!((refused, calls), (Err(OtaError::Identity), 1));
        calls = 0;
        let expired: Result<(), _> = retry_handshake(
            std::time::Instant::now(),
            |_| {},
            || {
                calls += 1;
                Err(if calls == 1 {
                    OtaError::Unavailable
                } else {
                    OtaError::Io
                })
            },
        );
        assert_eq!((expired, calls), (Err(OtaError::Timeout), 0));
        let late: Result<(), _> = retry_handshake(
            std::time::Instant::now() + std::time::Duration::from_millis(1),
            |_| {},
            || { std::thread::sleep(std::time::Duration::from_millis(2)); Ok(()) },
        );
        assert_eq!(late, Err(OtaError::Timeout));
    }
    #[test]
    fn helper_handshake_redials_after_a_stalled_peer() {
        let start = std::time::Instant::now();
        let deadline = start + std::time::Duration::from_millis(600);
        let mut calls = 0;
        let result = retry_helper_handshake(deadline, std::time::Duration::from_millis(80), |until| {
            calls += 1;
            let (mut client, mut peer) = UnixStream::pair().unwrap();
            if calls == 2 {
                peer.write_all(b"ok").unwrap();
            }
            let mut reply = [0; 2];
            deadline::read_exact(&mut client, &mut reply, until)?;
            Ok(reply)
        });
        assert_eq!(result, Ok(*b"ok"));
        assert_eq!(calls, 2);
        assert!(start.elapsed() < std::time::Duration::from_millis(500));
    }
    #[test]
    fn helper_handshake_stalled_peers_obey_the_total_deadline() {
        let start = std::time::Instant::now();
        let deadline = start + std::time::Duration::from_millis(220);
        let result: Result<(), _> = retry_helper_handshake(deadline, std::time::Duration::from_millis(70), |until| {
            let (mut client, _peer) = UnixStream::pair().unwrap();
            deadline::read_exact(&mut client, &mut [0], until)
        });
        assert_eq!(result, Err(OtaError::Timeout));
        assert!(start.elapsed() < std::time::Duration::from_millis(500));
    }
    #[test]
    fn helper_handshake_retries_attempt_timeout_between_reads() {
        let mut calls = 0;
        let result = retry_helper_handshake(std::time::Instant::now() + std::time::Duration::from_secs(2), std::time::Duration::from_millis(50), |_| {
            calls += 1;
            if calls == 1 { Err(OtaError::Timeout) } else { Ok(()) }
        });
        assert_eq!(result, Ok(()));
        assert_eq!(calls, 2);
    }
    #[test]
    fn helper_handshake_retries_slow_peer_verification() {
        let mut calls = 0;
        let result = retry_helper_handshake(std::time::Instant::now() + std::time::Duration::from_secs(2), std::time::Duration::from_millis(40), |until| {
            calls += 1;
            if calls == 1 {
                std::thread::sleep(std::time::Duration::from_millis(60));
                deadline::remaining(until)?;
            }
            Ok(())
        });
        assert_eq!(result, Ok(()));
        assert_eq!(calls, 2);
    }
    #[test]
    fn helper_request_keeps_ten_second_timeout_after_handshake() {
        let (mut client, mut peer) = UnixStream::pair().unwrap();
        client.set_read_timeout(Some(std::time::Duration::from_millis(100))).unwrap();
        client.set_write_timeout(Some(std::time::Duration::from_millis(100))).unwrap();
        restore_helper_request_timeout(&client, None).unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            peer.write_all(b"ok").unwrap();
        });
        let mut reply = [0; 2];
        client.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"ok");
    }
    #[test]
    fn adoption_context_deadline_preserves_invalid_frame_refusal() {
        for payload in [b"{".as_slice(), b"null".as_slice()] {
            let (mut client, mut server) = UnixStream::pair().unwrap();
            server
                .write_all(&(payload.len() as u32).to_be_bytes())
                .unwrap();
            server.write_all(payload).unwrap();
            let result: Result<ControlSession, _> = read_frame_until(
                &mut client,
                Some(std::time::Instant::now() + HANDSHAKE_RETRY),
            );
            assert!(matches!(result, Err(OtaError::Invalid)));
        }
        for length in [0, MAX_FRAME + 1] {
            let (mut client, mut server) = UnixStream::pair().unwrap();
            server.write_all(&(length as u32).to_be_bytes()).unwrap();
            let result: Result<ControlSession, _> = read_frame_until(
                &mut client,
                Some(std::time::Instant::now() + HANDSHAKE_RETRY),
            );
            assert!(matches!(result, Err(OtaError::Invalid)));
        }
    }
    #[test]
    fn shutdown_requires_receipt_for_the_exact_pending_effect() {
        let receipt =
            serde_json::json!({"schema":1,"kind":"effect-accepted","effectId":"shutdown-one"});
        assert!(verify_shutdown_receipt(&receipt, Some("shutdown-one")).is_ok());
        assert!(verify_shutdown_receipt(&receipt, None).is_err());
        assert!(verify_shutdown_receipt(&receipt, Some("another")).is_err());
        let mut changed = receipt;
        changed["unexpected"] = serde_json::json!(true);
        assert!(verify_shutdown_receipt(&changed, Some("shutdown-one")).is_err());
    }
    fn process(pid: u32) -> ProcessIdentity {
        ProcessIdentity {
            pid,
            boot_id: "boot".into(),
            birth: format!("{pid}:1"),
        }
    }
    fn ticket() -> LaunchTicket {
        LaunchTicket {
            schema: 1,
            installation_id: "installation".into(),
            transaction_id: "transaction".into(),
            launch_id: "a".repeat(64),
            native_session_id: "session".into(),
            nonce: "a".repeat(64),
            service: process(2),
            service_version: "1.0.0".into(),
            desktop_version: "1.0.0".into(),
            protocol: 3,
        }
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn inherited_socketpair_identifies_creator_but_fresh_socket_identifies_child() {
        use std::os::unix::net::UnixListener;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peer.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (mut parent, child) = UnixStream::pair().unwrap();
        parent
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        address.sun_family = libc::AF_UNIX as u8;
        let name = path.as_os_str().as_encoded_bytes();
        assert!(name.len() < 104);
        for (i, b) in name.iter().enumerate() {
            address.sun_path[i] = *b as i8;
        }
        address.sun_len = (name.len() + 3) as u8;
        let creator = std::process::id();
        let initial = peer_token(&parent).unwrap();
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            // Only async-signal-safe syscalls after fork in the test process.
            let mut token = [0u8; 32];
            let mut n = 32u32;
            unsafe {
                if libc::getsockopt(child.as_raw_fd(), 0, 6, token.as_mut_ptr().cast(), &mut n) != 0
                {
                    libc::_exit(2);
                }
                libc::write(child.as_raw_fd(), token.as_ptr().cast(), 32);
                let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
                if libc::connect(
                    fd,
                    (&address as *const libc::sockaddr_un).cast(),
                    u32::from(address.sun_len),
                ) != 0
                {
                    libc::_exit(3);
                }
                libc::write(fd, b"x".as_ptr().cast(), 1);
                let mut ack = [0u8; 1];
                libc::read(fd, ack.as_mut_ptr().cast(), 1);
                libc::close(fd);
                libc::_exit(0);
            }
        }
        drop(child);
        let mut inherited = [0u8; 32];
        parent.read_exact(&mut inherited).unwrap();
        let (mut fresh, _) = listener.accept().unwrap();
        let observed = peer_token(&fresh).unwrap();
        let inherited_after_write =
            u32::from_ne_bytes(peer_token(&parent).unwrap()[20..24].try_into().unwrap());
        fresh.write_all(b"y").unwrap();
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert_eq!(status, 0);
        assert_eq!(
            u32::from_ne_bytes(initial[20..24].try_into().unwrap()),
            creator
        );
        assert_eq!(
            u32::from_ne_bytes(inherited[20..24].try_into().unwrap()),
            creator
        );
        assert!([creator, pid as u32].contains(&inherited_after_write));
        assert_eq!(
            u32::from_ne_bytes(observed[20..24].try_into().unwrap()),
            pid as u32
        );
    }
    #[test]
    fn native_registration_requires_exact_home_port_and_standalone_argv() {
        let text = r#"<plist><dict><key>Label</key><string>com.pacer.serve</string><key>ProgramArguments</key><array><string>/opt/pacer</string><string>serve</string></array><key>EnvironmentVariables</key><dict><key>HOME</key><string>/tmp/user</string><key>PACER_HOME</key><string>/tmp/state</string><key>PACER_PORT</key><string>7433</string></dict></dict></plist>"#;
        let argv = parse_registration(
            text.as_bytes(),
            Path::new("/tmp/user"),
            Path::new("/tmp/state"),
            7433,
            "com.pacer.serve",
        )
        .unwrap();
        assert_eq!(argv, vec!["/opt/pacer", "serve"]);
        let associated = format!(
            r#"<plist><dict><key>Label</key><string>com.pacer.serve</string><key>AssociatedBundleIdentifiers</key><array><string>{}</string></array><key>ProgramArguments</key><array><string>/Applications/pacer.app/Contents/Resources/pacer</string><string>serve</string></array><key>EnvironmentVariables</key><dict><key>HOME</key><string>/tmp/user</string><key>PACER_HOME</key><string>/tmp/state</string><key>PACER_PORT</key><string>7433</string></dict></dict></plist>"#,
            super::super::trust::APP_ID
        );
        assert_eq!(
            parse_registration(
                associated.as_bytes(),
                Path::new("/tmp/user"),
                Path::new("/tmp/state"),
                7433,
                "com.pacer.serve",
            )
            .unwrap(),
            vec![
                "/Applications/pacer.app/Contents/Resources/pacer".to_string(),
                "serve".to_string()
            ]
        );
        assert!(parse_registration(
            associated
                .replace(super::super::trust::APP_ID, "other.app")
                .as_bytes(),
            Path::new("/tmp/user"),
            Path::new("/tmp/state"),
            7433,
            "com.pacer.serve",
        )
        .is_err());
        assert!(parse_registration(
            text.as_bytes(),
            Path::new("/tmp/user"),
            Path::new("/tmp/state"),
            7434,
            "com.pacer.serve"
        )
        .is_err());
        assert!(parse_registration(
            text.replace(
                "<string>serve</string>",
                "<string>script.ts</string><string>serve</string>"
            )
            .as_bytes(),
            Path::new("/tmp/user"),
            Path::new("/tmp/state"),
            7433,
            "com.pacer.serve"
        )
        .is_err());
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn ordinary_bootstrap_refuses_redirected_maintenance_directory() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        ordinary_maintenance_clear(&home).unwrap();
        let elsewhere = home.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700)).unwrap();
        symlink(&elsewhere, home.join("desktop-updates")).unwrap();
        assert!(ordinary_maintenance_clear(&home).is_err());
    }
    #[test]
    fn ordinary_lifecycle_never_replaces_attached_or_restarts_running_service() {
        use super::super::platform::{JobChange, LoadedJob};
        let bundled = Path::new("/tmp/pacer.app/Contents/Resources/pacer");
        assert!(managed_action("install", Some(Path::new("/opt/pacer")), bundled, None).is_err());
        assert!(managed_action(
            "restart",
            Some(bundled),
            bundled,
            Some(&LoadedJob {
                pid: Some(42),
                disabled: None
            })
        )
        .is_err());
        assert_eq!(
            managed_action("install", None, bundled, None).unwrap(),
            JobChange::Bootstrap
        );
        assert!(managed_action(
            "install",
            None,
            bundled,
            Some(&LoadedJob {
                pid: None,
                disabled: None
            })
        )
        .is_err());
        assert_eq!(
            managed_action(
                "start",
                Some(bundled),
                bundled,
                Some(&LoadedJob {
                    pid: None,
                    disabled: None
                })
            )
            .unwrap(),
            JobChange::Kickstart
        );
    }

    #[test]
    fn replace_gone_decision_and_definition() {
        use std::collections::BTreeMap;
        let dir = tempfile::tempdir().unwrap();
        let bundled = dir.path().join("pacer.app/Contents/Resources/pacer");
        std::fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        std::fs::write(&bundled, b"bundled").unwrap();
        let missing = dir.path().join("Cellar/pacer/bin/pacer");
        let foreign = dir.path().join("foreign-pacer");
        std::fs::write(&foreign, b"other").unwrap();

        assert_eq!(
            decide_existing_managed_program(&bundled, &bundled, true),
            ExistingManagedDecision::KeepBundled
        );
        assert_eq!(
            decide_existing_managed_program(&missing, &bundled, false),
            ExistingManagedDecision::ReplaceGone {
                unload_listed: false
            }
        );
        assert_eq!(
            decide_existing_managed_program(&missing, &bundled, true),
            ExistingManagedDecision::ReplaceGone {
                unload_listed: true
            }
        );
        assert_eq!(
            decide_existing_managed_program(&foreign, &bundled, true),
            ExistingManagedDecision::Refuse
        );

        // Consent may already have linked ~/.local/bin/pacer → bundled before install.
        let linked = dir.path().join(".local/bin/pacer");
        std::fs::create_dir_all(linked.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&bundled, &linked).unwrap();
        assert_eq!(
            decide_existing_managed_program(&linked, &bundled, true),
            ExistingManagedDecision::ReplaceGone {
                unload_listed: true
            }
        );

        let mut environment = BTreeMap::new();
        environment.insert("HOME".into(), "/tmp/user".into());
        environment.insert("PACER_HOME".into(), "/tmp/state".into());
        environment.insert("PACER_PORT".into(), "7433".into());
        environment.insert("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into());
        let definition =
            managed_replace_gone_definition("com.pacer.serve", &bundled, environment.clone());
        assert_eq!(
            definition.arguments,
            vec![bundled.to_string_lossy().into_owned(), "serve".into()]
        );
        assert_eq!(definition.environment, environment);
        assert!(definition.keep_alive && definition.run_at_load);
    }

    #[test]
    fn try_exists_err_refuses_replace_gone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("blocked");
        std::fs::create_dir(&blocked).unwrap();
        let target = blocked.join("pacer");
        std::fs::write(&target, b"x").unwrap();
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let bundled = dir.path().join("bundled");
        std::fs::write(&bundled, b"bundled").unwrap();
        assert_eq!(
            decide_existing_managed_program(&target, &bundled, true),
            ExistingManagedDecision::Refuse
        );
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn native_process_inventory_contains_exact_own_incarnation() {
        let own = native::process_details(std::process::id())
            .unwrap()
            .unwrap();
        assert!(native_process_inventory()
            .unwrap()
            .iter()
            .any(|p| p == &own));
    }

    #[test]
    fn own_link_repair_outcome_marks_mutation_only_after_bootout() {
        assert!(!OwnLinkRepairOutcome::RefusedBeforeMutation(OtaError::Identity).mutation_reached());
        assert!(OwnLinkRepairOutcome::Repaired.mutation_reached());
        assert!(OwnLinkRepairOutcome::FailedAfterMutation {
            forward: OtaError::Io,
            restore: None,
        }
        .mutation_reached());
        assert!(OwnLinkRepairOutcome::FailedAfterMutation {
            forward: OtaError::Timeout,
            restore: Some(OtaError::Io),
        }
        .mutation_reached());
    }

    #[test]
    fn own_link_repair_matches_only_the_stuck_desktop_own_link_shape() {
        let link = Path::new("/tmp/home/.local/bin/pacer");
        let foreign = Path::new("/tmp/home/.local/bin/other");
        assert!(own_link_repair_eligible(Some("desktop"), true, link, link));
        assert!(!own_link_repair_eligible(
            Some("desktop"),
            true,
            foreign,
            link
        ));
        assert!(!own_link_repair_eligible(
            Some("desktop"),
            false,
            link,
            link
        ));
        assert!(!own_link_repair_eligible(Some("cli"), true, link, link));
        assert!(!own_link_repair_eligible(None, true, link, link));
        assert!(!own_link_repair_eligible(
            Some("desktop"),
            true,
            link,
            foreign
        ));
    }

    #[test]
    fn own_link_repair_sequence_restores_after_bootout_even_when_stop_settle_fails() {
        use std::cell::RefCell;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let run = |stop: Result<OwnLinkStopOutcome, OwnLinkStopFailure<String>>,
                   replace: Result<(), String>,
                   bootstrap: Result<(), String>,
                   restore: Result<(), String>| {
            let calls = RefCell::new(Vec::new());
            let result = runtime.block_on(run_own_link_repair_sequence(
                async {
                    calls.borrow_mut().push("stop");
                    stop
                },
                async {
                    calls.borrow_mut().push("replace");
                    replace
                },
                async {
                    calls.borrow_mut().push("bootstrap");
                    bootstrap
                },
                async {
                    calls.borrow_mut().push("restore");
                    restore
                },
            ));
            (result, calls.into_inner())
        };
        assert_eq!(
            run(Ok(OwnLinkStopOutcome::Stopped), Ok(()), Ok(()), Ok(())),
            (
                OwnLinkRepairOutcome::Repaired,
                vec!["stop", "replace", "bootstrap"]
            )
        );
        assert_eq!(
            run(
                Ok(OwnLinkStopOutcome::Skipped),
                Err("replace-failed".into()),
                Ok(()),
                Ok(())
            ),
            (
                OwnLinkRepairOutcome::FailedAfterMutation {
                    forward: "replace-failed".into(),
                    restore: None,
                },
                vec!["stop", "replace", "restore"]
            )
        );
        assert_eq!(
            run(
                Ok(OwnLinkStopOutcome::Stopped),
                Ok(()),
                Err("bootstrap-failed".into()),
                Ok(())
            ),
            (
                OwnLinkRepairOutcome::FailedAfterMutation {
                    forward: "bootstrap-failed".into(),
                    restore: None,
                },
                vec!["stop", "replace", "bootstrap", "restore"]
            )
        );
        // Bootout succeeded; settle failed → must restore.
        assert_eq!(
            run(
                Err(OwnLinkStopFailure {
                    bootout_issued: true,
                    error: "settle-failed".into(),
                }),
                Ok(()),
                Ok(()),
                Ok(())
            ),
            (
                OwnLinkRepairOutcome::FailedAfterMutation {
                    forward: "settle-failed".into(),
                    restore: None,
                },
                vec!["stop", "restore"]
            )
        );
        // Refusal before bootout → no restore, not a mutating attempt.
        assert_eq!(
            run(
                Err(OwnLinkStopFailure {
                    bootout_issued: false,
                    error: "identity".into(),
                }),
                Ok(()),
                Ok(()),
                Ok(())
            ),
            (
                OwnLinkRepairOutcome::RefusedBeforeMutation("identity".into()),
                vec!["stop"]
            )
        );
        // Restore failure after bootout keeps both forward and restore errors.
        assert_eq!(
            run(
                Err(OwnLinkStopFailure {
                    bootout_issued: true,
                    error: "settle-failed".into(),
                }),
                Ok(()),
                Ok(()),
                Err("restore-failed".into())
            ),
            (
                OwnLinkRepairOutcome::FailedAfterMutation {
                    forward: "settle-failed".into(),
                    restore: Some("restore-failed".into()),
                },
                vec!["stop", "restore"]
            )
        );
    }
    #[test]
    fn control_ack_binds_exact_command_and_effect() {
        let binding = super::super::wire::Binding {
            schema: 1,
            command_id: "command".into(),
            installation_id: "installation".into(),
            transaction_id: Some("transaction".into()),
            revision: 4,
            nonce: "b".repeat(64),
        };
        let ack = ControlAck {
            schema: 1,
            kind: "ack".into(),
            action: "suppress-lifecycle".into(),
            binding: binding.clone(),
        };
        assert!(ack.matches(&binding, "suppress-lifecycle"));
        assert!(!ack.matches(&binding, "shutdown-service"));
        let mut changed = binding.clone();
        changed.nonce = "c".repeat(64);
        assert!(!ack.matches(&changed, "suppress-lifecycle"));
    }
    #[test]
    fn launch_ticket_and_navigation_reject_unbound_capabilities() {
        let mut wrong = ticket();
        wrong.launch_id = "b".repeat(64);
        assert!(wrong.validate().is_err());
        let mut state = NavigationState::default();
        assert!(state
            .begin_navigation("http://127.0.0.1:7433@evil.invalid")
            .is_err());
    }
    #[test]
    fn stale_document_or_forged_service_cannot_acknowledge_launch() {
        let mut state = NavigationState::with_ticket(Some(ticket())).unwrap();
        let old = state.begin_navigation("http://127.0.0.1:7433").unwrap();
        let current = state.begin_navigation("http://127.0.0.1:7433").unwrap();
        assert!(state
            .document_ready(
                "http://127.0.0.1:7433",
                &old,
                &process(1),
                &process(2),
                "session",
                "1.0.0",
                "1.0.0",
                3,
                true
            )
            .is_err());
        assert!(state
            .document_ready(
                "http://127.0.0.1:7433",
                &current,
                &process(1),
                &process(3),
                "session",
                "1.0.0",
                "1.0.0",
                3,
                true
            )
            .is_err());
        assert!(state
            .document_ready(
                "http://127.0.0.1:7433",
                &current,
                &process(1),
                &process(2),
                "session",
                "1.0.0",
                "1.0.0",
                3,
                false
            )
            .is_err());
        assert!(state
            .document_ready(
                "http://127.0.0.1:7433",
                &current,
                &process(1),
                &process(2),
                "session",
                "1.0.0",
                "1.0.0",
                3,
                true
            )
            .unwrap()
            .is_some());
        assert!(state
            .document_ready(
                "http://127.0.0.1:7433",
                &current,
                &process(1),
                &process(2),
                "session",
                "1.0.0",
                "1.0.0",
                3,
                true
            )
            .is_err());
    }
    #[test]
    #[cfg(target_os = "macos")]
    fn buffered_launch_ticket_needs_live_sender_for_peer_authentication() {
        let (mut sender, mut receiver) = UnixStream::pair().unwrap();
        send_launch_ticket(&mut sender, &ticket()).unwrap();
        let token = peer_token(&receiver).unwrap();
        assert_eq!(
            u32::from_ne_bytes(token[20..24].try_into().unwrap()),
            std::process::id()
        );
        assert_eq!(read_frame::<LaunchTicket>(&mut receiver).unwrap(), ticket());
        send_launch_ticket(&mut sender, &ticket()).unwrap();
        drop(sender);
        assert!(peer_token(&receiver).is_err());
        // Buffered bytes alone cannot authenticate the sender after close.
        assert_eq!(read_frame::<LaunchTicket>(&mut receiver).unwrap(), ticket());
    }
    #[test]
    fn ticket_framing_is_bounded_and_maintenance_is_explicit() {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        send_launch_ticket(&mut a, &ticket()).unwrap();
        assert_eq!(read_frame::<LaunchTicket>(&mut b).unwrap(), ticket());
        a.write_all(&u32::MAX.to_be_bytes()).unwrap();
        assert!(read_frame::<LaunchTicket>(&mut b).is_err());
        assert!(!NavigationState::default().maintenance_active());
        assert!(NavigationState::with_ticket(Some(ticket()))
            .unwrap()
            .maintenance_active());
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransactionContext {
    pub reservation_id: String,
    pub journal_sha256: Option<String>,
    pub authorized: bool,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HelperContext {
    pub schema: u32,
    pub binding: super::wire::Binding,
    pub target: super::wire::Installation,
    pub native_session_id: String,
    pub desktop: ProcessIdentity,
    pub service: ProcessIdentity,
    pub service_version: String,
    pub service_executable: String,
    pub protocol: u64,
    pub admission_protocol: u64,
    pub state_compatible: bool,
    pub transaction: Option<TransactionContext>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceChallenge {
    pub schema: u32,
    pub kind: String,
    pub nonce: String,
    pub service: ProcessIdentity,
    pub version: String,
    pub port: u16,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ControlSession {
    pub schema: u32,
    pub kind: String,
    pub nonce: String,
    pub session_id: String,
    pub client_id: String,
    pub service_version: String,
    pub installation: Option<super::wire::Installation>,
}
/// App protocol frames for native socket (feature = "native-socket")
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppOpRequest {
    pub schema: u32,
    pub kind: String, // "op"
    pub session_id: String,
    pub sequence: u64,
    pub op: String,
    pub params: serde_json::Value,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppOpResult {
    pub schema: u32,
    pub kind: String, // "op-result"
    pub sequence: u64,
    pub result: serde_json::Value,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppSnapshotRequest {
    pub schema: u32,
    pub kind: String, // "snapshot"
    pub session_id: String,
    pub sequence: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppSnapshotResponse {
    pub schema: u32,
    pub kind: String, // "snapshot"
    pub sequence: u64,
    pub snapshot: serde_json::Value,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppSubscribeEventsRequest {
    pub schema: u32,
    pub kind: String, // "subscribe-events"
    pub session_id: String,
    pub sequence: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppSubscribedResponse {
    pub schema: u32,
    pub kind: String, // "subscribed"
    pub sequence: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppHeartbeatRequest {
    pub schema: u32,
    pub kind: String, // "heartbeat"
    pub session_id: String,
    pub sequence: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppAliveResponse {
    pub schema: u32,
    pub kind: String, // "alive"
    pub sequence: u64,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppEventFrame {
    pub schema: u32,
    pub kind: String, // "event"
    pub event: String,
    pub data: serde_json::Value,
    pub id: u64,
}
/// Canonical executable is independently obtained from the verified registration,
/// never chosen by a wire peer or inferred from the port/health response.
pub struct ServiceEndpoint<'a> {
    pub home: &'a Path,
    pub port: u16,
    pub process: &'a ProcessIdentity,
    pub executable: &'a Path,
}
fn authenticate_service(
    endpoint: &ServiceEndpoint<'_>,
    trust: &ReleaseTrust,
    role: &str,
    ticket: Option<&LaunchTicket>,
    until: Option<std::time::Instant>,
) -> Result<(UnixStream, ControlSession), OtaError> {
    if role != "helper" {
        return authenticate_service_adoption_until(endpoint, trust, role, ticket, None, until);
    }
    let retry_until = until.unwrap_or_else(|| std::time::Instant::now() + HANDSHAKE_RETRY);
    let (stream, session) = retry_helper_handshake(retry_until, HANDSHAKE_ATTEMPT, |attempt_until| {
        authenticate_service_adoption_until(endpoint, trust, role, ticket, None, Some(attempt_until))
    })?;
    restore_helper_request_timeout(&stream, until)?;
    Ok((stream, session))
}
fn restore_helper_request_timeout(stream: &UnixStream, until: Option<std::time::Instant>) -> Result<(), OtaError> {
    let budget = match until { Some(until) => deadline::remaining(until)?, None => HANDSHAKE_RETRY };
    stream.set_read_timeout(Some(budget)).map_err(|_| OtaError::Io)?;
    stream.set_write_timeout(Some(budget)).map_err(|_| OtaError::Io)
}
const HANDSHAKE_RETRY: std::time::Duration = std::time::Duration::from_secs(10);
const HANDSHAKE_ATTEMPT: std::time::Duration = std::time::Duration::from_secs(1);
fn retry_helper_handshake<T>(
    deadline: std::time::Instant,
    attempt_budget: std::time::Duration,
    mut attempt: impl FnMut(std::time::Instant) -> Result<T, OtaError>,
) -> Result<T, OtaError> {
    retry_handshake(deadline, |pause| std::thread::sleep(pause.min(std::time::Duration::from_millis(50))), || {
        let remaining = deadline::remaining(deadline)?;
        attempt(std::time::Instant::now() + remaining.min(attempt_budget)).map_err(|error| {
            if error == OtaError::Timeout { OtaError::Io } else { error }
        })
    })
}
/// The service refuses a hello while it cannot account for every pacer process,
/// such as the desktop's short-lived sign-in CLI. That refusal precedes any
/// request frame, so a bounded retry never repeats an effect; a lasting refusal
/// still fails once the deadline passes.
fn retry_handshake<T>(
    deadline: std::time::Instant,
    pause: impl Fn(std::time::Duration),
    mut attempt: impl FnMut() -> Result<T, OtaError>,
) -> Result<T, OtaError> {
    loop {
        deadline::remaining(deadline)?;
        let result = attempt();
        deadline::remaining(deadline)?;
        match result {
            // Hello refusals arrive as a closed registered frame; retry while the
            // service may still be accounting for short-lived CLI processes.
            Err(OtaError::Io | OtaError::Unavailable | OtaError::HandshakeClosed) => {
                pause(deadline::remaining(deadline)?.min(super::OBSERVATION_INTERVAL))
            }
            other => return other,
        }
    }
}
fn authenticate_service_adoption(
    endpoint: &ServiceEndpoint<'_>,
    trust: &ReleaseTrust,
    role: &str,
    ticket: Option<&LaunchTicket>,
    adoption: Option<&AdoptionReconnectPlan>,
) -> Result<(UnixStream, ControlSession), OtaError> {
    authenticate_service_adoption_until(endpoint, trust, role, ticket, adoption, None)
}
fn authenticate_service_adoption_until(
    endpoint: &ServiceEndpoint<'_>,
    trust: &ReleaseTrust,
    role: &str,
    ticket: Option<&LaunchTicket>,
    adoption: Option<&AdoptionReconnectPlan>,
    until: Option<std::time::Instant>,
) -> Result<(UnixStream, ControlSession), OtaError> {
    if let Some(until) = until {
        deadline::remaining(until)?;
    }
    if ticket.is_some() && adoption.is_some() {
        return Err(OtaError::Identity);
    }
    let mut stream = UnixStream::connect(socket_path(endpoint.home, endpoint.port, unsafe {
        libc::getuid()
    })?)
    .map_err(|_| OtaError::Unavailable)?;
    stream
        .set_read_timeout(Some(match until {
            Some(until) => deadline::remaining(until)?,
            None => std::time::Duration::from_secs(10),
        }))
        .map_err(|_| OtaError::Io)?;
    stream
        .set_write_timeout(Some(match until {
            Some(until) => deadline::remaining(until)?,
            None => std::time::Duration::from_secs(10),
        }))
        .map_err(|_| OtaError::Io)?;
    let peer = trust.verify_peer(endpoint.process, CodeRole::Cli, &peer_token(&stream)?)?;
    if peer
        .details()
        .executable
        .canonicalize()
        .map_err(|_| OtaError::Identity)?
        != endpoint
            .executable
            .canonicalize()
            .map_err(|_| OtaError::Identity)?
    {
        return Err(OtaError::Identity);
    }
    let challenge: ServiceChallenge = read_frame_until(&mut stream, until)?;
    if challenge.schema != 1
        || challenge.kind != "challenge"
        || !valid_nonce(&challenge.nonce)
        || challenge.service != *endpoint.process
        || challenge.port != endpoint.port
    {
        return Err(OtaError::Identity);
    }
    let nonce = random_nonce()?;
    let mut hello = serde_json::json!({"schema":1,"kind":"hello","nonce":nonce,"challenge":challenge.nonce,"version":env!("CARGO_PKG_VERSION"),"role":role});
    if let Some(ticket) = ticket {
        ticket.validate()?;
        if ticket.service != *endpoint.process {
            return Err(OtaError::Identity);
        }
        hello["ticket"] = serde_json::to_value(ticket).map_err(|_| OtaError::Invalid)?;
    }
    if let Some(plan) = adoption {
        plan.validate()?;
        hello["adoption"] = serde_json::to_value(plan).map_err(|_| OtaError::Invalid)?;
    }
    write_frame_until(&mut stream, &hello, until)?;
    let session: ControlSession = read_registered_frame_until(&mut stream, until)?;
    if session.schema != 1
        || session.kind != "registered"
        || session.nonce != nonce
        || !identifier(&session.session_id)
        || !identifier(&session.client_id)
    {
        return Err(OtaError::Identity);
    }
    if let Some(until) = until {
        deadline::remaining(until)?;
    }
    Ok((stream, session))
}
/// An authenticated helper channel to a service, with no request sent. The
/// takeover helper holds it as proof of the bundled service's native endpoint.
pub fn authenticate_helper(
    endpoint: &ServiceEndpoint<'_>,
    trust: &ReleaseTrust,
) -> Result<UnixStream, OtaError> {
    authenticate_helper_until(endpoint, trust, None)
}
pub fn authenticate_helper_until(
    endpoint: &ServiceEndpoint<'_>,
    trust: &ReleaseTrust,
    until: Option<std::time::Instant>,
) -> Result<UnixStream, OtaError> {
    authenticate_service(endpoint, trust, "helper", None, until).map(|(stream, _)| stream)
}
/// Whether the service still holds an authenticated channel open.
pub fn channel_open(stream: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut byte = 0u8;
    let read = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            (&mut byte as *mut u8).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    read > 0 || read < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock
}
/// A helper's stdin target is descriptive only; this authenticated context is the
/// service's independently observed authority. Recovery returns recorded context.
pub fn helper_session(
    endpoint: &ServiceEndpoint<'_>,
    binding: &super::wire::Binding,
    trust: &ReleaseTrust,
) -> Result<HelperContext, OtaError> {
    let (mut stream, session) = authenticate_service(endpoint, trust, "helper", None, None)?;
    write_frame(
        &mut stream,
        &serde_json::json!({"schema":1,"kind":"helper-context","sessionId":session.session_id,"sequence":1,"binding":binding}),
    )?;
    let context: HelperContext = read_frame(&mut stream)?;
    if context.schema != 1
        || context.binding != *binding
        || context.target.id != binding.installation_id
        || context.service != *endpoint.process
        || context.protocol != 3
        || context.admission_protocol != 1
        || !context.state_compatible
    {
        return Err(OtaError::Identity);
    }
    Ok(context)
}
pub fn query_readiness(
    endpoint: &ServiceEndpoint<'_>,
    expected: &ExpectedReadiness,
    trust: &ReleaseTrust,
) -> Result<ReadinessObservation, OtaError> {
    let (mut stream, session) = authenticate_service(endpoint, trust, "helper", None, None)?;
    if expected.service != *endpoint.process {
        return Err(OtaError::Identity);
    }
    write_frame(
        &mut stream,
        &serde_json::json!({"schema":1,"kind":"query-readiness","sessionId":session.session_id,"sequence":1,"installationId":expected.installation_id,"transactionId":expected.transaction_id}),
    )?;
    let result: Option<ReadinessProof> = read_frame(&mut stream)?;
    Ok(result.map_or(ReadinessObservation::Pending, |proof| {
        match_readiness(expected, proof)
    }))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ControlAck {
    pub schema: u32,
    pub kind: String,
    pub action: String,
    pub binding: super::wire::Binding,
}
impl ControlAck {
    fn matches(&self, binding: &super::wire::Binding, action: &str) -> bool {
        self.schema == 1 && self.kind == "ack" && self.action == action && self.binding == *binding
    }
}
fn request_effect(
    endpoint: &ServiceEndpoint<'_>,
    binding: &super::wire::Binding,
    trust: &ReleaseTrust,
    kind: &str,
    expected: Option<&ProcessIdentity>,
) -> Result<(), OtaError> {
    let (mut stream, session) = authenticate_service(endpoint, trust, "helper", None, None)?;
    write_frame(
        &mut stream,
        &serde_json::json!({"schema":1,"kind":kind,"sessionId":session.session_id,"sequence":1,"binding":binding,"expected":expected}),
    )?;
    let ack: ControlAck = read_frame(&mut stream)?;
    if !ack.matches(binding, kind) {
        return Err(OtaError::Identity);
    }
    Ok(())
}
pub fn suppress_lifecycle(
    endpoint: &ServiceEndpoint<'_>,
    binding: &super::wire::Binding,
    trust: &ReleaseTrust,
) -> Result<(), OtaError> {
    request_effect(endpoint, binding, trust, "suppress-lifecycle", None)
}
pub fn request_service_shutdown(
    endpoint: &ServiceEndpoint<'_>,
    binding: &super::wire::Binding,
    expected: &ProcessIdentity,
    trust: &ReleaseTrust,
) -> Result<(), OtaError> {
    if expected != endpoint.process {
        return Err(OtaError::Identity);
    }
    request_effect(endpoint, binding, trust, "shutdown-service", Some(expected))
}
pub fn request_desktop_shutdown(
    endpoint: &ServiceEndpoint<'_>,
    binding: &super::wire::Binding,
    expected: &ProcessIdentity,
    trust: &ReleaseTrust,
) -> Result<(), OtaError> {
    request_effect(endpoint, binding, trust, "shutdown-desktop", Some(expected))
}
pub fn release_reservation(
    endpoint: &ServiceEndpoint<'_>,
    binding: &super::wire::Binding,
    trust: &ReleaseTrust,
) -> Result<(), OtaError> {
    request_effect(endpoint, binding, trust, "release-reservation", None)
}
pub fn maintenance_context(
    endpoint: &ServiceEndpoint<'_>,
    binding: &super::wire::Binding,
    trust: &ReleaseTrust,
) -> Result<HelperContext, OtaError> {
    helper_session(endpoint, binding, trust)
}
pub fn observe_launch(
    endpoint: &ServiceEndpoint<'_>,
    binding: &super::wire::Binding,
    launch_id: &str,
    trust: &ReleaseTrust,
) -> Result<Option<super::LaunchEvidence>, OtaError> {
    if !valid_nonce(launch_id) {
        return Err(OtaError::Invalid);
    }
    let (mut stream, session) = authenticate_service(endpoint, trust, "helper", None, None)?;
    write_frame(
        &mut stream,
        &serde_json::json!({"schema":1,"kind":"observe-launch","sessionId":session.session_id,"sequence":1,"binding":binding,"launchId":launch_id}),
    )?;
    let observed: Option<super::LaunchEvidence> = read_frame(&mut stream)?;
    if observed
        .as_ref()
        .is_some_and(|launch| launch.launch_id != launch_id)
    {
        return Err(OtaError::Identity);
    }
    Ok(observed)
}

pub fn parse_registration(
    bytes: &[u8],
    user_home: &Path,
    home: &Path,
    port: u16,
    label: &str,
) -> Result<Vec<String>, OtaError> {
    let value = plist::Value::from_reader_xml(bytes).map_err(|_| OtaError::Identity)?;
    let data = value.as_dictionary().ok_or(OtaError::Identity)?;
    let allowed = [
        "Label",
        "ProgramArguments",
        "EnvironmentVariables",
        "RunAtLoad",
        "KeepAlive",
        "ThrottleInterval",
        "ProcessType",
        "StandardOutPath",
        "StandardErrorPath",
        "AssociatedBundleIdentifiers",
    ];
    if data.keys().any(|key| !allowed.contains(&key.as_str()))
        || data.get("Label").and_then(plist::Value::as_string) != Some(label)
    {
        return Err(OtaError::Identity);
    }
    if let Some(associated) = data.get("AssociatedBundleIdentifiers") {
        let ok = associated.as_array().is_some_and(|items| {
            items.len() == 1 && items[0].as_string() == Some(super::trust::APP_ID)
        });
        if !ok {
            return Err(OtaError::Identity);
        }
    }
    let argv = data
        .get("ProgramArguments")
        .and_then(plist::Value::as_array)
        .ok_or(OtaError::Identity)?
        .iter()
        .map(|v| v.as_string().map(str::to_owned).ok_or(OtaError::Identity))
        .collect::<Result<Vec<_>, _>>()?;
    if !matches!(argv.len(), 2 | 4)
        || argv[1] != "serve"
        || !Path::new(&argv[0]).is_absolute()
        || argv.len() == 4 && (argv[2] != "--port" || argv[3] != port.to_string())
    {
        return Err(OtaError::Identity);
    }
    let env = data
        .get("EnvironmentVariables")
        .and_then(plist::Value::as_dictionary)
        .ok_or(OtaError::Identity)?;
    if env
        .keys()
        .any(|key| !["HOME", "PATH", "PACER_HOME", "PACER_PORT"].contains(&key.as_str()))
        || env.get("HOME").and_then(plist::Value::as_string) != user_home.to_str()
        || env.get("PACER_HOME").and_then(plist::Value::as_string) != home.to_str()
        || env
            .get("PACER_PORT")
            .and_then(plist::Value::as_string)
            .unwrap_or("4317")
            != port.to_string()
    {
        return Err(OtaError::Identity);
    }
    Ok(argv)
}
pub struct RegisteredService {
    pub home: PathBuf,
    pub port: u16,
    pub process: ProcessIdentity,
    pub executable: PathBuf,
}
impl RegisteredService {
    pub fn endpoint(&self) -> ServiceEndpoint<'_> {
        ServiceEndpoint {
            home: &self.home,
            port: self.port,
            process: &self.process,
            executable: &self.executable,
        }
    }
}
/// Registration and loaded job are read independently of public HTTP PID claims.
pub fn inspect_registered_service(
    user_home: &Path,
    home: &Path,
    port: u16,
    trust: &ReleaseTrust,
) -> Result<RegisteredService, OtaError> {
    let observed = observe_service_registration(user_home, home, port, trust)?;
    trust.verify_process(&observed.process, CodeRole::Cli)?;
    trust.verify_static(&observed.executable, CodeRole::Cli)?;
    Ok(RegisteredService {
        home: observed.home,
        port: observed.port,
        process: observed.process,
        executable: observed.executable,
    })
}

/// Read-only native ownership observations. These are not a verified endpoint or OTA authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedServiceRegistration {
    pub home: std::path::PathBuf,
    pub port: u16,
    pub process: ProcessIdentity,
    pub executable: std::path::PathBuf,
    pub registration: Vec<u8>,
    pub label: String,
}

fn service_registration_path(user_home: &Path, label: &str, fixture_root: Option<&Path>) -> PathBuf {
    let directory = fixture_root.map(Path::to_path_buf)
        .unwrap_or_else(|| user_home.join("Library/LaunchAgents"));
    directory.join(format!("{label}.plist"))
}

pub fn observe_service_registration(
    user_home: &Path,
    home: &Path,
    port: u16,
    trust: &ReleaseTrust,
) -> Result<ObservedServiceRegistration, OtaError> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let home = home.canonicalize().map_err(|_| OtaError::Identity)?;
    let user_home = user_home.canonicalize().map_err(|_| OtaError::Identity)?;
    let label = if let Some(policy) = trust.fixture_policy() {
        policy.validate_live().map_err(|_| OtaError::Identity)?;
        if home != policy.home || user_home != policy.home || port != policy.port {
            return Err(OtaError::Identity);
        }
        policy.service_label.as_str()
    } else {
        "com.pacer.serve"
    };
    let fixture_registration_dir = trust.fixture_policy().map(|policy| policy.root.join("registrations"));
    let path = service_registration_path(&user_home, label, fixture_registration_dir.as_deref());
    if path.canonicalize().map_err(|_| OtaError::Identity)? != path {
        return Err(OtaError::Identity);
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|_| OtaError::Identity)?;
    let metadata = file.metadata().map_err(|_| OtaError::Identity)?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::getuid() }
        || metadata.mode() & 0o022 != 0
        || metadata.len() > 65536
    {
        return Err(OtaError::Identity);
    }
    let mut bytes = Vec::new();
    file.take(65537)
        .read_to_end(&mut bytes)
        .map_err(|_| OtaError::Io)?;
    if bytes.len() > 65536 {
        return Err(OtaError::Invalid);
    }
    let argv = parse_registration(&bytes, &user_home, &home, port, label)?;
    let definition = super::platform::JobDefinition::from_plist(&bytes)?;
    let loaded = super::platform::copy_user_job(label)?.ok_or(OtaError::Identity)?;
    let pid = definition
        .match_loaded(&loaded)?
        .pid
        .ok_or(OtaError::Identity)?;
    let details = native::process_details(pid)
        .map_err(|_| OtaError::Identity)?
        .ok_or(OtaError::Identity)?;
    let executable = PathBuf::from(&argv[0])
        .canonicalize()
        .map_err(|_| OtaError::Identity)?;
    if details
        .executable
        .canonicalize()
        .map_err(|_| OtaError::Identity)?
        != executable
    {
        return Err(OtaError::Identity);
    }
    Ok(ObservedServiceRegistration {
        home,
        port,
        process: details.identity,
        executable,
        registration: bytes,
        label: label.to_owned(),
    })
}

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DesktopEffect {
    schema: u32,
    kind: String,
    effect_id: String,
    binding: super::wire::Binding,
}
struct Writer {
    stream: UnixStream,
    sequence: u64,
    pending: std::collections::BTreeMap<u64, String>,
}
/// A persistent fresh connection owns native liveness. Public heartbeat is unrelated.
pub struct NativeConnection {
    pub session: ControlSession,
    pub service: ProcessIdentity,
    writer: Mutex<Writer>,
    alive: AtomicBool,
    maintenance: AtomicBool,
    transaction: Mutex<Option<String>>,
    adoption: Mutex<Option<AdoptionReconnectPlan>>,
}
impl NativeConnection {
    pub fn connect(
        endpoint: &ServiceEndpoint<'_>,
        trust: &ReleaseTrust,
        ticket: Option<&LaunchTicket>,
        effect: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Result<Arc<Self>, OtaError> {
        Self::connect_adoption(endpoint, trust, ticket, None, effect)
    }
    pub fn connect_adoption(
        endpoint: &ServiceEndpoint<'_>,
        trust: &ReleaseTrust,
        ticket: Option<&LaunchTicket>,
        adoption: Option<&AdoptionReconnectPlan>,
        effect: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Result<Arc<Self>, OtaError> {
        let (mut stream, session) =
            authenticate_service_adoption(endpoint, trust, "desktop", ticket, adoption)?;
        if let Some(plan) = adoption {
            let branch = plan
                .branches()
                .find(|p| {
                    Path::new(&p.executable) == endpoint.executable
                        && p.version == session.service_version
                })
                .ok_or(OtaError::Identity)?;
            if session.session_id != branch.launch_id
                || session.installation.as_ref().map(|i| &i.id) != Some(&branch.installation_id)
            {
                return Err(OtaError::Identity);
            }
        }
        if session.installation.is_none() {
            return Err(OtaError::Identity);
        }
        let writer = stream.try_clone().map_err(|_| OtaError::Io)?;
        let connection = Arc::new(Self {
            session,
            service: endpoint.process.clone(),
            writer: Mutex::new(Writer {
                stream: writer,
                sequence: 0,
                pending: Default::default(),
            }),
            alive: AtomicBool::new(true),
            maintenance: AtomicBool::new(ticket.is_some() || adoption.is_some()),
            transaction: Mutex::new(
                ticket
                    .map(|t| t.transaction_id.clone())
                    .or_else(|| adoption.map(|p| p.transaction_id.clone())),
            ),
            adoption: Mutex::new(adoption.cloned()),
        });
        let reader = connection.clone();
        #[cfg(feature = "ota-fixture")]
        let fixture_trust = trust.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<(), OtaError> {
                let mut exit_receipt: Option<(String, &str)> = None;
                loop {
                    let value: serde_json::Value = read_frame(&mut stream)?;
                    match value.get("kind").and_then(serde_json::Value::as_str) {
                        Some("effect-accepted") => {
                            verify_shutdown_receipt(
                                &value,
                                exit_receipt.as_ref().map(|(id, _)| id.as_str()),
                            )?;
                            effect(exit_receipt.as_ref().unwrap().1);
                            return Ok(());
                        }
                        Some("alive" | "ready" | "op-result" | "snapshot" | "subscribed") => {
                            let sequence = value
                                .get("sequence")
                                .and_then(serde_json::Value::as_u64)
                                .ok_or(OtaError::Invalid)?;
                            let expected = reader
                                .writer
                                .lock()
                                .map_err(|_| OtaError::Invalid)?
                                .pending
                                .remove(&sequence)
                                .ok_or(OtaError::Invalid)?;
                            if value.get("schema").and_then(serde_json::Value::as_u64) != Some(1)
                                || value["kind"] != expected
                            {
                                return Err(OtaError::Identity);
                            }
                        }
                        Some("event") => {
                            // Event frames are delivered via read_app_frame; ignore here.
                        }
                        Some("adoption-reconnect") => {
                            #[derive(Deserialize)]
                            #[serde(rename_all = "camelCase", deny_unknown_fields)]
                            struct ReconnectEffect {
                                schema: u32,
                                kind: String,
                                effect_id: String,
                                plan: AdoptionReconnectPlan,
                            }
                            let command: ReconnectEffect =
                                serde_json::from_value(value).map_err(|_| OtaError::Invalid)?;
                            command.plan.validate()?;
                            let own = native::process_details(std::process::id())
                                .map_err(|_| OtaError::Identity)?
                                .ok_or(OtaError::Identity)?;
                            if command.schema != 1
                                || command.kind != "adoption-reconnect"
                                || !identifier(&command.effect_id)
                                || command.plan.desktop != own.identity
                                || command.plan.native_session_id != reader.session.session_id
                                || reader.session.installation.as_ref().map(|i| &i.id)
                                    != Some(&command.plan.installation_id)
                            {
                                return Err(OtaError::Identity);
                            }
                            let mut saved =
                                reader.adoption.lock().map_err(|_| OtaError::Invalid)?;
                            if saved.as_ref().is_some_and(|old| old != &command.plan) {
                                return Err(OtaError::Identity);
                            }
                            *reader.transaction.lock().map_err(|_| OtaError::Invalid)? =
                                Some(command.plan.transaction_id.clone());
                            let reconnect_now = command.plan.recovery;
                            *saved = Some(command.plan);
                            reader.maintenance.store(true, Ordering::SeqCst);
                            effect("maintenance");
                            if reconnect_now
                                && exit_receipt
                                    .replace((command.effect_id.clone(), "adoption-reconnect"))
                                    .is_some()
                            {
                                return Err(OtaError::Invalid);
                            }
                            reader.send(
                                "effect-ack",
                                serde_json::json!({"effectId":command.effect_id}),
                                None,
                            )?;
                        }
                        #[cfg(feature = "ota-fixture")]
                        Some("fixture-shutdown") => {
                            #[derive(Deserialize)]
                            #[serde(rename_all = "camelCase", deny_unknown_fields)]
                            struct FixtureShutdown {
                                schema: u32,
                                kind: String,
                                effect_id: String,
                            }
                            let command: FixtureShutdown =
                                serde_json::from_value(value).map_err(|_| OtaError::Invalid)?;
                            let policy = fixture_trust
                                .fixture_policy()
                                .ok_or(OtaError::Unavailable)?;
                            policy.validate_live().map_err(|_| OtaError::Identity)?;
                            let own = native::process_details(std::process::id())
                                .map_err(|_| OtaError::Identity)?
                                .ok_or(OtaError::Identity)?;
                            fixture_trust.verify_process(&own.identity, CodeRole::Desktop)?;
                            if command.schema != 1
                                || command.kind != "fixture-shutdown"
                                || !identifier(&command.effect_id)
                                || own.executable != policy.current_app.join("Contents/MacOS/pacer")
                            {
                                return Err(OtaError::Identity);
                            }
                            reader.maintenance.store(true, Ordering::SeqCst);
                            effect("maintenance");
                            if exit_receipt
                                .replace((command.effect_id.clone(), "shutdown"))
                                .is_some()
                            {
                                return Err(OtaError::Invalid);
                            }
                            reader.send(
                                "effect-ack",
                                serde_json::json!({"effectId":command.effect_id}),
                                None,
                            )?;
                            // Remain alive until the service confirms it consumed
                            // the ACK; EOF cannot overtake peer verification.
                        }
                        Some("maintenance" | "shutdown" | "resume") => {
                            let command: DesktopEffect =
                                serde_json::from_value(value).map_err(|_| OtaError::Invalid)?;
                            if command.schema != 1
                                || !identifier(&command.effect_id)
                                || command.binding.installation_id
                                    != reader
                                        .session
                                        .installation
                                        .as_ref()
                                        .ok_or(OtaError::Identity)?
                                        .id
                                || command.binding.transaction_id.is_none()
                            {
                                return Err(OtaError::Identity);
                            }
                            let mut transaction =
                                reader.transaction.lock().map_err(|_| OtaError::Invalid)?;
                            if command.kind == "maintenance" {
                                if transaction.as_ref().is_some_and(|tx| {
                                    Some(tx) != command.binding.transaction_id.as_ref()
                                }) {
                                    return Err(OtaError::Identity);
                                }
                                *transaction = command.binding.transaction_id.clone();
                                reader.maintenance.store(true, Ordering::SeqCst);
                                effect("maintenance");
                            } else if *transaction != command.binding.transaction_id
                                || !reader.maintenance.load(Ordering::SeqCst)
                            {
                                return Err(OtaError::Identity);
                            }
                            if command.kind == "shutdown"
                                && exit_receipt
                                    .replace((command.effect_id.clone(), "shutdown"))
                                    .is_some()
                            {
                                return Err(OtaError::Invalid);
                            }
                            reader.send(
                                "effect-ack",
                                serde_json::json!({"effectId":command.effect_id}),
                                None,
                            )?;
                            if command.kind == "resume" {
                                reader.maintenance.store(false, Ordering::SeqCst);
                                *transaction = None;
                                reader
                                    .adoption
                                    .lock()
                                    .map_err(|_| OtaError::Invalid)?
                                    .take();
                                effect("resume");
                            }
                        }
                        _ => return Err(OtaError::Invalid),
                    }
                }
            })();
            let _ = result;
            reader.close();
        });
        let heartbeat = connection.clone();
        std::thread::spawn(move || {
            while heartbeat.alive() {
                std::thread::sleep(std::time::Duration::from_secs(5));
                if heartbeat.alive()
                    && heartbeat
                        .send("heartbeat", serde_json::json!({}), Some("alive"))
                        .is_err()
                {
                    heartbeat.close();
                }
            }
        });
        Ok(connection)
    }
    fn send(
        &self,
        kind: &str,
        fields: serde_json::Value,
        ack: Option<&str>,
    ) -> Result<(), OtaError> {
        if !self.alive() {
            return Err(OtaError::Unavailable);
        }
        let mut writer = self.writer.lock().map_err(|_| OtaError::Invalid)?;
        writer.sequence = writer.sequence.checked_add(1).ok_or(OtaError::Invalid)?;
        let sequence = writer.sequence;
        let mut value = serde_json::json!({"schema":1,"kind":kind,"sessionId":self.session.session_id,"sequence":sequence});
        value
            .as_object_mut()
            .ok_or(OtaError::Invalid)?
            .extend(fields.as_object().ok_or(OtaError::Invalid)?.clone());
        if let Some(ack) = ack {
            if writer.pending.len() >= 8 {
                return Err(OtaError::Invalid);
            }
            writer.pending.insert(sequence, ack.into());
        }
        write_frame(&mut writer.stream, &value)
    }
    pub fn reconnect_plan(&self) -> Option<AdoptionReconnectPlan> {
        self.adoption.lock().ok().and_then(|p| p.clone())
    }
    pub fn document_ready(&self, proof: Option<ReadinessProof>) -> Result<(), OtaError> {
        let mut fields = serde_json::json!({"validStateRead":true,"protocol":3,"serviceVersion":self.session.service_version,"proof":proof});
        if let Some(plan) = self
            .reconnect_plan()
            .filter(|p| p.native_session_id != self.session.session_id)
        {
            let branch = plan
                .branches()
                .find(|p| p.launch_id == self.session.session_id)
                .ok_or(OtaError::Identity)?;
            let own = native::process_details(std::process::id())
                .map_err(|_| OtaError::Identity)?
                .ok_or(OtaError::Identity)?;
            if own.identity != plan.desktop || proof.is_some() {
                return Err(OtaError::Identity);
            }
            fields["adoptionProof"] = serde_json::to_value(AdoptionReadinessProof {
                installation_id: plan.installation_id.clone(),
                transaction_id: plan.transaction_id.clone(),
                resulting_installation_id: branch.installation_id.clone(),
                branch: branch.branch,
                desktop: own.identity,
                native_session_id: self.session.session_id.clone(),
                desktop_version: env!("CARGO_PKG_VERSION").into(),
                service: self.service.clone(),
                service_version: self.session.service_version.clone(),
                protocol: 3,
                desktop_signed_in: true,
                valid_state_read: true,
            })
            .map_err(|_| OtaError::Invalid)?;
        }
        self.send("desktop-ready", fields, Some("ready"))
    }
    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }
    pub fn maintenance_active(&self) -> bool {
        self.maintenance.load(Ordering::SeqCst)
    }
    pub fn close(&self) {
        self.alive.store(false, Ordering::SeqCst);
        if let Ok(writer) = self.writer.lock() {
            let _ = writer.stream.shutdown(std::net::Shutdown::Both);
        }
    }
    /// Send an op request and wait for the result.
    pub fn send_op(&self, op: &str, params: serde_json::Value) -> Result<serde_json::Value, OtaError> {
        if !self.alive() {
            return Err(OtaError::Unavailable);
        }
        let mut writer = self.writer.lock().map_err(|_| OtaError::Invalid)?;
        writer.sequence = writer.sequence.checked_add(1).ok_or(OtaError::Invalid)?;
        let sequence = writer.sequence;
        let request = AppOpRequest {
            schema: 1,
            kind: "op".into(),
            session_id: self.session.session_id.clone(),
            sequence,
            op: op.into(),
            params,
        };
        write_frame(&mut writer.stream, &request)?;
        // Read response
        let response: AppOpResult = read_frame(&mut writer.stream)?;
        if response.schema != 1 || response.kind != "op-result" || response.sequence != sequence {
            return Err(OtaError::Identity);
        }
        Ok(response.result)
    }
    /// Send a snapshot request and wait for the snapshot.
    pub fn send_snapshot(&self) -> Result<serde_json::Value, OtaError> {
        if !self.alive() {
            return Err(OtaError::Unavailable);
        }
        let mut writer = self.writer.lock().map_err(|_| OtaError::Invalid)?;
        writer.sequence = writer.sequence.checked_add(1).ok_or(OtaError::Invalid)?;
        let sequence = writer.sequence;
        let request = AppSnapshotRequest {
            schema: 1,
            kind: "snapshot".into(),
            session_id: self.session.session_id.clone(),
            sequence,
        };
        write_frame(&mut writer.stream, &request)?;
        let response: AppSnapshotResponse = read_frame(&mut writer.stream)?;
        if response.schema != 1 || response.kind != "snapshot" || response.sequence != sequence {
            return Err(OtaError::Identity);
        }
        Ok(response.snapshot)
    }
    /// Subscribe to event push.
    pub fn subscribe_events(&self) -> Result<(), OtaError> {
        if !self.alive() {
            return Err(OtaError::Unavailable);
        }
        let mut writer = self.writer.lock().map_err(|_| OtaError::Invalid)?;
        writer.sequence = writer.sequence.checked_add(1).ok_or(OtaError::Invalid)?;
        let sequence = writer.sequence;
        let request = AppSubscribeEventsRequest {
            schema: 1,
            kind: "subscribe-events".into(),
            session_id: self.session.session_id.clone(),
            sequence,
        };
        write_frame(&mut writer.stream, &request)?;
        let response: AppSubscribedResponse = read_frame(&mut writer.stream)?;
        if response.schema != 1 || response.kind != "subscribed" || response.sequence != sequence {
            return Err(OtaError::Identity);
        }
        Ok(())
    }
    /// Send a heartbeat and wait for alive response.
    pub fn send_heartbeat(&self) -> Result<(), OtaError> {
        if !self.alive() {
            return Err(OtaError::Unavailable);
        }
        let mut writer = self.writer.lock().map_err(|_| OtaError::Invalid)?;
        writer.sequence = writer.sequence.checked_add(1).ok_or(OtaError::Invalid)?;
        let sequence = writer.sequence;
        let request = AppHeartbeatRequest {
            schema: 1,
            kind: "heartbeat".into(),
            session_id: self.session.session_id.clone(),
            sequence,
        };
        write_frame(&mut writer.stream, &request)?;
        let response: AppAliveResponse = read_frame(&mut writer.stream)?;
        if response.schema != 1 || response.kind != "alive" || response.sequence != sequence {
            return Err(OtaError::Identity);
        }
        Ok(())
    }
    /// Read the next app frame (for event stream).
    pub fn read_app_frame(&self) -> Result<AppEventFrame, OtaError> {
        if !self.alive() {
            return Err(OtaError::Unavailable);
        }
        let mut writer = self.writer.lock().map_err(|_| OtaError::Invalid)?;
        let frame: AppEventFrame = read_frame(&mut writer.stream)?;
        if frame.schema != 1 || frame.kind != "event" {
            return Err(OtaError::Identity);
        }
        Ok(frame)
    }
}

fn managed_action(
    action: &str,
    registered: Option<&Path>,
    bundled: &Path,
    loaded: Option<&super::platform::LoadedJob>,
) -> Result<super::platform::JobChange, OtaError> {
    use super::platform::JobChange;
    if !matches!(action, "install" | "start" | "restart")
        || registered.is_some_and(|path| path != bundled)
    {
        return Err(OtaError::Identity);
    }
    match (registered, loaded) {
        (None, None) if action == "install" => Ok(JobChange::Bootstrap),
        (Some(_), None) => Ok(JobChange::Bootstrap),
        (Some(_), Some(job)) if job.pid.is_none() => Ok(JobChange::Kickstart),
        _ => Err(OtaError::Identity),
    }
}

/// Pure decision for an existing managed-install registration's program path.
/// Callers must already have matched label/HOME/PACER_HOME/PACER_PORT via
/// [`parse_registration`]. Fail-closed when the foreign program exists or when
/// `try_exists` errors (`nothing_to_preserve` is false).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExistingManagedDecision {
    KeepBundled,
    /// Missing program (or consent already replaced it with the app's own link to
    /// the bundled CLI): rewrite after admission checks; unload only if still listed.
    ReplaceGone { unload_listed: bool },
    Refuse,
}

/// True when `program` is a symlink whose canonical target is the verified bundled CLI.
/// Consent may create `~/.local/bin/pacer` → bundled before managed install runs; the
/// registration still names that path and must be rewritten to the bundled argv.
fn program_is_app_link_to_bundled(program: &Path, bundled: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(program) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return false;
    }
    match (program.canonicalize(), bundled.canonicalize()) {
        (Ok(target), Ok(want)) => target == want,
        _ => false,
    }
}

fn decide_existing_managed_program(
    program: &Path,
    bundled: &Path,
    listed: bool,
) -> ExistingManagedDecision {
    if program == bundled {
        ExistingManagedDecision::KeepBundled
    } else if super::takeover::nothing_to_preserve(program)
        || program_is_app_link_to_bundled(program, bundled)
    {
        ExistingManagedDecision::ReplaceGone {
            unload_listed: listed,
        }
    } else {
        ExistingManagedDecision::Refuse
    }
}

fn managed_replace_gone_definition(
    label: &str,
    bundled: &Path,
    environment: std::collections::BTreeMap<String, String>,
) -> super::platform::JobDefinition {
    super::platform::JobDefinition {
        label: label.to_owned(),
        arguments: vec![bundled.to_string_lossy().into_owned(), "serve".into()],
        environment,
        keep_alive: true,
        run_at_load: true,
    }
}

/// Bounded kernel inventory. No process environments or untrusted executable probes.
// Native audit-token process discovery is unavailable on other platforms.
#[cfg(not(target_os = "macos"))]
pub fn native_process_inventory() -> Result<Vec<native::ProcessDetails>, OtaError> {
    Err(OtaError::Unavailable)
}

#[cfg(target_os = "macos")]
pub fn native_process_inventory() -> Result<Vec<native::ProcessDetails>, OtaError> {
    unsafe extern "C" {
        fn proc_listallpids(buffer: *mut libc::c_void, size: libc::c_int) -> libc::c_int;
        fn proc_name(pid: libc::c_int, buffer: *mut libc::c_void, size: u32) -> libc::c_int;
    }
    let mut pids = vec![0i32; 65536];
    let count = unsafe { proc_listallpids(pids.as_mut_ptr().cast(), (pids.len() * 4) as i32) };
    if count <= 0 || count as usize >= pids.len() {
        return Err(OtaError::Identity);
    }
    let mut result = Vec::new();
    for pid in pids.into_iter().take(count as usize).filter(|pid| *pid > 0) {
        match native::process_details(pid as u32) {
            Ok(Some(details)) if details.uid == unsafe { libc::geteuid() } => result.push(details),
            Ok(Some(_)) | Ok(None) => {}
            Err(_) => {
                let mut name = [0u8; 64];
                let size = unsafe { proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
                if size > 0
                    && std::str::from_utf8(&name[..size as usize])
                        .is_ok_and(|name| name.trim_end_matches('\0').starts_with("pacer"))
                {
                    return Err(OtaError::Identity);
                }
            }
        }
    }
    Ok(result)
}

#[cfg(target_os = "macos")]
fn ordinary_maintenance_clear(home: &Path) -> Result<(), OtaError> {
    use super::platform_fs::{read_owned_file, PrivateDir};
    let updates = home.join("desktop-updates");
    match std::fs::symlink_metadata(&updates) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(OtaError::Identity),
        Ok(_) => {}
    }
    {
        PrivateDir::open(&updates)?;
        match std::fs::symlink_metadata(updates.join("admission.sqlite")) {
            Ok(_) => {
                if !super::recovery_authority::admission_clear(home)? {
                    return Err(OtaError::Busy);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(OtaError::Identity),
        }
        for entry in std::fs::read_dir(&updates).map_err(|_| OtaError::Identity)? {
            let path = entry.map_err(|_| OtaError::Identity)?.path();
            if path.extension().is_some_and(|s| s == "json") {
                let value: serde_json::Value =
                    serde_json::from_slice(&read_owned_file(&path, 262144)?)
                        .map_err(|_| OtaError::Identity)?;
                if !matches!(
                    value["phase"].as_str(),
                    Some("idle" | "available" | "ready" | "complete" | "restored" | "error")
                ) {
                    return Err(OtaError::Busy);
                }
            }
        }
    }
    Ok(())
}

/// First-run registration and stopped managed-service startup. Never adopts or kills.
#[cfg(target_os = "macos")]
pub async fn managed_service_action(
    user_home: &Path,
    home: &Path,
    port: u16,
    action: &str,
    trust: &ReleaseTrust,
) -> Result<(), OtaError> {
    use super::{
        platform::{copy_user_job, JobDefinition, OwnedJob},
        platform_fs::{read_owned_file, PrivateDir},
    };
    use std::{
        collections::BTreeMap,
        fs::OpenOptions,
        os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    };
    let user_home = user_home.canonicalize().map_err(|_| OtaError::Identity)?;
    let own = native::process_details(std::process::id())
        .map_err(|_| OtaError::Identity)?
        .ok_or(OtaError::Identity)?;
    trust.verify_process(&own.identity, CodeRole::Desktop)?;
    let executable = own
        .executable
        .canonicalize()
        .map_err(|_| OtaError::Identity)?;
    let app = executable
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or(OtaError::Identity)?;
    if !app.to_string_lossy().ends_with(".app") || executable != app.join("Contents/MacOS/pacer") {
        return Err(OtaError::Identity);
    }
    let bundled = app.join("Contents/Resources/pacer");
    trust.verify_static(app, CodeRole::Desktop)?;
    trust.verify_static(&bundled, CodeRole::Cli)?;
    trust.verify_static(
        &app.join("Contents/Resources/pacer-update-helper"),
        CodeRole::Helper,
    )?;
    if !home.exists() {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(home)
            .map_err(|_| OtaError::Identity)?;
    }
    let home = home.canonicalize().map_err(|_| OtaError::Identity)?;
    let home_meta = std::fs::symlink_metadata(&home).map_err(|_| OtaError::Identity)?;
    if !home_meta.is_dir()
        || home_meta.uid() != unsafe { libc::geteuid() }
        || home_meta.mode() & 0o077 != 0
    {
        return Err(OtaError::Identity);
    }
    let (label, registration_dir, locks) = if let Some(policy) = trust.fixture_policy() {
        policy.validate_live().map_err(|_| OtaError::Identity)?;
        if policy.home != home
            || policy.home != user_home
            || policy.port != port
            || policy.current_app != app
        {
            return Err(OtaError::Identity);
        }
        (
            policy.service_label.clone(),
            policy.root.join("registrations"),
            policy.root.join("locks"),
        )
    } else {
        (
            "com.pacer.serve".into(),
            user_home.join("Library/LaunchAgents"),
            PathBuf::from(format!("/private/tmp/pacer-ota-{}", unsafe {
                libc::geteuid()
            })),
        )
    };
    let lock_dir = PrivateDir::create(&locks)?;
    let _locks = lock_dir.acquire_locks(app, &home)?;
    ordinary_maintenance_clear(&home)?;
    let path = registration_dir.join(format!("{label}.plist"));
    let existing = match std::fs::symlink_metadata(&path) {
        Ok(_) => Some(read_owned_file(&path, 131072)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(OtaError::Identity),
    };
    let loaded = copy_user_job(&label)?;
    let mut environment = BTreeMap::new();
    environment.insert("HOME".into(), user_home.to_string_lossy().into_owned());
    environment.insert("PACER_HOME".into(), home.to_string_lossy().into_owned());
    environment.insert("PACER_PORT".into(), port.to_string());
    environment.insert("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into());
    // A formula uninstall can leave a valid registration whose program no longer
    // exists. That is nothing to preserve: write the managed definition instead of
    // refusing (ADR 0011 takeover cannot pin a missing binary). Admission checks
    // run before any rewrite/unload; a still-listed job is unloaded only after the
    // plist names the verified bundled CLI (see `bootout_rewritten_listed_job`).
    let mut replace_gone: Option<(Vec<u8>, bool)> = None;
    let definition = if let Some(bytes) = existing.as_ref() {
        let argv = parse_registration(bytes, &user_home, &home, port, &label)?;
        let program = Path::new(&argv[0]);
        match decide_existing_managed_program(program, &bundled, loaded.is_some()) {
            ExistingManagedDecision::KeepBundled => JobDefinition::from_plist(bytes)?,
            ExistingManagedDecision::ReplaceGone { unload_listed } => {
                replace_gone = Some((bytes.clone(), unload_listed));
                managed_replace_gone_definition(&label, &bundled, environment.clone())
            }
            ExistingManagedDecision::Refuse => return Err(OtaError::Identity),
        }
    } else {
        managed_replace_gone_definition(&label, &bundled, environment)
    };
    // Replace-gone treats the listing as unmatched so managed_action selects
    // Bootstrap after rewrite (+ unload when still listed).
    let observed = if replace_gone.is_some() {
        None
    } else {
        loaded
            .as_ref()
            .map(|v| definition.match_loaded(v))
            .transpose()?
    };
    let change = managed_action(
        action,
        existing.as_ref().map(|_| bundled.as_path()),
        &bundled,
        observed.as_ref(),
    )?;
    let replace_gone_program = replace_gone.as_ref().and_then(|_| {
        existing.as_ref().and_then(|bytes| {
            parse_registration(bytes, &user_home, &home, port, &label)
                .ok()
                .map(|argv| PathBuf::from(argv[0].clone()))
        })
    });
    let bundled_canon = bundled.canonicalize().unwrap_or_else(|_| bundled.clone());
    // Before a service exists there is no admission authority to enroll other CLI work.
    // The still-listed job we are about to replace (including a consent-created link to
    // the bundled CLI) is not "other" work.
    for process in native_process_inventory()? {
        if trust
            .fixture_policy()
            .is_some_and(|policy| !policy.permits_path(&process.executable))
        {
            continue;
        }
        if process.identity == own.identity {
            continue;
        }
        if let Some(old) = replace_gone_program.as_ref() {
            if process.executable == *old
                || process.executable == bundled
                || process
                    .executable
                    .canonicalize()
                    .ok()
                    .as_ref()
                    == Some(&bundled_canon)
            {
                continue;
            }
        }
        let name = process
            .executable
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if process.executable == bundled || name == "pacer" || name.starts_with("pacer-") {
            return Err(OtaError::Busy);
        }
    }
    // When a listed gone/link job still holds the port, unload after rewrite frees it;
    // binding first would Busy-refuse the path we are about to fix.
    let port_guard = if replace_gone.as_ref().is_some_and(|(_, unload)| *unload) {
        None
    } else {
        Some(
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
                .map_err(|_| OtaError::Busy)?,
        )
    };
    let job = OwnedJob {
        definition,
        plist_path: path.clone(),
        role: CodeRole::Cli,
    };
    if let Some((expected, unload_listed)) = replace_gone {
        let bytes = job.definition.to_plist()?;
        job.stage_fixture_registration(trust, &bytes)?;
        super::platform_fs::replace_registration(&path, &expected, &bytes)?;
        if unload_listed {
            job.bootout_rewritten_listed_job(trust).await?;
        }
    } else if existing.is_none() {
        let bytes = job.definition.to_plist()?;
        job.stage_fixture_registration(trust, &bytes)?;
        for parent in [user_home.join("Library"), registration_dir.clone()] {
            if !parent.exists() {
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&parent)
                    .map_err(|_| OtaError::Identity)?;
            }
        }
        if registration_dir
            .canonicalize()
            .map_err(|_| OtaError::Identity)?
            != registration_dir
        {
            return Err(OtaError::Identity);
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|_| OtaError::Identity)?;
        file.write_all(&bytes).map_err(|_| OtaError::Io)?;
        file.sync_all().map_err(|_| OtaError::Io)?;
        std::fs::File::open(&registration_dir)
            .and_then(|f| f.sync_all())
            .map_err(|_| OtaError::Io)?;
    }
    drop(port_guard);
    job.change(trust, change).await
}

/// Exact stuck shape after consent relinked `~/.local/bin/pacer` before takeover:
/// desktop owner, the terminal link is Ours, and the registration still names that
/// link. Foreign symlinks, other owners and missing owner records are refused.
/// Callers must already have validated label/home/port via `parse_registration`.
pub fn own_link_repair_eligible(
    owner: Option<&str>,
    link_is_ours: bool,
    registered_program: &Path,
    terminal_link: &Path,
) -> bool {
    owner == Some("desktop") && link_is_ours && registered_program == terminal_link
}

/// Cheap Busy precheck before ending a connected session for own-link repair:
/// try the OTA locks and scan update-journal phases. Does not mutate anything.
/// Returns true only for `OtaError::Busy`; other failures let the full repair run.
#[cfg(target_os = "macos")]
pub fn own_link_repair_is_busy(
    user_home: &Path,
    home: &Path,
    port: u16,
    trust: &ReleaseTrust,
) -> bool {
    use super::platform_fs::PrivateDir;
    let Ok(user_home) = user_home.canonicalize() else {
        return false;
    };
    let Ok(home) = home.canonicalize() else {
        return false;
    };
    let Ok(Some(own)) = native::process_details(std::process::id()) else {
        return false;
    };
    if trust
        .verify_process(&own.identity, CodeRole::Desktop)
        .is_err()
    {
        return false;
    }
    let Ok(executable) = own.executable.canonicalize() else {
        return false;
    };
    let Some(app) = executable
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
    else {
        return false;
    };
    if !app.to_string_lossy().ends_with(".app") || executable != app.join("Contents/MacOS/pacer") {
        return false;
    }
    let locks = if let Some(policy) = trust.fixture_policy() {
        if policy.validate_live().is_err()
            || policy.home != home
            || policy.home != user_home
            || policy.port != port
            || policy.current_app != app
        {
            return false;
        }
        policy.root.join("locks")
    } else {
        PathBuf::from(format!("/private/tmp/pacer-ota-{}", unsafe {
            libc::geteuid()
        }))
    };
    let Ok(lock_dir) = PrivateDir::create(&locks) else {
        return false;
    };
    match lock_dir.acquire_locks(app, &home) {
        Ok(_guard) => {}
        Err(OtaError::Busy) => return true,
        Err(_) => return false,
    }
    match ordinary_maintenance_clear(&home) {
        Ok(()) => false,
        Err(OtaError::Busy) => true,
        Err(_) => false,
    }
}

/// Fail-closed form of [`own_link_repair_is_busy`] for restarting an owned older service:
/// true only when this verified desktop holds the OTA locks and no update or maintenance
/// journal is in flight. Any uncertainty (unverified desktop, unreadable journal) is not clear.
#[cfg(target_os = "macos")]
pub fn owned_service_restart_clear(
    user_home: &Path,
    home: &Path,
    port: u16,
    trust: &ReleaseTrust,
) -> bool {
    use super::platform_fs::PrivateDir;
    let (Ok(user_home), Ok(home)) = (user_home.canonicalize(), home.canonicalize()) else {
        return false;
    };
    let Ok(Some(own)) = native::process_details(std::process::id()) else {
        return false;
    };
    if trust.verify_process(&own.identity, CodeRole::Desktop).is_err() {
        return false;
    }
    let Ok(executable) = own.executable.canonicalize() else {
        return false;
    };
    let Some(app) = executable.parent().and_then(Path::parent).and_then(Path::parent) else {
        return false;
    };
    if !app.to_string_lossy().ends_with(".app") || executable != app.join("Contents/MacOS/pacer") {
        return false;
    }
    let locks = if let Some(policy) = trust.fixture_policy() {
        if policy.validate_live().is_err()
            || policy.home != home
            || policy.home != user_home
            || policy.port != port
            || policy.current_app != app
        {
            return false;
        }
        policy.root.join("locks")
    } else {
        PathBuf::from(format!("/private/tmp/pacer-ota-{}", unsafe { libc::geteuid() }))
    };
    let Ok(lock_dir) = PrivateDir::create(&locks) else {
        return false;
    };
    let Ok(_guard) = lock_dir.acquire_locks(app, &home) else {
        return false;
    };
    ordinary_maintenance_clear(&home).is_ok()
}

/// Disk-only eligibility for the stuck own-link shape (loaded job optional).
/// Used when Identity-on-install finds nothing loaded, and before scheduling repair.
#[cfg(target_os = "macos")]
pub fn own_link_repair_disk_eligible(
    user_home: &Path,
    home: &Path,
    port: u16,
    trust: &ReleaseTrust,
    owner: Option<&str>,
    link_is_ours: bool,
    terminal_link: &Path,
) -> bool {
    let Ok(user_home) = user_home.canonicalize() else {
        return false;
    };
    let Ok(home) = home.canonicalize() else {
        return false;
    };
    let label = if let Some(policy) = trust.fixture_policy() {
        if policy.validate_live().is_err()
            || policy.home != home
            || policy.home != user_home
            || policy.port != port
        {
            return false;
        }
        policy.service_label.as_str()
    } else {
        "com.pacer.serve"
    };
    let fixture_registration_dir = trust
        .fixture_policy()
        .map(|policy| policy.root.join("registrations"));
    let path = service_registration_path(&user_home, label, fixture_registration_dir.as_deref());
    let Ok(bytes) = super::platform_fs::read_owned_file(&path, 131072) else {
        return false;
    };
    let Ok(argv) = parse_registration(&bytes, &user_home, &home, port, label) else {
        return false;
    };
    if !own_link_repair_eligible(owner, link_is_ours, Path::new(&argv[0]), terminal_link) {
        return false;
    }
    // KeepAlive can stay listed after a formula binary is gone (crash-loop PID or
    // none). Own-link repair needs the stuck live process: a pid whose executable
    // is the bundled CLI reached through the terminal link.
    let Ok(Some(value)) = super::platform::copy_user_job(label) else {
        return false;
    };
    let Some(pid) = value
        .as_dictionary()
        .and_then(|dict| dict.get("PID"))
        .and_then(|pid| pid.as_unsigned_integer())
        .map(|pid| pid as u32)
    else {
        return false;
    };
    let Ok(Some(details)) = native::process_details(pid) else {
        return false;
    };
    // Live process must be the CLI the terminal link resolves to (bundled).
    let Ok(want) = terminal_link.canonicalize() else {
        return false;
    };
    details.executable.canonicalize().ok().as_ref() == Some(&want)
        || details.executable == want
}

#[cfg(not(target_os = "macos"))]
pub fn own_link_repair_disk_eligible(
    _user_home: &Path,
    _home: &Path,
    _port: u16,
    _trust: &ReleaseTrust,
    _owner: Option<&str>,
    _link_is_ours: bool,
    _terminal_link: &Path,
) -> bool {
    false
}

/// Outcome of the own-link stop step before replace/bootstrap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnLinkStopOutcome {
    /// Nothing was loaded; no bootout issued.
    Skipped,
    /// Bootout succeeded and the label settled absent.
    Stopped,
}

/// Stop failed; `bootout_issued` means restore is mandatory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnLinkStopFailure<E> {
    pub bootout_issued: bool,
    pub error: E,
}

/// Result of the shared own-link repair sequence (production and fakes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnLinkRepairOutcome<E> {
    Repaired,
    /// Validation / Busy / Identity before launchctl bootout.
    /// Non-Busy refusals end automatic repair for the launch; Busy stays connected
    /// and retries while the session lives (capped per launch).
    RefusedBeforeMutation(E),
    /// Failed after bootout (or after a successful stop with a forward error).
    /// `restore` is set when restoring the original registration also failed.
    FailedAfterMutation {
        forward: E,
        restore: Option<E>,
    },
}

impl OwnLinkRepairOutcome<OtaError> {
    pub fn mutation_reached(&self) -> bool {
        matches!(self, Self::Repaired | Self::FailedAfterMutation { .. })
    }

    pub fn into_result(self) -> Result<(), OtaError> {
        match self {
            Self::Repaired => Ok(()),
            Self::RefusedBeforeMutation(error) => Err(error),
            // Callers that need the restore cause read FailedAfterMutation.restore.
            Self::FailedAfterMutation { forward, .. } => Err(forward),
        }
    }
}

/// Validate → pin → stop → replace → bootstrap.
/// Once launchctl bootout has succeeded, always restore on any later failure
/// (including settle failures inside stop). Forward and restore errors are both kept.
pub async fn run_own_link_repair_sequence<E>(
    stop: impl std::future::Future<Output = Result<OwnLinkStopOutcome, OwnLinkStopFailure<E>>>,
    replace: impl std::future::Future<Output = Result<(), E>>,
    bootstrap_new: impl std::future::Future<Output = Result<(), E>>,
    restore_and_bootstrap_original: impl std::future::Future<Output = Result<(), E>>,
) -> OwnLinkRepairOutcome<E> {
    match stop.await {
        Ok(_) => {}
        Err(OwnLinkStopFailure {
            bootout_issued: false,
            error,
        }) => {
            return OwnLinkRepairOutcome::RefusedBeforeMutation(error);
        }
        Err(OwnLinkStopFailure {
            bootout_issued: true,
            error,
        }) => {
            return match restore_and_bootstrap_original.await {
                Ok(()) => OwnLinkRepairOutcome::FailedAfterMutation {
                    forward: error,
                    restore: None,
                },
                Err(restore_error) => OwnLinkRepairOutcome::FailedAfterMutation {
                    forward: error,
                    restore: Some(restore_error),
                },
            };
        }
    }
    match async {
        replace.await?;
        bootstrap_new.await
    }
    .await
    {
        Ok(()) => OwnLinkRepairOutcome::Repaired,
        Err(error) => match restore_and_bootstrap_original.await {
            Ok(()) => OwnLinkRepairOutcome::FailedAfterMutation {
                forward: error,
                restore: None,
            },
            Err(restore_error) => OwnLinkRepairOutcome::FailedAfterMutation {
                forward: error,
                restore: Some(restore_error),
            },
        },
    }
}

/// Own-link-only stop: match the on-disk (symlink) registration, pin the loaded
/// pid, bootout the label, wait for that incarnation to exit and the label to
/// unload. Does not call `stop_exact`, `match_loaded` changes, or `managed_action`.
/// Once bootout succeeds, settle failures return `bootout_issued: true` so restore runs.
#[cfg(target_os = "macos")]
async fn stop_own_link_job(
    trust: &ReleaseTrust,
    original: &super::platform::OwnedJob,
    pinned: &ProcessIdentity,
    bundled: &Path,
) -> Result<OwnLinkStopOutcome, OwnLinkStopFailure<OtaError>> {
    use super::platform::{
        copy_user_job, settle_absent, wait_exact_exit, PINNED_BOOTOUT_SETTLE_MS,
    };
    let refuse = |error: OtaError| OwnLinkStopFailure {
        bootout_issued: false,
        error,
    };
    let after_bootout = |error: OtaError| OwnLinkStopFailure {
        bootout_issued: true,
        error,
    };
    let loaded = copy_user_job(&original.definition.label).map_err(refuse)?;
    let matched = loaded
        .as_ref()
        .map(|value| original.definition.match_loaded(value))
        .transpose()
        .map_err(refuse)?
        .ok_or_else(|| refuse(OtaError::Identity))?;
    let pid = matched.pid.ok_or_else(|| refuse(OtaError::Identity))?;
    let details = native::process_details(pid)
        .map_err(|_| refuse(OtaError::Identity))?
        .ok_or_else(|| refuse(OtaError::Identity))?;
    if details.identity != *pinned {
        return Err(refuse(OtaError::Identity));
    }
    trust
        .verify_process(&details.identity, CodeRole::Cli)
        .map_err(refuse)?;
    let executable = details
        .executable
        .canonicalize()
        .map_err(|_| refuse(OtaError::Identity))?;
    if executable != bundled {
        return Err(refuse(OtaError::Identity));
    }
    let program = Path::new(
        original
            .definition
            .arguments
            .first()
            .ok_or_else(|| refuse(OtaError::Identity))?,
    );
    if program
        .canonicalize()
        .map_err(|_| refuse(OtaError::Identity))?
        != bundled
    {
        return Err(refuse(OtaError::Identity));
    }
    let domain = format!("gui/{}", unsafe { libc::geteuid() });
    let target = format!("{domain}/{}", original.definition.label);
    let mut command = tokio::process::Command::new("/bin/launchctl");
    command
        .arg("bootout")
        .arg(&target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    // Timeout or unknown status: bootout may have taken effect — restore is mandatory.
    let status = match tokio::time::timeout(std::time::Duration::from_secs(10), command.status()).await
    {
        Err(_) => return Err(after_bootout(OtaError::Timeout)),
        Ok(Err(_)) => return Err(after_bootout(OtaError::Io)),
        Ok(Ok(status)) => status,
    };
    if !status.success() {
        // Definite bootout failure with the original job still loaded: nothing changed.
        if copy_user_job(&original.definition.label)
            .ok()
            .flatten()
            .is_some_and(|loaded| original.definition.match_loaded(&loaded).is_ok())
        {
            return Err(refuse(OtaError::Io));
        }
        return Err(after_bootout(OtaError::Io));
    }
    wait_exact_exit(pinned)
        .await
        .map_err(after_bootout)?;
    let remaining = settle_absent(
        || copy_user_job(&original.definition.label),
        || native::awake_now().map_err(|_| OtaError::Identity),
        PINNED_BOOTOUT_SETTLE_MS,
        std::time::Duration::from_millis(50),
    )
    .await
    .map_err(after_bootout)?;
    if remaining.is_some() {
        return Err(after_bootout(OtaError::Identity));
    }
    Ok(OwnLinkStopOutcome::Stopped)
}

/// Restore the original own-link registration: rewrite bytes if needed, re-verify
/// they match the original and that the terminal link still resolves to the bundled
/// CLI, then bootstrap and match the loaded job.
#[cfg(target_os = "macos")]
async fn restore_own_link_registration(
    path: &Path,
    current_expected: &[u8],
    original_bytes: &[u8],
    terminal_link: &Path,
    bundled: &Path,
    original: &super::platform::OwnedJob,
) -> Result<(), OtaError> {
    use super::{
        platform::copy_user_job,
        platform_fs::{read_owned_file, replace_registration},
    };
    let on_disk = match read_owned_file(path, 131072) {
        Ok(bytes) => bytes,
        Err(_) => current_expected.to_vec(),
    };
    if on_disk != original_bytes {
        replace_registration(path, &on_disk, original_bytes)?;
    }
    let verified = read_owned_file(path, 131072)?;
    if verified != original_bytes {
        return Err(OtaError::Identity);
    }
    if terminal_link
        .canonicalize()
        .map_err(|_| OtaError::Identity)?
        != bundled
    {
        return Err(OtaError::Identity);
    }
    // Bootout failed with the original job still loaded: treat as already restored.
    if let Some(loaded) = copy_user_job(&original.definition.label)? {
        if original.definition.match_loaded(&loaded).is_ok() {
            return Ok(());
        }
    }
    bootstrap_own_link_plist(path, &original.definition.label).await?;
    let loaded = copy_user_job(&original.definition.label)?.ok_or(OtaError::Identity)?;
    original.definition.match_loaded(&loaded)?;
    Ok(())
}

#[cfg(target_os = "macos")]
async fn bootstrap_own_link_job(
    trust: &ReleaseTrust,
    job: &super::platform::OwnedJob,
) -> Result<(), OtaError> {
    use super::platform::JobChange;
    // Forward repair always writes the bundled CLI path (regular file).
    #[cfg(feature = "ota-fixture")]
    if crate::ota::fixture_fault::consume_own_link(
        crate::ota::fixture_fault::Point::OwnLinkBootstrap,
    )? {
        return Err(OtaError::Unavailable);
    }
    job.change(trust, JobChange::Bootstrap).await
}

#[cfg(target_os = "macos")]
async fn bootstrap_own_link_plist(path: &Path, label: &str) -> Result<(), OtaError> {
    use super::platform::{copy_user_job, PINNED_BOOTOUT_SETTLE_MS};
    let domain = format!("gui/{}", unsafe { libc::geteuid() });
    let mut command = tokio::process::Command::new("/bin/launchctl");
    command
        .arg("bootstrap")
        .arg(&domain)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let status = tokio::time::timeout(std::time::Duration::from_secs(10), command.status())
        .await
        .map_err(|_| OtaError::Timeout)?
        .map_err(|_| OtaError::Io)?;
    if !status.success() {
        return Err(OtaError::Io);
    }
    let start = native::awake_now().map_err(|_| OtaError::Identity)?;
    loop {
        if copy_user_job(label)?.is_some() {
            return Ok(());
        }
        let now = native::awake_now().map_err(|_| OtaError::Identity)?;
        if native::elapsed_ms(&start, &now).map_err(|_| OtaError::Identity)?
            >= PINNED_BOOTOUT_SETTLE_MS
        {
            return Err(OtaError::Identity);
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// Rewrite a desktop-owned registration that still names the app's own terminal
/// link so it points at the bundled CLI, then reload the job. Matches only
/// `own_link_repair_eligible`; does not widen managed_action or detect_takeover.
/// A loaded job without a pid is refused (Identity) without bootout.
#[cfg(target_os = "macos")]
pub async fn repair_own_link_registration(
    user_home: &Path,
    home: &Path,
    port: u16,
    trust: &ReleaseTrust,
    owner: Option<&str>,
    link_is_ours: bool,
    terminal_link: &Path,
) -> OwnLinkRepairOutcome<OtaError> {
    use super::{
        platform::{copy_user_job, JobDefinition, OwnedJob},
        platform_fs::{read_owned_file, replace_registration, PrivateDir},
    };
    use std::{collections::BTreeMap, os::unix::fs::MetadataExt};
    let refuse = |error: OtaError| OwnLinkRepairOutcome::RefusedBeforeMutation(error);
    let user_home = match user_home.canonicalize() {
        Ok(path) => path,
        Err(_) => return refuse(OtaError::Identity),
    };
    let own = match native::process_details(std::process::id()) {
        Ok(Some(details)) => details,
        _ => return refuse(OtaError::Identity),
    };
    if trust
        .verify_process(&own.identity, CodeRole::Desktop)
        .is_err()
    {
        return refuse(OtaError::Identity);
    }
    let executable = match own.executable.canonicalize() {
        Ok(path) => path,
        Err(_) => return refuse(OtaError::Identity),
    };
    let app = match executable
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
    {
        Some(path) => path,
        None => return refuse(OtaError::Identity),
    };
    if !app.to_string_lossy().ends_with(".app") || executable != app.join("Contents/MacOS/pacer") {
        return refuse(OtaError::Identity);
    }
    let bundled = app.join("Contents/Resources/pacer");
    if trust.verify_static(app, CodeRole::Desktop).is_err()
        || trust.verify_static(&bundled, CodeRole::Cli).is_err()
        || trust
            .verify_static(
                &app.join("Contents/Resources/pacer-update-helper"),
                CodeRole::Helper,
            )
            .is_err()
    {
        return refuse(OtaError::Identity);
    }
    let home = match home.canonicalize() {
        Ok(path) => path,
        Err(_) => return refuse(OtaError::Identity),
    };
    let home_meta = match std::fs::symlink_metadata(&home) {
        Ok(meta) => meta,
        Err(_) => return refuse(OtaError::Identity),
    };
    if !home_meta.is_dir()
        || home_meta.uid() != unsafe { libc::geteuid() }
        || home_meta.mode() & 0o077 != 0
    {
        return refuse(OtaError::Identity);
    }
    let (label, registration_dir, locks) = if let Some(policy) = trust.fixture_policy() {
        if policy.validate_live().is_err()
            || policy.home != home
            || policy.home != user_home
            || policy.port != port
            || policy.current_app != app
        {
            return refuse(OtaError::Identity);
        }
        (
            policy.service_label.clone(),
            policy.root.join("registrations"),
            policy.root.join("locks"),
        )
    } else {
        (
            "com.pacer.serve".into(),
            user_home.join("Library/LaunchAgents"),
            PathBuf::from(format!("/private/tmp/pacer-ota-{}", unsafe {
                libc::geteuid()
            })),
        )
    };
    let lock_dir = match PrivateDir::create(&locks) {
        Ok(dir) => dir,
        Err(error) => return refuse(error),
    };
    let _locks = match lock_dir.acquire_locks(app, &home) {
        Ok(guard) => guard,
        Err(error) => return refuse(error),
    };
    if let Err(error) = ordinary_maintenance_clear(&home) {
        return refuse(error);
    }
    let path = registration_dir.join(format!("{label}.plist"));
    let bytes = match std::fs::symlink_metadata(&path) {
        Ok(_) => match read_owned_file(&path, 131072) {
            Ok(bytes) => bytes,
            Err(error) => return refuse(error),
        },
        Err(_) => return refuse(OtaError::Identity),
    };
    let argv = match parse_registration(&bytes, &user_home, &home, port, &label) {
        Ok(argv) => argv,
        Err(error) => return refuse(error),
    };
    let registered = Path::new(&argv[0]);
    if !own_link_repair_eligible(owner, link_is_ours, registered, terminal_link) {
        return refuse(OtaError::Identity);
    }
    if registered
        .canonicalize()
        .map_err(|_| OtaError::Identity)
        .ok()
        .as_ref()
        != Some(&bundled)
    {
        return refuse(OtaError::Identity);
    }
    let original_definition = match JobDefinition::from_plist(&bytes) {
        Ok(definition) => definition,
        Err(error) => return refuse(error),
    };
    let loaded = match copy_user_job(&label) {
        Ok(loaded) => loaded,
        Err(error) => return refuse(error),
    };
    let matched = match loaded
        .as_ref()
        .map(|value| original_definition.match_loaded(value))
        .transpose()
    {
        Ok(matched) => matched,
        Err(error) => return refuse(error),
    };
    // Loaded with no pid: refuse without bootout (same contract as stop_exact).
    let pinned = match matched.as_ref().and_then(|job| job.pid) {
        Some(pid) => {
            let details = match native::process_details(pid) {
                Ok(Some(details)) => details,
                _ => return refuse(OtaError::Identity),
            };
            if trust
                .verify_process(&details.identity, CodeRole::Cli)
                .is_err()
            {
                return refuse(OtaError::Identity);
            }
            let executable = match details.executable.canonicalize() {
                Ok(path) => path,
                Err(_) => return refuse(OtaError::Identity),
            };
            if executable != bundled {
                return refuse(OtaError::Identity);
            }
            Some(details.identity)
        }
        None if loaded.is_some() => return refuse(OtaError::Identity),
        None => None,
    };
    let mut environment = BTreeMap::new();
    environment.insert("HOME".into(), user_home.to_string_lossy().into_owned());
    environment.insert("PACER_HOME".into(), home.to_string_lossy().into_owned());
    environment.insert("PACER_PORT".into(), port.to_string());
    environment.insert("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into());
    let managed = JobDefinition {
        label: label.clone(),
        arguments: vec![bundled.to_string_lossy().into_owned(), "serve".into()],
        environment,
        keep_alive: true,
        run_at_load: true,
    };
    let next = match managed.to_plist() {
        Ok(bytes) => bytes,
        Err(error) => return refuse(error),
    };
    let original_job = OwnedJob {
        definition: original_definition,
        plist_path: path.clone(),
        role: CodeRole::Cli,
    };
    let managed_job = OwnedJob {
        definition: managed,
        plist_path: path.clone(),
        role: CodeRole::Cli,
    };
    let terminal_link = terminal_link.to_path_buf();
    let bundled_path = bundled.clone();
    run_own_link_repair_sequence(
        async {
            match pinned.as_ref() {
                Some(process) => {
                    stop_own_link_job(trust, &original_job, process, &bundled_path).await
                }
                None => Ok(OwnLinkStopOutcome::Skipped),
            }
        },
        async { replace_registration(&path, &bytes, &next) },
        async { bootstrap_own_link_job(trust, &managed_job).await },
        async {
            restore_own_link_registration(
                &path,
                &next,
                &bytes,
                &terminal_link,
                &bundled_path,
                &original_job,
            )
            .await
        },
    )
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FixtureCleanupAck {
    pub schema: u32,
    pub kind: String,
    pub reservation_id: String,
    pub installation_id: String,
    pub service: ProcessIdentity,
    pub desktops: Vec<ProcessIdentity>,
}
/// Dedicated compiled lease only; normal releases never expose a cleanup bypass.
pub fn request_fixture_cleanup(
    endpoint: &ServiceEndpoint<'_>,
    trust: &ReleaseTrust,
) -> Result<FixtureCleanupAck, OtaError> {
    let policy = trust.fixture_policy().ok_or(OtaError::Unavailable)?;
    policy.validate_live().map_err(|_| OtaError::Identity)?;
    if endpoint.home != policy.home || endpoint.port != policy.port {
        return Err(OtaError::Identity);
    }
    let (mut stream, session) = authenticate_service(endpoint, trust, "helper", None, None)?;
    write_frame(
        &mut stream,
        &serde_json::json!({"schema":1,"kind":"fixture-cleanup","sessionId":session.session_id,"sequence":1}),
    )?;
    let ack: FixtureCleanupAck = read_frame(&mut stream)?;
    if ack.schema != 1
        || ack.kind != "fixture-cleanup"
        || ack.reservation_id != format!("fixture-cleanup-{}", policy.nonce)
        || !identifier(&ack.installation_id)
        || ack.service != *endpoint.process
    {
        return Err(OtaError::Identity);
    }
    if ack.desktops.len() > 32 {
        return Err(OtaError::Invalid);
    }
    Ok(ack)
}
