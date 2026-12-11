//! The service's responder on the native control socket (`NativeControlBridge.accept` and
//! `handle` in `src/update/desktop/native-provider.ts`).
//!
//! Per connection: the peer's uid must be ours before anything is sent; the service sends a
//! `challenge`; the first frame must be a strict `hello` echoing it within 10 s; the peer must
//! pass [`verify_peer`] for its role, twice (the second time pinned to the incarnation of the
//! first, so a reused pid fails); then `registered`. Every request must carry the session id and
//! the next sequence number and re-verifies the same incarnation before it is handled. A refused
//! hello is logged once per reason per 5 minutes; any refusal after registration closes the
//! connection. At most 8 connections are served; a connection idle for 30 s is closed.
//!
//! Heartbeats and effect acknowledgements are channel mechanics and answered here. What any
//! other request means for the update record belongs to the [`Authority`] (S4.11); the default
//! refuses everything, so a build without one fails closed.
use crate::ProcessIdentity;
use crate::adapter::Binding;
use crate::control::{self, Hello, Request};
use crate::frame;
use crate::peer::{
    CodeIdentity, PeerCredentials, Role, VerifiedPeer, own_uid, peer_credentials, verify_peer,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A refusal with a fixed reason; never peer-supplied text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal(pub &'static str);

pub struct Config {
    pub port: u16,
    pub service: ProcessIdentity,
    pub version: String,
    pub hello_timeout: Duration,
    pub idle_timeout: Duration,
    pub effect_timeout: Duration,
    pub max_peers: usize,
    /// The service's check of its own code identity (`verifyService`), run before a hello is
    /// accepted and before every helper request. [`Config::new`] refuses until a caller
    /// supplies the real check.
    pub verify_service: Box<dyn Fn() -> bool + Send + Sync>,
    /// Stops the service after an acknowledged `shutdown-service`.
    pub shutdown: Box<dyn Fn() + Send + Sync>,
    /// Where refused hellos are logged (serve.log).
    pub log: Box<dyn Fn(&str) + Send + Sync>,
}

impl Config {
    pub fn new(port: u16, service: ProcessIdentity, version: impl Into<String>) -> Self {
        Self {
            port,
            service,
            version: version.into(),
            hello_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(30),
            effect_timeout: Duration::from_secs(10),
            max_peers: 8,
            // Fail closed: a caller that forgets the service's own check serves nobody.
            verify_service: Box::new(|| false),
            shutdown: Box::new(|| {}),
            log: Box::new(|line| eprintln!("{line}")),
        }
    }
}

/// What the authority grants a desktop hello.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesktopAdmission {
    /// The ticket's or adoption's session id; a fresh one when `None`.
    pub session_id: Option<String>,
    pub installation: Option<Value>,
}

/// A registered connection.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub connection: u64,
    pub role: Role,
    pub process: ProcessIdentity,
    pub executable: PathBuf,
    pub session_id: String,
    pub client_id: String,
    pub installation: Option<Value>,
}

pub enum Reply {
    Frame(Value),
    /// Send the frame, then stop the service (`shutdown-service`).
    FrameThenShutdown(Value),
}

/// The update state machine's side of the channel (S4.11, S4.13). Defaults refuse.
pub trait Authority: Send + Sync {
    fn admit_desktop(
        &self,
        _peer: &VerifiedPeer,
        _hello: &Hello,
    ) -> Result<DesktopAdmission, Refusal> {
        Err(Refusal("desktop sessions unavailable"))
    }
    fn handle(
        &self,
        _session: &Session,
        _request: &Request,
        _channel: &Channel,
    ) -> Result<Reply, Refusal> {
        Err(Refusal("request unavailable"))
    }
    /// A connection completed its hello and was sent `registered`.
    fn registered(&self, _session: &Session) {}
    /// A connection ended, registered or not.
    fn closed(&self, _connection: u64) {}
}

/// Refuses every desktop and helper request.
pub struct Deny;
impl Authority for Deny {}

const HELLO_LOG_INTERVAL: Duration = Duration::from_secs(300);

struct Live {
    session: Session,
    writer: Arc<Mutex<UnixStream>>,
}

struct Pending {
    connection: u64,
    confirm_exit: bool,
    done: mpsc::Sender<()>,
}

pub struct Channel {
    config: Config,
    code: Arc<dyn CodeIdentity>,
    authority: Arc<dyn Authority>,
    hello_log: Mutex<HashMap<&'static str, Instant>>,
    sessions: Mutex<HashMap<u64, Live>>,
    streams: Mutex<HashMap<u64, UnixStream>>,
    effects: Mutex<HashMap<String, Pending>>,
    next: AtomicU64,
    active: AtomicUsize,
    stop: AtomicBool,
}

/// Stops the channel when dropped.
pub struct ChannelHandle {
    channel: Arc<Channel>,
    accept: Option<JoinHandle<()>>,
}

impl ChannelHandle {
    pub fn channel(&self) -> &Arc<Channel> {
        &self.channel
    }
    pub fn stop(&mut self) {
        self.channel.stop.store(true, Ordering::SeqCst);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        let streams: Vec<UnixStream> = lock(&self.channel.streams)
            .drain()
            .map(|(_, s)| s)
            .collect();
        for stream in streams {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

impl Drop for ChannelHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Channel {
    /// Serves `listener` (already bound privately by the caller) on background threads.
    pub fn start(
        listener: UnixListener,
        config: Config,
        code: Arc<dyn CodeIdentity>,
        authority: Arc<dyn Authority>,
    ) -> std::io::Result<ChannelHandle> {
        listener.set_nonblocking(true)?;
        let channel = Arc::new(Self {
            config,
            code,
            authority,
            hello_log: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            streams: Mutex::new(HashMap::new()),
            effects: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            active: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
        });
        let serving = channel.clone();
        let accept = std::thread::Builder::new()
            .name("pacer-native-accept".into())
            .spawn(move || serving.accept_loop(&listener))?;
        Ok(ChannelHandle {
            channel,
            accept: Some(accept),
        })
    }

    fn accept_loop(self: &Arc<Self>, listener: &UnixListener) {
        while !self.stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    if self.active.load(Ordering::SeqCst) >= self.config.max_peers
                        || stream.set_nonblocking(false).is_err()
                    {
                        continue;
                    }
                    let id = self.next.fetch_add(1, Ordering::SeqCst);
                    let Ok(clone) = stream.try_clone() else {
                        continue;
                    };
                    lock(&self.streams).insert(id, clone);
                    self.active.fetch_add(1, Ordering::SeqCst);
                    let this = self.clone();
                    let spawned = std::thread::Builder::new()
                        .name("pacer-native-peer".into())
                        .spawn(move || {
                            this.serve(id, stream);
                            this.close(id);
                        });
                    if spawned.is_err() {
                        self.close(id);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    }

    fn close(&self, id: u64) {
        if let Some(stream) = lock(&self.streams).remove(&id) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        lock(&self.sessions).remove(&id);
        self.authority.closed(id);
        // Dropping the senders fails every effect still waiting on this connection.
        lock(&self.effects).retain(|_, pending| pending.connection != id);
        self.active.fetch_sub(1, Ordering::SeqCst);
    }

    /// Logs a refused hello once per reason per 5 minutes. Returns whether it logged.
    pub fn log_hello_refusal(&self, reason: &'static str, now: Instant) -> bool {
        let mut log = lock(&self.hello_log);
        if log
            .get(reason)
            .is_some_and(|last| now.duration_since(*last) < HELLO_LOG_INTERVAL)
        {
            return false;
        }
        log.insert(reason, now);
        drop(log);
        (self.config.log)(&format!("pacer: native hello rejected: {reason}"));
        true
    }

    fn refuse_hello(&self, reason: &'static str) {
        self.log_hello_refusal(reason, Instant::now());
    }

    /// Live registered sessions.
    pub fn sessions(&self) -> Vec<Session> {
        lock(&self.sessions)
            .values()
            .map(|live| live.session.clone())
            .collect()
    }

    fn write(writer: &Mutex<UnixStream>, value: &Value) -> bool {
        frame::write_value(&mut *lock(writer), value).is_ok()
    }

    /// Sends an effect (`maintenance`, `shutdown`, `resume`) to a registered desktop and waits
    /// up to 10 s for its `effect-ack`. A `shutdown` is confirmed with `effect-accepted`.
    pub fn effect(
        &self,
        connection: u64,
        kind: &'static str,
        binding: Option<&Binding>,
    ) -> Result<(), Refusal> {
        self.effect_with_plan(connection, kind, binding, None)
    }

    /// Adoption reconnect includes the authenticated durable plan in the desktop effect.
    pub fn effect_with_plan(
        &self,
        connection: u64,
        kind: &'static str,
        binding: Option<&Binding>,
        plan: Option<&Value>,
    ) -> Result<(), Refusal> {
        let denied = Refusal("effect unavailable");
        let writer = lock(&self.sessions)
            .get(&connection)
            .filter(|live| live.session.role == Role::Desktop)
            .map(|live| live.writer.clone())
            .ok_or(denied)?;
        let effect_id = uuid::Uuid::new_v4().to_string();
        let (done, acked) = mpsc::channel();
        let confirm_exit = matches!(kind, "shutdown" | "fixture-shutdown")
            || (kind == "adoption-reconnect" && plan.is_some_and(|p| p["recovery"] == true));
        lock(&self.effects).insert(
            effect_id.clone(),
            Pending {
                connection,
                confirm_exit,
                done,
            },
        );
        let mut frame = json!({"schema":1,"kind":kind,"effectId":effect_id});
        if let Some(binding) = binding {
            frame["binding"] = json!(binding);
        }
        if let Some(plan) = plan {
            frame["plan"] = plan.clone();
        }
        let sent = Self::write(&writer, &frame);
        let result = if sent {
            acked
                .recv_timeout(self.config.effect_timeout)
                .map_err(|_| denied)
        } else {
            Err(denied)
        };
        lock(&self.effects).remove(&effect_id);
        result
    }

    fn serve(&self, id: u64, mut stream: UnixStream) {
        let Ok(credentials) = peer_credentials(&stream) else {
            return;
        };
        if credentials.uid != own_uid() {
            self.refuse_hello("verifyPeer: uid");
            return;
        }
        let Some(session) = self.handshake(id, &mut stream, &credentials) else {
            return;
        };
        let mut sequence = 0_u64;
        while !self.stop.load(Ordering::SeqCst) {
            // A whole request must arrive within the idle limit, not merely one byte of it.
            let idle = Instant::now() + self.config.idle_timeout;
            let Ok(Some(value)) = frame::read_value_until(&stream, idle) else {
                return;
            };
            let Some(request) = control::parse_request(&value) else {
                return;
            };
            if request.session_id != session.session_id
                || Some(request.sequence) != sequence.checked_add(1)
            {
                return;
            }
            sequence = request.sequence;
            if verify_peer(
                self.code.as_ref(),
                &credentials,
                session.role,
                Some(&session.process),
            )
            .is_err()
            {
                return;
            }
            if !self.respond(id, &session, &request) {
                return;
            }
        }
    }

    fn writer(&self, id: u64) -> Option<Arc<Mutex<UnixStream>>> {
        lock(&self.sessions)
            .get(&id)
            .map(|live| live.writer.clone())
    }

    fn respond(&self, id: u64, session: &Session, request: &Request) -> bool {
        let Some(writer) = self.writer(id) else {
            return false;
        };
        if request.kind == "heartbeat" {
            return Self::write(&writer, &control::alive(request.sequence));
        }
        if control::request_role(&request.kind).is_some_and(|role| role != session.role) {
            return false;
        }
        if request.kind == "effect-ack" {
            let effect_id = request
                .body
                .get("effectId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            // Only the connection the effect went to may settle it.
            let pending = {
                let mut effects = lock(&self.effects);
                if effects.get(effect_id).is_none_or(|p| p.connection != id) {
                    return false;
                }
                effects.remove(effect_id)
            };
            let Some(pending) = pending else {
                return false;
            };
            if pending.confirm_exit
                && !Self::write(
                    &writer,
                    &json!({"schema":1,"kind":"effect-accepted","effectId":effect_id}),
                )
            {
                return false;
            }
            return pending.done.send(()).is_ok();
        }
        if session.role == Role::Helper && !(self.config.verify_service)() {
            return false;
        }
        match self.authority.handle(session, request, self) {
            Ok(Reply::Frame(value)) => Self::write(&writer, &value),
            Ok(Reply::FrameThenShutdown(value)) => {
                let sent = Self::write(&writer, &value);
                if sent {
                    (self.config.shutdown)();
                }
                sent
            }
            Err(_) => false,
        }
    }

    fn handshake(
        &self,
        id: u64,
        stream: &mut UnixStream,
        credentials: &PeerCredentials,
    ) -> Option<Session> {
        let deadline = Instant::now() + self.config.hello_timeout;
        let _ = stream.set_write_timeout(Some(self.config.hello_timeout));
        let nonce = crate::validate::random_nonce().ok()?;
        let challenge = control::challenge(
            &nonce,
            &self.config.service,
            &self.config.version,
            self.config.port,
        );
        frame::write_value(stream, &challenge).ok()?;
        // One deadline for the whole hello, however it is split across reads. Framing errors,
        // timeouts and a silent close end the connection without a log line.
        let value = frame::read_value_until(stream, deadline).ok()??;
        if Instant::now() >= deadline {
            return None;
        }
        let refused = |reason| {
            self.refuse_hello(reason);
            None
        };
        let Some(hello) = control::parse_hello(&value) else {
            return refused("helloSchema");
        };
        if hello.challenge != nonce {
            return refused("challenge mismatch");
        }
        let peer = match verify_peer(self.code.as_ref(), credentials, hello.role, None) {
            Ok(peer) => peer,
            Err(reason) => return refused(verify_reason(reason)),
        };
        if !(self.config.verify_service)() {
            return refused("verifyService");
        }
        if hello.ticket.is_some() && hello.adoption.is_some() {
            return refused("ticket and adoption");
        }
        let admission = match hello.role {
            Role::Desktop => match self.authority.admit_desktop(&peer, &hello) {
                Ok(admission) => admission,
                Err(Refusal(reason)) => return refused(reason),
            },
            _ if hello.ticket.is_some() || hello.adoption.is_some() => {
                return refused("adoption/ticket verification");
            }
            _ => DesktopAdmission::default(),
        };
        if let Err(reason) = verify_peer(
            self.code.as_ref(),
            credentials,
            hello.role,
            Some(&peer.process),
        ) {
            return refused(verify_reason(reason));
        }
        let session = Session {
            connection: id,
            role: hello.role,
            process: peer.process,
            executable: peer.executable,
            session_id: admission
                .session_id
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            client_id: uuid::Uuid::new_v4().to_string(),
            installation: admission.installation,
        };
        let writer = Arc::new(Mutex::new(stream.try_clone().ok()?));
        let registered = control::registered(
            &hello.nonce,
            &session.session_id,
            &session.client_id,
            &self.config.version,
            session.installation.as_ref(),
        );
        if self.stop.load(Ordering::SeqCst) {
            return None;
        }
        // Registered before the frame goes out, so the peer's first request finds its session.
        lock(&self.sessions).insert(
            id,
            Live {
                session: session.clone(),
                writer: writer.clone(),
            },
        );
        // Before the frame goes out, so the peer's first request finds the authority's state;
        // a failed write ends the connection, which reports `closed`.
        self.authority.registered(&session);
        if !Self::write(&writer, &registered) {
            lock(&self.sessions).remove(&id);
            return None;
        }
        Some(session)
    }
}

fn verify_reason(reason: &'static str) -> &'static str {
    match reason {
        "uid" => "verifyPeer: uid",
        "process" => "verifyPeer: process",
        "process incarnation" => "verifyPeer: process incarnation",
        _ => "verifyPeer: code requirement",
    }
}

#[cfg(test)]
#[path = "tests/channel.rs"]
mod tests;
