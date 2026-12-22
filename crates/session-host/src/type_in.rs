//! `typeIntoSession` (`src/messaging/live.ts`): pacer's own viewer pastes a message into an
//! interactive agent's terminal and submits it. A 1.2 host grants a delivery window (ADR 0023); a
//! 1.1 host is driven with take and release. Blocking, for the live-message poll.
use crate::hub::frame_type;
use pacer_sessions::{
    framing::{Frame, WireDecoder, wire},
    version::{negotiate, parse_versions},
};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant},
};

const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";
/// The controller label the host records for pacer's own viewer (`viewerLabel` of its hello).
pub const PACER_CONTROLLER: &str = "cli:pacer";
/// The host's own delivery timeout (`DELIVERY_TIMING.timeoutMs`): its grant or refusal is due by then.
const HOST_DELIVERY_TIMEOUT: Duration = Duration::from_millis(10_000);
const EXPIRED_UNUSED: &str = "expired-unused";

/// How long pacer waits for the agent's input box to take a paste before it submits.
pub struct TypeTiming {
    pub submit_delay: Duration,
    pub timeout: Duration,
}

impl Default for TypeTiming {
    fn default() -> Self {
        Self {
            submit_delay: Duration::from_millis(150),
            timeout: Duration::from_millis(3000),
        }
    }
}

/// "Typed": the paste and Enter reached the PTY. Nothing was typed otherwise: `Busy` when the
/// guard failed (the run or question changed); `Refused` when another viewer holds control of a
/// 1.1 host; `Pending` when a 1.2 host did not grant a window, or it expired before any input
/// arrived, with its reason naming the cause.
#[derive(Debug, PartialEq, Eq)]
pub enum TypeResult {
    Typed,
    Busy,
    Refused(Option<String>),
    Pending(String),
}

/// `SessionInputError`: the session failed, and whether any input had been sent first (it may
/// already be in the agent, so it is never resent).
#[derive(Debug)]
pub struct SessionInputError {
    pub message: String,
    pub input_attempted: bool,
}

/// `typedText`: text only. No control character can end a bracketed paste or press a key; line
/// breaks and tabs stay.
pub fn typed_text(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(*c, '\u{0}'..='\u{8}' | '\u{b}'..='\u{1f}' | '\u{7f}'..='\u{9f}'))
        .collect()
}

struct Reply {
    kind: u8,
    body: Value,
}

struct Client {
    socket: UnixStream,
    decoder: WireDecoder,
    replies: std::collections::VecDeque<Reply>,
    failure: Option<String>,
    timeout: Duration,
}

impl Client {
    fn pump(&mut self, until: Instant) {
        let left = until
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        let _ = self.socket.set_read_timeout(Some(left));
        let mut buf = [0u8; 8192];
        match self.socket.read(&mut buf) {
            Ok(0) => {
                self.failure
                    .get_or_insert_with(|| "the session closed the connection".into());
            }
            Ok(n) => match self.decoder.push(&buf[..n]) {
                Ok(frames) => frames.into_iter().for_each(|f| self.keep(f)),
                Err(e) => self.failure = Some(e.to_string()),
            },
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(e) => self.failure = Some(e.to_string()),
        }
    }

    fn keep(&mut self, f: Frame) {
        let wanted = [
            frame_type::CONTROL,
            frame_type::GRANTED,
            frame_type::DELIVERED,
        ];
        if wanted.contains(&f.kind) {
            match serde_json::from_slice(&f.data) {
                Ok(body) => self.replies.push_back(Reply { kind: f.kind, body }),
                Err(e) => self.failure = Some(e.to_string()),
            }
        }
    }

    /// The next control, grant or delivery reply, within `wait`.
    fn next(&mut self, wait: Duration) -> Result<Reply, String> {
        let until = Instant::now() + wait;
        loop {
            if let Some(r) = self.replies.pop_front() {
                return Ok(r);
            }
            if let Some(f) = &self.failure {
                return Err(f.clone());
            }
            if Instant::now() >= until {
                return Err("the session did not answer in time".into());
            }
            self.pump(until);
        }
    }

    fn send(&mut self, kind: u8, data: &[u8]) -> Result<(), String> {
        let bytes = wire(kind, data).map_err(|e| e.to_string())?;
        self.socket.write_all(&bytes).map_err(|e| e.to_string())
    }

    fn send_json(&mut self, kind: u8, body: &Value) -> Result<(), String> {
        self.send(kind, body.to_string().as_bytes())
    }
}

fn is_reason(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// Connect as viewer `pacer`, paste `text` and submit it while `still_idle` holds.
pub fn type_into_session(
    path: &Path,
    text: &str,
    timing: &TypeTiming,
    still_idle: &mut dyn FnMut() -> bool,
) -> Result<TypeResult, SessionInputError> {
    let mut attempted = false;
    run(path, text, timing, still_idle, &mut attempted).map_err(|message| SessionInputError {
        message,
        input_attempted: attempted,
    })
}

fn run(
    path: &Path,
    text: &str,
    timing: &TypeTiming,
    still_idle: &mut dyn FnMut() -> bool,
    attempted: &mut bool,
) -> Result<TypeResult, String> {
    let socket = UnixStream::connect(path).map_err(|e| e.to_string())?;
    // A host that stops reading must not hold the poll for ever.
    socket
        .set_write_timeout(Some(timing.timeout))
        .map_err(|e| e.to_string())?;
    let mut c = Client {
        socket,
        decoder: WireDecoder::default(),
        replies: Default::default(),
        failure: None,
        timeout: timing.timeout,
    };
    let body = typed_text(text);
    let paste = format!("{PASTE_START}{body}{PASTE_END}");
    let mut type_it = |c: &mut Client, attempted: &mut bool| -> Result<(), String> {
        *attempted = true;
        c.send(frame_type::INPUT, paste.as_bytes())?;
        // Give the agent's input box a moment to take the paste before it is submitted.
        if !timing.submit_delay.is_zero() {
            std::thread::sleep(timing.submit_delay);
        }
        c.send(frame_type::INPUT, b"\r")
    };
    c.send_json(
        frame_type::HELLO,
        &json!({"v": 1, "client": "cli", "label": "pacer", "versions": [1, 2],
            "pacer": std::env::var("PACER_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").into())}),
    )?;
    let hello = c.next(c.timeout)?.body;
    let minor = negotiate(
        Some([1, 2]),
        parse_versions(&hello["versions"]).unwrap_or([1, 1]),
    )
    .unwrap_or(1);
    if minor >= 2 {
        return deliver(&mut c, still_idle, attempted, &mut type_it);
    }
    c.send(frame_type::TAKE, b"{}")?;
    let mut control = c.next(c.timeout)?;
    while control.body["you"] != true
        && control.body["reason"] != "refused"
        && control
            .body
            .get("controller")
            .is_none_or(|v| v.is_null() || v == "")
    {
        control = c.next(c.timeout)?;
    }
    if control.body["you"] != true {
        return Ok(TypeResult::Refused(is_reason(&control.body, "controller")));
    }
    if !still_idle() {
        c.send(frame_type::RELEASE, b"{}")?;
        return Ok(TypeResult::Busy);
    }
    type_it(&mut c, attempted)?;
    c.send(frame_type::RELEASE, b"{}")?;
    // The host applies frames in order: once control is back, the input reached the PTY.
    while c.next(c.timeout)?.body["you"] == true {}
    Ok(TypeResult::Typed)
}

fn deliver(
    c: &mut Client,
    still_idle: &mut dyn FnMut() -> bool,
    attempted: &mut bool,
    type_it: &mut dyn FnMut(&mut Client, &mut bool) -> Result<(), String>,
) -> Result<TypeResult, String> {
    c.send(frame_type::DELIVER, b"{}")?;
    // The host answers within its own timeout; another client's completed delivery is only news.
    let wait = HOST_DELIVERY_TIMEOUT + c.timeout;
    let mut reply = c.next(wait)?;
    while reply.kind == frame_type::CONTROL
        || (reply.kind == frame_type::DELIVERED && reply.body["ok"] == true)
    {
        reply = c.next(wait)?;
    }
    if reply.kind == frame_type::DELIVERED {
        let reason = is_reason(&reply.body, "reason")
            .unwrap_or_else(|| "the session refused the delivery".into());
        return Ok(TypeResult::Pending(reason));
    }
    if !still_idle() {
        c.send(frame_type::DELIVER, br#"{"cancel":true}"#)?;
        return Ok(TypeResult::Busy);
    }
    if let Some(ended) = c
        .replies
        .iter()
        .find(|r| r.kind == frame_type::DELIVERED && r.body["ok"] != true)
    {
        let reason =
            is_reason(&ended.body, "reason").unwrap_or_else(|| "the delivery window ended".into());
        return Ok(TypeResult::Pending(reason));
    }
    type_it(c, attempted)?;
    c.send(frame_type::DELIVER, br#"{"done":true}"#)?;
    // The host applies frames in order: its delivered reply means the input reached the PTY. A
    // window that expired before any of our input arrived makes the host drop all of it.
    loop {
        let done = c.next(c.timeout)?;
        if done.kind != frame_type::DELIVERED {
            continue;
        }
        if done.body["ok"] == true {
            return Ok(TypeResult::Typed);
        }
        let reason = is_reason(&done.body, "reason");
        if done.body["cause"] == EXPIRED_UNUSED {
            return Ok(TypeResult::Pending(
                reason.unwrap_or_else(|| "the delivery window expired".into()),
            ));
        }
        return Err(format!(
            "the delivery window ended before the input was submitted: {}",
            reason.unwrap_or_else(|| "undefined".into())
        ));
    }
}
