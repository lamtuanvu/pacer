//! Runs one adapter command over a helper's stdin and stdout (`runAdapterCommand` in
//! `src/update/desktop/adapter.ts`; the helper side is `run_pipe` in `ota/helper.rs`).
//!
//! The service writes the command, then reads frames that must carry the command's exact
//! binding and sequence numbers counting from 0: `hello` first (checked against the identity
//! the service verified locally, never the reverse), then the command's own frames. Install
//! and adopt stop at `prepared`; the service writes `authorize-install` only when its
//! authorisation callback agrees, and from that write on the hand-off is uncertain: the
//! helper may be changing the app, so a failure must keep the reservation for recovery.
use crate::Identifiers;
use crate::adapter::{
    AdapterCommand, AdapterFrame, Arch, Command, FrameKind, RemoteError, install_authorization,
    parse_frame,
};
use crate::frame::{self, FrameError};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Identity the service verified for this helper before it opened the pipe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperIdentity {
    pub version: String,
    pub bundle_id: String,
    pub arch: Arch,
}

/// The helper process behind a pipe.
pub trait HelperProcess: Send {
    /// The exit code once the process ended, without blocking. A signal is `-1`.
    fn try_exit(&mut self) -> std::io::Result<Option<i32>>;
    /// Stop the process before any authorisation was sent. Must address the verified
    /// process only, never a reused pid.
    fn abort(&mut self);
    /// The helper may have received an authorisation or a recovery command: from now on it
    /// must be left to finish, never stopped.
    fn handed_off(&mut self) {}
}

pub struct HelperPipe {
    pub identity: HelperIdentity,
    pub input: Box<dyn Write + Send>,
    pub output: Box<dyn Read + Send>,
    pub process: Box<dyn HelperProcess>,
}

/// Whether an install authorisation may have reached the helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handoff {
    /// Nothing that can change the app was sent: the reservation may be released.
    None,
    /// An authorisation (or a recovery command) was written: only recovery can tell.
    Uncertain,
    /// The helper confirmed the authorisation.
    Acknowledged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Unavailable,
    Protocol,
    Closed,
    Cancelled,
    Timeout,
    /// The helper reported an error frame.
    Remote(RemoteError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    Frame,
    Schema,
    Binding,
    Sequence,
    Terminal,
    Hello,
    Identity,
    Order,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Initial,
    Prepared,
    Authorizing,
    Authorized,
}

/// Which check rejected a helper stream. Enumerated values and integers only, never payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rejection {
    pub check: Check,
    pub kind: Option<&'static str>,
    pub sequence: Option<u64>,
    pub expected: u64,
    pub phase: Phase,
    pub hello: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("desktop update adapter failed: {reason:?} (hand-off {handoff:?})")]
pub struct AdapterError {
    pub reason: Failure,
    pub handoff: Handoff,
    pub rejection: Option<Rejection>,
    /// The helper ended before sending any frame.
    pub before_frames: bool,
}

impl AdapterError {
    fn early(reason: Failure) -> Self {
        Self {
            reason,
            handoff: Handoff::None,
            rejection: None,
            before_frames: true,
        }
    }

    /// The serve.log line `adapter.ts` writes for a rejected stream.
    pub fn log_line(&self, command: &str) -> Option<String> {
        let r = self.rejection?;
        Some(format!(
            "pacer: desktop update adapter rejected {command} stream: check={:?} kind={} sequence={} expected={} phase={:?} hello={}",
            r.check,
            r.kind.unwrap_or("none"),
            r.sequence.map_or("none".into(), |n| n.to_string()),
            r.expected,
            r.phase,
            r.hello
        )
        .to_lowercase())
    }
}

/// The verified prepared frame handed to the authorisation callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub frame: AdapterFrame,
    pub reservation_id: String,
    pub journal_sha256: String,
}

pub struct Options<'a> {
    pub timeout: Duration,
    pub no_progress: Duration,
    pub cancel: Option<&'a AtomicBool>,
    pub on_progress: Option<&'a mut dyn FnMut(u64, Option<u64>)>,
    /// Rechecks the live session, reservation and journal. `false` revokes.
    pub authorize: Option<&'a mut dyn FnMut(&Prepared) -> bool>,
    pub on_authorized: Option<&'a mut dyn FnMut(&AdapterFrame)>,
}

impl Options<'_> {
    /// The defaults of `adapter.ts`: check 30 s, download 30 min, other commands 10 min; a
    /// download that makes no progress for 60 s times out.
    pub fn for_command(command: &Command) -> Self {
        Self {
            timeout: Duration::from_secs(match command {
                Command::Check { .. } => 30,
                Command::Download { .. } => 1800,
                _ => 600,
            }),
            no_progress: Duration::from_secs(60),
            cancel: None,
            on_progress: None,
            authorize: None,
            on_authorized: None,
        }
    }
}

enum Event {
    Frame(serde_json::Value),
    Eof,
    Invalid,
    Broken,
}

const POLL: Duration = Duration::from_millis(25);
/// How long frames are still read after the helper exited with a failure.
const EXIT_GRACE: Duration = Duration::from_secs(1);

/// Runs `command` to its terminal frame (`checked`, `downloaded` or `outcome`). Success needs
/// the terminal frame, a clean end of stream and exit code 0.
pub fn run(
    mut pipe: HelperPipe,
    command: &AdapterCommand,
    ids: &Identifiers,
    mut options: Options<'_>,
) -> Result<AdapterFrame, AdapterError> {
    if command.command.authorizes() && options.authorize.is_none() {
        // Nothing was sent: the helper the caller spawned is stopped, not left to exit.
        pipe.process.abort();
        return Err(AdapterError::early(Failure::Unavailable));
    }
    if !command.valid(ids) {
        pipe.process.abort();
        return Err(AdapterError::early(Failure::Protocol));
    }
    let max = Duration::from_secs(1800);
    if options.timeout.is_zero()
        || options.timeout > max
        || options.no_progress.is_zero()
        || options.no_progress > max
    {
        pipe.process.abort();
        return Err(AdapterError::early(Failure::Protocol));
    }
    let (sender, events) = mpsc::channel();
    let mut output = pipe.output;
    std::thread::spawn(move || {
        loop {
            let event = match frame::read_value(&mut output) {
                Ok(Some(value)) => Event::Frame(value),
                Ok(None) => Event::Eof,
                Err(FrameError::Invalid) => Event::Invalid,
                Err(_) => Event::Broken,
            };
            let last = !matches!(event, Event::Frame(_));
            if sender.send(event).is_err() || last {
                return;
            }
        }
    });
    let mut run = Run {
        command,
        ids,
        identity: &pipe.identity,
        handoff: Handoff::None,
        hello: false,
        sequence: 0,
        phase: Phase::Initial,
        prepared: None,
        terminal: None,
        downloaded: 0,
        total: None,
        stall: None,
    };
    let result = run.drive(
        &mut pipe.input,
        pipe.process.as_mut(),
        &events,
        &mut options,
    );
    if run.handoff != Handoff::None {
        pipe.process.handed_off();
    } else if result.is_err() {
        pipe.process.abort();
    }
    result
}

struct Run<'a> {
    command: &'a AdapterCommand,
    ids: &'a Identifiers,
    identity: &'a HelperIdentity,
    handoff: Handoff,
    hello: bool,
    sequence: u64,
    phase: Phase,
    prepared: Option<Prepared>,
    terminal: Option<AdapterFrame>,
    downloaded: u64,
    total: Option<u64>,
    stall: Option<Instant>,
}

impl Run<'_> {
    fn error(&self, reason: Failure, rejection: Option<Rejection>) -> AdapterError {
        AdapterError {
            reason,
            handoff: self.handoff,
            rejection,
            before_frames: self.sequence == 0,
        }
    }

    fn drive(
        &mut self,
        input: &mut Box<dyn Write + Send>,
        process: &mut dyn HelperProcess,
        events: &mpsc::Receiver<Event>,
        options: &mut Options<'_>,
    ) -> Result<AdapterFrame, AdapterError> {
        let deadline = Instant::now() + options.timeout;
        // A recovery command may resume a mutation the helper's own journal authorised. The
        // process is marked kept before the write, so no later panic or drop can stop it (R1).
        if self.command.command.recovers() {
            self.handoff = Handoff::Uncertain;
            process.handed_off();
        }
        frame::write_value(input, &self.command.to_value())
            .map_err(|_| self.error(Failure::Closed, None))?;
        self.progressed(options);
        let (mut eof, mut exit) = (false, None::<(i32, Instant)>);
        loop {
            if options.cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                return Err(self.error(Failure::Cancelled, None));
            }
            let now = Instant::now();
            match exit {
                Some((0, _)) if eof => {
                    return self
                        .terminal
                        .take()
                        .ok_or_else(|| self.error(Failure::Closed, None));
                }
                // A failed exit still lets frames already written (an `error`) be read first.
                Some((_, at)) if eof || now >= at + EXIT_GRACE => {
                    return Err(self.error(Failure::Closed, None));
                }
                _ => {}
            }
            if now >= deadline || self.stall.is_some_and(|s| now >= s) {
                return Err(self.error(Failure::Timeout, None));
            }
            // After the end of stream only the exit code is still awaited.
            let event = if eof {
                std::thread::sleep(POLL);
                Err(mpsc::RecvTimeoutError::Timeout)
            } else {
                events.recv_timeout(POLL)
            };
            match event {
                Ok(Event::Frame(value)) => self.accept(&value, input, process, options)?,
                Ok(Event::Eof) => {
                    if self.terminal.is_none() {
                        return Err(self.error(Failure::Closed, None));
                    }
                    eof = true;
                }
                Ok(Event::Invalid) => {
                    let rejection = self.rejection(Check::Frame, None, self.sequence);
                    return Err(self.error(Failure::Protocol, Some(rejection)));
                }
                Ok(Event::Broken) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(self.error(Failure::Closed, None));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if exit.is_none() {
                match process.try_exit() {
                    Ok(Some(code)) => exit = Some((code, Instant::now())),
                    Err(_) => return Err(self.error(Failure::Closed, None)),
                    Ok(None) => {}
                }
            }
        }
    }

    fn progressed(&mut self, options: &Options<'_>) {
        if matches!(self.command.command, Command::Download { .. }) {
            self.stall = Some(Instant::now() + options.no_progress);
        }
    }

    fn rejection(&self, check: Check, frame: Option<&AdapterFrame>, expected: u64) -> Rejection {
        Rejection {
            check,
            kind: frame.map(|f| f.kind.name()),
            sequence: frame.map(|f| f.sequence),
            expected,
            phase: self.phase,
            hello: self.hello,
        }
    }

    fn reject(&self, check: Check, frame: Option<&AdapterFrame>, expected: u64) -> AdapterError {
        self.error(
            Failure::Protocol,
            Some(self.rejection(check, frame, expected)),
        )
    }

    fn accept(
        &mut self,
        value: &serde_json::Value,
        input: &mut Box<dyn Write + Send>,
        process: &mut dyn HelperProcess,
        options: &mut Options<'_>,
    ) -> Result<(), AdapterError> {
        let expected = self.sequence;
        self.sequence += 1;
        let Some(frame) = parse_frame(value, self.ids) else {
            return Err(self.reject(Check::Schema, None, expected));
        };
        let fr = Some(&frame);
        if frame.binding != self.command.binding {
            return Err(self.reject(Check::Binding, fr, expected));
        }
        if frame.sequence != expected {
            return Err(self.reject(Check::Sequence, fr, expected));
        }
        if self.terminal.is_some() {
            return Err(self.reject(Check::Terminal, fr, expected));
        }
        let command = &self.command.command;
        match &frame.kind {
            // A bound, sequenced error is the helper refusing the command, before or after hello.
            FrameKind::Error(code) => return Err(self.error(Failure::Remote(*code), None)),
            FrameKind::Hello {
                version,
                bundle_id,
                arch,
            } => {
                if self.hello {
                    return Err(self.reject(Check::Order, fr, expected));
                }
                let identity = self.identity;
                if *version != identity.version
                    || *bundle_id != identity.bundle_id
                    || *arch != identity.arch
                {
                    return Err(self.reject(Check::Identity, fr, expected));
                }
                self.hello = true;
                return Ok(());
            }
            _ if !self.hello => return Err(self.reject(Check::Hello, fr, expected)),
            FrameKind::Checked { .. } => {
                if !matches!(command, Command::Check { .. }) {
                    return Err(self.reject(Check::Order, fr, expected));
                }
            }
            FrameKind::Progress { downloaded, total } => {
                self.progress(&frame, *downloaded, *total, expected, options)?;
                return Ok(());
            }
            FrameKind::Downloaded {
                candidate,
                downloaded,
                total,
            } => {
                self.progress(&frame, *downloaded, Some(*total), expected, options)?;
                let Command::Download { candidate: wanted } = command else {
                    return Err(self.reject(Check::Order, fr, expected));
                };
                if candidate != wanted {
                    return Err(self.reject(Check::Order, fr, expected));
                }
                self.stall = None;
            }
            FrameKind::Prepared {
                reservation_id,
                journal_sha256,
            } => {
                if !command.authorizes()
                    || self.phase != Phase::Initial
                    || self.command.binding.transaction_id.as_deref()
                        != Some(reservation_id.as_str())
                {
                    return Err(self.reject(Check::Order, fr, expected));
                }
                self.phase = Phase::Prepared;
                let prepared = Prepared {
                    frame: frame.clone(),
                    reservation_id: reservation_id.clone(),
                    journal_sha256: journal_sha256.clone(),
                };
                self.prepared = Some(prepared.clone());
                return self.authorize(&prepared, input, process, options);
            }
            FrameKind::Authorized {
                reservation_id,
                journal_sha256,
            } => {
                let prepared = self.prepared.as_ref();
                if !command.authorizes()
                    || self.phase != Phase::Authorizing
                    || prepared.map(|p| &p.reservation_id) != Some(reservation_id)
                    || prepared.map(|p| &p.journal_sha256) != Some(journal_sha256)
                {
                    return Err(self.reject(Check::Order, fr, expected));
                }
                self.handoff = Handoff::Acknowledged;
                self.phase = Phase::Authorized;
                if let Some(callback) = options.on_authorized.as_mut() {
                    callback(&frame);
                }
                return Ok(());
            }
            FrameKind::Outcome(_) => {
                let after_authorization = command.authorizes() && self.phase == Phase::Authorized;
                if !command.recovers() && !after_authorization {
                    return Err(self.reject(Check::Order, fr, expected));
                }
            }
        }
        self.terminal = Some(frame);
        Ok(())
    }

    fn progress(
        &mut self,
        frame: &AdapterFrame,
        downloaded: u64,
        total: Option<u64>,
        expected: u64,
        options: &mut Options<'_>,
    ) -> Result<(), AdapterError> {
        let ordered = matches!(self.command.command, Command::Download { .. })
            && downloaded >= self.downloaded
            && total.is_none_or(|t| downloaded <= t)
            && self.total.is_none_or(|known| Some(known) == total);
        if !ordered {
            return Err(self.reject(Check::Order, Some(frame), expected));
        }
        if downloaded > self.downloaded {
            self.progressed(options);
        }
        self.downloaded = downloaded;
        self.total = total;
        if matches!(frame.kind, FrameKind::Progress { .. })
            && let Some(callback) = options.on_progress.as_mut()
        {
            callback(downloaded, total);
        }
        Ok(())
    }

    fn authorize(
        &mut self,
        prepared: &Prepared,
        input: &mut Box<dyn Write + Send>,
        process: &mut dyn HelperProcess,
        options: &mut Options<'_>,
    ) -> Result<(), AdapterError> {
        let allowed = options
            .authorize
            .as_mut()
            .is_some_and(|authorize| authorize(prepared));
        if !allowed {
            return Err(self.error(Failure::Cancelled, None));
        }
        if options.cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(self.error(Failure::Cancelled, None));
        }
        let Some(continuation) = install_authorization(
            &self.command.binding,
            &prepared.reservation_id,
            &prepared.journal_sha256,
        ) else {
            return Err(self.error(Failure::Closed, None));
        };
        let bytes = frame::encode(&continuation).map_err(|_| self.error(Failure::Closed, None))?;
        // From here a partial write may have reached the helper: only recovery can resolve it.
        // The process is marked kept before the first byte goes out, so a panic in a caller
        // callback can never unwind into a drop guard that kills a mid-install helper (R1).
        self.handoff = Handoff::Uncertain;
        self.phase = Phase::Authorizing;
        process.handed_off();
        input
            .write_all(&bytes)
            .and_then(|()| input.flush())
            .map_err(|_| self.error(Failure::Closed, None))
    }
}

/// After a failed fresh install, releases the managed reservation only when nothing that could
/// change the app reached the helper (`service.ts`: `pre_handoff`). Returns whether it released.
pub fn release_before_handoff(
    home: &std::path::Path,
    transaction_id: &str,
    recovery: bool,
    error: &AdapterError,
) -> Result<bool, pacer_admission::AdmissionError> {
    if recovery || error.handoff != Handoff::None {
        return Ok(false);
    }
    pacer_admission::release(home, transaction_id)?;
    Ok(true)
}

#[cfg(test)]
#[path = "tests/pipe.rs"]
mod tests;
