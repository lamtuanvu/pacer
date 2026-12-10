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
use std::collections::{BTreeMap, VecDeque};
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
    hello: bool,
}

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
            && conn.hello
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
                    && let Some(reply) = self.driver.respond_static(&msg, &self.launch.profile)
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
            hello: false,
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
        }
    }

    fn replay(&mut self, from_seq: u64) {
        let mut torn = 0;
        let mut failed = false;
        if let Some(conn) = &mut self.conn {
            let stream = &mut conn.stream;
            let _ = journal::each_from(
                self.dir,
                from_seq,
                &mut |line| {
                    failed = write_frame(stream, &FromWrapper::Line(line)).is_err();
                    !failed
                },
                &mut torn,
            );
        }
        if failed {
            self.conn = None;
            return;
        }
        let seq = self.journal.last_seq();
        self.reply(&FromWrapper::Live { seq });
        if let Some(conn) = &mut self.conn {
            conn.hello = true;
        }
    }

    fn on_send(&mut self, msg: Value) {
        if let Some(why) = bad_service_id(&msg) {
            return self.error("bad_id", why);
        }
        if serde_json::to_vec(&msg).map_or(0, |b| b.len()) > MAX_TURN_BYTES {
            return self.error("too_large", "a message is capped at 8 MiB");
        }
        if self.exited.is_some() || self.stdin.is_none() {
            return self.error("agent_gone", "the agent has exited");
        }
        let _ = self.write(&msg);
    }

    /// The main loop; returns once the agent has exited and its output drained.
    fn run(&mut self) {
        loop {
            let ev = self
                .pending
                .pop_front()
                .or_else(|| self.rx.recv_timeout(TICK).ok());
            if let Some(ev) = ev {
                self.handle(ev);
            }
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

/// A service-originated JSON-RPC request or control request must carry an
/// `s-` string id, so it can never collide with the wrapper's `w-` ids.
/// Responses (answers to the agent's own requests) keep the agent's ids.
fn bad_service_id(msg: &Value) -> Option<&'static str> {
    let obj = msg.as_object()?;
    let prefixed = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .is_some_and(|s| s.starts_with("s-"))
    };
    if obj.contains_key("method") && obj.contains_key("id") && !prefixed(obj.get("id")) {
        return Some("a request id from the service must be a string starting with s-");
    }
    if obj.get("type").and_then(Value::as_str) == Some("control_request")
        && !prefixed(obj.get("request_id"))
    {
        return Some("a control request_id from the service must be a string starting with s-");
    }
    None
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

/// What stands between `posix_spawn` and the agent: the gate.
struct Gate {
    writer: std::fs::File,
}

impl Gate {
    fn release(mut self) -> std::io::Result<()> {
        self.writer.write_all(b"g")?;
        self.writer.flush()
    }
}

struct Spawned {
    pid: Pid,
    gate: Gate,
    stdin: std::fs::File,
    stdout: std::fs::File,
}

fn spawn_exec(
    dir: &Path,
    launch: &Launch,
    env: &[(String, String)],
) -> crate::error::Result<Spawned> {
    let exe = std::env::current_exe()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let (gate_r, gate_w) = std::io::pipe()?;
    let (in_r, in_w) = std::io::pipe()?;
    let (out_r, out_w) = std::io::pipe()?;
    let stderr = create_new_private(&dir.join("stderr"))?;
    let (gate_r, in_r, out_w, stderr): (OwnedFd, OwnedFd, OwnedFd, OwnedFd) = (
        high(OwnedFd::from(gate_r))?,
        high(OwnedFd::from(in_r))?,
        high(OwnedFd::from(out_w))?,
        high(OwnedFd::from(stderr))?,
    );
    let mut argv = vec![
        exe.display().to_string(),
        "_attempt-exec".into(),
        launch.umask.clone().unwrap_or_else(|| "-".into()),
        launch.cwd.display().to_string(),
    ];
    argv.extend(launch.argv.iter().cloned());
    let pid = spawn::spawn(&Spawn {
        exe: &exe,
        argv: &argv,
        env,
        fds: &[
            (in_r.as_fd(), 0),
            (out_w.as_fd(), 1),
            (stderr.as_fd(), 2),
            (gate_r.as_fd(), 3),
        ],
        isolation: Isolation::Group,
    })?;
    Ok(Spawned {
        pid,
        gate: Gate {
            writer: std::fs::File::from(OwnedFd::from(gate_w)),
        },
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
    let _ = umask(Mode::from_bits_truncate(0o077));
    if !is_fresh(dir) {
        log(dir, "refusing to start: the attempt directory is not fresh");
        return 2;
    }
    if write_private(&dir.join("pid"), std::process::id().to_string().as_bytes()).is_err() {
        return EXIT_WRAPPER_FAILED;
    }
    match attempt(dir, drivers) {
        Ok(code) => code,
        Err(e) => {
            log(dir, &format!("wrapper failed: {e}"));
            write_failure(dir, "wrapper_failed", &e.to_string());
            write_exit(dir, EXIT_WRAPPER_FAILED);
            EXIT_WRAPPER_FAILED
        }
    }
}

fn attempt(dir: &Path, drivers: &Drivers) -> crate::error::Result<i32> {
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
    let result = attempt_bound(dir, &launch, driver, listener, &env);
    let _ = std::fs::remove_file(&socket_path);
    result
}

fn attempt_bound(
    dir: &Path,
    launch: &Launch,
    driver: Arc<dyn AgentDriver>,
    listener: UnixListener,
    env: &[(String, String)],
) -> crate::error::Result<i32> {
    // Signals are blocked before any thread exists, so every thread inherits
    // the mask and only the signal thread receives them.
    let mut signals = SigSet::empty();
    for sig in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP] {
        signals.add(sig);
    }
    signals.thread_block()?;
    let journal = Journal::create(dir, launch.journal_cap())?;
    let spawned = spawn_exec(dir, launch, env)?;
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
        let stdin = spawned.stdin;
        move || write_agent_lines(stdin, stdin_rx)
    });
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
    // The agent runs from here on: exactly one per attempt.
    if spawned.gate.release().is_err() {
        let _ = killpg(spawned.pid, Signal::SIGKILL);
        let _ = waitpid(spawned.pid, None);
        return Err(invalid_gate());
    }
    let spec = LaunchSpec {
        argv: launch.argv.clone(),
        env: BTreeMap::new(),
        profile: launch.profile.clone(),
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
/// become the agent. fd 3 is the gate; end-of-file means the wrapper died
/// before releasing it, and no agent runs.
pub fn run_attempt_exec(args: &[String]) -> i32 {
    use std::os::unix::process::CommandExt;
    let [mask, cwd, program, rest @ ..] = args else {
        eprintln!("usage: pacer _attempt-exec <umask|-> <cwd> <argv...>");
        return 2;
    };
    let mut byte = [0u8; 1];
    match std::fs::File::open("/dev/fd/3").and_then(|mut gate| gate.read(&mut byte)) {
        Ok(1) => {}
        // EOF: the wrapper is gone and never released the gate.
        Ok(_) => return 0,
        Err(e) => {
            eprintln!("pacer: the gate cannot be read: {e}");
            return 0;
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

    #[test]
    fn service_ids_must_carry_the_prefix() {
        assert!(bad_service_id(&json!({"method":"turn/start","id":7})).is_some());
        assert!(bad_service_id(&json!({"method":"turn/start","id":"w-1"})).is_some());
        assert!(bad_service_id(&json!({"method":"turn/start","id":"s-1"})).is_none());
        assert!(bad_service_id(&json!({"type":"control_request","request_id":"x"})).is_some());
        assert!(bad_service_id(&json!({"type":"control_request","request_id":"s-9"})).is_none());
        // A response keeps the agent's id.
        assert!(bad_service_id(&json!({"id":7,"result":{}})).is_none());
        assert!(bad_service_id(&json!({"type":"user","text":"hi"})).is_none());
    }

    #[test]
    fn non_json_agent_output_is_kept_raw() {
        assert_eq!(parse_agent_line(b"not json", 0), json!({"_raw":"not json"}));
        assert_eq!(parse_agent_line(b"{\"a\":1}", 0), json!({"a":1}));
        assert_eq!(parse_agent_line(b"xxxx", 10), json!({"_oversize":14}));
    }
}
