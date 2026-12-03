//! Async viewer socket hub porting `src/session/viewers.ts` over `pacer_sessions::control::Controller`.
use pacer_sessions::{
    control::{ControlAction, Controller, valid_from},
    framing::{WireDecoder, wire},
    version::{negotiate, parse_versions},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{Notify, mpsc, oneshot},
    task::{AbortHandle, JoinHandle},
    time::Instant,
};

pub use pacer_sessions::control::DeliveryTiming;

pub mod frame_type {
    pub const HELLO: u8 = 1;
    pub const SNAPSHOT: u8 = 2;
    pub const OUTPUT: u8 = 3;
    pub const RESIZE: u8 = 4;
    pub const CONTROL: u8 = 5;
    pub const RESYNC: u8 = 6;
    pub const EXIT: u8 = 7;
    pub const TAKE: u8 = 8;
    pub const RELEASE: u8 = 9;
    pub const INPUT: u8 = 10;
    pub const SIZE: u8 = 11;
    pub const FOCUS: u8 = 12;
    pub const DELIVER: u8 = 13;
    pub const GRANTED: u8 = 14;
    pub const DELIVERED: u8 = 15;
}

const CAP: usize = 1024 * 1024;
pub const MAX_INBOUND_FRAME: usize = CAP;
pub const END_FLUSH_TIMEOUT_MS: u64 = 250;
const SLICE: usize = 64 * 1024;
const CURSOR_REPORT_MS: u64 = 2000;
const HELLO_TIMEOUT_MS: u64 = 5000;
const MAX_VIEWERS: usize = 16;

#[derive(Debug, Clone)]
pub struct HostProtocol {
    pub pacer: String,
    pub versions: [u64; 2],
}

pub type SnapshotFn = Box<dyn FnMut() -> Vec<u8> + Send>;
pub type SinceFn = Box<dyn FnMut(u64) -> Option<Vec<Vec<u8>>> + Send>;
pub type MarkerFn = Box<dyn FnMut(&str, &str) + Send>;
pub type ChangedFn = Box<dyn FnMut(usize, Option<&str>, Option<&str>) + Send>;
pub type InputFn = Box<dyn FnMut(&[u8], bool) + Send>;
pub type ResizeFn = Box<dyn FnMut(u16, u16) + Send>;
pub type ReleaseFn = Box<dyn FnMut(&str) + Send>;

pub struct HubHandlers {
    pub snapshot: SnapshotFn,
    pub since: SinceFn,
    pub marker: MarkerFn,
    pub changed: ChangedFn,
    pub input: InputFn,
    pub resize: ResizeFn,
    pub release: ReleaseFn,
}

impl Default for HubHandlers {
    fn default() -> Self {
        Self {
            snapshot: Box::new(|| wire(frame_type::SNAPSHOT, b"{}").unwrap_or_default()),
            since: Box::new(|_| None),
            marker: Box::new(|_, _| {}),
            changed: Box::new(|_, _, _| {}),
            input: Box::new(|_, _| {}),
            resize: Box::new(|_, _| {}),
            release: Box::new(|_| {}),
        }
    }
}

pub struct Hub {
    cmd_tx: mpsc::UnboundedSender<Command>,
    size: Arc<AtomicUsize>,
    summary: Arc<Mutex<(Option<String>, Option<String>)>>,
    closing: Arc<AtomicBool>,
    cursor_until_ms: Arc<AtomicU64>,
    next_conn_id: Arc<AtomicU64>,
    tasks: Arc<Mutex<HashMap<u64, (AbortHandle, AbortHandle)>>>,
    start: Instant,
    actor: JoinHandle<()>,
}

struct InboundGuard {
    counter: Arc<AtomicUsize>,
    bytes: usize,
}

impl Drop for InboundGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

fn reserve_inbound(counter: &Arc<AtomicUsize>, bytes: usize) -> Option<InboundGuard> {
    counter
        .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            cur.checked_add(bytes)
                .filter(|&next| next <= MAX_INBOUND_FRAME)
        })
        .ok()
        .map(|_| InboundGuard {
            counter: Arc::clone(counter),
            bytes,
        })
}

enum Command {
    RegisterPending {
        id: String,
        cancel: oneshot::Sender<()>,
    },
    Join {
        id: String,
        label: String,
        hello: Value,
        from: Option<u64>,
        queue: Arc<ViewerQueue>,
        _guard: InboundGuard,
    },
    Take {
        id: String,
        body: Value,
        _guard: InboundGuard,
    },
    Release {
        id: String,
        _guard: InboundGuard,
    },
    Input {
        id: String,
        bytes: Vec<u8>,
        _guard: InboundGuard,
    },
    Size {
        id: String,
        body: Value,
        _guard: InboundGuard,
    },
    Focus {
        id: String,
        _guard: InboundGuard,
    },
    Deliver {
        id: String,
        body: Value,
        _guard: InboundGuard,
    },
    Disconnect {
        id: String,
    },
    Broadcast {
        frame: Vec<u8>,
    },
    ResyncSnapshot {
        id: String,
        reply: oneshot::Sender<Option<Vec<u8>>>,
    },
    End {
        code: i32,
        at: Option<f64>,
        reply: oneshot::Sender<()>,
    },
    Destroy,
}

struct QueueState {
    snapshot: Option<Vec<u8>>,
    pending: VecDeque<Vec<u8>>,
    queued_bytes: usize,
    in_flight_bytes: usize,
    resync: bool,
    drain_then_close: bool,
    closed: bool,
    exit: Option<(i32, Option<f64>)>,
    done_tx: Option<oneshot::Sender<()>>,
}

struct ViewerQueue {
    state: Mutex<QueueState>,
    notify: Notify,
}

impl ViewerQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(QueueState {
                snapshot: None,
                pending: VecDeque::new(),
                queued_bytes: 0,
                in_flight_bytes: 0,
                resync: false,
                drain_then_close: false,
                closed: false,
                exit: None,
                done_tx: None,
            }),
            notify: Notify::new(),
        })
    }

    fn enqueue_frame(&self, bytes: Vec<u8>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.closed || st.resync || st.drain_then_close {
            return;
        }
        if st.queued_bytes + st.in_flight_bytes + bytes.len() > CAP {
            st.pending.clear();
            st.queued_bytes = 0;
            st.resync = true;
            self.notify.notify_one();
            return;
        }
        st.queued_bytes += bytes.len();
        st.pending.push_back(bytes);
        self.notify.notify_one();
    }

    fn set_initial_snapshot(&self, bytes: Vec<u8>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.closed || st.drain_then_close {
            return;
        }
        st.snapshot = Some(bytes);
        self.notify.notify_one();
    }

    fn reject_with_exit(&self, code: i32, reason: &str) {
        let payload = json!({ "code": code, "reason": reason });
        if let Ok(bytes) = serde_json::to_vec(&payload)
            && let Ok(packet) = wire(frame_type::EXIT, &bytes)
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.pending.clear();
            st.snapshot = None;
            st.queued_bytes = packet.len();
            st.pending.push_back(packet);
            st.drain_then_close = true;
        }
        self.notify.notify_one();
    }

    fn destroy(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pending.clear();
        st.queued_bytes = 0;
        st.snapshot = None;
        st.exit = None;
        st.closed = true;
        if let Some(tx) = st.done_tx.take() {
            let _ = tx.send(());
        }
        self.notify.notify_one();
    }
}

struct Actor {
    controller: Controller,
    host_versions: [u64; 2],
    handlers: HubHandlers,
    viewers: HashMap<String, Arc<ViewerQueue>>,
    pending: HashMap<String, oneshot::Sender<()>>,
    cached_snapshot: Option<Vec<u8>>,
    closing: Arc<AtomicBool>,
    cursor_until_ms: Arc<AtomicU64>,
    size: Arc<AtomicUsize>,
    summary: Arc<Mutex<(Option<String>, Option<String>)>>,
    start: Instant,
}

impl Actor {
    fn now_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn fresh_snapshot(&mut self) -> Vec<u8> {
        if let Some(cached) = &self.cached_snapshot {
            return cached.clone();
        }
        let bytes = (self.handlers.snapshot)();
        self.cached_snapshot = Some(bytes.clone());
        bytes
    }

    fn sync_summary(&self) {
        let ctrl = self.controller.holder().map(str::to_owned);
        let act = self.controller.active().map(str::to_owned);
        self.size.store(self.controller.size(), Ordering::Release);
        let mut guard = self.summary.lock().unwrap_or_else(|e| e.into_inner());
        *guard = (ctrl, act);
    }

    fn flush_controller_effects(&mut self) {
        self.sync_summary();
        let actions = self.controller.take_actions();
        let messages = self.controller.take_messages_framed();

        // Dispatch queued wire messages to viewers.
        for (id, kind, body) in messages {
            if let Some(queue) = self.viewers.get(&id)
                && let Ok(json_bytes) = serde_json::to_vec(&body)
                && let Ok(packet) = wire(kind, &json_bytes)
            {
                queue.enqueue_frame(packet);
            }
        }

        for action in actions {
            match action {
                ControlAction::Changed => {
                    self.cached_snapshot = None;
                    let size = self.controller.size();
                    let holder = self.controller.holder().map(str::to_owned);
                    let active = self.controller.active().map(str::to_owned);
                    (self.handlers.changed)(size, holder.as_deref(), active.as_deref());
                }
                ControlAction::Marker { kind, label } => {
                    (self.handlers.marker)(kind, &label);
                }
                ControlAction::Input { bytes, delivery } => {
                    (self.handlers.input)(&bytes, delivery);
                }
                ControlAction::Resize { cols, rows } => {
                    (self.handlers.resize)(cols, rows);
                }
                ControlAction::Release { label } => {
                    (self.handlers.release)(&label);
                }
            }
        }
    }

    fn handle_join(
        &mut self,
        id: String,
        label: String,
        hello: Value,
        from: Option<u64>,
        queue: Arc<ViewerQueue>,
    ) {
        self.pending.remove(&id);
        if self.closing.load(Ordering::Acquire) {
            queue.destroy();
            return;
        }
        let versions = hello.get("versions").and_then(parse_versions);
        if negotiate(versions, self.host_versions).is_none() {
            queue.reject_with_exit(1, "This session runs on an older pacer. Reopen to update.");
            return;
        }
        if self.controller.size() >= MAX_VIEWERS {
            queue.reject_with_exit(
                1,
                "Session already has 16 viewers; detach a viewer and try again.",
            );
            return;
        }

        if !self.controller.join(&id, &label, &hello) {
            queue.destroy();
            return;
        }
        self.viewers.insert(id.clone(), Arc::clone(&queue));
        self.cached_snapshot = None;
        self.sync_summary();

        let actions = self.controller.take_actions();
        let messages = self.controller.take_messages_framed();
        let mut attach_markers = Vec::new();
        for action in actions {
            match action {
                ControlAction::Changed => {
                    let size = self.controller.size();
                    let holder = self.controller.holder().map(str::to_owned);
                    let active = self.controller.active().map(str::to_owned);
                    (self.handlers.changed)(size, holder.as_deref(), active.as_deref());
                }
                ControlAction::Marker { kind, label } => {
                    attach_markers.push((kind, label));
                }
                _ => {}
            }
        }

        let control_packet = messages
            .into_iter()
            .find(|(msg_id, _, _)| msg_id == &id)
            .and_then(|(_, kind, body)| {
                serde_json::to_vec(&body)
                    .ok()
                    .and_then(|b| wire(kind, &b).ok())
            });

        let missing = from.and_then(|n| (self.handlers.since)(n));
        if let Some(chunks) = missing {
            for chunk in chunks {
                if let Ok(packet) = wire(frame_type::OUTPUT, &chunk) {
                    queue.enqueue_frame(packet);
                }
            }
            if let Some(packet) = control_packet {
                queue.enqueue_frame(packet);
            }
        } else {
            let mut combined = self.fresh_snapshot();
            if let Some(packet) = control_packet {
                combined.extend_from_slice(&packet);
            }
            queue.set_initial_snapshot(combined);
        }

        for (kind, marker_label) in attach_markers {
            (self.handlers.marker)(kind, &marker_label);
        }
    }
}

impl Hub {
    pub fn new(
        protocol: Option<HostProtocol>,
        timing: DeliveryTiming,
        refuse_deliver: bool,
        handlers: HubHandlers,
    ) -> Self {
        let host_versions = protocol.as_ref().map_or([1, 1], |p| p.versions);
        let mut controller = match &protocol {
            Some(p) => Controller::with_host(p.versions, &p.pacer),
            None => Controller::default(),
        };
        controller.set_delivery(timing);
        controller.set_refuse_deliver(refuse_deliver);

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let size = Arc::new(AtomicUsize::new(0));
        let summary = Arc::new(Mutex::new((None, None)));
        let closing = Arc::new(AtomicBool::new(false));
        let cursor_until_ms = Arc::new(AtomicU64::new(0));
        let next_conn_id = Arc::new(AtomicU64::new(1));
        let tasks = Arc::new(Mutex::new(HashMap::new()));
        let start = Instant::now();

        let actor_size = Arc::clone(&size);
        let actor_summary = Arc::clone(&summary);
        let actor_closing = Arc::clone(&closing);
        let actor_cursor_until = Arc::clone(&cursor_until_ms);

        let actor = tokio::spawn(async move {
            let mut actor = Actor {
                controller,
                host_versions,
                handlers,
                viewers: HashMap::new(),
                pending: HashMap::new(),
                cached_snapshot: None,
                closing: actor_closing,
                cursor_until_ms: actor_cursor_until,
                size: actor_size,
                summary: actor_summary,
                start,
            };

            loop {
                let now_ms = actor.now_ms();
                actor.controller.advance_to(now_ms);
                actor.flush_controller_effects();

                let deadline = actor
                    .controller
                    .next_deadline_ms()
                    .map(|ms| actor.start + Duration::from_millis(ms));

                tokio::select! {
                    cmd = cmd_rx.recv() => {
                        let Some(cmd) = cmd else { break; };
                        let now_ms = actor.now_ms();
                        actor.controller.advance_to(now_ms);
                        actor.flush_controller_effects();

                        match cmd {
                            Command::RegisterPending { id, cancel } => {
                                if actor.closing.load(Ordering::Acquire) {
                                    let _ = cancel.send(());
                                } else {
                                    actor.pending.insert(id, cancel);
                                }
                            }
                            Command::Join { id, label, hello, from, queue, _guard } => {
                                actor.handle_join(id, label, hello, from, queue);
                            }
                            Command::Take { id, body, _guard } => {
                                if !actor.closing.load(Ordering::Acquire) {
                                    actor.controller.take(&id, &body);
                                    actor.flush_controller_effects();
                                }
                            }
                            Command::Release { id, _guard } => {
                                if !actor.closing.load(Ordering::Acquire) {
                                    actor.controller.release(&id);
                                    actor.flush_controller_effects();
                                }
                            }
                            Command::Input { id, bytes, _guard } => {
                                if !actor.closing.load(Ordering::Acquire) {
                                    let until = actor.cursor_until_ms.load(Ordering::Acquire);
                                    let cursor = now_ms < until;
                                    actor.controller.input(&id, &bytes, cursor);
                                    actor.flush_controller_effects();
                                }
                            }
                            Command::Size { id, body, _guard } => {
                                if !actor.closing.load(Ordering::Acquire) {
                                    actor.controller.resize(&id, &body);
                                    actor.flush_controller_effects();
                                }
                            }
                            Command::Focus { id, _guard } => {
                                if !actor.closing.load(Ordering::Acquire) {
                                    actor.controller.focus(&id);
                                    actor.flush_controller_effects();
                                }
                            }
                            Command::Deliver { id, body, _guard } => {
                                if !actor.closing.load(Ordering::Acquire) {
                                    actor.controller.deliver(&id, &body);
                                    actor.flush_controller_effects();
                                }
                            }
                            Command::Disconnect { id } => {
                                actor.pending.remove(&id);
                                let removed = actor.viewers.remove(&id);
                                if let Some(ctrl) = removed {
                                    ctrl.destroy();
                                }
                                if actor.closing.load(Ordering::Acquire) {
                                    actor.size.store(actor.viewers.len(), Ordering::Release);
                                } else {
                                    actor.controller.disconnect(&id);
                                    actor.flush_controller_effects();
                                }
                            }
                            Command::Broadcast { frame } => {
                                actor.cached_snapshot = None;
                                for queue in actor.viewers.values() {
                                    queue.enqueue_frame(frame.clone());
                                }
                            }
                            Command::ResyncSnapshot { id, reply } => {
                                if actor.viewers.contains_key(&id) {
                                    let mut combined = actor.fresh_snapshot();
                                    if let Some(body) = actor.controller.state_body(&id, None)
                                        && let Ok(bytes) = serde_json::to_vec(&body)
                                        && let Ok(packet) = wire(frame_type::CONTROL, &bytes)
                                    {
                                        combined.extend_from_slice(&packet);
                                    }
                                    let _ = reply.send(Some(combined));
                                } else {
                                    let _ = reply.send(None);
                                }
                            }
                            Command::End { code, at, reply } => {
                                actor.closing.store(true, Ordering::Release);
                                actor.controller.end();
                                actor.flush_controller_effects();
                                actor.cached_snapshot = None;
                                for (_, cancel) in actor.pending.drain() {
                                    let _ = cancel.send(());
                                }
                                let mut done_rxs = Vec::with_capacity(actor.viewers.len());
                                let mut queues = Vec::with_capacity(actor.viewers.len());
                                for queue in actor.viewers.values() {
                                    let (tx, rx) = oneshot::channel();
                                    let mut st = queue.state.lock().unwrap_or_else(|e| e.into_inner());
                                    if st.closed {
                                        let _ = tx.send(());
                                    } else {
                                        st.exit = Some((code, at));
                                        st.done_tx = Some(tx);
                                        queue.notify.notify_one();
                                    }
                                    done_rxs.push(rx);
                                    queues.push(Arc::clone(queue));
                                }
                                tokio::spawn(async move {
                                    let _ = tokio::time::timeout(
                                        Duration::from_millis(END_FLUSH_TIMEOUT_MS),
                                        async move {
                                            for rx in done_rxs {
                                                let _ = rx.await;
                                            }
                                        },
                                    )
                                    .await;
                                    for queue in queues {
                                        queue.destroy();
                                    }
                                    let _ = reply.send(());
                                });
                            }
                            Command::Destroy => {
                                actor.closing.store(true, Ordering::Release);
                                actor.cached_snapshot = None;
                                for (_, cancel) in actor.pending.drain() {
                                    let _ = cancel.send(());
                                }
                                for (_, ctrl) in actor.viewers.drain() {
                                    ctrl.destroy();
                                }
                                actor.controller.end();
                                let _ = actor.controller.take_actions();
                                let _ = actor.controller.take_messages_framed();
                                actor.size.store(0, Ordering::Release);
                                *actor.summary.lock().unwrap_or_else(|e| e.into_inner()) = (None, None);
                                (actor.handlers.changed)(0, None, None);
                                break;
                            }
                        }
                    }
                    _ = async {
                        match deadline {
                            Some(at) => tokio::time::sleep_until(at).await,
                            None => std::future::pending::<()>().await,
                        }
                    } => {}
                }
            }
        });

        Self {
            cmd_tx,
            size,
            summary,
            closing,
            cursor_until_ms,
            next_conn_id,
            tasks,
            start,
            actor,
        }
    }

    pub fn add<S>(&self, stream: S)
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let mut task_guard = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        if self.closing.load(Ordering::Acquire) {
            return;
        }
        let seq = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let id = format!("v-{seq}");
        let (mut reader, writer) = tokio::io::split(stream);
        let queue = ViewerQueue::new();
        let (cancel_tx, mut cancel_rx) = oneshot::channel();
        let _ = self.cmd_tx.send(Command::RegisterPending {
            id: id.clone(),
            cancel: cancel_tx,
        });

        // Writer task owns `writer` and `queue`.
        let writer_queue = Arc::clone(&queue);
        let writer_cmd_tx = self.cmd_tx.clone();
        let writer_id = id.clone();
        let writer_handle = tokio::spawn(async move {
            run_writer(writer_id, writer, writer_queue, writer_cmd_tx).await;
        });
        let writer_abort = writer_handle.abort_handle();

        let cmd_tx = self.cmd_tx.clone();
        let tasks = Arc::clone(&self.tasks);
        let hello_deadline = Instant::now() + Duration::from_millis(HELLO_TIMEOUT_MS);
        let reader_handle = tokio::spawn(async move {
            let mut decoder = WireDecoder::with_max_frame(MAX_INBOUND_FRAME);
            let mut buf = vec![0u8; 16384];
            let mut joined = false;
            let inbound_queued = Arc::new(AtomicUsize::new(0));

            loop {
                let n = if !joined {
                    tokio::select! {
                        _ = tokio::time::sleep_until(hello_deadline) => break,
                        _ = &mut cancel_rx => break,
                        res = reader.read(&mut buf) => match res {
                            Ok(n) => n,
                            Err(_) => break,
                        }
                    }
                } else {
                    match reader.read(&mut buf).await {
                        Ok(n) => n,
                        Err(_) => break,
                    }
                };
                if n == 0 {
                    break;
                }
                if inbound_queued
                    .load(Ordering::Acquire)
                    .saturating_add(decoder.pending_len())
                    .saturating_add(n)
                    > MAX_INBOUND_FRAME.saturating_add(5)
                {
                    break;
                }
                let Ok(frames) = decoder.push(&buf[..n]) else {
                    break;
                };
                for frame in frames {
                    let cost = frame.data.len().max(1);
                    let Some(guard) = reserve_inbound(&inbound_queued, cost) else {
                        let _ = cmd_tx.send(Command::Disconnect { id });
                        writer_handle.abort();
                        tasks.lock().unwrap_or_else(|e| e.into_inner()).remove(&seq);
                        return;
                    };
                    if frame.kind == frame_type::HELLO && !joined {
                        let Ok(h) = serde_json::from_slice::<Value>(&frame.data) else {
                            let _ = cmd_tx.send(Command::Disconnect { id });
                            writer_handle.abort();
                            tasks.lock().unwrap_or_else(|e| e.into_inner()).remove(&seq);
                            return;
                        };
                        let v_ok = h.get("v").and_then(Value::as_f64) == Some(1.0);
                        let from_ok = match h.get("from") {
                            None => true,
                            Some(raw) => valid_from(raw),
                        };
                        let versions_ok = match h.get("versions") {
                            None => true,
                            Some(raw) => parse_versions(raw).is_some(),
                        };
                        if !v_ok || !from_ok || !versions_ok {
                            let _ = cmd_tx.send(Command::Disconnect { id });
                            writer_handle.abort();
                            tasks.lock().unwrap_or_else(|e| e.into_inner()).remove(&seq);
                            return;
                        }
                        joined = true;
                        let from = h.get("from").and_then(Value::as_f64).map(|f| f as u64);
                        let label = viewer_label(&h);
                        let _ = cmd_tx.send(Command::Join {
                            id: id.clone(),
                            label,
                            hello: h,
                            from,
                            queue: Arc::clone(&queue),
                            _guard: guard,
                        });
                    } else if joined {
                        match frame.kind {
                            frame_type::TAKE => {
                                let Ok(body) = serde_json::from_slice::<Value>(&frame.data) else {
                                    let _ = cmd_tx.send(Command::Disconnect { id });
                                    writer_handle.abort();
                                    tasks.lock().unwrap_or_else(|e| e.into_inner()).remove(&seq);
                                    return;
                                };
                                let _ = cmd_tx.send(Command::Take {
                                    id: id.clone(),
                                    body,
                                    _guard: guard,
                                });
                            }
                            frame_type::RELEASE => {
                                let _ = cmd_tx.send(Command::Release {
                                    id: id.clone(),
                                    _guard: guard,
                                });
                            }
                            frame_type::INPUT => {
                                let _ = cmd_tx.send(Command::Input {
                                    id: id.clone(),
                                    bytes: frame.data,
                                    _guard: guard,
                                });
                            }
                            frame_type::SIZE => {
                                let Ok(body) = serde_json::from_slice::<Value>(&frame.data) else {
                                    let _ = cmd_tx.send(Command::Disconnect { id });
                                    writer_handle.abort();
                                    tasks.lock().unwrap_or_else(|e| e.into_inner()).remove(&seq);
                                    return;
                                };
                                let _ = cmd_tx.send(Command::Size {
                                    id: id.clone(),
                                    body,
                                    _guard: guard,
                                });
                            }
                            frame_type::FOCUS => {
                                let _ = cmd_tx.send(Command::Focus {
                                    id: id.clone(),
                                    _guard: guard,
                                });
                            }
                            frame_type::DELIVER => {
                                let Ok(body) = serde_json::from_slice::<Value>(&frame.data) else {
                                    let _ = cmd_tx.send(Command::Disconnect { id });
                                    writer_handle.abort();
                                    tasks.lock().unwrap_or_else(|e| e.into_inner()).remove(&seq);
                                    return;
                                };
                                let _ = cmd_tx.send(Command::Deliver {
                                    id: id.clone(),
                                    body,
                                    _guard: guard,
                                });
                            }
                            _ => {}
                        }
                    }
                }
            }
            let _ = cmd_tx.send(Command::Disconnect { id });
            writer_handle.abort();
            tasks.lock().unwrap_or_else(|e| e.into_inner()).remove(&seq);
        });
        task_guard.insert(seq, (reader_handle.abort_handle(), writer_abort));
    }

    pub fn broadcast(&self, frame: Vec<u8>) {
        let _ = self.cmd_tx.send(Command::Broadcast { frame });
    }

    pub fn answered_cursor_report(&self) {
        let now_ms = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.cursor_until_ms
            .store(now_ms.saturating_add(CURSOR_REPORT_MS), Ordering::Release);
    }

    pub fn size(&self) -> usize {
        self.size.load(Ordering::Acquire)
    }

    pub fn controller(&self) -> Option<String> {
        self.summary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
    }

    pub fn active(&self) -> Option<String> {
        self.summary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
            .clone()
    }

    /// Ends every viewer with the exit code and optional end timestamp, waiting at most `END_FLUSH_TIMEOUT_MS` (250 ms) for flush.
    pub async fn end(&self, code: i32, at: Option<f64>) {
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(Command::End {
                code,
                at,
                reply: tx,
            })
            .is_err()
        {
            return;
        }
        let _ = tokio::time::timeout(Duration::from_millis(END_FLUSH_TIMEOUT_MS), rx).await;
    }

    fn abort_connections(&self) {
        let handles: Vec<(AbortHandle, AbortHandle)> = {
            self.tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .drain()
                .map(|(_, pair)| pair)
                .collect()
        };
        for (reader, writer) in handles {
            reader.abort();
            writer.abort();
        }
    }

    pub fn destroy(&self) {
        self.closing.store(true, Ordering::Release);
        self.abort_connections();
        let _ = self.cmd_tx.send(Command::Destroy);
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Release);
        self.abort_connections();
        let _ = self.cmd_tx.send(Command::Destroy);
        self.actor.abort();
        self.size.store(0, Ordering::Release);
        *self.summary.lock().unwrap_or_else(|e| e.into_inner()) = (None, None);
    }
}

async fn run_writer<W>(
    id: String,
    mut writer: W,
    queue: Arc<ViewerQueue>,
    cmd_tx: mpsc::UnboundedSender<Command>,
) where
    W: AsyncWrite + Unpin,
{
    loop {
        enum Work {
            Snapshot(Vec<u8>),
            Resync,
            Frame(Vec<u8>),
            Exit(i32, Option<f64>),
            Close,
            Wait,
        }

        let work = {
            let mut st = queue.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(snap) = st.snapshot.take() {
                Work::Snapshot(snap)
            } else if st.resync && !st.closed {
                st.resync = false;
                Work::Resync
            } else if let Some(frame) = st.pending.pop_front() {
                st.queued_bytes = st.queued_bytes.saturating_sub(frame.len());
                st.in_flight_bytes = frame.len();
                Work::Frame(frame)
            } else if st.closed {
                Work::Close
            } else if let Some((code, at)) = st.exit.take() {
                Work::Exit(code, at)
            } else {
                Work::Wait
            }
        };

        match work {
            Work::Snapshot(bytes) => {
                let mut offset = 0;
                let mut failed = false;
                while offset < bytes.len() {
                    let end = (offset + SLICE).min(bytes.len());
                    {
                        let mut st = queue.state.lock().unwrap_or_else(|e| e.into_inner());
                        st.in_flight_bytes = end - offset;
                    }
                    if writer.write_all(&bytes[offset..end]).await.is_err() {
                        failed = true;
                        break;
                    }
                    offset = end;
                    let mut st = queue.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.in_flight_bytes = 0;
                }
                if !failed {
                    let _ = writer.flush().await;
                }
                let mut st = queue.state.lock().unwrap_or_else(|e| e.into_inner());
                st.in_flight_bytes = 0;
                if failed {
                    st.closed = true;
                    if let Some(tx) = st.done_tx.take() {
                        let _ = tx.send(());
                    }
                    break;
                }
            }
            Work::Resync => {
                let Ok(resync_pkt) = wire(frame_type::RESYNC, b"{}") else {
                    break;
                };
                let (tx, rx) = oneshot::channel();
                if cmd_tx
                    .send(Command::ResyncSnapshot {
                        id: id.clone(),
                        reply: tx,
                    })
                    .is_err()
                {
                    break;
                }
                let Ok(Some(combined)) = rx.await else {
                    break;
                };
                if writer.write_all(&resync_pkt).await.is_err() {
                    break;
                }
                let mut st = queue.state.lock().unwrap_or_else(|e| e.into_inner());
                st.snapshot = Some(combined);
            }
            Work::Frame(bytes) => {
                let mut offset = 0;
                let mut failed = false;
                while offset < bytes.len() {
                    let end = (offset + SLICE).min(bytes.len());
                    if writer.write_all(&bytes[offset..end]).await.is_err() {
                        failed = true;
                        break;
                    }
                    offset = end;
                    let mut st = queue.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.in_flight_bytes = bytes.len().saturating_sub(offset);
                }
                if !failed {
                    let _ = writer.flush().await;
                }
                let mut st = queue.state.lock().unwrap_or_else(|e| e.into_inner());
                st.in_flight_bytes = 0;
                if st.drain_then_close && st.pending.is_empty() {
                    st.closed = true;
                }
                if failed {
                    st.closed = true;
                    if let Some(tx) = st.done_tx.take() {
                        let _ = tx.send(());
                    }
                    break;
                }
            }
            Work::Exit(code, at) => {
                let mut body = json!({ "code": code });
                if let Some(at) = at.filter(|t| t.is_finite()) {
                    body["at"] = json!((at + 0.5).floor() as i64);
                }
                if let Ok(json_bytes) = serde_json::to_vec(&body)
                    && let Ok(packet) = wire(frame_type::EXIT, &json_bytes)
                {
                    let _ = writer.write_all(&packet).await;
                    let _ = writer.flush().await;
                }
                let _ = writer.shutdown().await;
                let mut st = queue.state.lock().unwrap_or_else(|e| e.into_inner());
                st.closed = true;
                if let Some(tx) = st.done_tx.take() {
                    let _ = tx.send(());
                }
                break;
            }
            Work::Close => {
                let _ = writer.flush().await;
                let _ = writer.shutdown().await;
                let mut st = queue.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(tx) = st.done_tx.take() {
                    let _ = tx.send(());
                }
                break;
            }
            Work::Wait => {
                let notified = queue.notify.notified();
                notified.await;
            }
        }
    }
    let _ = cmd_tx.send(Command::Disconnect { id });
}

pub fn viewer_label(hello: &Value) -> String {
    let prefix = if hello.get("client").and_then(Value::as_str) == Some("app") {
        "app:"
    } else {
        "cli:"
    };
    let raw = match hello.get("label") {
        None | Some(Value::Null) => "viewer".to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Array(_)) => String::new(),
        Some(Value::Object(_)) => "[object Object]".to_owned(),
    };
    let mut units = Vec::with_capacity(64);
    for ch in raw
        .chars()
        .filter(|c| !matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'))
    {
        let mut buf = [0u16; 2];
        for u in ch.encode_utf16(&mut buf) {
            if units.len() >= 64 {
                break;
            }
            units.push(*u);
        }
        if units.len() >= 64 {
            break;
        }
    }
    format!("{prefix}{}", String::from_utf16_lossy(&units))
}
