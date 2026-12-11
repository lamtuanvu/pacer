//! The desktop update state machine (`createDesktopUpdateRuntime` in
//! `src/update/desktop/service.ts`), with service adoption (`adopt`) and without the retired
//! pause and resume of 0.21.1 to 0.21.4 (decision D2: dropped).
//!
//! ```text
//!  idle ──check──▶ checking ──checked──▶ idle (candidate) ──download──▶ downloading ──▶ ready
//!    ▲               │ fail: error/idle                         │ fail: error            │
//!    │               ▼                                          ▼                        │ restart
//!    └──────────── error ◀────────────── pre_handoff ◀─────── reserved ◀── waiting ◀────┘
//!                                                (handoff none)   │   (reservation granted;
//!                                                                 │    cancel/close → ready)
//!                                         authorize-install sent  ▼
//!                                         installing ──outcome──▶ complete | restored
//!                                              │ handoff uncertain
//!                                              ▼
//!                                         recovery-failed ──recover──▶ complete | restored
//! ```
//!
//! Safety rules, as TypeScript keeps them:
//! - The reservation is taken in `waiting` and released only when nothing that could change
//!   the app reached the helper (a fresh install that failed with hand-off `none`), or after an
//!   authenticated outcome proof, or when reconciliation finds a transaction that never started.
//! - A failure after the authorisation write (hand-off uncertain or acknowledged) moves to
//!   `recovery-failed` with `handoff_uncertain` and keeps the reservation; only the helper's
//!   recovery command, with fresh native authority, may resolve it.
//! - Every transition is one compare-and-swap record write, so a crash leaves the last durable
//!   phase; on the next start reconciliation maps it to a defined phase (see [`Runtime::reconcile`]).
use crate::deps::{
    Adapter, AdapterRequest, Clock, Failure, Gate, Hooks, Native, Publisher, Reason, Session,
    Settings, mark_setup_health_required, unavailable,
};
use crate::policy::{self, Request};
use crate::record::{self, Action, Phase, RecordError, UpdateRecord};
use pacer_desktop_native::adapter::{FrameKind, Installation, Outcome, Ownership};
use pacer_desktop_native::pipe::{Handoff, Prepared};
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

/// Shown when a nightly check reaches a desktop helper that predates update channels.
pub const NIGHTLY_HELPER_TOO_OLD: &str =
    "This desktop app is too old for the nightly channel. Update the app or switch to Stable.";
pub const CHECK_UNAVAILABLE: &str = "check_unavailable";
pub const CHECK_INTERRUPTED: &str = "check_interrupted";
pub const DOWNLOAD_FAILED: &str = "download_failed";
pub const HELPER_INTEGRITY_DETAIL: &str =
    "pacer couldn't verify its update helper. Reinstall pacer from the website, then check again.";
pub const HELPER_DATA_FOLDER_DETAIL: &str = "pacer's data folder has unexpected permissions. Check its owner and permissions, then check again.";
pub const STORAGE_FAILURE_DETAIL: &str = "pacer couldn't prepare the update because there isn't enough free disk space or its data folder isn't writable. Free some space, then check again.";
const TRANSIENT_CHECK_DETAIL: &str =
    "Couldn't check for updates. Check your connection, then try again.";
const DOWNLOAD_FAILED_DETAIL: &str = "The update couldn't be downloaded. Check your connection, then choose Download update to try again.";
const DOWNLOAD_INTERRUPTED_DETAIL: &str =
    "The download was interrupted. Choose Download update to try again.";
const GENERIC_DOWNLOAD_DETAIL: &str = "The update couldn't be downloaded. Try again later.";
const RETIRED_CHANNEL_DETAIL: &str =
    "Updates stopped working until pacer's service restarts. Restart pacer, then check again.";
const CHECK_RETRY_DELAYS: [f64; 3] = [60_000.0, 300_000.0, 900_000.0];
const FAILURE_DELAYS: [f64; 5] = [60_000.0, 300_000.0, 900_000.0, 3_600_000.0, 21_600_000.0];
const DAY_MS: f64 = 86_400_000.0;

fn conflict() -> CoreError {
    CoreError::new(Code::Conflict, "Desktop update state changed")
        .hint("Read the current status and retry with a new request ID.")
}

fn superseded(error: &CoreError) -> bool {
    matches!(error.code, Code::Conflict | Code::NotAllowed)
}

/// What a public operation or a job failed with.
#[derive(Debug)]
enum Fault {
    Core(CoreError),
    Adapter(Failure),
}

impl From<CoreError> for Fault {
    fn from(error: CoreError) -> Self {
        Self::Core(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivePhase {
    Checking,
    Downloading,
    Reserved,
    Recovering,
}

#[derive(Clone)]
struct Active {
    token: u64,
    cancel: Arc<AtomicBool>,
    previous: UpdateRecord,
    phase: ActivePhase,
}

struct RecoveryAttempt {
    transaction_id: String,
    count: u32,
    retry_at: Option<f64>,
}

#[derive(Default)]
struct Inner {
    known: HashMap<String, Installation>,
    watched: HashMap<String, String>,
    active: HashMap<String, Active>,
    waiting_sessions: HashMap<String, String>,
    next_check: HashMap<String, f64>,
    failures: HashMap<String, usize>,
    initialized: HashSet<String>,
    coordination_errors: HashSet<String>,
    delivery_errors: HashSet<String>,
    pending_publications: HashSet<String>,
    recovery_attempts: HashMap<String, RecoveryAttempt>,
    check_retries: HashMap<String, (usize, f64)>,
    handed_over: HashSet<String>,
    started: bool,
    stopped: bool,
    runtime_error: bool,
}

/// The dependencies of one runtime.
pub struct Deps {
    pub native: Arc<dyn Native>,
    pub adapter: Option<Arc<dyn Adapter>>,
    pub gate: Arc<dyn Gate>,
    pub publisher: Arc<dyn Publisher>,
    pub clock: Arc<dyn Clock>,
    pub settings: Arc<dyn Settings>,
    /// A value in `[0, 1]` for the check jitter (up to an hour).
    pub random: Arc<dyn Fn() -> f64 + Send + Sync>,
}

/// One installation-keyed update state machine per service home.
pub struct Runtime {
    home: PathBuf,
    adoption: Arc<crate::adopt::Runtime>,
    deps: Deps,
    inner: Mutex<Inner>,
    /// Serialises ticks and public mutations, as the single TypeScript event loop does.
    turn: Mutex<()>,
    ticking: AtomicBool,
    next_token: AtomicU64,
    jobs: Arc<(Mutex<usize>, Condvar)>,
    log: Box<dyn Fn(&str) + Send + Sync>,
    /// Test seam: the next job thread fails to spawn.
    #[cfg(test)]
    pub(crate) spawn_fails: AtomicBool,
}

/// Clears an installation's `active` entry when its operation ends, however it ends: a job
/// that panics must not leave the installation looking busy until the service restarts. It
/// never releases anything (fail closed); reconciliation decides what happens next.
struct ActiveGuard<'a> {
    runtime: &'a Runtime,
    id: &'a str,
    token: u64,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        let mut inner = lock(&self.runtime.inner);
        if inner
            .active
            .get(self.id)
            .is_some_and(|a| a.token == self.token)
        {
            inner.active.remove(self.id);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Runtime {
    pub fn new(home: PathBuf, deps: Deps) -> Arc<Self> {
        Arc::new(Self {
            adoption: crate::adopt::Runtime::new(
                home.clone(),
                deps.native.clone(),
                deps.adapter.clone(),
                deps.gate.clone(),
                deps.clock.clone(),
            ),
            home,
            deps,
            inner: Mutex::new(Inner::default()),
            turn: Mutex::new(()),
            ticking: AtomicBool::new(false),
            next_token: AtomicU64::new(1),
            jobs: Arc::new((Mutex::new(0), Condvar::new())),
            log: Box::new(|line| eprintln!("{line}")),
            #[cfg(test)]
            spawn_fails: AtomicBool::new(false),
        })
    }

    pub fn with_log(home: PathBuf, deps: Deps, log: Box<dyn Fn(&str) + Send + Sync>) -> Arc<Self> {
        let mut runtime = Self::new(home, deps);
        if let Some(r) = Arc::get_mut(&mut runtime) {
            r.log = log;
        }
        runtime
    }

    pub fn home(&self) -> &std::path::Path {
        &self.home
    }

    fn jitter(&self) -> f64 {
        (self.deps.random)().clamp(0.0, 1.0) * 3_600_000.0
    }

    fn now(&self) -> f64 {
        self.deps.clock.monotonic_ms()
    }

    fn record(&self, id: &str) -> Result<UpdateRecord, CoreError> {
        record::read(&self.home, id)
    }

    fn live_session(&self, id: &str) -> Option<Session> {
        let boot = self.deps.clock.boot_id();
        self.deps
            .native
            .sessions()
            .into_iter()
            .find(|s| s.installation.id == id && s.boot_id == boot)
    }

    fn is_current(&self, session: &Session) -> bool {
        self.live_session(&session.installation.id)
            .is_some_and(|current| {
                current.session_id == session.session_id
                    && current.desktop == session.desktop
                    && current.service == session.service
            })
    }

    fn installation(&self, id: &str) -> Result<Installation, CoreError> {
        record::assert_identifier(id)?;
        lock(&self.inner)
            .known
            .get(id)
            .cloned()
            .ok_or_else(unavailable)
    }

    fn operational(&self) -> Result<(), CoreError> {
        let inner = lock(&self.inner);
        if !inner.started || inner.stopped || inner.runtime_error {
            return Err(unavailable());
        }
        Ok(())
    }

    fn stopped(&self) -> bool {
        lock(&self.inner).stopped
    }

    fn require_session(&self, id: &str) -> Result<Session, CoreError> {
        self.operational()?;
        self.installation(id)?;
        {
            let inner = lock(&self.inner);
            if !inner.initialized.contains(id) || inner.coordination_errors.contains(id) {
                return Err(unavailable());
            }
        }
        self.live_session(id).ok_or_else(unavailable)
    }

    fn verified(&self, id: &str) -> Result<Session, CoreError> {
        let session = self.require_session(id)?;
        if self.deps.native.reverify(&session).is_err() {
            return Err(unavailable());
        }
        if self.stopped() || !self.is_current(&session) {
            return Err(unavailable());
        }
        Ok(session)
    }

    /// Publishes the latest status; a failed delivery is retried by the next tick and shown as
    /// a delivery warning, never as a transaction failure.
    fn emit(&self, id: &str) {
        let Ok(mut status) = self.status_view(id) else {
            return;
        };
        if status["error"]["code"] == "notification_failed" {
            status["error"] = Value::Null;
        }
        let delivered = self.deps.publisher.publish(id, &status);
        let mut inner = lock(&self.inner);
        if delivered {
            inner.delivery_errors.remove(id);
            inner.pending_publications.remove(id);
        } else {
            inner.delivery_errors.insert(id.to_owned());
            inner.pending_publications.insert(id.to_owned());
        }
    }

    fn persist(&self, next: &UpdateRecord) -> Result<UpdateRecord, CoreError> {
        let saved = record::write(&self.home, next, next.revision)?;
        self.emit(&saved.installation_id);
        Ok(saved)
    }

    /// `refreshStaleCandidate`: clears a candidate the registered installation already has, and
    /// arms a fresh check first, so even a failed write does not wait for the daily cadence.
    fn refresh_stale_candidate(&self, id: &str) -> Result<UpdateRecord, CoreError> {
        if self.adoption.pending(id)? {
            return self.record(id);
        }
        let installed = match self.live_session(id) {
            Some(session) => session.installation,
            None => self.installation(id)?,
        };
        let value = self.record(id)?;
        let Some(reconciled) = policy::reconcile_stale_candidate(&installed, &value) else {
            return Ok(value);
        };
        lock(&self.inner)
            .next_check
            .insert(id.to_owned(), self.now());
        match self.persist(&reconciled) {
            Ok(saved) => Ok(saved),
            Err(error) if error.code == Code::Conflict => {
                // Another writer advanced the record: retry once against its revision.
                let Ok(fresh) = self.record(id) else {
                    return Ok(reconciled);
                };
                match policy::reconcile_stale_candidate(&installed, &fresh) {
                    None => Ok(fresh),
                    Some(again) => Ok(self.persist(&again).unwrap_or(again)),
                }
            }
            // Status stays readable; the view masks the stale candidate meanwhile.
            Err(_) => Ok(reconciled),
        }
    }

    /// Bounded retries of interrupted or transient checks: 1, 5 and 15 minutes plus up to an
    /// hour of jitter, then the daily cadence. Never arms installs.
    fn arm_check_retry(&self, id: &str, immediate: bool) {
        let jitter = self.jitter();
        let now = self.now();
        let mut inner = lock(&self.inner);
        let prior = inner.check_retries.get(id).map_or(0, |(count, _)| *count);
        let count = (prior + 1).min(CHECK_RETRY_DELAYS.len() + 1);
        let retry_at = if count > CHECK_RETRY_DELAYS.len() {
            now + DAY_MS
        } else if immediate {
            now
        } else {
            now + CHECK_RETRY_DELAYS[count - 1] + jitter
        };
        inner.check_retries.insert(id.to_owned(), (count, retry_at));
        inner.next_check.insert(id.to_owned(), retry_at);
    }

    fn retry_check_on_reconnect(&self, id: &str) {
        let now = self.now();
        let mut inner = lock(&self.inner);
        let Some((count, _)) = inner.check_retries.get(id).copied() else {
            return;
        };
        if count >= CHECK_RETRY_DELAYS.len() {
            return;
        }
        inner.check_retries.insert(id.to_owned(), (count + 1, now));
        inner.next_check.insert(id.to_owned(), now);
    }

    fn failed(&self, id: &str) {
        {
            let mut inner = lock(&self.inner);
            inner.coordination_errors.insert(id.to_owned());
            inner.initialized.remove(id);
        }
        self.emit(id);
    }

    /// Runs `job` on its own thread; an error poisons only this installation until the next
    /// reconciliation (`track`).
    fn track(
        self: &Arc<Self>,
        id: &str,
        job: impl FnOnce(&Arc<Self>) -> Result<(), Fault> + Send + 'static,
    ) {
        let this = self.clone();
        let id_copy = id.to_owned();
        let id = id.to_owned();
        {
            let (count, _) = &*self.jobs;
            *lock(count) += 1;
        }
        let jobs = self.jobs.clone();
        #[cfg(test)]
        let refused = self.spawn_fails.swap(false, Ordering::SeqCst);
        #[cfg(not(test))]
        let refused = false;
        let spawned = if refused {
            Err(std::io::Error::other("spawn refused by the test seam"))
        } else {
            std::thread::Builder::new()
                .name("pacer-desktop-update".into())
                .spawn(move || {
                    // A panic in a job must not leave the counter raised or the installation usable.
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&this)));
                    match result {
                        Ok(Ok(())) => {}
                        Ok(Err(Fault::Core(error))) => {
                            (this.log)(&format!(
                                "pacer: desktop update job failed: {}",
                                error.message
                            ));
                            this.failed(&id);
                        }
                        Ok(Err(Fault::Adapter(failure))) => {
                            (this.log)(&format!(
                                "pacer: desktop update job failed: {}",
                                failure.reason.message()
                            ));
                            this.failed(&id);
                        }
                        Err(_) => this.failed(&id),
                    }
                    let (count, done) = &*jobs;
                    *lock(count) -= 1;
                    done.notify_all();
                })
                .map(|_| ())
        };
        if let Err(error) = spawned {
            // The job never ran: nothing owns the operation it was handed. Drop its `active`
            // entry so reconciliation sees the record as interrupted, and fail closed: no
            // release; the next tick reconciles (an open transaction goes to recovery).
            (self.log)(&format!("pacer: desktop update job not started: {error}"));
            lock(&self.inner).active.remove(&id_copy);
            self.failed(&id_copy);
            let (count, done) = &*self.jobs;
            *lock(count) -= 1;
            done.notify_all();
        }
    }

    fn replay(
        &self,
        current: &UpdateRecord,
        request: &Request,
        action: Action,
        params: &[(&str, Value)],
    ) -> Result<bool, CoreError> {
        let receipt = policy::replay(current, request, action, params)?;
        if let Some(receipt) = &receipt
            && receipt.transaction_id != current.transaction_id
        {
            return Err(conflict());
        }
        Ok(receipt.is_some())
    }

    /// Applies `change` and records the receipt in one write; a replayed request answers the
    /// current record with no second effect.
    fn commit_request(
        &self,
        request: &Request,
        action: Action,
        params: &[(&str, Value)],
        change: impl Fn(&UpdateRecord) -> Result<UpdateRecord, CoreError>,
    ) -> Result<(UpdateRecord, bool), CoreError> {
        let current = self.record(&request.installation_id)?;
        if self.replay(&current, request, action, params)? {
            return Ok((current, true));
        }
        let next = policy::remember(change(&current)?, request, action, params)?;
        match self.persist(&next) {
            Ok(saved) => Ok((saved, false)),
            Err(error) if error.code == Code::Conflict => {
                let fresh = self.record(&request.installation_id)?;
                if self.replay(&fresh, request, action, params)? {
                    return Ok((fresh, true));
                }
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    fn release(&self, id: &str, transaction_id: Option<&str>) -> Result<(), CoreError> {
        if let Some(tx) = transaction_id
            && self.installation(id)?.ownership == Ownership::Managed
        {
            self.deps.gate.release(tx)?;
        }
        Ok(())
    }

    /// Revokes a waiting restart and any operation that still needs the desktop session. A
    /// check or download helper is the service's own child and survives a desktop closing;
    /// once native authorisation is durable the helper owns shutdown and recovery.
    fn revoke_waiting(&self, id: &str, shutdown: bool) -> Result<(), CoreError> {
        let value = self.record(id)?;
        if value.phase == Phase::Waiting {
            self.persist(&policy::cancel_restart(&value)?)?;
            if let Some(tx) = &value.transaction_id {
                lock(&self.inner).waiting_sessions.remove(tx);
            }
        }
        let inner = lock(&self.inner);
        if let Some(operation) = inner.active.get(id)
            && operation.phase != ActivePhase::Recovering
            && (value.phase == Phase::Reserved || (shutdown && value.phase.network()))
        {
            operation.cancel.store(true, Ordering::SeqCst);
        }
        Ok(())
    }

    /// Learns the installations of live sessions; a re-registered desktop refreshes its record;
    /// a session that closed revokes its waiting restart.
    fn observe(&self) -> Result<(), CoreError> {
        let home = self.home.canonicalize().map_err(|_| unavailable())?;
        let sessions = self.deps.native.sessions();
        for session in &sessions {
            record::assert_identifier(&session.installation.id)?;
            record::assert_identifier(&session.desktop_client_id)?;
            record::assert_identifier(&session.session_id)?;
            let theirs = std::path::Path::new(&session.installation.pacer_home)
                .canonicalize()
                .map_err(|_| unavailable())?;
            if theirs != home {
                return Err(unavailable());
            }
            let id = session.installation.id.clone();
            let changed = {
                let mut inner = lock(&self.inner);
                let changed = inner.watched.get(&id) != Some(&session.session_id);
                if changed || !inner.known.contains_key(&id) {
                    // A re-registered desktop can report a hand-installed version.
                    inner.known.insert(id.clone(), session.installation.clone());
                }
                if changed {
                    inner.watched.insert(id.clone(), session.session_id.clone());
                }
                changed
            };
            if changed {
                // A corrupt record poisons only this installation.
                if self.refresh_stale_candidate(&id).is_err() {
                    self.failed(&id);
                }
                self.retry_check_on_reconnect(&id);
            }
        }
        let closed: Vec<String> = {
            let mut inner = lock(&self.inner);
            let closed: Vec<String> = inner
                .watched
                .iter()
                .filter(|(id, sid)| {
                    !sessions
                        .iter()
                        .any(|s| &&s.installation.id == id && &&s.session_id == sid)
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in &closed {
                inner.watched.remove(id);
            }
            closed
        };
        if !self.stopped() {
            for id in closed {
                if self.revoke_waiting(&id, false).is_err() {
                    self.failed(&id);
                }
            }
        }
        Ok(())
    }

    fn reset_after_network(value: &UpdateRecord, previous: &UpdateRecord) -> UpdateRecord {
        let ready = previous.phase == Phase::Ready;
        let mut next = value.clone();
        next.phase = if ready { Phase::Ready } else { Phase::Idle };
        next.candidate = previous.candidate.clone();
        next.downloaded_bytes = if ready { previous.downloaded_bytes } else { 0 };
        next.total_bytes = if ready { previous.total_bytes } else { None };
        next.error = None;
        next
    }

    fn is_active(&self, id: &str, token: u64) -> bool {
        lock(&self.inner)
            .active
            .get(id)
            .is_some_and(|a| a.token == token)
    }

    fn new_active(&self, previous: UpdateRecord, phase: ActivePhase) -> Active {
        Active {
            token: self.next_token.fetch_add(1, Ordering::SeqCst),
            cancel: Arc::new(AtomicBool::new(false)),
            previous,
            phase,
        }
    }

    /// One check or download, then the automatic download a fresh candidate allows.
    fn network(
        self: &Arc<Self>,
        id: &str,
        operation: &Active,
        request: &AdapterRequest,
    ) -> Result<(), Fault> {
        let guard = ActiveGuard {
            runtime: self,
            id,
            token: operation.token,
        };
        let outcome = self.network_run(id, operation, request);
        if let Err(fault) = outcome
            && self.is_active(id, operation.token)
            && !self.stopped()
        {
            self.network_failed(id, operation, request, &fault)?;
        }
        drop(guard);
        if !self.stopped() && matches!(request, AdapterRequest::Check { .. }) {
            let value = self.record(id)?;
            if value.phase == Phase::Idle
                && value.auto_download
                && value
                    .candidate
                    .as_ref()
                    .is_some_and(|c| value.failed_version.as_deref() != Some(c.version.as_str()))
                && self.live_session(id).is_some()
            {
                let request = Request {
                    installation_id: id.to_owned(),
                    request_id: uuid::Uuid::new_v4().to_string(),
                    expect_revision: value.revision,
                };
                if let Err(error) = self.start_network(&request, "download", true)
                    && !superseded(&error)
                {
                    return Err(error.into());
                }
            }
        }
        Ok(())
    }

    fn network_run(
        self: &Arc<Self>,
        id: &str,
        operation: &Active,
        request: &AdapterRequest,
    ) -> Result<(), Fault> {
        let adapter = self
            .deps
            .adapter
            .clone()
            .ok_or(Fault::Adapter(Failure::new(Reason::Unavailable)))?;
        let this = self.clone();
        let cancel = operation.cancel.clone();
        let mut on_progress = |downloaded: u64, total: Option<u64>| {
            let ok = (|| {
                if !this.is_active(id, operation.token) || this.stopped() {
                    return Err(conflict());
                }
                let mut value = this.record(id)?;
                if value.phase != Phase::Downloading {
                    return Err(conflict());
                }
                value.downloaded_bytes = downloaded;
                value.total_bytes = total;
                this.persist(&value).map(|_| ())
            })();
            // A progress write that is refused ends the operation, as a throw in TypeScript's
            // progress callback does.
            if ok.is_err() {
                cancel.store(true, Ordering::SeqCst);
            }
        };
        let mut authorize = |_: &Prepared| Ok(false);
        let mut on_authorized = || {};
        let frame = adapter
            .run(
                request,
                Hooks {
                    cancel: &operation.cancel,
                    on_progress: &mut on_progress,
                    authorize: &mut authorize,
                    on_authorized: &mut on_authorized,
                },
            )
            .map_err(Fault::Adapter)?;
        if !self.is_active(id, operation.token) || self.stopped() {
            return Ok(());
        }
        let mut value = self.record(id)?;
        let installed = self.installation(id)?;
        let expected = match operation.phase {
            ActivePhase::Checking => Phase::Checking,
            _ => Phase::Downloading,
        };
        if value.phase != expected {
            return Err(conflict().into());
        }
        match frame.kind {
            FrameKind::Checked { candidate: offered } => {
                if let Some(offered) = &offered
                    && (offered.arch != installed.arch
                        || !offered.protocol_majors.contains(&3)
                        || !offered.rollback_compatible)
                {
                    return Err(CoreError::new(
                        Code::NotAllowed,
                        "Desktop release is incompatible",
                    )
                    .into());
                }
                let candidate =
                    offered.filter(|c| policy::version_cmp(&c.version, &installed.version) > 0);
                let previous = &operation.previous;
                let previous_ready =
                    previous.phase == Phase::Ready && previous.candidate == candidate;
                value.candidate = candidate;
                value.phase = if previous_ready {
                    Phase::Ready
                } else {
                    Phase::Idle
                };
                value.checked_at = Some(self.deps.clock.now_s());
                value.error = None;
                value.downloaded_bytes = if previous_ready {
                    previous.downloaded_bytes
                } else {
                    0
                };
                value.total_bytes = if previous_ready {
                    previous.total_bytes
                } else {
                    None
                };
                self.persist(&value)?;
                let next = self.now() + DAY_MS + self.jitter();
                let mut inner = lock(&self.inner);
                inner.failures.remove(id);
                inner.check_retries.remove(id);
                inner.next_check.insert(id.to_owned(), next);
            }
            FrameKind::Downloaded {
                candidate,
                downloaded,
                total,
            } => {
                value.phase = Phase::Ready;
                value.candidate = Some(candidate);
                value.downloaded_bytes = downloaded;
                value.total_bytes = Some(total);
                value.error = None;
                self.persist(&value)?;
            }
            _ => return Err(conflict().into()),
        }
        Ok(())
    }

    fn network_failed(
        &self,
        id: &str,
        operation: &Active,
        request: &AdapterRequest,
        fault: &Fault,
    ) -> Result<(), CoreError> {
        let value = self.record(id)?;
        let expected = match operation.phase {
            ActivePhase::Checking => Phase::Checking,
            _ => Phase::Downloading,
        };
        if value.phase != expected {
            return Ok(());
        }
        let restored = Self::reset_after_network(&value, &operation.previous);
        let failure = match fault {
            Fault::Adapter(failure) => Some(*failure),
            Fault::Core(_) => None,
        };
        let reason = failure.map(|f| f.reason);
        let check = matches!(request, AdapterRequest::Check { .. });
        let download = !check;
        let integrity = reason == Some(Reason::Integrity);
        let storage = reason == Some(Reason::Storage);
        let data_folder = integrity && failure.is_some_and(|f| f.data_folder);
        let retired = reason == Some(Reason::ChannelRetired);
        let nightly = matches!(request, AdapterRequest::Check { nightly: true, .. });
        // A helper that predates channels closes on the nightly key without sending a frame.
        let too_old = check
            && nightly
            && reason == Some(Reason::Closed)
            && failure.is_some_and(|f| f.before_frames);
        let transient = !too_old
            && !integrity
            && !storage
            && !retired
            && check
            && matches!(
                reason,
                Some(Reason::Unavailable | Reason::Closed | Reason::Cancelled | Reason::Timeout)
            );
        let diagnostic = if too_old {
            NIGHTLY_HELPER_TOO_OLD
        } else {
            reason.map_or("Desktop update could not be verified", Reason::message)
        };
        let detail = if storage {
            STORAGE_FAILURE_DETAIL
        } else if data_folder {
            HELPER_DATA_FOLDER_DETAIL
        } else if integrity {
            HELPER_INTEGRITY_DETAIL
        } else if retired {
            RETIRED_CHANNEL_DETAIL
        } else if transient {
            TRANSIENT_CHECK_DETAIL
        } else if download {
            if matches!(
                reason,
                Some(Reason::Protocol | Reason::Remote | Reason::HelperDenied)
            ) {
                GENERIC_DOWNLOAD_DETAIL
            } else {
                DOWNLOAD_FAILED_DETAIL
            }
        } else {
            diagnostic
        };
        let code = if transient {
            CHECK_UNAVAILABLE
        } else if download {
            DOWNLOAD_FAILED
        } else {
            "update_failed"
        };
        let mut next = restored;
        if next.phase != Phase::Ready {
            next.phase = Phase::Error;
        }
        next.error = Some(RecordError::new(code, detail));
        self.persist(&next)?;
        if check {
            self.arm_check_retry(id, false);
        } else {
            let jitter = self.jitter();
            let now = self.now();
            let mut inner = lock(&self.inner);
            let count = inner.failures.get(id).copied().unwrap_or(0) + 1;
            inner.failures.insert(id.to_owned(), count);
            let delay = FAILURE_DELAYS[(count - 1).min(FAILURE_DELAYS.len() - 1)];
            inner.next_check.insert(id.to_owned(), now + delay + jitter);
        }
        Ok(())
    }

    fn start_network(
        self: &Arc<Self>,
        request: &Request,
        command: &'static str,
        automatic: bool,
    ) -> Result<Value, CoreError> {
        self.verified(&request.installation_id)?;
        let id = request.installation_id.clone();
        if automatic && !self.record(&id)?.auto_download {
            return self.status(&id);
        }
        if command == "check" && !self.deps.settings.checks_enabled() {
            return Err(CoreError::new(
                Code::NotAllowed,
                "Update checking is disabled",
            ));
        }
        if !self
            .deps
            .adapter
            .as_ref()
            .is_some_and(|a| a.capable(command))
        {
            return Err(unavailable());
        }
        let previous = Mutex::new(None);
        let (saved, repeated) = self.commit_request(
            request,
            if command == "check" {
                Action::Check
            } else {
                Action::Download
            },
            &[],
            |current| {
                if current.phase.pending() || current.phase.network() {
                    return Err(conflict());
                }
                if command == "download" && current.candidate.is_none() {
                    return Err(conflict());
                }
                *lock(&previous) = Some(current.clone());
                let mut next = current.clone();
                next.phase = if command == "check" {
                    Phase::Checking
                } else {
                    Phase::Downloading
                };
                next.error = None;
                if command == "download" {
                    next.downloaded_bytes = 0;
                    next.total_bytes = None;
                }
                Ok(next)
            },
        )?;
        if !repeated {
            let previous = lock(&previous).take().unwrap_or_else(|| saved.clone());
            let operation = self.new_active(
                previous,
                if command == "check" {
                    ActivePhase::Checking
                } else {
                    ActivePhase::Downloading
                },
            );
            lock(&self.inner)
                .active
                .insert(id.clone(), operation.clone());
            let input = if command == "check" {
                // Read on every check, so a channel change applies to the next check.
                AdapterRequest::Check {
                    installation_id: id.clone(),
                    revision: saved.revision,
                    nightly: self.deps.settings.nightly(),
                }
            } else {
                AdapterRequest::Download {
                    installation_id: id.clone(),
                    revision: saved.revision,
                    candidate: saved.candidate.clone().ok_or_else(conflict)?,
                }
            };
            self.track(&id, move |this| {
                let id = input.installation_id().to_owned();
                this.network(&id, &operation, &input)
            });
        }
        self.status(&id)
    }

    /// Runs the install (or, with `recovery`, the recovery) of the record's transaction.
    fn install(self: &Arc<Self>, id: &str, session: &Session, recovery: bool) -> Result<(), Fault> {
        let previous = self.record(id)?;
        let Some(transaction_id) = previous.transaction_id.clone() else {
            return Ok(());
        };
        let operation = {
            let mut inner = lock(&self.inner);
            if inner.active.contains_key(id) {
                return Ok(());
            }
            if recovery {
                let count = inner
                    .recovery_attempts
                    .get(id)
                    .filter(|a| a.transaction_id == transaction_id)
                    .map_or(0, |a| a.count);
                inner.recovery_attempts.insert(
                    id.to_owned(),
                    RecoveryAttempt {
                        transaction_id: transaction_id.clone(),
                        count: count + 1,
                        retry_at: None,
                    },
                );
            }
            let operation = Active {
                token: self.next_token.fetch_add(1, Ordering::SeqCst),
                cancel: Arc::new(AtomicBool::new(false)),
                previous: previous.clone(),
                phase: if recovery {
                    ActivePhase::Recovering
                } else {
                    ActivePhase::Reserved
                },
            };
            inner.active.insert(id.to_owned(), operation.clone());
            operation
        };
        let _guard = ActiveGuard {
            runtime: self,
            id,
            token: operation.token,
        };
        let result = self.install_run(
            id,
            session,
            recovery,
            &previous,
            &transaction_id,
            &operation,
        );
        match result {
            Ok(()) => Ok(()),
            Err(fault) => self.install_failed(id, recovery, &transaction_id, fault),
        }
    }

    fn install_run(
        self: &Arc<Self>,
        id: &str,
        session: &Session,
        recovery: bool,
        previous: &UpdateRecord,
        transaction_id: &str,
        operation: &Active,
    ) -> Result<(), Fault> {
        let adapter = self
            .deps
            .adapter
            .clone()
            .ok_or(Fault::Adapter(Failure::new(Reason::Unavailable)))?;
        let request = if recovery {
            AdapterRequest::Recover {
                installation_id: id.to_owned(),
                revision: previous.revision,
                transaction_id: transaction_id.to_owned(),
            }
        } else {
            AdapterRequest::Install {
                installation_id: id.to_owned(),
                revision: previous.revision,
                transaction_id: transaction_id.to_owned(),
                candidate: previous.candidate.clone().ok_or_else(conflict)?,
                target: self.installation(id)?,
            }
        };
        let this = self.clone();
        let reserved = |this: &Self| {
            this.record(id).is_ok_and(|r| {
                r.phase == Phase::Reserved && r.transaction_id.as_deref() == Some(transaction_id)
            })
        };
        let mut authorize = |prepared: &Prepared| -> Result<bool, CoreError> {
            if this.stopped() || !this.is_current(session) {
                return Ok(false);
            }
            this.deps.native.reverify(session)?;
            if this.stopped() || !this.is_current(session) || !reserved(&this) {
                return Ok(false);
            }
            let allowed = this.deps.native.authorize_install(session, prepared)?;
            Ok(allowed && !this.stopped() && this.is_current(session) && reserved(&this))
        };
        let cancel = operation.cancel.clone();
        let this2 = self.clone();
        let mut on_authorized = || {
            let moved = (|| {
                let mut value = this2.record(id)?;
                if value.phase != Phase::Reserved
                    || value.transaction_id.as_deref() != Some(transaction_id)
                {
                    return Err(conflict());
                }
                value.phase = Phase::Installing;
                this2.persist(&value).map(|_| ())
            })();
            if moved.is_err() {
                cancel.store(true, Ordering::SeqCst);
            }
        };
        let mut on_progress = |_: u64, _: Option<u64>| {};
        let frame = adapter
            .run(
                &request,
                Hooks {
                    cancel: &operation.cancel,
                    on_progress: &mut on_progress,
                    authorize: &mut authorize,
                    on_authorized: &mut on_authorized,
                },
            )
            .map_err(Fault::Adapter)?;
        let FrameKind::Outcome(outcome) = frame.kind else {
            return Err(conflict().into());
        };
        let mut value = self.record(id)?;
        if value.transaction_id.as_deref() != Some(transaction_id) {
            return Err(conflict().into());
        }
        if outcome == Outcome::RecoveryFailed {
            lock(&self.inner).recovery_attempts.remove(id);
            value.phase = Phase::RecoveryFailed;
            value.error = Some(RecordError::new(
                "recovery_failed",
                "Desktop recovery requires repair",
            ));
            self.persist(&value)?;
            return Ok(());
        }
        let (confirmed, attempted) = self.deps.native.verify_outcome(session, &value, outcome)?;
        if outcome == Outcome::Committed && !attempted {
            return Err(conflict().into());
        }
        let mut expected = self.installation(id)?;
        if outcome == Outcome::Committed {
            expected.version = value
                .candidate
                .as_ref()
                .map(|c| c.version.clone())
                .ok_or_else(conflict)?;
        }
        if confirmed != expected {
            return Err(conflict().into());
        }
        lock(&self.inner).known.insert(id.to_owned(), confirmed);
        let completed = outcome == Outcome::Committed;
        let mut done = self.record(id)?;
        done.phase = if completed {
            Phase::Complete
        } else {
            Phase::Restored
        };
        done.error = None;
        if outcome == Outcome::Restored && attempted {
            done.failed_version = value.candidate.as_ref().map(|c| c.version.clone());
        } else {
            done.failed_version = value.failed_version.clone();
        }
        done.request_id = None;
        done.requested_by = None;
        done.requester_boot_id = None;
        self.persist(&done)?;
        if completed {
            mark_setup_health_required(&self.home);
        }
        // Release before anything else: replacement runners may start only after the swap.
        self.release(id, Some(transaction_id))?;
        if completed {
            self.signal_committed(transaction_id);
        }
        lock(&self.inner).recovery_attempts.remove(id);
        Ok(())
    }

    fn install_failed(
        &self,
        id: &str,
        recovery: bool,
        transaction_id: &str,
        fault: Fault,
    ) -> Result<(), Fault> {
        let mut value = self.record(id)?;
        if value.transaction_id.as_deref() != Some(transaction_id)
            // A verified terminal outcome stays terminal if reservation cleanup fails.
            || matches!(value.phase, Phase::Complete | Phase::Restored)
        {
            return Err(fault);
        }
        // Only a fresh install can prove nothing was handed off.
        if let Fault::Adapter(failure) = &fault
            && !recovery
            && failure.handoff == Handoff::None
        {
            let detail = match failure.reason {
                Reason::Storage => STORAGE_FAILURE_DETAIL,
                Reason::Integrity if failure.data_folder => HELPER_DATA_FOLDER_DETAIL,
                Reason::Integrity => HELPER_INTEGRITY_DETAIL,
                reason => reason.message(),
            };
            value.phase = Phase::Error;
            value.request_id = None;
            value.requested_by = None;
            value.requester_boot_id = None;
            value.error = Some(RecordError::new("pre_handoff", detail));
            self.persist(&value)?;
            self.release(id, Some(transaction_id))?;
            return Ok(());
        }
        value.phase = Phase::RecoveryFailed;
        value.error = Some(RecordError::new(
            "handoff_uncertain",
            "Desktop update requires transaction recovery",
        ));
        self.persist(&value)?;
        // Retry only recovery, with fresh native authority; never release or reinstall.
        let now = self.now();
        let stopped = self.stopped();
        let mut inner = lock(&self.inner);
        let count = inner
            .recovery_attempts
            .get(id)
            .filter(|a| a.transaction_id == transaction_id)
            .map_or(0, |a| a.count);
        if !stopped && count < 5 {
            inner.recovery_attempts.insert(
                id.to_owned(),
                RecoveryAttempt {
                    transaction_id: transaction_id.to_owned(),
                    count,
                    retry_at: Some(now + 1000.0 * f64::from(2_u32.pow(count))),
                },
            );
        }
        Ok(())
    }

    /// The commit signal (ADR 2026-11-25 point 4). Native runners outlive the service, so the
    /// handover has nothing to move (S4.10); it is logged once per transaction.
    fn signal_committed(&self, transaction_id: &str) {
        if lock(&self.inner)
            .handed_over
            .insert(transaction_id.to_owned())
        {
            (self.log)("pacer: handover (commit): signalled=0");
        }
    }

    fn advance_waiting(self: &Arc<Self>, id: &str) -> Result<(), Fault> {
        let value = self.record(id)?;
        let (Phase::Waiting, Some(tx)) = (value.phase, value.transaction_id.clone()) else {
            return Ok(());
        };
        let session = self.live_session(id);
        let installed = match &session {
            Some(s) => s.installation.clone(),
            None => self.installation(id)?,
        };
        // The target is already installed: nothing is left to wait for.
        if value
            .candidate
            .as_ref()
            .is_some_and(|c| policy::version_cmp(&c.version, &installed.version) <= 0)
        {
            self.persist(&policy::cancel_restart(&value)?)?;
            lock(&self.inner).waiting_sessions.remove(&tx);
            self.release(id, Some(&tx))?;
            let mut released = self.record(id)?;
            if released.transaction_id.as_deref() == Some(tx.as_str())
                && released.phase == Phase::Ready
            {
                released.transaction_id = None;
                self.persist(&released)?;
            }
            self.refresh_stale_candidate(id)?;
            return Ok(());
        }
        let boot = self.deps.clock.boot_id();
        let Some(session) = session.filter(|s| {
            value.requester_boot_id.as_deref() == Some(boot.as_str())
                && value.requested_by.as_deref() == Some(s.desktop_client_id.as_str())
                && lock(&self.inner).waiting_sessions.get(&tx) == Some(&s.session_id)
        }) else {
            self.revoke_waiting(id, false)?;
            return Ok(());
        };
        self.deps.native.reverify(&session)?;
        if !self.is_current(&session) || self.stopped() {
            self.revoke_waiting(id, false)?;
            return Ok(());
        }
        // Wait for all open work: nothing runs through the swap, and nothing is stopped.
        let (reserved, blockers) = if self.installation(id)?.ownership == Ownership::Attached {
            (true, Vec::new())
        } else {
            self.deps.gate.reserve(&tx)?
        };
        let mut value = self.record(id)?;
        if value.phase != Phase::Waiting
            || value.transaction_id.as_deref() != Some(tx.as_str())
            || !self.is_current(&session)
            || self.stopped()
        {
            if reserved {
                self.release(id, Some(&tx))?;
            }
            if value.phase == Phase::Waiting {
                self.revoke_waiting(id, false)?;
            }
            return Ok(());
        }
        if !reserved {
            if value.blockers != blockers {
                value.blockers = blockers;
                self.persist(&value)?;
            }
            return Ok(());
        }
        value.phase = Phase::Reserved;
        value.blockers.clear();
        if let Err(error) = self.persist(&value) {
            self.release(id, Some(&tx))?;
            return Err(error.into());
        }
        let session = session.clone();
        self.track(id, move |this| {
            let id = session.installation.id.clone();
            this.install(&id, &session, false)
        });
        Ok(())
    }

    /// Reconciles a recorded installation once before it is eligible for public mutation or
    /// scheduling, mapping whatever phase a crash left to a defined one. Returns whether the
    /// caller should skip it this tick.
    ///
    /// - `waiting`: back to `ready` and the reservation (if any) released: no hand-off yet.
    /// - `checking`/`downloading` with no live helper: `error` (`check_interrupted`, retried
    ///   automatically) or `interrupted`.
    /// - `reserved` and later open phases: the helper's recovery command, never a release.
    /// - `ready`, `pre_handoff`, `complete` or `restored` still naming a transaction: release.
    fn reconcile(self: &Arc<Self>, id: &str) -> Result<bool, Fault> {
        if lock(&self.inner).initialized.contains(id) {
            return Ok(false);
        }
        let Some(session) = self.live_session(id) else {
            return Ok(true);
        };
        if self.deps.native.reverify(&session).is_err() {
            return Ok(true);
        }
        if self.stopped() || !self.is_current(&session) {
            return Ok(true);
        }
        let value = self.record(id)?;
        let active = lock(&self.inner).active.contains_key(id);
        if value.phase == Phase::Waiting {
            self.persist(&policy::cancel_restart(&value)?)?;
            self.release(id, value.transaction_id.as_deref())?;
        } else if value.phase.network() && !active {
            let check = value.phase == Phase::Checking;
            let mut next = value.clone();
            next.phase = Phase::Error;
            next.error = Some(RecordError::new(
                if check {
                    CHECK_INTERRUPTED
                } else {
                    "interrupted"
                },
                if check {
                    TRANSIENT_CHECK_DETAIL
                } else {
                    DOWNLOAD_INTERRUPTED_DETAIL
                },
            ));
            self.persist(&next)?;
            if check {
                self.arm_check_retry(id, true);
            }
        } else if value.phase.open_transaction() {
            if !self
                .deps
                .adapter
                .as_ref()
                .is_some_and(|a| a.capable("recover"))
                || !self.deps.native.installs()
            {
                return Err(unavailable().into());
            }
            let session = session.clone();
            self.track(id, move |this| {
                let id = session.installation.id.clone();
                this.install(&id, &session, true)
            });
        } else if let Some(tx) = value.transaction_id.clone()
            && ((value.phase == Phase::Ready && value.request_id.is_none())
                || (value.phase == Phase::Error
                    && value
                        .error
                        .as_ref()
                        .is_some_and(|e| e.code == "pre_handoff"))
                || matches!(value.phase, Phase::Complete | Phase::Restored))
        {
            self.release(id, Some(&tx))?;
            // A ready or never-started transaction whose target is already installed is stale.
            let mut released = self.record(id)?;
            let stale = released.transaction_id.as_deref() == Some(tx.as_str())
                && released.candidate.as_ref().is_some_and(|c| {
                    policy::version_cmp(&c.version, &session.installation.version) <= 0
                })
                && ((released.phase == Phase::Ready && released.request_id.is_none())
                    || (released.phase == Phase::Error
                        && released
                            .error
                            .as_ref()
                            .is_some_and(|e| e.code == "pre_handoff")));
            if stale {
                released.transaction_id = None;
                self.persist(&released)?;
                self.refresh_stale_candidate(id)?;
            }
        }
        {
            let mut inner = lock(&self.inner);
            inner.initialized.insert(id.to_owned());
            inner.coordination_errors.remove(id);
        }
        self.emit(id);
        Ok(true)
    }

    /// The status without side effects (the stale candidate is masked, not cleared).
    fn status_view(&self, id: &str) -> Result<Value, CoreError> {
        let installation = self.installation(id)?;
        let value = self.record(id)?;
        let mut status = policy::status(&installation, &value)?;
        self.adoption.status(id, &mut status)?;
        if self.adoption.pending(id)? {
            return Ok(status);
        }
        let inner = lock(&self.inner);
        if inner.runtime_error || inner.coordination_errors.contains(id) {
            status["actions"] = json!([]);
            status["error"] = json!({
                "code": "coordination_failed",
                "message": "Desktop update paused. Rechecking the connection and saved update state.",
                "hint": "Pacer will retry automatically. If this persists, quit and reopen Pacer; keep update recovery files in place.",
            });
            return Ok(status);
        }
        if inner.delivery_errors.contains(id) && status["error"].is_null() {
            status["error"] = json!({
                "code": "notification_failed",
                "message": "Update status notifications are delayed. Retrying automatically.",
                "hint": "Update controls are still available.",
            });
        }
        if !inner.initialized.contains(id) {
            status["actions"] = json!([]);
            return Ok(status);
        }
        drop(inner);
        if self.live_session(id).is_none() {
            status["actions"] = if value.phase == Phase::Waiting {
                json!(["cancel"])
            } else {
                json!([])
            };
            return Ok(status);
        }
        let adapter = self.deps.adapter.as_ref();
        let capable = |c: &str| adapter.is_some_and(|a| a.capable(c));
        let installs = self.deps.native.installs() && capable("install");
        let actions: Vec<Value> = status["actions"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|a| match a.as_str() {
                Some("adopt") => self.adoption.capable(),
                Some("check") => capable("check"),
                Some("download") => capable("download"),
                Some("restart") => installs,
                _ => true,
            })
            .collect();
        status["actions"] = Value::Array(actions);
        Ok(status)
    }

    // ----- public operations -----

    /// `desktop.update.status`.
    pub fn status(&self, id: &str) -> Result<Value, CoreError> {
        self.installation(id)?;
        self.refresh_stale_candidate(id)?;
        self.status_view(id)
    }

    /// The statuses of every known installation (the snapshot's `desktopUpdates`).
    pub fn list_statuses(&self) -> Vec<Value> {
        let mut ids: Vec<String> = lock(&self.inner).known.keys().cloned().collect();
        ids.sort();
        ids.iter().filter_map(|id| self.status(id).ok()).collect()
    }

    /// The desktop client a restart is bound to (`boundClientId`).
    pub fn bound_client_id(&self, id: &str) -> Result<String, CoreError> {
        Ok(self.require_session(id)?.desktop_client_id)
    }

    pub fn check(self: &Arc<Self>, request: &Request) -> Result<Value, CoreError> {
        let _turn = lock(&self.turn);
        self.start_network(request, "check", false)
    }

    pub fn download(self: &Arc<Self>, request: &Request) -> Result<Value, CoreError> {
        let _turn = lock(&self.turn);
        self.start_network(request, "download", false)
    }

    /// `desktop.update.restart`: only for the displayed version, from the verified desktop
    /// session that asked; the permission expires with that session.
    pub fn restart(self: &Arc<Self>, request: &Request, version: &str) -> Result<Value, CoreError> {
        let _turn = lock(&self.turn);
        let id = &request.installation_id;
        let session = self.verified(id)?;
        let client_id = session.desktop_client_id.clone();
        if !self.deps.native.installs()
            || !self
                .deps
                .adapter
                .as_ref()
                .is_some_and(|a| a.capable("install"))
        {
            return Err(unavailable());
        }
        let boot = self.deps.clock.boot_id();
        let current = self.record(id)?;
        let next = policy::request_restart(&current, request, version, &client_id, &boot)?;
        if next != current {
            let saved = match self.persist(&next) {
                Ok(saved) => saved,
                Err(error) if error.code == Code::Conflict => {
                    let fresh = self.record(id)?;
                    if policy::request_restart(&fresh, request, version, &client_id, &boot)?
                        != fresh
                    {
                        return Err(error);
                    }
                    fresh
                }
                Err(error) => return Err(error),
            };
            if let Some(tx) = saved.transaction_id {
                lock(&self.inner)
                    .waiting_sessions
                    .insert(tx, session.session_id.clone());
            }
        } else if next.transaction_id.as_ref().is_none_or(|tx| {
            lock(&self.inner).waiting_sessions.get(tx) != Some(&session.session_id)
        }) {
            return Err(conflict());
        }
        self.status(id)
    }

    /// `desktop.update.cancel`: a waiting restart, or a running check or download.
    pub fn cancel(&self, request: &Request) -> Result<Value, CoreError> {
        let _turn = lock(&self.turn);
        self.operational()?;
        let id = &request.installation_id;
        self.installation(id)?;
        let current = self.record(id)?;
        if self.replay(&current, request, Action::Cancel, &[])? {
            return self.status(id);
        }
        if current.phase == Phase::Waiting {
            self.persist(&policy::remember(
                policy::cancel_restart(&current)?,
                request,
                Action::Cancel,
                &[],
            )?)?;
        } else if current.phase.network() {
            let operation = lock(&self.inner)
                .active
                .get(id)
                .cloned()
                .ok_or_else(conflict)?;
            self.persist(&policy::remember(
                Self::reset_after_network(&current, &operation.previous),
                request,
                Action::Cancel,
                &[],
            )?)?;
            lock(&self.inner).active.remove(id);
            operation.cancel.store(true, Ordering::SeqCst);
        } else {
            return Err(conflict());
        }
        self.status(id)
    }

    /// `desktop.update.configure`.
    pub fn configure(&self, request: &Request, auto_download: bool) -> Result<Value, CoreError> {
        let _turn = lock(&self.turn);
        self.require_session(&request.installation_id)?;
        self.commit_request(
            request,
            Action::Configure,
            &[("autoDownload", Value::Bool(auto_download))],
            |current| {
                if current.phase.open_transaction() {
                    return Err(conflict());
                }
                let mut next = current.clone();
                next.auto_download = auto_download;
                Ok(next)
            },
        )?;
        self.status(&request.installation_id)
    }

    pub fn adopt(&self, request: &Request) -> Result<Value, CoreError> {
        let _turn = lock(&self.turn);
        self.operational()?;
        self.installation(&request.installation_id)?;
        self.adoption.adopt(request)?;
        self.emit(&request.installation_id);
        self.status(&request.installation_id)
    }
    pub fn adopt_cancel(&self, request: &Request) -> Result<Value, CoreError> {
        let _turn = lock(&self.turn);
        self.operational()?;
        self.installation(&request.installation_id)?;
        self.adoption.cancel(request)?;
        self.emit(&request.installation_id);
        self.status(&request.installation_id)
    }

    pub fn start(self: &Arc<Self>) -> Result<(), CoreError> {
        let _turn = lock(&self.turn);
        {
            let mut inner = lock(&self.inner);
            if inner.started {
                return Ok(());
            }
            if inner.stopped {
                return Err(unavailable());
            }
            inner.started = true;
        }
        let started = self
            .adoption
            .start()
            .and_then(|()| self.observe())
            .and_then(|()| {
                let ids: Vec<String> = lock(&self.inner).known.keys().cloned().collect();
                for id in ids {
                    self.reconcile(&id).map_err(|_| unavailable())?;
                }
                Ok(())
            });
        if started.is_err() {
            lock(&self.inner).runtime_error = true;
            return Err(unavailable());
        }
        Ok(())
    }

    /// Stops scheduling. A waiting restart is revoked and a running check or download is
    /// cancelled; an install that was handed off is left to the helper.
    pub fn stop(&self) {
        self.adoption.stop();
        let ids: Vec<String> = {
            let inner = lock(&self.inner);
            if inner.stopped {
                return;
            }
            inner.known.keys().cloned().collect()
        };
        for id in ids {
            if self.revoke_waiting(&id, true).is_err() {
                lock(&self.inner).runtime_error = true;
            }
        }
        lock(&self.inner).stopped = true;
    }

    /// One scheduler pass (every second): observe sessions, reconcile, advance waiting
    /// restarts, run due checks and retry undelivered statuses.
    pub fn tick(self: &Arc<Self>) {
        {
            let inner = lock(&self.inner);
            if !inner.started || inner.stopped {
                return;
            }
        }
        if self.ticking.swap(true, Ordering::SeqCst) {
            return;
        }
        let _turn = lock(&self.turn);
        let result = (|| -> Result<(), CoreError> {
            {
                let mut inner = lock(&self.inner);
                if inner.runtime_error {
                    let ids: Vec<String> = inner.known.keys().cloned().collect();
                    for id in ids {
                        inner.initialized.remove(&id);
                        inner.coordination_errors.insert(id);
                    }
                }
            }
            self.adoption.tick()?;
            for installation in self.adoption.completed() {
                lock(&self.inner)
                    .known
                    .insert(installation.id.clone(), installation);
            }
            self.observe()?;
            for id in self.adoption.changes() {
                self.emit(&id);
            }
            lock(&self.inner).runtime_error = false;
            let ids: Vec<String> = lock(&self.inner).known.keys().cloned().collect();
            for id in ids {
                if self.adoption.pending(&id)? || lock(&self.inner).active.contains_key(&id) {
                    continue;
                }
                if self.tick_one(&id).is_err() {
                    self.failed(&id);
                }
            }
            let pending: Vec<String> = lock(&self.inner)
                .pending_publications
                .iter()
                .cloned()
                .collect();
            for id in pending {
                self.emit(&id);
            }
            Ok(())
        })();
        if result.is_err() {
            lock(&self.inner).runtime_error = true;
        }
        self.ticking.store(false, Ordering::SeqCst);
    }

    fn tick_one(self: &Arc<Self>, id: &str) -> Result<(), Fault> {
        let pending = self.record(id)?;
        let now = self.now();
        {
            let mut inner = lock(&self.inner);
            let due = inner.recovery_attempts.get(id).is_some_and(|r| {
                r.retry_at.is_some_and(|at| now >= at)
                    && pending.transaction_id.as_deref() == Some(r.transaction_id.as_str())
                    && pending.phase == Phase::RecoveryFailed
                    && pending
                        .error
                        .as_ref()
                        .is_some_and(|e| e.code == "handoff_uncertain")
            });
            if due {
                inner.initialized.remove(id);
                if let Some(r) = inner.recovery_attempts.get_mut(id) {
                    r.retry_at = None;
                }
            }
        }
        if self.reconcile(id)? {
            return Ok(());
        }
        let value = self.record(id)?;
        if value.phase == Phase::Waiting {
            return self.advance_waiting(id);
        }
        if lock(&self.inner).active.contains_key(id)
            || value.phase.pending()
            || self.live_session(id).is_none()
            || !self.deps.settings.checks_enabled()
        {
            return Ok(());
        }
        let jitter = self.jitter();
        let due_at = {
            let mut inner = lock(&self.inner);
            *inner.next_check.entry(id.to_owned()).or_insert_with(|| {
                if policy::check_due(value.checked_at, self.deps.clock.now_s()) {
                    now
                } else {
                    let elapsed = self.deps.clock.now_s() - value.checked_at.unwrap_or(0.0);
                    now + (policy::CHECK_INTERVAL_S - elapsed).max(0.0) * 1000.0 + jitter
                }
            })
        };
        if now >= due_at {
            let request = Request {
                installation_id: id.to_owned(),
                request_id: uuid::Uuid::new_v4().to_string(),
                expect_revision: value.revision,
            };
            if let Err(error) = self.start_network(&request, "check", false)
                && !superseded(&error)
            {
                return Err(error.into());
            }
        }
        Ok(())
    }

    /// Waits until no job runs (tests and shutdown only).
    pub fn settled(&self, timeout: std::time::Duration) -> bool {
        let (count, done) = &*self.jobs;
        let guard = lock(count);
        let (guard, result) = done
            .wait_timeout_while(guard, timeout, |n| *n > 0)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(guard);
        !result.timed_out() && self.adoption.settled(timeout)
    }
}

#[cfg(test)]
#[path = "tests/machine.rs"]
mod tests;
