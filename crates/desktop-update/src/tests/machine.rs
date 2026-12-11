#![allow(clippy::unwrap_used)]
//! The state machine against fakes: every transition and every crash point a record can be
//! left in. The real helper pipe, channel and installation checks have their own tests.
use super::*;
use crate::deps::{Hooks, Reason};
use crate::record::tests::{candidate, home};
use crate::record::{Blocker, BlockerKind};
use pacer_desktop_native::ProcessIdentity;
use pacer_desktop_native::adapter::{AdapterFrame, Binding, Installation, Ownership};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::AtomicU32;
use std::time::Duration;

type Step = Box<dyn FnOnce(&AdapterRequest, Hooks<'_>) -> Result<FrameKind, Failure> + Send>;

#[derive(Default)]
struct FakeAdapter {
    steps: Mutex<VecDeque<Step>>,
    requests: Mutex<Vec<AdapterRequest>>,
}
impl FakeAdapter {
    fn push(
        &self,
        step: impl FnOnce(&AdapterRequest, Hooks<'_>) -> Result<FrameKind, Failure> + Send + 'static,
    ) {
        lock(&self.steps).push_back(Box::new(step));
    }
    fn names(&self) -> Vec<&'static str> {
        lock(&self.requests)
            .iter()
            .map(AdapterRequest::name)
            .collect()
    }
}
impl Adapter for FakeAdapter {
    fn capable(&self, _: &str) -> bool {
        true
    }
    fn run(&self, request: &AdapterRequest, hooks: Hooks<'_>) -> Result<AdapterFrame, Failure> {
        lock(&self.requests).push(request.clone());
        let step = lock(&self.steps).pop_front();
        let Some(step) = step else {
            return Err(Failure::new(Reason::Unavailable));
        };
        let kind = step(request, hooks)?;
        Ok(AdapterFrame {
            binding: Binding::fresh(request.installation_id(), None, 0).unwrap(),
            sequence: 1,
            kind,
        })
    }
}

struct FakeNative {
    sessions: Mutex<Vec<Session>>,
    outcome_version: Mutex<String>,
    authorized: AtomicU32,
}
impl Native for FakeNative {
    fn sessions(&self) -> Vec<Session> {
        lock(&self.sessions).clone()
    }
    fn reverify(&self, session: &Session) -> Result<(), CoreError> {
        if lock(&self.sessions).contains(session) {
            Ok(())
        } else {
            Err(unavailable())
        }
    }
    fn installs(&self) -> bool {
        true
    }
    fn authorize_install(&self, _: &Session, _: &Prepared) -> Result<bool, CoreError> {
        self.authorized.fetch_add(1, Ordering::SeqCst);
        Ok(true)
    }
    fn verify_outcome(
        &self,
        session: &Session,
        _: &UpdateRecord,
        outcome: Outcome,
    ) -> Result<(Installation, bool), CoreError> {
        let mut installation = session.installation.clone();
        if outcome == Outcome::Committed {
            installation.version = lock(&self.outcome_version).clone();
        }
        Ok((installation, true))
    }
}

#[derive(Default)]
struct FakeGate {
    held: Mutex<HashSet<String>>,
    blocked: Mutex<Vec<Blocker>>,
    released: Mutex<Vec<String>>,
}
impl Gate for FakeGate {
    fn reserve(&self, tx: &str) -> Result<(bool, Vec<Blocker>), CoreError> {
        let blocked = lock(&self.blocked).clone();
        if !blocked.is_empty() {
            return Ok((false, blocked));
        }
        lock(&self.held).insert(tx.to_owned());
        Ok((true, Vec::new()))
    }
    fn release(&self, tx: &str) -> Result<(), CoreError> {
        lock(&self.held).remove(tx);
        lock(&self.released).push(tx.to_owned());
        Ok(())
    }
}

#[derive(Default)]
struct FakePublisher(Mutex<Vec<Value>>);
impl Publisher for FakePublisher {
    fn publish(&self, _: &str, status: &Value) -> bool {
        lock(&self.0).push(status.clone());
        true
    }
}

struct FakeClock(Mutex<f64>);
impl Clock for FakeClock {
    fn now_s(&self) -> f64 {
        1_800_000_000.0 + *lock(&self.0) / 1000.0
    }
    fn monotonic_ms(&self) -> f64 {
        *lock(&self.0)
    }
    fn boot_id(&self) -> String {
        "boot-1".into()
    }
}

struct FakeSettings;
impl Settings for FakeSettings {
    fn checks_enabled(&self) -> bool {
        true
    }
    fn nightly(&self) -> bool {
        false
    }
}

struct World {
    home: tempfile::TempDir,
    adapter: Arc<FakeAdapter>,
    native: Arc<FakeNative>,
    gate: Arc<FakeGate>,
    clock: Arc<FakeClock>,
    runtime: Arc<Runtime>,
}

const ID: &str = "inst-1";

fn installation(home: &Path) -> Installation {
    Installation {
        id: ID.into(),
        app_path: "/Applications/Fixture.app".into(),
        bundle_id: pacer_desktop_native::IDENTIFIERS.app.into(),
        owner_uid: 501,
        arch: candidate("1.0.0").arch,
        pacer_home: home.canonicalize().unwrap().to_string_lossy().into_owned(),
        port: 8787,
        service_label: "label".into(),
        ownership: Ownership::Managed,
        version: "1.0.0".into(),
    }
}

fn process(pid: u32) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        boot_id: "boot-1".into(),
        birth: "1".into(),
    }
}

fn session(home: &Path) -> Session {
    Session {
        installation: installation(home),
        desktop_client_id: "client-1".into(),
        session_id: "session-1".into(),
        boot_id: "boot-1".into(),
        desktop: process(10),
        service: process(11),
    }
}

impl World {
    fn new() -> Self {
        Self::at(home())
    }

    /// A runtime over an existing home (a service restart after a crash).
    fn at(home: tempfile::TempDir) -> Self {
        let adapter = Arc::new(FakeAdapter::default());
        let native = Arc::new(FakeNative {
            sessions: Mutex::new(vec![session(home.path())]),
            outcome_version: Mutex::new("1.1.0".into()),
            authorized: AtomicU32::new(0),
        });
        let gate = Arc::new(FakeGate::default());
        let clock = Arc::new(FakeClock(Mutex::new(0.0)));
        let runtime = Runtime::with_log(
            home.path().to_path_buf(),
            Deps {
                native: native.clone(),
                adapter: Some(adapter.clone()),
                gate: gate.clone(),
                publisher: Arc::new(FakePublisher::default()),
                clock: clock.clone(),
                settings: Arc::new(FakeSettings),
                random: Arc::new(|| 0.0),
            },
            Box::new(|_| {}),
        );
        Self {
            home,
            adapter,
            native,
            gate,
            clock,
            runtime,
        }
    }

    fn record(&self) -> UpdateRecord {
        record::read(self.home.path(), ID).unwrap()
    }

    fn put(&self, value: &UpdateRecord) {
        let current = self.record();
        let mut next = value.clone();
        next.revision = current.revision;
        record::write(self.home.path(), &next, current.revision).unwrap();
    }

    fn settle(&self) {
        assert!(self.runtime.settled(Duration::from_secs(10)));
    }

    /// Start: observe the sessions and reconcile every known installation.
    fn started(&self) {
        self.runtime.start().unwrap();
        self.settle();
    }

    fn advance(&self, ms: f64) {
        *lock(&self.clock.0) += ms;
    }

    fn request(&self, id: &str) -> Request {
        Request {
            installation_id: ID.into(),
            request_id: id.into(),
            expect_revision: self.record().revision,
        }
    }

    fn checked(&self, version: Option<&str>) {
        let offered = version.map(candidate);
        self.adapter
            .push(move |_, _| Ok(FrameKind::Checked { candidate: offered }));
    }

    fn downloaded(&self, version: &str) {
        let offered = candidate(version);
        self.adapter.push(move |_, hooks| {
            (hooks.on_progress)(5, Some(10));
            Ok(FrameKind::Downloaded {
                candidate: offered,
                downloaded: 10,
                total: 10,
            })
        });
    }

    fn installs(&self, outcome: Outcome) {
        self.adapter.push(move |request, hooks| {
            let binding = Binding::fresh(ID, Some("tx"), 0).unwrap();
            let prepared = Prepared {
                frame: AdapterFrame {
                    binding,
                    sequence: 1,
                    kind: FrameKind::Prepared {
                        reservation_id: "tx".into(),
                        journal_sha256: "b".repeat(64),
                    },
                },
                reservation_id: "tx".into(),
                journal_sha256: "b".repeat(64),
            };
            if matches!(request, AdapterRequest::Install { .. }) {
                if !(hooks.authorize)(&prepared).unwrap_or(false) {
                    return Err(Failure::new(Reason::Cancelled));
                }
                (hooks.on_authorized)();
            }
            Ok(FrameKind::Outcome(outcome))
        });
    }

    /// Reaches `ready` with a downloaded 1.1.0 through a scheduled check.
    fn ready(&self) {
        self.started();
        self.checked(Some("1.1.0"));
        self.downloaded("1.1.0");
        self.runtime.tick();
        self.settle();
        let value = self.record();
        assert_eq!(value.phase, Phase::Ready, "{:?}", value.error);
    }

    fn restart(&self) -> UpdateRecord {
        self.runtime
            .restart(&self.request("restart-1"), "1.1.0")
            .unwrap();
        self.record()
    }
}

fn failure(reason: Reason, handoff: Handoff) -> Failure {
    Failure {
        reason,
        handoff,
        before_frames: false,
        data_folder: false,
    }
}

#[test]
fn a_scheduled_check_finds_a_candidate_and_downloads_it_automatically() {
    let world = World::new();
    world.ready();
    let value = world.record();
    assert!(value.downloaded());
    assert_eq!(value.candidate.unwrap().version, "1.1.0");
    assert_eq!(world.adapter.names(), ["check", "download"]);
    let status = world.runtime.status(ID).unwrap();
    assert_eq!(status["actions"], json!(["check", "restart", "configure"]));
}

#[test]
fn no_newer_release_leaves_idle_and_schedules_the_next_check_a_day_later() {
    let world = World::new();
    world.started();
    world.checked(Some("0.9.0"));
    world.runtime.tick();
    world.settle();
    let value = world.record();
    assert_eq!((value.phase, value.candidate), (Phase::Idle, None));
    world.advance(3_600_000.0);
    world.runtime.tick();
    world.settle();
    assert_eq!(world.adapter.names(), ["check"]);
}

#[test]
fn a_full_install_reserves_hands_off_and_completes_then_releases() {
    let world = World::new();
    world.ready();
    let waiting = world.restart();
    assert_eq!(waiting.phase, Phase::Waiting);
    let tx = waiting.transaction_id.clone().unwrap();
    world.installs(Outcome::Committed);
    world.runtime.tick();
    world.settle();
    let done = world.record();
    assert_eq!(done.phase, Phase::Complete);
    assert_eq!(world.native.authorized.load(Ordering::SeqCst), 1);
    assert_eq!(*lock(&world.gate.released), [tx]);
    assert!(world.home.path().join("setup-health.required").exists());
    assert_eq!(done.request_id, None);
}

#[test]
fn a_blocked_reservation_waits_and_records_its_blockers() {
    let world = World::new();
    world.ready();
    world.restart();
    let blocker = Blocker {
        kind: BlockerKind::Task,
        id: "task-1".into(),
        label: "task".into(),
    };
    lock(&world.gate.blocked).push(blocker.clone());
    world.runtime.tick();
    world.settle();
    let value = world.record();
    assert_eq!(
        (value.phase, value.blockers),
        (Phase::Waiting, vec![blocker])
    );
    lock(&world.gate.blocked).clear();
    world.installs(Outcome::Committed);
    world.runtime.tick();
    world.settle();
    assert_eq!(world.record().phase, Phase::Complete);
}

#[test]
fn a_failure_before_the_handoff_releases_the_reservation() {
    let world = World::new();
    world.ready();
    let tx = world.restart().transaction_id.unwrap();
    world
        .adapter
        .push(|_, _| Err(failure(Reason::Closed, Handoff::None)));
    world.runtime.tick();
    world.settle();
    let value = world.record();
    assert_eq!(value.phase, Phase::Error);
    assert_eq!(value.error.unwrap().code, "pre_handoff");
    assert_eq!(*lock(&world.gate.released), [tx]);
}

#[test]
fn a_failure_after_the_handoff_keeps_the_reservation_and_only_recovery_resolves_it() {
    let world = World::new();
    world.ready();
    let tx = world.restart().transaction_id.unwrap();
    world
        .adapter
        .push(|_, _| Err(failure(Reason::Closed, Handoff::Uncertain)));
    world.runtime.tick();
    world.settle();
    let value = world.record();
    assert_eq!(value.phase, Phase::RecoveryFailed);
    assert_eq!(value.error.unwrap().code, "handoff_uncertain");
    assert!(lock(&world.gate.released).is_empty());
    assert!(lock(&world.gate.held).contains(&tx));
    // The retry is recovery, never a reinstall, and the restored outcome releases.
    world.installs(Outcome::Restored);
    world.advance(1_500.0);
    world.runtime.tick();
    world.settle();
    world.runtime.tick();
    world.settle();
    assert_eq!(
        world.adapter.names(),
        ["check", "download", "install", "recover"]
    );
    let value = world.record();
    assert_eq!(value.phase, Phase::Restored);
    assert_eq!(value.failed_version.as_deref(), Some("1.1.0"));
    assert_eq!(*lock(&world.gate.released), [tx]);
}

#[test]
fn an_unproven_outcome_is_never_terminal() {
    let world = World::new();
    world.ready();
    world.restart();
    // The helper claims a commit, but the proven installation is still the old version.
    *lock(&world.native.outcome_version) = "1.0.0".into();
    world.installs(Outcome::Committed);
    world.runtime.tick();
    world.settle();
    let value = world.record();
    assert_eq!(value.phase, Phase::RecoveryFailed);
    assert!(lock(&world.gate.released).is_empty());
}

#[test]
fn cancel_returns_a_waiting_restart_to_ready_before_the_reservation() {
    let world = World::new();
    world.ready();
    world.restart();
    world.runtime.cancel(&world.request("cancel-1")).unwrap();
    let value = world.record();
    assert_eq!((value.phase, value.request_id), (Phase::Ready, None));
    assert!(lock(&world.gate.held).is_empty());
}

#[test]
fn a_closed_desktop_session_revokes_its_waiting_restart() {
    let world = World::new();
    world.ready();
    world.restart();
    lock(&world.native.sessions).clear();
    world.runtime.tick();
    world.settle();
    assert_eq!(world.record().phase, Phase::Ready);
    assert!(
        world.runtime.status(ID).unwrap()["actions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_replayed_check_has_no_second_effect() {
    let world = World::new();
    world.started();
    world.checked(None);
    let request = world.request("check-1");
    world.runtime.check(&request).unwrap();
    world.settle();
    world.runtime.check(&request).unwrap();
    world.settle();
    assert_eq!(world.adapter.names(), ["check"]);
}

#[test]
fn a_transient_check_failure_is_retried_after_a_minute() {
    let world = World::new();
    world.started();
    world
        .adapter
        .push(|_, _| Err(failure(Reason::Timeout, Handoff::None)));
    world.runtime.tick();
    world.settle();
    let value = world.record();
    assert_eq!(value.phase, Phase::Error);
    assert_eq!(value.error.unwrap().code, CHECK_UNAVAILABLE);
    world.checked(None);
    world.advance(61_000.0);
    world.runtime.tick();
    world.settle();
    assert_eq!(world.record().phase, Phase::Idle);
    assert_eq!(world.adapter.names(), ["check", "check"]);
}

/// A fresh runtime over a record a crash left in `phase`.
fn crashed_in(phase: Phase) -> World {
    let world = World::new();
    world.ready();
    let waiting = world.restart();
    let mut value = waiting.clone();
    value.phase = phase;
    if phase.network() {
        value = UpdateRecord::initial(ID);
        value.request_history = waiting.request_history.clone();
        value.phase = phase;
    }
    world.put(&value);
    // The tx is held as the crashed service left it.
    if let Some(tx) = &waiting.transaction_id {
        lock(&world.gate.held).insert(tx.clone());
    }
    let World { home, gate, .. } = world;
    let next = World::at(home);
    *lock(&next.gate.held) = lock(&gate.held).clone();
    next
}

#[test]
fn crash_in_waiting_reconciles_to_ready_and_releases() {
    let world = crashed_in(Phase::Waiting);
    world.started();
    assert_eq!(world.record().phase, Phase::Ready);
    assert_eq!(lock(&world.gate.released).len(), 1);
    assert!(world.adapter.names().is_empty());
}

#[test]
fn crash_in_checking_or_downloading_reconciles_to_an_interrupted_error() {
    let world = crashed_in(Phase::Checking);
    world.started();
    let value = world.record();
    assert_eq!(value.phase, Phase::Error);
    assert_eq!(value.error.unwrap().code, CHECK_INTERRUPTED);
    let world = crashed_in(Phase::Downloading);
    world.started();
    let value = world.record();
    assert_eq!(value.error.unwrap().code, "interrupted");
}

#[test]
fn crash_in_any_open_transaction_runs_recovery_and_never_releases_first() {
    for phase in [
        Phase::Reserved,
        Phase::Installing,
        Phase::Verifying,
        Phase::RollingBack,
        Phase::RecoveryFailed,
    ] {
        let world = crashed_in(phase);
        // What the gate had released when the helper ran recovery.
        let seen = Arc::new(Mutex::new(None::<usize>));
        let (gate, at_recover) = (world.gate.clone(), seen.clone());
        world.adapter.push(move |_, _| {
            *lock(&at_recover) = Some(lock(&gate.released).len());
            Ok(FrameKind::Outcome(Outcome::Restored))
        });
        world.started();
        assert_eq!(*lock(&seen), Some(0), "released before recovery: {phase:?}");
        assert_eq!(world.adapter.names(), ["recover"], "{phase:?}");
        assert_eq!(world.record().phase, Phase::Restored, "{phase:?}");
        assert_eq!(lock(&world.gate.released).len(), 1, "{phase:?}");
    }
}

#[test]
fn crash_after_a_terminal_outcome_releases_the_named_transaction() {
    for phase in [Phase::Complete, Phase::Restored] {
        let world = crashed_in(phase);
        world.started();
        assert_eq!(lock(&world.gate.released).len(), 1, "{phase:?}");
        assert!(world.adapter.names().is_empty());
    }
}

#[test]
fn without_a_session_every_operation_is_unavailable_and_adoption_is_never_offered() {
    let world = World::new();
    lock(&world.native.sessions).clear();
    world.runtime.start().unwrap();
    let error = world.runtime.check(&Request {
        installation_id: ID.into(),
        request_id: "r".into(),
        expect_revision: 0,
    });
    assert_eq!(error.unwrap_err().code, Code::NotAllowed);
    let world = World::new();
    world.started();
    let request = world.request("adopt-1");
    assert_eq!(
        world.runtime.adopt(&request).unwrap_err().code,
        Code::NotAllowed
    );
    let actions = world.runtime.status(ID).unwrap()["actions"].clone();
    assert!(!actions.as_array().unwrap().contains(&json!("adopt")));
}

#[test]
fn configure_is_refused_during_an_open_transaction() {
    let world = World::new();
    world.ready();
    world
        .runtime
        .configure(&world.request("conf-1"), false)
        .unwrap();
    assert!(!world.record().auto_download);
    let mut value = world.restart();
    value.phase = Phase::Reserved;
    world.put(&value);
    let refused = world.runtime.configure(&world.request("conf-2"), true);
    assert_eq!(refused.unwrap_err().code, Code::Conflict);
}

#[test]
fn a_panicking_check_clears_its_operation_and_reconciles_as_interrupted() {
    let world = World::new();
    world.started();
    world.adapter.push(|_, _| panic!("helper adapter panicked"));
    world.runtime.check(&world.request("check-1")).unwrap();
    world.settle();
    assert!(!lock(&world.runtime.inner).active.contains_key(ID));
    assert_eq!(world.record().phase, Phase::Checking);
    world.runtime.tick();
    world.settle();
    let value = world.record();
    assert_eq!(value.phase, Phase::Error);
    assert_eq!(value.error.unwrap().code, CHECK_INTERRUPTED);
}

#[test]
fn a_panicking_install_keeps_the_reservation_and_the_next_tick_recovers() {
    let world = World::new();
    world.ready();
    let tx = world.restart().transaction_id.unwrap();
    world.adapter.push(|_, _| panic!("helper adapter panicked"));
    world.runtime.tick();
    world.settle();
    // Fail closed: the operation is gone, nothing was released, the record stays reserved.
    assert!(!lock(&world.runtime.inner).active.contains_key(ID));
    assert!(lock(&world.gate.released).is_empty());
    assert_eq!(world.record().phase, Phase::Reserved);
    world
        .adapter
        .push(|_, _| Ok(FrameKind::Outcome(Outcome::Restored)));
    world.runtime.tick();
    world.settle();
    assert_eq!(
        world.adapter.names(),
        ["check", "download", "install", "recover"]
    );
    assert_eq!(world.record().phase, Phase::Restored);
    assert_eq!(*lock(&world.gate.released), [tx]);
}

#[test]
fn an_install_job_that_cannot_start_fails_closed_and_the_next_tick_recovers() {
    let world = World::new();
    world.ready();
    let tx = world.restart().transaction_id.unwrap();
    world.runtime.spawn_fails.store(true, Ordering::SeqCst);
    world.runtime.tick();
    world.settle();
    // Reserved and still held: no release, the installation shows a coordination error.
    assert_eq!(world.record().phase, Phase::Reserved);
    assert!(lock(&world.gate.released).is_empty());
    let status = world.runtime.status(ID).unwrap();
    assert_eq!(status["error"]["code"], "coordination_failed", "{status}");
    world
        .adapter
        .push(|_, _| Ok(FrameKind::Outcome(Outcome::Restored)));
    world.runtime.tick();
    world.settle();
    assert_eq!(world.adapter.names(), ["check", "download", "recover"]);
    assert_eq!(world.record().phase, Phase::Restored);
    assert_eq!(*lock(&world.gate.released), [tx]);
}

#[test]
fn a_check_job_that_cannot_start_leaves_no_operation_and_reconciles_as_interrupted() {
    let world = World::new();
    world.started();
    world.runtime.spawn_fails.store(true, Ordering::SeqCst);
    world.runtime.check(&world.request("check-1")).unwrap();
    world.settle();
    assert!(!lock(&world.runtime.inner).active.contains_key(ID));
    world.runtime.tick();
    world.settle();
    assert_eq!(world.record().error.unwrap().code, CHECK_INTERRUPTED);
}
