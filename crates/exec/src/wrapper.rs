//! `pacer _attempt <dir>`: the process that owns one attempt.
//!
//! The wrapper outlives the service. It owns the agent's stdin and stdout
//! pipes, so a service restart never closes them; journals every message in
//! both directions; answers permission requests from the profile; and serves
//! one service connection at a time over the control socket.
//!
//! Order (design §3.5, steps 3-4): write `pid`; read `launch.json` and the
//! secrets frame; bind the socket; spawn `_attempt-exec` in its own process
//! group behind the fd-3 gate; write `child`; release the gate; run the
//! driver handshake; write `started`.

use crate::driver::{
    AdapterError, AgentDriver, Channel, Dir, DriverState, Drivers, JournalLine, LaunchSpec, TurnRef,
};
use crate::frames::{FromWrapper, MAX_TURN_BYTES, ToWrapper, read_frame, write_frame};
use crate::journal::{self, Append, Journal};
use crate::launch::{Launch, create_new_private, is_fresh};
use crate::procs::{self, Ended};
use crate::socket;
use crate::spawn::{self, Isolation, Spawn, high};
use nix::sys::signal::{SigSet, Signal, killpg};
use nix::sys::stat::{Mode, umask};
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::Pid;
use pacer_foundation::fsutil::write_private;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::{BufReader, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(25);
const TERM_TO_KILL: Duration = Duration::from_secs(5);
const DRAIN: Duration = Duration::from_secs(1);
/// One agent output line is journaled whole up to this size; more is dropped
/// (and noted) so a runaway line cannot exhaust memory.
const MAX_AGENT_LINE: usize = 16 * 1024 * 1024;
/// The exit code of a wrapper that failed before an agent ran.
const EXIT_WRAPPER_FAILED: i32 = 70;

pub fn log(dir: &Path, text: &str) {
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(dir.join("wrapper.log"))
    {
        let _ = writeln!(f, "{} {text}", journal::now_ms());
    }
}

pub fn write_exit(dir: &Path, code: i32) {
    let _ = write_private(&dir.join("exit"), code.to_string().as_bytes());
}

fn write_failure(dir: &Path, code: &str, message: &str) {
    let _ = write_private(
        &dir.join("failure"),
        json!({"code": code, "message": message})
            .to_string()
            .as_bytes(),
    );
}

enum Ev {
    AgentLine(Vec<u8>, usize),
    AgentEof,
    Conn(UnixStream),
    Frame(u64, ToWrapper),
    Closed(u64),
    Signal,
}

struct Conn {
    id: u64,
    stream: UnixStream,
    connected_at: Instant,
    /// `hello` was received; the replay may still be streaming.
    hello: bool,
    /// The replay is done: this connection now receives every new line.
    live: bool,
    replay: Option<journal::Reader>,
}

/// A connection that sends no `hello` within this long is dropped (N10).
const HELLO_WITHIN: Duration = Duration::from_secs(5);
/// Replay lines sent per loop pass, so a long journal never stalls the loop.
const REPLAY_CHUNK: usize = 256;

struct Stopping {
    stage: u8,
    since: Instant,
    grace: Duration,
}

struct Core<'a> {
    dir: &'a Path,
    launch: &'a Launch,
    driver: Arc<dyn AgentDriver>,
    journal: Journal,
    state: DriverState,
    rx: Receiver<Ev>,
    tx: Sender<Ev>,
    pending: VecDeque<Ev>,
    stdin: Option<Sender<Vec<u8>>>,
    conn: Option<Conn>,
    conn_ids: u64,
    ids: u64,
    /// Every service id used so far; a repeat is refused (B3).
    seen_ids: HashSet<String>,
    agent: Pid,
    exited: Option<Ended>,
    eof: bool,
    full: bool,
    stopping: Option<Stopping>,
    by_signal: bool,
    failure: Option<(String, String)>,
}

impl Channel for Core<'_> {
    fn write(&mut self, msg: &Value) -> Result<(), AdapterError> {
        self.record(Dir::In, msg.clone());
        self.to_agent(msg);
        Ok(())
    }

    fn read(&mut self, timeout: Duration) -> Result<Option<Value>, AdapterError> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(Ev::AgentLine(bytes, dropped)) => {
                    let msg = parse_agent_line(&bytes, dropped);
                    self.record(Dir::Out, msg.clone());
                    return Ok(Some(msg));
                }
                Ok(Ev::AgentEof) => {
                    self.eof = true;
                    return Err(AdapterError::Closed);
                }
                Ok(ev @ Ev::Signal) => {
                    self.pending.push_back(ev);
                    return Err(AdapterError::Protocol("terminated".into()));
                }
                Ok(other) => self.pending.push_back(other),
                Err(_) => return Ok(None),
            }
        }
    }

    fn next_id(&mut self) -> String {
        self.ids += 1;
        format!("w-{}", self.ids)
    }
}

fn parse_agent_line(bytes: &[u8], dropped: usize) -> Value {
    if dropped > 0 {
        return json!({"_oversize": bytes.len() + dropped});
    }
    match serde_json::from_slice::<Value>(bytes) {
        Ok(v) => v,
        Err(_) => json!({"_raw": String::from_utf8_lossy(bytes)}),
    }
}

impl Core<'_> {
    fn to_agent(&self, msg: &Value) {
        if let Some(tx) = &self.stdin
            && let Ok(mut bytes) = serde_json::to_vec(msg)
        {
            bytes.push(b'\n');
            let _ = tx.send(bytes);
        }
    }

    fn record(&mut self, dir: Dir, msg: Value) -> Option<JournalLine> {
        if self.full {
            return None;
        }
        match self.journal.append(dir, msg) {
            Ok(Append::Written(line)) => {
                self.driver.decode(&line, &mut self.state);
                self.broadcast(&line);
                Some(line)
            }
            Ok(Append::Full) => {
                let cap = self.launch.journal_cap();
                let size = if cap.is_multiple_of(1 << 20) {
                    format!("{} MiB", cap >> 20)
                } else {
                    format!("{cap} bytes")
                };
                self.fail(
                    "protocol_journal_full",
                    format!("protocol journal full ({size})"),
                );
                None
            }
            Err(e) => {
                self.fail("protocol_journal_error", format!("protocol journal: {e}"));
                None
            }
        }
    }

    /// The attempt fails: no more journaling, the turn is interrupted and the
    /// agent stopped.
    fn fail(&mut self, code: &str, message: String) {
        self.full = true;
        write_failure(self.dir, code, &message);
        log(self.dir, &message);
        self.failure = Some((code.into(), message));
        self.begin_stop(Duration::from_millis(self.launch.stop_grace_ms()));
    }

    fn broadcast(&mut self, line: &JournalLine) {
        if let Some(conn) = &mut self.conn
            && conn.live
            && write_frame(&mut conn.stream, &FromWrapper::Line(line.clone())).is_err()
        {
            self.conn = None;
        }
    }

    fn reply(&mut self, frame: &FromWrapper) {
        if let Some(conn) = &mut self.conn
            && write_frame(&mut conn.stream, frame).is_err()
        {
            self.conn = None;
        }
    }

    fn error(&mut self, code: &str, message: &str) {
        self.reply(&FromWrapper::Error {
            code: code.into(),
            message: message.into(),
        });
    }

    fn turn_ref(&self) -> TurnRef {
        TurnRef {
            id: self
                .state
                .0
                .get("turn")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        }
    }

    /// DROP9: the driver's interrupt, `grace`, SIGTERM to the group, 5 s,
    /// SIGKILL. Idempotent.
    fn begin_stop(&mut self, grace: Duration) {
        if self.stopping.is_some() || self.exited.is_some() {
            return;
        }
        self.stopping = Some(Stopping {
            stage: 0,
            since: Instant::now(),
            grace,
        });
        let driver = self.driver.clone();
        let turn = self.turn_ref();
        let _ = driver.interrupt(self, &turn);
    }

    fn advance_stop(&mut self) {
        let agent = self.agent;
        let Some(stop) = &mut self.stopping else {
            return;
        };
        let due = match stop.stage {
            0 => stop.grace,
            1 => TERM_TO_KILL,
            _ => return,
        };
        if stop.since.elapsed() < due {
            return;
        }
        let sig = if stop.stage == 0 {
            Signal::SIGTERM
        } else {
            Signal::SIGKILL
        };
        stop.stage += 1;
        stop.since = Instant::now();
        let _ = killpg(agent, sig);
    }

    fn poll_agent(&mut self) {
        if self.exited.is_some() {
            return;
        }
        self.exited = match waitpid(self.agent, Some(WaitPidFlag::WNOHANG)) {
            Ok(WaitStatus::StillAlive) | Err(nix::errno::Errno::EINTR) => None,
            Ok(WaitStatus::Exited(_, code)) => Some(Ended::Code(code)),
            Ok(WaitStatus::Signaled(_, sig, _)) => Some(Ended::Signal(sig as i32)),
            Ok(_) => None,
            Err(_) => Some(Ended::Code(EXIT_WRAPPER_FAILED)),
        };
        if self.exited.is_some() {
            // The agent is gone: its pipe is closed and strays in its group go.
            self.stdin = None;
            if procs::group_exists(self.agent.as_raw()) {
                let _ = killpg(self.agent, Signal::SIGKILL);
            }
        }
    }

    fn handle(&mut self, ev: Ev) {
        match ev {
            Ev::AgentLine(bytes, dropped) => {
                let msg = parse_agent_line(&bytes, dropped);
                self.record(Dir::Out, msg.clone());
                if self.exited.is_none()
                    && let Some(reply) = self
                        .driver
                        .respond_static(&msg, &self.launch.profile.profile())
                {
                    let _ = self.write(&reply);
                }
            }
            Ev::AgentEof => self.eof = true,
            Ev::Signal => {
                self.by_signal = true;
                self.begin_stop(Duration::from_millis(self.launch.stop_grace_ms()));
            }
            Ev::Conn(stream) => self.accept(stream),
            Ev::Closed(id) => {
                if self.conn.as_ref().is_some_and(|c| c.id == id) {
                    self.conn = None;
                }
            }
            Ev::Frame(id, frame) => {
                if self.conn.as_ref().is_some_and(|c| c.id == id) {
                    self.on_frame(frame);
                }
            }
        }
    }

    fn accept(&mut self, mut stream: UnixStream) {
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        if self.conn.is_some() {
            let _ = write_frame(
                &mut stream,
                &FromWrapper::Error {
                    code: "busy".into(),
                    message: "another connection owns this attempt".into(),
                },
            );
            return;
        }
        let Ok(reader) = stream.try_clone() else {
            return;
        };
        self.conn_ids += 1;
        let id = self.conn_ids;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            while let Ok(Some(frame)) = read_frame::<ToWrapper>(&mut reader) {
                if tx.send(Ev::Frame(id, frame)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Ev::Closed(id));
        });
        self.conn = Some(Conn {
            id,
            stream,
            connected_at: Instant::now(),
            hello: false,
            live: false,
            replay: None,
        });
    }

    fn on_frame(&mut self, frame: ToWrapper) {
        let hello = self.conn.as_ref().is_some_and(|c| c.hello);
        match frame {
            ToWrapper::Hello { from_seq } => {
                if hello {
                    return self.error("duplicate_hello", "hello was already sent");
                }
                self.replay(from_seq);
            }
            _ if !hello => {
                self.error("hello_required", "the first frame must be hello");
                self.conn = None;
            }
            ToWrapper::Send { msg } => self.on_send(msg),
            ToWrapper::Stop { grace_ms } => self.begin_stop(Duration::from_millis(grace_ms)),
            ToWrapper::Close => self.close_input(),
        }
    }

    /// The done rule's close (R3-B2): the driver may write a last message, then the agent's
    /// stdin is closed once everything queued has been written. Idempotent.
    fn close_input(&mut self) {
        if self.stdin.is_none() {
            return;
        }
        let driver = self.driver.clone();
        driver.close(self);
        self.stdin = None;
    }

    fn replay(&mut self, from_seq: u64) {
        let reader = journal::Reader::open(self.dir, from_seq).ok().flatten();
        if let Some(conn) = &mut self.conn {
            conn.hello = true;
            conn.replay = reader;
        }
    }

    fn replaying(&self) -> bool {
        self.conn.as_ref().is_some_and(|c| c.hello && !c.live)
    }

    /// Send up to `REPLAY_CHUNK` replay lines; at the end of the journal,
    /// send `live` and turn on the stream. Runs between loop passes (N12).
    fn pump_replay(&mut self) {
        let Some(conn) = &mut self.conn else {
            return;
        };
        if !conn.hello || conn.live {
            return;
        }
        let mut failed = false;
        let mut done = conn.replay.is_none();
        if let Some(reader) = &mut conn.replay {
            for _ in 0..REPLAY_CHUNK {
                match reader.next_line() {
                    Ok(Some(line)) => {
                        if write_frame(&mut conn.stream, &FromWrapper::Line(line)).is_err() {
                            failed = true;
                            break;
                        }
                    }
                    _ => {
                        done = true;
                        break;
                    }
                }
            }
        }
        if failed {
            self.conn = None;
            return;
        }
        if done {
            let seq = self.journal.last_seq();
            if let Some(conn) = &mut self.conn {
                conn.replay = None;
                conn.live = true;
            }
            self.reply(&FromWrapper::Live { seq });
        }
    }

    fn drop_silent_connection(&mut self) {
        if self
            .conn
            .as_ref()
            .is_some_and(|c| !c.hello && c.connected_at.elapsed() > HELLO_WITHIN)
        {
            self.error("hello_required", "no hello within 5 seconds");
            self.conn = None;
        }
    }

    fn on_send(&mut self, msg: Value) {
        let id = match check_service_message(&msg, &self.seen_ids) {
            Ok(id) => id,
            Err((code, why)) => return self.error(code, why),
        };
        if serde_json::to_vec(&msg).map_or(0, |b| b.len()) > MAX_TURN_BYTES {
            return self.error("too_large", "a message is capped at 8 MiB");
        }
        if self.exited.is_some() || self.stdin.is_none() {
            return self.error("agent_gone", "the agent has exited");
        }
        // The id is spent only once the message is written (R2).
        if let Some(id) = id {
            self.seen_ids.insert(id);
        }
        let _ = self.write(&msg);
    }

    /// The main loop; returns once the agent has exited and its output drained.
    fn run(&mut self) {
        loop {
            let wait = if self.replaying() {
                Duration::ZERO
            } else {
                TICK
            };
            let ev = self
                .pending
                .pop_front()
                .or_else(|| self.rx.recv_timeout(wait).ok());
            if let Some(ev) = ev {
                self.handle(ev);
            }
            self.pump_replay();
            self.drop_silent_connection();
            self.poll_agent();
            self.advance_stop();
            self.journal.maybe_sync();
            if self.exited.is_some() {
                break;
            }
        }
        let end = Instant::now() + DRAIN;
        while !self.eof && Instant::now() < end {
            if let Ok(ev) = self.rx.recv_timeout(Duration::from_millis(20)) {
                self.handle(ev);
            }
        }
    }

    fn finish(&mut self) -> i32 {
        let ended = self.exited.unwrap_or(Ended::Code(EXIT_WRAPPER_FAILED));
        let code = if self.by_signal {
            143
        } else {
            ended.exit_code()
        };
        self.journal.sync();
        write_exit(self.dir, code);
        let failure = self.failure.as_ref().map(|(c, _)| c.clone());
        self.reply(&FromWrapper::Exit { code, failure });
        if let Some(conn) = &self.conn {
            let _ = conn.stream.shutdown(std::net::Shutdown::Write);
        }
        code
    }
}

/// What the service may send (B3, N11): a JSON object; a request or control
/// request carries a fresh `s-` string id (never one used before, so ids stay
/// unique across reconnects); a response may answer an agent request but not
/// impersonate one of the wrapper's own `w-` ids.
fn check_service_message(
    msg: &Value,
    seen: &HashSet<String>,
) -> Result<Option<String>, (&'static str, &'static str)> {
    let Some(obj) = msg.as_object() else {
        return Err(("bad_message", "a message must be a JSON object"));
    };
    let id_of = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
    let fresh = |id: Option<String>, what| match id {
        Some(id) if id.starts_with("s-") => {
            if seen.contains(&id) {
                Err(("duplicate_id", "that id was already used"))
            } else {
                Ok(Some(id))
            }
        }
        _ => Err(("bad_id", what)),
    };
    if obj.contains_key("method") && obj.contains_key("id") {
        return fresh(
            id_of(obj.get("id")),
            "a request id from the service must be a string starting with s-",
        );
    }
    if obj.get("type").and_then(Value::as_str) == Some("control_request") {
        return fresh(
            id_of(obj.get("request_id")),
            "a control request_id from the service must be a string starting with s-",
        );
    }
    if !obj.contains_key("method")
        && (obj.contains_key("result") || obj.contains_key("error"))
        && id_of(obj.get("id")).is_some_and(|id| id.starts_with("w-"))
    {
        return Err(("bad_id", "a response may not use a w- id"));
    }
    Ok(None)
}

fn read_agent_lines(out: std::fs::File, tx: Sender<Ev>) {
    let mut reader = BufReader::new(out);
    let mut line = Vec::new();
    let mut dropped = 0usize;
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for &b in &chunk[..n] {
            if b == b'\n' {
                if tx
                    .send(Ev::AgentLine(std::mem::take(&mut line), dropped))
                    .is_err()
                {
                    return;
                }
                dropped = 0;
            } else if line.len() < MAX_AGENT_LINE {
                line.push(b);
            } else {
                dropped += 1;
            }
        }
    }
    if !line.is_empty() {
        let _ = tx.send(Ev::AgentLine(line, dropped));
    }
    let _ = tx.send(Ev::AgentEof);
}

fn write_agent_lines(mut stdin: std::fs::File, rx: Receiver<Vec<u8>>) {
    while let Ok(bytes) = rx.recv() {
        if stdin
            .write_all(&bytes)
            .and_then(|()| stdin.flush())
            .is_err()
        {
            return;
        }
    }
}

/// The environment the agent gets: the wrapper's own, the keys from fd 3, and
/// `PWD`. The wrapper itself never holds the keys in its environment.
fn agent_env(launch: &Launch, secrets: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    env.extend(secrets.iter().map(|(k, v)| (k.clone(), v.clone())));
    env.insert("PWD".into(), launch.cwd.display().to_string());
    env.into_iter().collect()
}

fn open_secrets(launch: &Launch) -> crate::error::Result<BTreeMap<String, String>> {
    if !launch.secrets {
        return Ok(BTreeMap::new());
    }
    // Descriptor 3 is the secrets pipe. `/dev/fd/3` reopens it without `unsafe`.
    let mut file = std::fs::File::open("/dev/fd/3")?;
    crate::secrets::read(&mut file)
}

struct Spawned {
    pid: Pid,
    stdin: std::fs::File,
    stdout: std::fs::File,
}

fn spawn_exec(
    dir: &Path,
    launch: &Launch,
    env: &[(String, String)],
    original_umask: u32,
) -> crate::error::Result<Spawned> {
    let exe = std::env::current_exe()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let (in_r, in_w) = std::io::pipe()?;
    let (out_r, out_w) = std::io::pipe()?;
    let stderr = create_new_private(&dir.join("stderr"))?;
    let (in_r, out_w, stderr): (OwnedFd, OwnedFd, OwnedFd) = (
        high(OwnedFd::from(in_r))?,
        high(OwnedFd::from(out_w))?,
        high(OwnedFd::from(stderr))?,
    );
    let mut argv = vec![
        exe.display().to_string(),
        "_attempt-exec".into(),
        // No `umask` in launch.json: the agent gets the umask the wrapper was
        // started with, not the wrapper's own private 077 (B1).
        launch
            .umask
            .clone()
            .unwrap_or_else(|| format!("{original_umask:04o}")),
        launch.cwd.display().to_string(),
    ];
    argv.extend(launch.argv.iter().cloned());
    let pid = spawn::spawn(&Spawn {
        exe: &exe,
        argv: &argv,
        env,
        fds: &[(in_r.as_fd(), 0), (out_w.as_fd(), 1), (stderr.as_fd(), 2)],
        isolation: Isolation::Group,
    })?;
    Ok(Spawned {
        pid,
        stdin: std::fs::File::from(OwnedFd::from(in_w)),
        stdout: std::fs::File::from(OwnedFd::from(out_r)),
    })
}

fn write_child(dir: &Path, pid: Pid) -> crate::error::Result<()> {
    let proc = procs::lookup(pid.as_raw())
        .ok_or_else(|| crate::error::invalid("the agent process cannot be identified"))?;
    let birth = proc
        .birth()
        .ok_or_else(|| crate::error::invalid("the agent's birth time cannot be read"))?;
    let at = journal::now_ms() / 1000;
    let body = json!({
        "pid": pid.as_raw(),
        "pgid": proc.pgid,
        "birth": birth,
        "lstart": proc.lstart,
        "at": at,
    });
    write_private(&dir.join("child"), body.to_string().as_bytes())?;
    Ok(())
}

/// Run one attempt. Returns the process exit code (also the `exit` receipt).
pub fn run_attempt(dir: &Path, drivers: &Drivers) -> i32 {
    // The wrapper's own files are private; the agent gets the umask we were
    // started with (or `launch.umask`).
    let original = umask(Mode::from_bits_truncate(0o077)).bits() as u32;
    if !is_fresh(dir) {
        log(dir, "refusing to start: the attempt directory is not fresh");
        return 2;
    }
    // `pid` is the lock: created exclusively, before anything else is written.
    // A second wrapper on the same directory loses here and writes no receipt.
    match create_new_private(&dir.join("pid")) {
        Ok(mut f) => {
            if f.write_all(std::process::id().to_string().as_bytes())
                .is_err()
            {
                return EXIT_WRAPPER_FAILED;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            log(
                dir,
                "refusing to start: another wrapper owns this directory",
            );
            return 2;
        }
        Err(_) => return EXIT_WRAPPER_FAILED,
    }
    match attempt(dir, drivers, original) {
        Ok(code) => code,
        Err(e) => {
            log(dir, &format!("wrapper failed: {e}"));
            write_failure(dir, "wrapper_failed", &e.to_string());
            write_exit(dir, EXIT_WRAPPER_FAILED);
            EXIT_WRAPPER_FAILED
        }
    }
}

fn attempt(dir: &Path, drivers: &Drivers, original_umask: u32) -> crate::error::Result<i32> {
    use crate::error::invalid;
    let launch = Launch::read(dir)?;
    let driver = drivers
        .get(&launch.driver)
        .ok_or_else(|| invalid(format!("no driver named {}", launch.driver)))?;
    let secrets = open_secrets(&launch)?;
    let env = agent_env(&launch, &secrets);
    drop(secrets);
    // The runtime directory was checked at prepare time; check it again at
    // bind time, since the path is only a name until we hold the socket.
    if launch.socket.as_os_str().len() > crate::runtime::MAX_SOCKET_PATH {
        return Err(invalid("the control socket path is over 100 bytes"));
    }
    if let Some(parent) = launch.socket.parent() {
        crate::runtime::ensure_private_dir(parent)?;
    }
    let listener = socket::bind_fresh(&launch.socket)?;
    let socket_path = launch.socket.clone();
    let result = attempt_bound(dir, &launch, driver, listener, &env, original_umask);
    let _ = std::fs::remove_file(&socket_path);
    crate::runtime::remove_fallback_dir(&socket_path);
    result
}

fn attempt_bound(
    dir: &Path,
    launch: &Launch,
    driver: Arc<dyn AgentDriver>,
    listener: UnixListener,
    env: &[(String, String)],
    original_umask: u32,
) -> crate::error::Result<i32> {
    // Signals are blocked before any thread exists, so every thread inherits
    // the mask and only the signal thread receives them.
    let mut signals = SigSet::empty();
    for sig in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP] {
        signals.add(sig);
    }
    signals.thread_block()?;
    let journal = Journal::create(dir, launch.journal_cap())?;
    let spawned = spawn_exec(dir, launch, env, original_umask)?;
    // The agent group exists but the agent has not run: the gate is closed.
    if let Err(e) = write_child(dir, spawned.pid) {
        let _ = killpg(spawned.pid, Signal::SIGKILL);
        let _ = waitpid(spawned.pid, None);
        return Err(e);
    }
    let (tx, rx) = channel();
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            while signals.wait().is_ok() {
                if tx.send(Ev::Signal).is_err() {
                    return;
                }
            }
        });
    }
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if !socket::peer_is_us(&stream) {
                    continue;
                }
                if tx.send(Ev::Conn(stream)).is_err() {
                    return;
                }
            }
        });
    }
    let (stdin_tx, stdin_rx) = channel();
    std::thread::spawn({
        let tx = tx.clone();
        let stdout = spawned.stdout;
        move || read_agent_lines(stdout, tx)
    });
    let mut core = Core {
        dir,
        launch,
        driver: driver.clone(),
        journal,
        state: DriverState::default(),
        rx,
        tx,
        pending: VecDeque::new(),
        stdin: Some(stdin_tx),
        conn: None,
        conn_ids: 0,
        ids: 0,
        seen_ids: HashSet::new(),
        agent: spawned.pid,
        exited: None,
        eof: false,
        full: false,
        stopping: None,
        by_signal: false,
        failure: None,
    };
    // Seam (X3): hold the gate so a test can kill the wrapper before the
    // agent is released. Absent from release builds.
    #[cfg(feature = "test-seams")]
    if let Some(ms) = std::env::var("PACER_TEST_BEFORE_GATE_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        std::thread::sleep(Duration::from_millis(ms));
    }
    // The agent runs from here on: exactly one per attempt. The gate is one
    // byte on the agent's stdin; `_attempt-exec` reads it and then execs, so
    // no extra descriptor survives into the agent (N1).
    let mut stdin = spawned.stdin;
    if stdin.write_all(b"g").and_then(|()| stdin.flush()).is_err() {
        let _ = killpg(spawned.pid, Signal::SIGKILL);
        let _ = waitpid(spawned.pid, None);
        return Err(invalid_gate());
    }
    std::thread::spawn(move || write_agent_lines(stdin, stdin_rx));
    let spec = LaunchSpec {
        argv: launch.argv.clone(),
        env: BTreeMap::new(),
        profile: launch.profile.profile(),
        session: launch.session.clone(),
    };
    match driver.open(&mut core, &spec) {
        Ok(session) => {
            let _ = write_private(
                &dir.join("started"),
                (journal::now_ms() / 1000).to_string().as_bytes(),
            );
            let _ = write_private(&dir.join("harness-session"), session.id.as_bytes());
        }
        Err(e) => {
            log(dir, &format!("handshake failed: {e}"));
            core.failure = Some(("handshake_failed".into(), e.to_string()));
            write_failure(dir, "handshake_failed", &e.to_string());
            if matches!(core.pending.front(), Some(Ev::Signal)) {
                core.by_signal = true;
            }
            let _ = killpg(core.agent, Signal::SIGKILL);
        }
    }
    core.run();
    Ok(core.finish())
}

fn invalid_gate() -> crate::error::ExecError {
    crate::error::invalid("the gate could not be released")
}

/// `pacer _attempt-exec <umask|-> <cwd> <argv...>`: wait at the gate, then
/// become the agent. The gate is the first byte on stdin; end-of-file means
/// the wrapper died before releasing it, and no agent runs.
pub fn run_attempt_exec(args: &[String]) -> i32 {
    use std::os::unix::process::CommandExt;
    let [mask, cwd, program, rest @ ..] = args else {
        eprintln!("usage: pacer _attempt-exec <umask|-> <cwd> <argv...>");
        return 2;
    };
    let mut byte = [0u8; 1];
    let stdin = std::io::stdin();
    loop {
        match nix::unistd::read(stdin.as_fd(), &mut byte) {
            Ok(1) => break,
            Err(nix::errno::Errno::EINTR) => {}
            // EOF: the wrapper is gone and never released the gate.
            Ok(_) => {
                eprintln!("pacer: gate closed before release; the agent did not run");
                return 0;
            }
            Err(e) => {
                eprintln!("pacer: the gate cannot be read: {e}");
                return 0;
            }
        }
    }
    if mask != "-" {
        match u32::from_str_radix(mask, 8) {
            Ok(bits) => {
                let _ = umask(Mode::from_bits_truncate(bits as nix::libc::mode_t));
            }
            Err(_) => {
                eprintln!("pacer: bad umask {mask}");
                return 2;
            }
        }
    }
    let error = std::process::Command::new(program)
        .args(rest)
        .current_dir(cwd)
        .exec();
    eprintln!("pacer: cannot run {program}: {error}");
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => 126,
        _ => 127,
    }
}

/// The entry point for `pacer _attempt` and `pacer _attempt-exec`.
pub fn main(cmd: &str, args: &[String], drivers: &Drivers) -> i32 {
    match (cmd, args) {
        ("_attempt", [dir]) => run_attempt(Path::new(dir), drivers),
        ("_attempt", _) => {
            eprintln!("usage: pacer _attempt <run-dir>");
            2
        }
        ("_attempt-exec", args) => run_attempt_exec(args),
        _ => 2,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn check(msg: Value) -> Result<Option<String>, (&'static str, &'static str)> {
        check_service_message(&msg, &HashSet::new())
    }

    #[test]
    fn service_ids_must_carry_the_prefix() {
        assert!(check(json!({"method":"turn/start","id":7})).is_err());
        assert!(check(json!({"method":"turn/start","id":"w-1"})).is_err());
        assert!(check(json!({"method":"turn/start","id":"s-1"})).is_ok());
        assert!(check(json!({"type":"control_request","request_id":"x"})).is_err());
        assert!(check(json!({"type":"control_request","request_id":"s-9"})).is_ok());
        // A response keeps the agent's id.
        assert!(check(json!({"id":7,"result":{}})).is_ok());
        assert!(check(json!({"type":"user","text":"hi"})).is_ok());
    }

    #[test]
    fn a_repeated_id_and_odd_messages_are_refused() {
        let mut seen = HashSet::new();
        let req = json!({"method":"turn/start","id":"s-3-1"});
        // Checking does not spend the id; recording it does (R2).
        assert_eq!(
            check_service_message(&req, &seen).unwrap().as_deref(),
            Some("s-3-1")
        );
        assert!(check_service_message(&req, &seen).is_ok());
        seen.insert("s-3-1".into());
        assert_eq!(
            check_service_message(&req, &seen).unwrap_err().0,
            "duplicate_id"
        );
        assert_eq!(check(json!("text")).unwrap_err().0, "bad_message");
        assert_eq!(check(json!([1])).unwrap_err().0, "bad_message");
        assert!(check(json!({"id":"w-4","result":{}})).is_err());
        assert!(check(json!({"id":"w-4","error":{}})).is_err());
        assert!(check(json!({"id":"a-4","result":{}})).is_ok());
    }

    #[test]
    fn non_json_agent_output_is_kept_raw() {
        assert_eq!(parse_agent_line(b"not json", 0), json!({"_raw":"not json"}));
        assert_eq!(parse_agent_line(b"{\"a\":1}", 0), json!({"a":1}));
        assert_eq!(parse_agent_line(b"xxxx", 10), json!({"_oversize":14}));
    }
}
