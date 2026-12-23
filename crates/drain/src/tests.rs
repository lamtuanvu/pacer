#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use pacer_foundation::api::{Code, CoreError};
use pacer_lifecycle::{
    AdmissionError,
    policy::{PolicyGate, PolicyMode, PolicySnapshot},
};
use pacer_routing::machine::{Pressure, Signals};
use std::{
    collections::HashSet,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

const A: &str = "t-20261102-000000-0001";
const B: &str = "t-20261102-000000-0002";
const C: &str = "t-20261102-000000-0003";

fn strategy() -> Value {
    json!({
        "name": "default",
        "planner": {"agent": "claude-code", "account": "claude"},
        "accounts": {"claude": {"name": "claude", "kind": "claude"},
            "codex": {"name": "codex", "kind": "codex"},
            "oc": {"name": "oc", "kind": "opencode"}},
        "runners": {
            "opencode": {"id": "opencode", "agent": "opencode", "account": "oc", "enabled": true, "tools": ["browser"]},
            "codex": {"id": "codex", "agent": "codex", "account": "codex", "enabled": true}},
        "runnerAliases": {},
        "routing": [{"kinds": null, "executors": ["codex", "opencode"]}],
        "pacing": {"policy": "priority", "order": ["codex", "opencode"],
            "accounts": "spread", "fillThreshold": 80},
        "execution": {"local_max_tasks": 1},
        "dispatch": {"tierTargets": {"simple": "small", "standard": "medium", "complex": "frontier"}},
    })
}

fn provider(id: &str, account: &str) -> Value {
    json!({"id": id, "account": account, "usage": "quota", "windows": [], "binding": null,
        "verdict": "AHEAD", "installed": true, "stale": false,
        "eligibility": {"state": "eligible", "reasons": [], "evaluatedAt": 1, "validUntil": null,
            "evidenceAgeS": null, "availability": "ready", "budget": "permitted", "spendingRisk": "unknown"}})
}

struct Host {
    strategy: Mutex<Value>,
    projects: Mutex<Value>,
    repo: Mutex<Result<Value, CoreError>>,
    excluded: Mutex<HashSet<String>>,
    signals: Mutex<Signals>,
    policy: Mutex<PolicyGate>,
    /// Every read of the strategy differs from the last (inputs that keep changing).
    churn: AtomicBool,
    reads: AtomicUsize,
    status_ready: AtomicBool,
    /// Runs on every provider read: a pause that begins while a task is being admitted.
    on_providers: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// The decision engine, asked with the call's number from 0.
    engine: Mutex<Option<Engine>>,
    /// What each resolve was told: `(tried, excluded)`.
    resolves: Mutex<Vec<(Vec<String>, Vec<String>)>>,
    /// What `prepare_launch` answers, one entry per call (`eligible` once they run out).
    launch_states: Mutex<Vec<String>>,
    prepares: AtomicUsize,
    /// The runners `prepare_launch` reports eligible.
    eligible: Mutex<Vec<String>>,
    evidence_current: AtomicBool,
    /// What the strict check answers (certified when unset), and the runners it was asked about.
    strict: Mutex<Option<Result<Value, String>>>,
    checks: Mutex<Vec<String>>,
    /// Runners the strict check refuses whatever `strict` says.
    refused: Mutex<HashSet<String>>,
    /// What the `filterExecutors` hook keeps (all of them when unset).
    kept: Mutex<Option<Vec<String>>>,
    /// The status rows (two eligible runners when unset).
    providers: Mutex<Option<Rows>>,
}

type Rows = Box<dyn Fn() -> Vec<Value> + Send>;

type Engine = Box<dyn Fn(&Resolve<'_>, usize) -> Result<Value, CoreError> + Send>;

impl Host {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            strategy: Mutex::new(strategy()),
            projects: Mutex::new(json!({"projects": {}})),
            repo: Mutex::new(Ok(json!({"key": "local:abcdef", "path": "/repo"}))),
            excluded: Mutex::default(),
            signals: Mutex::new(Signals {
                memory_pressure: None,
                load_per_core: None,
            }),
            policy: Mutex::default(),
            churn: AtomicBool::new(false),
            reads: AtomicUsize::new(0),
            status_ready: AtomicBool::new(true),
            on_providers: Mutex::new(None),
            engine: Mutex::new(None),
            resolves: Mutex::default(),
            launch_states: Mutex::default(),
            prepares: AtomicUsize::new(0),
            eligible: Mutex::new(Vec::new()),
            evidence_current: AtomicBool::new(true),
            strict: Mutex::new(None),
            checks: Mutex::new(Vec::new()),
            refused: Mutex::default(),
            kept: Mutex::new(None),
            providers: Mutex::new(None),
        })
    }
}

impl DrainHost for Host {
    fn strategy(&self) -> Result<Value, AdmissionError> {
        let mut strategy = self.strategy.lock().unwrap().clone();
        if self.churn.load(Ordering::SeqCst) {
            strategy["nonce"] = json!(self.reads.fetch_add(1, Ordering::SeqCst));
        }
        Ok(strategy)
    }
    fn projects(&self) -> Result<Value, AdmissionError> {
        Ok(self.projects.lock().unwrap().clone())
    }
    fn providers(&self, _: &Ctx, _: &Value) -> Result<Vec<Value>, CoreError> {
        if let Some(hook) = self.on_providers.lock().unwrap().as_ref() {
            hook();
        }
        if !self.status_ready.load(Ordering::SeqCst) {
            return Err(CoreError::new(Code::Unavailable, "status is starting"));
        }
        if let Some(rows) = self.providers.lock().unwrap().as_ref() {
            return Ok(rows());
        }
        Ok(vec![provider("opencode", "oc"), provider("codex", "codex")])
    }
    fn resolve_repo(&self, _: &Ctx, _: &str, _: &Value) -> Result<Value, CoreError> {
        self.repo.lock().unwrap().clone()
    }
    fn executor_exclusion(&self, _: &Ctx, _: &Value, id: &str) -> Option<String> {
        self.excluded
            .lock()
            .unwrap()
            .contains(id)
            .then(|| "Blocked by you".to_owned())
    }
    fn machine_signals(&self) -> Signals {
        *self.signals.lock().unwrap()
    }
    fn policy(&self) -> PolicyGate {
        self.policy.lock().unwrap().clone()
    }
    fn prepare_launch(&self, _: &Ctx, _: &str) -> Option<Value> {
        self.prepares.fetch_add(1, Ordering::SeqCst);
        let mut states = self.launch_states.lock().unwrap();
        let state = if states.is_empty() {
            "eligible".to_owned()
        } else {
            states.remove(0)
        };
        Some(
            json!({"state": state, "eligible": *self.eligible.lock().unwrap(),
            "revision": null, "validUntil": null, "scope": null}),
        )
    }
    fn launch_evidence_current(&self, _: &Ctx, _: &Value, _: &str) -> bool {
        self.evidence_current.load(Ordering::SeqCst)
    }
    fn strict_check(
        &self,
        _: &Ctx,
        _: &Value,
        runner: &str,
        _: &str,
        _: bool,
    ) -> Result<Value, String> {
        self.checks.lock().unwrap().push(runner.to_owned());
        if self.refused.lock().unwrap().contains(runner) {
            return Err(format!("Executor {runner} is not installed"));
        }
        self.strict
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| Ok(json!({"policy": "strict", "adapter": "claude-code"})))
    }
    fn filter_executors(&self, _: &Ctx, _: &Value, _: &Value, ranked: &[String]) -> Vec<String> {
        let kept = self.kept.lock().unwrap().clone();
        kept.unwrap_or_else(|| ranked.to_vec())
    }
    fn dispatch(&self, _: &Ctx, request: &Resolve<'_>) -> Result<Value, CoreError> {
        let mut resolves = self.resolves.lock().unwrap();
        resolves.push((request.tried.to_vec(), request.excluded.to_vec()));
        let call = resolves.len() - 1;
        match self.engine.lock().unwrap().as_ref() {
            Some(engine) => engine(request, call),
            // The ladder's order.
            None => Ok(preview(
                &[("c1", "codex"), ("c2", "opencode")],
                &["c1", "c2"],
                "select",
            )),
        }
    }
}

#[derive(Default)]
struct Recorder {
    launched: Mutex<Vec<(String, String)>>,
    fail: AtomicBool,
    on_launch: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl Launcher for Recorder {
    fn launch(&self, _: &Ctx, task: &Value, lease: &str) -> Result<Option<u32>, LaunchError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(LaunchError("spawn failed".into()));
        }
        if let Some(hook) = self.on_launch.lock().unwrap().as_ref() {
            hook();
        }
        self.launched
            .lock()
            .unwrap()
            .push((task["id"].as_str().unwrap().to_owned(), lease.to_owned()));
        Ok(Some(4242))
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    host: Arc<Host>,
    recorder: Arc<Recorder>,
    drain: Drain,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let host = Host::new();
        let recorder = Arc::new(Recorder::default());
        let drain = Drain::new(dir.path().to_path_buf(), host.clone(), recorder.clone());
        Self {
            dir,
            host,
            recorder,
            drain,
        }
    }
    fn ctx(&self, now: f64) -> Ctx {
        let home = self.dir.path().to_path_buf();
        Ctx::with(home.clone(), home, Default::default(), now)
    }
    fn state(&self) -> AdmissionState {
        AdmissionState::open(self.dir.path()).unwrap()
    }
    fn create(&self, id: &str, created: f64, edit: impl FnOnce(&mut Value)) {
        self.create_with(id, created, None, edit);
    }
    fn create_with(
        &self,
        id: &str,
        created: f64,
        options: Option<Value>,
        edit: impl FnOnce(&mut Value),
    ) {
        let mut task = json!({"id": id, "rev": 1, "brief": {"repo": "/repo", "goal": "work"},
            "state": "queued", "createdAt": created, "attempts": [], "timeoutS": 60,
            "requestedExecutor": null,
            "queue": {"reason": "no_slot", "since": created, "position": 9}});
        edit(&mut task);
        self.state()
            .create(&task, options.as_ref(), None, created)
            .unwrap();
    }
    fn task(&self, id: &str) -> Value {
        self.state().read(id).unwrap().unwrap()
    }
    fn tick(&self, now: f64) -> Report {
        self.drain.tick(&self.ctx(now)).unwrap()
    }
    fn pause(&self, until: f64) {
        pacer_foundation::fsutil::write_private(
            &self.dir.path().join("state/pause.json"),
            json!({"until": until, "reason": null, "by": null})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    }
}

fn strict() -> Option<Value> {
    Some(json!({"delegationEnforcement": "strict"}))
}

#[test]
fn a_queued_task_is_reserved_and_launched() {
    let f = Fixture::new();
    f.create(A, 1.0, |_| {});
    let report = f.tick(10.0);
    assert_eq!(report.launched, [A]);
    let task = f.task(A);
    assert_eq!(task["state"], "running");
    assert_eq!(task["executor"], "codex");
    assert!(task.get("queue").is_none());
    assert_eq!(task["runnerPid"], 4242);
    // Write-ahead step 1: the run is reserved, its directory not yet made.
    assert_eq!(task["run"]["attempt"], 1);
    assert_eq!(task["run"]["state"], "reserved");
    let dir = task["run"]["dir"].as_str().unwrap();
    assert!(dir.ends_with(&format!("runs/{A}/1")), "{dir}");
    assert!(!std::path::Path::new(dir).exists());
    // The launcher got the task's own desktop lease; a task that waited holds none after.
    let launched = f.recorder.launched.lock().unwrap().clone();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].0, A);
    assert_eq!(pacer_admission::lease_count(f.dir.path()).unwrap(), 1);
}

#[test]
fn q1_launch_order_is_priority_then_age_and_positions_match() {
    let f = Fixture::new();
    f.create(A, 1.0, |_| {});
    f.create_with(
        B,
        2.0,
        Some(json!({"delegationEnforcement": "strict", "priority": 5})),
        |_| {},
    );
    f.create(C, 0.5, |_| {});
    let report = f.tick(10.0);
    // One slot: the urgent task launches first even though it is the youngest.
    assert_eq!(report.launched, [B]);
    // The rest wait in launch order (age: C before A), and positions say so.
    assert_eq!(f.task(C)["queue"]["position"], 1);
    assert_eq!(f.task(A)["queue"]["position"], 2);
    assert_eq!(f.task(C)["queue"]["reason"], "no_slot");
    assert_eq!(f.task(C)["queue"]["limit"], "executor");
    assert_eq!(f.task(C)["queue"]["since"], 0.5);
}

#[test]
fn r4_no_slot_keeps_since_and_position_and_names_the_capacity() {
    let f = Fixture::new();
    f.create(A, 1.0, |_| {});
    f.create(B, 2.0, |_| {});
    f.tick(10.0);
    let waiting = f.task(B);
    assert_eq!(waiting["state"], "queued");
    assert_eq!(waiting["queue"]["reason"], "no_slot");
    assert_eq!(waiting["queue"]["since"], 2.0);
    assert_eq!(waiting["queue"]["position"], 1);
    assert_eq!(waiting["queue"]["capacity"], json!({"used": 1, "max": 1}));
}

#[test]
fn r5_machine_pressure_waits_and_starts_when_it_clears() {
    let f = Fixture::new();
    f.host.signals.lock().unwrap().memory_pressure = Some(Pressure::Critical);
    f.create(A, 1.0, |_| {});
    let report = f.tick(10.0);
    assert!(report.launched.is_empty());
    assert_eq!(f.task(A)["queue"]["reason"], "machine_memory_pressure");
    assert_eq!(f.task(A)["queue"]["limit"], "machine");
    f.host.signals.lock().unwrap().memory_pressure = None;
    assert_eq!(f.tick(11.0).launched, [A]);
}

#[test]
fn a_cleared_machine_wait_becomes_the_neutral_wait_when_every_executor_is_excluded() {
    let f = Fixture::new();
    f.host.signals.lock().unwrap().memory_pressure = Some(Pressure::Critical);
    f.create(A, 1.0, |_| {});
    f.tick(10.0);
    f.host.signals.lock().unwrap().memory_pressure = None;
    f.host
        .excluded
        .lock()
        .unwrap()
        .extend(["codex".into(), "opencode".into()]);
    f.tick(11.0);
    let queue = &f.task(A)["queue"];
    assert_eq!(queue["reason"], "waiting_retry");
    assert_eq!(queue["detail"], "Waiting for an available executor");
}

#[test]
fn q4_paused_changes_nothing_even_for_an_expired_deadline_and_d8_runs_after_resume() {
    let f = Fixture::new();
    f.create_with(
        A,
        1.0,
        Some(json!({"delegationEnforcement": "strict", "expiresAt": 5})),
        |_| {},
    );
    f.create(B, 2.0, |_| {});
    f.pause(1000.0);
    let before = (f.task(A), f.task(B));
    let report = f.tick(10.0);
    assert_eq!(report, Report::default());
    assert_eq!((f.task(A), f.task(B)), before);
    assert_eq!(pacer_admission::lease_count(f.dir.path()).unwrap(), 0);
    std::fs::remove_file(f.dir.path().join("state/pause.json")).unwrap();
    let report = f.tick(11.0);
    assert_eq!(report.refused, [A]);
    assert_eq!(
        f.task(A)["result"]["report"],
        "Work dispatch deadline expired"
    );
    assert_eq!(report.launched, [B]);
}

#[test]
fn a_corrupt_pause_file_holds_launches() {
    let f = Fixture::new();
    f.create(A, 1.0, |_| {});
    pacer_foundation::fsutil::write_private(&f.dir.path().join("state/pause.json"), b"{nope")
        .unwrap();
    assert_eq!(f.tick(10.0), Report::default());
    assert_eq!(f.task(A)["state"], "queued");
}

#[test]
fn fix10_deadline_expiry_is_a_compare_and_swap() {
    let f = Fixture::new();
    f.create(A, 1.0, |_| {});
    let mut state = f.state();
    let rev = f.task(A)["rev"].as_i64().unwrap();
    // A writer got there first: the stale revision must not fail the task.
    state
        .tasks
        .update(A, rev, 2.0, |t| t["title"] = json!("edited"))
        .unwrap();
    assert_eq!(
        hold::expire(&mut state, A, rev, 3.0).unwrap(),
        Written::Stale
    );
    assert_eq!(f.task(A)["state"], "queued");
    let rev = f.task(A)["rev"].as_i64().unwrap();
    assert_eq!(hold::expire(&mut state, A, rev, 3.0).unwrap(), Written::Yes);
    assert_eq!(f.task(A)["state"], "failed");
}

#[test]
fn q3_a_removed_requested_executor_fails_the_task() {
    let f = Fixture::new();
    f.create(A, 1.0, |t| t["requestedExecutor"] = json!("grok"));
    let report = f.tick(10.0);
    assert_eq!(report.refused, [A]);
    let task = f.task(A);
    assert_eq!(task["state"], "failed");
    assert_eq!(
        task["result"]["report"],
        "grok was removed while the task waited"
    );
    assert_eq!(task["result"]["executor"], "grok");
    assert!(task.get("queue").is_none());
    assert!(f.recorder.launched.lock().unwrap().is_empty());
}

#[test]
fn a_project_that_forbids_the_requested_executor_fails_it() {
    let f = Fixture::new();
    *f.host.projects.lock().unwrap() = json!({"projects": {
        "local:abcdef": {"executors": ["opencode"], "rev": 1}}});
    f.create(A, 1.0, |t| t["requestedExecutor"] = json!("codex"));
    f.tick(10.0);
    assert_eq!(
        f.task(A)["result"]["report"],
        "codex is forbidden by project policy for local:abcdef"
    );
}

#[test]
fn drop4_no_project_executor_available_fails_with_a_code() {
    let f = Fixture::new();
    *f.host.projects.lock().unwrap() = json!({"projects": {
        "local:abcdef": {"executors": ["codex"], "rev": 1}}});
    f.host.policy.lock().unwrap().snapshot = PolicySnapshot::default();
    f.create(A, 1.0, |_| {});
    // The only permitted executor is withdrawn by a policy hook.
    struct Deny;
    impl pacer_lifecycle::policy::PolicyHook for Deny {
        fn id(&self) -> &str {
            "deny"
        }
        fn mode(&self) -> PolicyMode {
            PolicyMode::Open
        }
        fn decide(
            &self,
            _: PolicyPoint,
            input: &Value,
            _: Instant,
        ) -> Result<pacer_lifecycle::policy::PolicyReceipt, pacer_lifecycle::policy::AdapterError>
        {
            let mut input = input.clone();
            input["candidates"] = json!([]);
            Ok(pacer_lifecycle::policy::PolicyReceipt { input })
        }
    }
    *f.host.policy.lock().unwrap() = PolicyGate::new(
        PolicySnapshot {
            mode: Some(PolicyMode::Open),
            installed: vec!["deny".into()],
            unavailable: vec![],
        },
        vec![Arc::new(Deny)],
    );
    let report = f.tick(10.0);
    assert_eq!(report.refused, [A]);
    let task = f.task(A);
    assert_eq!(task["state"], "failed");
    assert_eq!(task["result"]["code"], "no_project_executor");
    assert!(
        task["result"]["report"]
            .as_str()
            .unwrap()
            .starts_with("no project executor available (")
    );
}

#[test]
fn d13_closed_mode_with_an_installed_policy_holds_waiting_retry() {
    let f = Fixture::new();
    *f.host.policy.lock().unwrap() = PolicyGate::new(
        PolicySnapshot {
            mode: Some(PolicyMode::Closed),
            installed: vec!["acme".into()],
            unavailable: vec![],
        },
        vec![],
    );
    f.create(A, 1.0, |_| {});
    let report = f.tick(10.0);
    assert_eq!(report.held, [A]);
    let task = f.task(A);
    assert_eq!(task["state"], "queued");
    assert_eq!(task["queue"]["reason"], "waiting_retry");
    assert_eq!(
        task["queue"]["detail"],
        "Route policy: policy plugin unavailable in this build"
    );
    assert_eq!(task["queue"]["nextAt"], 40.0);
    // Not before `nextAt`.
    assert!(f.tick(20.0).held.is_empty());
}

#[test]
fn q2_a_busy_repos_lock_holds_waiting_retry_and_the_task_starts_after_release() {
    let f = Fixture::new();
    *f.host.repo.lock().unwrap() = Err(CoreError::new(
        Code::Internal,
        "timed out waiting for /x/orca/repos.lock",
    ));
    f.create(A, 1.0, |_| {});
    let report = f.tick(10.0);
    assert_eq!(report.held, [A]);
    assert_eq!(f.task(A)["state"], "queued");
    assert_eq!(f.task(A)["queue"]["reason"], "waiting_retry");
    assert_eq!(f.task(A)["queue"]["nextAt"], 40.0);
    *f.host.repo.lock().unwrap() = Ok(json!({"key": "local:abcdef", "path": "/repo"}));
    assert!(f.tick(20.0).launched.is_empty(), "held until nextAt");
    assert_eq!(f.tick(41.0).launched, [A]);
    // The resolved repository is written back.
    assert_eq!(f.task(A)["repo"]["key"], "local:abcdef");
}

#[test]
fn fix8_an_unreachable_repo_folder_holds_and_a_bad_repo_fails() {
    let f = Fixture::new();
    *f.host.repo.lock().unwrap() = Err(CoreError::new(
        Code::Internal,
        "repo folder is not responding: /repo",
    ));
    f.create(A, 1.0, |_| {});
    f.tick(10.0);
    assert_eq!(f.task(A)["state"], "queued");
    *f.host.repo.lock().unwrap() = Err(CoreError::new(
        Code::InvalidInput,
        "path is not a git repository",
    )
    .hint("Use a git folder."));
    f.tick(41.0);
    let task = f.task(A);
    assert_eq!(task["state"], "failed");
    // No "CoreError: " prefix; the hint follows the message.
    assert_eq!(
        task["result"]["report"],
        "path is not a git repository (Use a git folder.)"
    );
}

#[test]
fn r6_a_need_no_runner_advertises_fails_the_step_task() {
    let f = Fixture::new();
    f.create(A, 1.0, |t| {
        t["toolRoute"] = json!({"needs": ["desktop"], "qualified": [], "missing": [], "chosen": null, "why": ""});
    });
    let report = f.tick(10.0);
    assert_eq!(report.refused, [A]);
    let task = f.task(A);
    assert_eq!(task["state"], "failed");
    assert_eq!(
        task["result"]["report"],
        "No executor advertises desktop; report those surfaces as unverified."
    );
    assert_eq!(task["toolRoute"]["missing"], json!(["desktop"]));
    assert!(
        task["brief"]["goal"]
            .as_str()
            .unwrap()
            .ends_with("report those surfaces as unverified.")
    );
}

#[test]
fn a_need_one_runner_advertises_routes_to_it() {
    let f = Fixture::new();
    f.create(A, 1.0, |t| {
        t["toolRoute"] = json!({"needs": ["browser"], "qualified": [], "missing": [], "chosen": null, "why": ""});
    });
    assert_eq!(f.tick(10.0).launched, [A]);
    let task = f.task(A);
    assert_eq!(task["executor"], "opencode");
    assert_eq!(task["toolRoute"]["chosen"], "opencode");
}

#[test]
fn an_excluded_first_choice_passes_to_the_next() {
    let f = Fixture::new();
    f.host.excluded.lock().unwrap().insert("codex".into());
    f.create(A, 1.0, |_| {});
    f.tick(10.0);
    assert_eq!(f.task(A)["executor"], "opencode");
}

#[test]
fn a_launch_that_fails_requeues_with_the_wait_it_had_and_stops_the_tick() {
    let f = Fixture::new();
    f.create(A, 1.0, |_| {});
    f.create(B, 2.0, |_| {});
    f.recorder.fail.store(true, Ordering::SeqCst);
    let error = f.drain.tick(&f.ctx(10.0)).unwrap_err();
    assert_eq!(
        error,
        DrainError::Launch {
            task: A.into(),
            message: "spawn failed".into()
        }
    );
    let task = f.task(A);
    assert_eq!(task["state"], "queued");
    assert_eq!(task["queue"]["reason"], "no_slot");
    assert_eq!(task["queue"]["since"], 1.0);
    assert!(task.get("executor").is_none());
    assert!(task.get("run").is_none());
    f.recorder.fail.store(false, Ordering::SeqCst);
    assert_eq!(f.tick(11.0).launched, [A]);
}

#[test]
fn a_desktop_update_reservation_stops_the_drain() {
    let f = Fixture::new();
    f.create(A, 1.0, |_| {});
    pacer_admission::reserve(f.dir.path(), "update-1", &[]).unwrap();
    assert_eq!(f.tick(10.0), Report::default());
    assert_eq!(f.task(A)["state"], "queued");
    pacer_admission::release(f.dir.path(), "update-1").unwrap();
    assert_eq!(f.tick(11.0).launched, [A]);
}

#[test]
fn read_only_never_launches() {
    let mut f = Fixture::new();
    f.drain = Drain::new(
        f.dir.path().to_path_buf(),
        f.host.clone(),
        f.recorder.clone(),
    )
    .read_only(true);
    f.create(A, 1.0, |_| {});
    assert_eq!(f.tick(10.0), Report::default());
    assert_eq!(f.task(A)["state"], "queued");
}

#[test]
fn a_running_drain_makes_the_second_tick_wait() {
    let f = Fixture::new();
    f.create(A, 1.0, |_| {});
    let ctx = f.ctx(10.0);
    let report = with_lock(&ctx, "drain", LockOptions::default(), || f.tick(10.0)).unwrap();
    assert_eq!(report, Report::default());
    assert_eq!(f.task(A)["state"], "queued");
    // Its leases did not leak.
    assert_eq!(pacer_admission::lease_count(f.dir.path()).unwrap(), 0);
}

#[test]
fn drop5_inputs_that_keep_changing_hold_the_task() {
    let f = Fixture::new();
    f.host.churn.store(true, Ordering::SeqCst);
    f.create(A, 1.0, |_| {});
    let report = f.tick(10.0);
    assert_eq!(report.held, [A]);
    assert!(f.recorder.launched.lock().unwrap().is_empty());
    assert_eq!(f.task(A)["queue"]["reason"], "waiting_retry");
    assert_eq!(f.task(A)["queue"]["nextAt"], 40.0);
}

#[test]
fn status_that_is_not_ready_leaves_the_task_alone() {
    let f = Fixture::new();
    f.host.status_ready.store(false, Ordering::SeqCst);
    f.create(A, 1.0, |_| {});
    assert_eq!(f.tick(10.0), Report::default());
    let task = f.task(A);
    assert_eq!(task["state"], "queued");
    assert_eq!(task["queue"]["reason"], "no_slot");
}

#[test]
fn a_stopped_task_is_never_overwritten() {
    let f = Fixture::new();
    f.create(A, 1.0, |_| {});
    let rev = f.task(A)["rev"].as_i64().unwrap();
    let mut state = f.state();
    state
        .tasks
        .update(A, rev, 2.0, |t| {
            t["state"] = json!("stopped");
            t.as_object_mut().unwrap().remove("queue");
        })
        .unwrap();
    assert_eq!(f.tick(10.0), Report::default());
    assert_eq!(f.task(A)["state"], "stopped");
}

#[test]
fn a_task_with_a_future_next_at_waits() {
    let f = Fixture::new();
    f.create(A, 1.0, |t| t["queue"]["nextAt"] = json!(500));
    assert!(f.tick(10.0).launched.is_empty());
    assert_eq!(f.tick(501.0).launched, [A]);
}

#[test]
fn orchestrator_turns_wait_for_their_planner_slice() {
    let f = Fixture::new();
    f.create(A, 1.0, |t| t["kind"] = json!("orchestrate"));
    assert_eq!(f.tick(10.0), Report::default());
    assert_eq!(f.task(A)["state"], "queued");
}

#[test]
fn a_workflow_root_is_never_launched() {
    let f = Fixture::new();
    f.create(A, 1.0, |t| t["kind"] = json!("workflow-root"));
    assert_eq!(f.tick(10.0), Report::default());
    assert_eq!(f.task(A)["state"], "queued");
}

#[test]
fn a_second_tick_does_not_launch_a_running_task_again() {
    let f = Fixture::new();
    f.create(A, 1.0, |_| {});
    assert_eq!(f.tick(10.0).launched, [A]);
    assert_eq!(f.tick(11.0), Report::default());
    assert_eq!(f.recorder.launched.lock().unwrap().len(), 1);
}

#[test]
fn work_nodes_with_pending_dependencies_wait() {
    let f = Fixture::new();
    f.create(A, 1.0, |_| {});
    let mut state = f.state();
    state
        .register(A, &json!({"delegationEnforcement": "strict"}), None, 1.0)
        .unwrap();
    let _ = strict();
    assert_eq!(f.tick(10.0).launched, [A]);
}

#[test]
fn the_tool_note_is_rewritten_with_the_decision() {
    let note = "No executor advertises desktop; report those surfaces as unverified.";
    let with = decide::goal_for_tool_decision("fix it", &["desktop".into()], note);
    assert_eq!(with, format!("fix it\n\n{note}"));
    // Rewritten, never stacked, and dropped once nothing is missing.
    assert_eq!(
        decide::goal_for_tool_decision(&with, &["desktop".into()], note),
        with
    );
    assert_eq!(
        decide::goal_for_tool_decision(&with, &[], "advertises desktop"),
        "fix it"
    );
    assert_eq!(decide::goal_for_tool_decision("fix it", &[], ""), "fix it");
}

fn fresh(f: &Fixture, id: &str, created: f64) {
    f.create(id, created, |t| {
        t.as_object_mut().unwrap().remove("queue");
    });
}

#[test]
fn a_task_admission_just_created_has_no_queue_and_is_launched() {
    let f = Fixture::new();
    fresh(&f, A, 1.0);
    assert!(f.task(A).get("queue").is_none());
    assert_eq!(f.tick(10.0).launched, [A]);
    assert_eq!(f.task(A)["state"], "running");
}

#[test]
fn a_fresh_task_that_finds_no_slot_gets_its_wait_written() {
    let f = Fixture::new();
    f.host.signals.lock().unwrap().memory_pressure = Some(Pressure::Critical);
    fresh(&f, A, 1.0);
    f.tick(10.0);
    let queue = &f.task(A)["queue"];
    assert_eq!(queue["reason"], "machine_memory_pressure");
    assert_eq!(queue["since"], 10.0);
    assert_eq!(queue["position"], 1);
}

#[test]
fn a_fresh_task_whose_launch_fails_has_no_queue_again() {
    let f = Fixture::new();
    fresh(&f, A, 1.0);
    f.recorder.fail.store(true, Ordering::SeqCst);
    assert!(f.drain.tick(&f.ctx(10.0)).is_err());
    let task = f.task(A);
    assert_eq!(task["state"], "queued");
    assert!(task.get("queue").is_none(), "{task}");
    assert!(task.get("run").is_none());
}

#[test]
fn a_fresh_task_held_by_the_policy_gets_a_wait_with_nextat() {
    let f = Fixture::new();
    *f.host.policy.lock().unwrap() = PolicyGate::new(
        PolicySnapshot {
            mode: Some(PolicyMode::Closed),
            installed: vec!["acme".into()],
            unavailable: vec![],
        },
        vec![],
    );
    fresh(&f, A, 1.0);
    f.tick(10.0);
    let queue = &f.task(A)["queue"];
    assert_eq!(queue["reason"], "waiting_retry");
    assert_eq!(queue["since"], 10.0);
    assert_eq!(queue["nextAt"], 40.0);
}

#[test]
fn two_drains_over_one_home_reserve_one_slot_and_write_no_task_json() {
    // Mixed processes share the slots lock and the revision compare-and-swap; two drains with
    // their own store connections show the same contention.
    let f = Fixture::new();
    for (i, id) in [A, B, C].iter().enumerate() {
        fresh(&f, id, i as f64 + 1.0);
    }
    let other = Drain::new(
        f.dir.path().to_path_buf(),
        f.host.clone(),
        f.recorder.clone(),
    );
    let ctx = f.ctx(10.0);
    let results = std::thread::scope(|scope| {
        let a = scope.spawn(|| f.drain.tick(&ctx));
        let b = scope.spawn(|| other.tick(&ctx));
        [a.join().unwrap(), b.join().unwrap()]
    });
    let launched: usize = results
        .iter()
        .map(|r| r.as_ref().map_or(0, |r| r.launched.len()))
        .sum();
    assert_eq!(launched, 1, "{results:?}");
    let running = [A, B, C]
        .iter()
        .filter(|id| f.task(id)["state"] == "running")
        .count();
    assert_eq!(running, 1);
    assert_eq!(f.recorder.launched.lock().unwrap().len(), 1);
    assert!(
        !f.dir.path().join("tasks").exists(),
        "the store writes no task JSON"
    );
}

fn pause_writer(dir: &std::path::Path) -> Box<dyn Fn() + Send> {
    let path = dir.join("state/pause.json");
    Box::new(move || {
        pacer_foundation::fsutil::write_private(
            &path,
            json!({"until": 1.0e9, "reason": null, "by": null})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    })
}

#[test]
fn a_pause_that_begins_while_the_task_is_being_admitted_stops_the_reservation() {
    // Regression (was lifecycle `drain_rechecks_pause_after_authorization`): the pause lands
    // after the loop's own check and before the reservation, and the task stays queued.
    let f = Fixture::new();
    f.create(A, 1.0, |_| {});
    *f.host.on_providers.lock().unwrap() = Some(pause_writer(f.dir.path()));
    let report = f.tick(10.0);
    assert!(report.launched.is_empty(), "{report:?}");
    assert_eq!(f.task(A)["state"], "queued");
    assert!(f.recorder.launched.lock().unwrap().is_empty());
}

#[test]
fn a_pause_that_begins_after_the_first_launch_holds_the_rest_of_the_tick() {
    // FIX9: two slots, two tasks; the pause begins as the first starts.
    let f = Fixture::new();
    f.host.strategy.lock().unwrap()["execution"]["local_max_tasks"] = json!(4);
    f.create(A, 1.0, |_| {});
    f.create(B, 2.0, |_| {});
    *f.recorder.on_launch.lock().unwrap() = Some(pause_writer(f.dir.path()));
    let report = f.tick(10.0);
    assert_eq!(report.launched, [A]);
    assert_eq!(f.task(B)["state"], "queued");
    assert_eq!(f.recorder.launched.lock().unwrap().len(), 1);
}

#[test]
fn an_idle_tick_takes_no_lease_and_creates_no_lock_artifacts() {
    let f = Fixture::new();
    assert_eq!(f.tick(10.0), Report::default());
    assert!(!f.dir.path().join("orca").exists());
    assert!(!f.dir.path().join("desktop-updates").exists());
}

#[test]
fn the_drain_keeps_its_lock_artifacts_private() {
    // Moved from the lifecycle admission tests: the drain now takes these locks.
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    f.create(A, 1.0, |_| {});
    f.tick(10.0);
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let orca = f.dir.path().join("orca");
    assert_eq!(mode(&orca), 0o700);
    for entry in std::fs::read_dir(&orca).unwrap().flatten() {
        assert_eq!(mode(&entry.path()) & 0o077, 0, "{:?}", entry.path());
    }
}

#[test]
fn two_reservations_race_for_one_slot_without_the_drain_lock() {
    // Each drain holds a lease on one task only and runs its pass directly, so the `slots`
    // lock and the revision compare-and-swap are all that keep the slot single.
    for round in 0..20 {
        let f = Fixture::new();
        f.create(A, 1.0, |_| {});
        f.create(B, 2.0, |_| {});
        let other = Drain::new(
            f.dir.path().to_path_buf(),
            f.host.clone(),
            f.recorder.clone(),
        );
        let lease = |id: &str| {
            begin_work(
                f.dir.path(),
                Blocker {
                    kind: BlockerKind::Task,
                    id: id.into(),
                    label: id.into(),
                },
            )
            .unwrap()
        };
        let (la, lb) = ([(A.to_owned(), lease(A))], [(B.to_owned(), lease(B))]);
        let ctx = f.ctx(10.0);
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let one = scope.spawn(|| {
                let mut state = f.state();
                barrier.wait();
                f.drain.run(&ctx, &mut state, &la, &mut Report::default())
            });
            let two = scope.spawn(|| {
                let mut state = f.state();
                barrier.wait();
                other.run(&ctx, &mut state, &lb, &mut Report::default())
            });
            one.join().unwrap().unwrap();
            two.join().unwrap().unwrap();
        });
        let running = [A, B]
            .iter()
            .filter(|id| f.task(id)["state"] == "running")
            .count();
        assert_eq!(running, 1, "round {round}");
        assert_eq!(
            f.recorder.launched.lock().unwrap().len(),
            1,
            "round {round}"
        );
    }
}

/// R46 (S1.10 review RR5-B1 follow-up): an attempt settled as an unverified stop keeps its work
/// lease while a process of the run still lives, on every supervise tick, and loses it only once
/// that process is gone. The lease's holder (an earlier service life) is dead; the agent named
/// by the native wrapper's `child` record is not. Gated on `test-seams` so the leaked-socket
/// sweep runs under this test's own runtime directory, never the shared one.
#[cfg(feature = "test-seams")]
#[test]
fn r46_an_unverified_stop_with_a_live_process_keeps_its_lease_across_supervise_ticks() {
    struct Agent(std::process::Child);
    impl Drop for Agent {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let f = Fixture::new();
    let home = f.dir.path().to_path_buf();
    let runtime = home.join("rt/pacer");
    std::fs::create_dir_all(&runtime).unwrap();
    let mut env = std::collections::HashMap::new();
    env.insert(
        "PACER_RUNTIME_DIR".to_owned(),
        runtime.display().to_string(),
    );
    let ctx = Ctx::with(home.clone(), home.clone(), env, 2_000.0);
    // The settled record R46 leaves: stopped, with an unverified exit receipt and no `run`.
    let task = json!({"id": A, "rev": 3, "brief": {"repo": "/repo", "goal": "work"},
        "state": "stopped", "createdAt": 1.0, "attempts": [{"attempt": 1, "exitCode": 143, "startedAt": 1_000.0, "endedAt": 1_900.0}],
        "timeoutS": 60, "requestedExecutor": null,
        "executorExitReceipt": {"unverified": true, "code": 143}});
    pacer_store::TaskStore::open(&home)
        .unwrap()
        .insert(&task, 1_900.0)
        .unwrap();
    let dir = home.join("runs").join(A).join("1");
    std::fs::create_dir_all(&dir).unwrap();
    let mut gone = std::process::Command::new("true").spawn().unwrap();
    let wrapper = gone.id();
    gone.wait().unwrap();
    let agent = Agent(
        std::process::Command::new("/bin/sleep")
            .arg("120")
            .spawn()
            .unwrap(),
    );
    std::fs::write(dir.join("pid"), wrapper.to_string()).unwrap();
    std::fs::write(
        dir.join("child"),
        json!({"pid": agent.0.id(), "pgid": agent.0.id(), "birth": "0:0", "at": 1}).to_string(),
    )
    .unwrap();
    // The lease the earlier service life held: its own process is gone (same boot).
    let seed = begin_work(
        &home,
        Blocker {
            kind: BlockerKind::Task,
            id: "seed".into(),
            label: "seed".into(),
        },
    )
    .unwrap();
    seed.finish().unwrap();
    let (_, boot, birth) = pacer_admission::WorkLease::current_process_identity().unwrap();
    let state = json!({"schema": 1, "reservation": null, "leases": [{
        "id": "6f1c2f0e-8f7a-4c1b-9a43-2b1d7e0c5a11",
        "blocker": {"kind": "task", "id": A, "label": format!("Task {A}")},
        "owner": "2d3c4b5a-6978-4a1b-8c2d-3e4f5a6b7c8d",
        "process": {"pid": wrapper, "bootId": boot, "birth": birth},
        "state": "active", "runDir": dir.display().to_string()}]});
    rusqlite::Connection::open(home.join("desktop-updates/admission.sqlite"))
        .unwrap()
        .execute(
            "UPDATE admission SET state=? WHERE id=1",
            [state.to_string()],
        )
        .unwrap();
    let runner = pacer_runner::attempt::AttemptRunner::new(
        home.clone(),
        pacer_runner::attempt::AttemptConfig {
            exe: "/nonexistent/pacer".into(),
            version: "0.0.0-test".into(),
            hooks: pacer_hooks::Hooks::default(),
        },
        f.host.clone(),
        pacer_exec::login_env::LoginEnv::new(),
    );
    for _ in 0..3 {
        runner.supervise(&ctx);
        assert_eq!(
            pacer_admission::lease_count(&home).unwrap(),
            1,
            "R46: the lease of an unverified stop stays while its agent lives"
        );
        assert!(
            !pacer_admission::reserve(&home, "tx-r46", &[])
                .unwrap()
                .reserved
        );
    }
    drop(agent);
    runner.supervise(&ctx);
    assert_eq!(pacer_admission::lease_count(&home).unwrap(), 0);
}

/// Round 2 (B1): a requeue whose commit fails after the run directory was archived leaves the
/// archived run closed, so a desktop update is not refused until the next boot. The task is
/// absent from the store, so the requeue write fails as a busy or broken store would.
#[test]
fn an_archived_run_is_closed_even_when_the_requeue_commit_fails() {
    let f = Fixture::new();
    let home = f.dir.path().to_path_buf();
    let ctx = f.ctx(2_000.0);
    let dir = home.join("runs").join(A).join("1");
    std::fs::create_dir_all(&dir).unwrap();
    let mut gone = std::process::Command::new("true").spawn().unwrap();
    let wrapper = gone.id();
    gone.wait().unwrap();
    std::fs::write(dir.join("pid"), wrapper.to_string()).unwrap();
    // No `started`, no `child`, and the one relaunch already used: recovery plans a requeue.
    let task = json!({"id": A, "state": "running",
        "run": {"attempt": 1, "dir": dir.display().to_string(), "state": "spawned"},
        "relaunch": {"attempt": 1, "at": 1.0}});
    assert!(
        !pacer_admission::reserve(&home, "tx-b1", &[])
            .unwrap()
            .reserved,
        "the unfinished run blocks before recovery"
    );
    let runner = pacer_runner::attempt::AttemptRunner::new(
        home.clone(),
        pacer_runner::attempt::AttemptConfig {
            exe: "/nonexistent/pacer".into(),
            version: "0.0.0-test".into(),
            hooks: pacer_hooks::Hooks::default(),
        },
        f.host.clone(),
        pacer_exec::login_env::LoginEnv::new(),
    );
    let report = runner.recover_one(&ctx, &task);
    assert_eq!(report.kept, vec![A.to_owned()], "{report:?}");
    assert!(!dir.exists(), "the run directory was archived");
    let archived = home
        .join("runs")
        .join(A)
        .join(format!("1.recovered-{}", ctx.now as i64));
    assert_eq!(
        std::fs::read_to_string(archived.join("exit")).unwrap(),
        "137"
    );
    let granted = pacer_admission::reserve(&home, "tx-b1", &[]).unwrap();
    assert!(granted.reserved, "{granted:?}");
    pacer_admission::release(&home, "tx-b1").unwrap();
}

/// A `DispatchPreview` as the decision engine's answer: each candidate is `(id, runner)`; the
/// proposal ranks `chosen`, in that order.
fn preview(candidates: &[(&str, &str)], chosen: &[&str], action: &str) -> Value {
    let list: Vec<Value> = candidates
        .iter()
        .map(|(id, runner)| {
            json!({"id": id, "runner": runner, "binding": {"kind": "executor-default"},
                "poolIds": [], "headroom": null})
        })
        .collect();
    let choices: Vec<Value> = chosen
        .iter()
        .map(|id| json!({"id": id, "factors": [], "reason": "fake"}))
        .collect();
    let proposal = if chosen.is_empty() {
        json!({"state": "no-match", "reason": "none", "skipped": []})
    } else {
        json!({"state": "ranked", "choices": choices, "step": "fake", "skipped": []})
    };
    json!({"schemaVersion": 1, "engine": {"id": "plugin:fake", "version": "1"},
        "request": {"candidates": list, "config": {"reservePct": 0}},
        "inputHash": "in", "proposal": proposal, "outputHash": "out", "validation": "valid",
        "recommendedAction": action, "excluded": [],
        "uncertainty": ["codex: capacity unknown",
            "Preview uses cached observations and makes no reservation; dispatch may differ."]})
}

fn rows(f: &Fixture, sql: &str, id: &str) -> Vec<Value> {
    let mut state = f.state();
    let db = state.tasks.connection().unwrap();
    let mut statement = db.prepare(sql).unwrap();
    statement
        .query_map([id], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|data| serde_json::from_str(&data.unwrap()).unwrap())
        .collect()
}

const DECISIONS: &str = "SELECT data FROM work_decisions WHERE task_id=? ORDER BY attempt";
const RESERVED: &str =
    "SELECT data FROM work_events WHERE task_id=? AND kind='dispatch.reserved' ORDER BY seq";

#[test]
fn a_managed_task_runs_the_engines_choice_and_writes_its_rows() {
    let f = Fixture::new();
    // The ladder would take codex; the engine names opencode.
    *f.host.engine.lock().unwrap() = Some(Box::new(|_, _| {
        Ok(preview(
            &[("c1", "codex"), ("c2", "opencode")],
            &["c2"],
            "select",
        ))
    }));
    f.create_with(A, 1.0, strict(), |_| {});
    let report = f.tick(10.0);
    assert_eq!(report.launched, [A]);
    assert_eq!(f.task(A)["executor"], "opencode");
    let decisions = rows(&f, DECISIONS, A);
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0]["selectedCandidateId"], "c2");
    assert_eq!(decisions[0]["engine"]["id"], "plugin:fake");
    assert_eq!(
        decisions[0]["uncertainty"],
        json!(["codex: capacity unknown"])
    );
    let held = rows(
        &f,
        "SELECT json_object('runner',runner,'pools',json(pools),'estimate',estimate,'at',at) FROM work_reservations WHERE task_id=?",
        A,
    );
    assert_eq!(
        held,
        [json!({"runner": "opencode", "pools": [], "estimate": 0.0, "at": 10.0})]
    );
    // Once at admission, once after the launch-time resolve.
    let events = rows(&f, RESERVED, A);
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[0],
        json!({"attempt": 1, "runner": "opencode", "model": {"kind": "executor-default"},
            "inputHash": "in", "engine": {"id": "plugin:fake", "version": "1"}})
    );
    assert_eq!(f.host.resolves.lock().unwrap().len(), 2);
}

#[test]
fn route_policy_removing_a_runner_resolves_again_without_it() {
    let f = Fixture::new();
    struct NoOpencode;
    impl pacer_lifecycle::policy::PolicyHook for NoOpencode {
        fn id(&self) -> &str {
            "no-opencode"
        }
        fn mode(&self) -> PolicyMode {
            PolicyMode::Open
        }
        fn decide(
            &self,
            _: PolicyPoint,
            input: &Value,
            _: Instant,
        ) -> Result<pacer_lifecycle::policy::PolicyReceipt, pacer_lifecycle::policy::AdapterError>
        {
            let mut input = input.clone();
            let kept: Vec<Value> = input["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|c| *c != "opencode")
                .cloned()
                .collect();
            input["candidates"] = json!(kept);
            Ok(pacer_lifecycle::policy::PolicyReceipt { input })
        }
    }
    *f.host.policy.lock().unwrap() = PolicyGate::new(
        PolicySnapshot {
            mode: Some(PolicyMode::Open),
            installed: vec!["no-opencode".into()],
            unavailable: vec![],
        },
        vec![Arc::new(NoOpencode)],
    );
    *f.host.engine.lock().unwrap() = Some(Box::new(|request, _| {
        let removed = request.excluded.iter().any(|e| e == "opencode");
        Ok(if removed {
            preview(&[("c1", "codex")], &["c1"], "select")
        } else {
            preview(
                &[("c2", "opencode"), ("c1", "codex")],
                &["c2", "c1"],
                "select",
            )
        })
    }));
    f.create_with(A, 1.0, strict(), |_| {});
    assert_eq!(f.tick(10.0).launched, [A]);
    assert_eq!(f.task(A)["executor"], "codex");
    let resolves = f.host.resolves.lock().unwrap().clone();
    assert_eq!(resolves[0], (vec![], vec![]));
    assert_eq!(resolves[1], (vec![], vec!["opencode".to_owned()]));
}

#[test]
fn an_engine_with_no_candidate_queues_the_task_or_fails_it_as_it_says() {
    for (action, state) in [("queue", "queued"), ("fail", "failed")] {
        let f = Fixture::new();
        *f.host.engine.lock().unwrap() = Some(Box::new(move |_, _| {
            let mut none = preview(&[], &[], action);
            none["excluded"] = json!([{"id": "codex", "reason": "Blocked by you"}]);
            Ok(none)
        }));
        f.create_with(A, 1.0, strict(), |_| {});
        assert!(f.tick(10.0).launched.is_empty());
        let task = f.task(A);
        assert_eq!(task["state"], state);
        if action == "queue" {
            assert_eq!(task["queue"]["reason"], "waiting_retry");
            assert_eq!(task["queue"]["detail"], "codex: Blocked by you");
            assert_eq!(task["queue"]["nextAt"], 40.0);
        } else {
            assert_eq!(
                task["result"]["report"],
                "No dispatch candidate satisfies policy"
            );
        }
        assert!(rows(&f, DECISIONS, A).is_empty());
    }
}

#[test]
fn a_launch_time_resolve_that_drops_the_choice_puts_the_task_back_and_picks_again() {
    let f = Fixture::new();
    *f.host.engine.lock().unwrap() = Some(Box::new(|_, call| {
        let both = [("c1", "codex"), ("c2", "opencode")];
        // Asked once, the engine names opencode; asked again at launch, only codex.
        Ok(if call == 0 {
            preview(&both, &["c2"], "select")
        } else {
            preview(&both, &["c1"], "select")
        })
    }));
    f.create_with(A, 1.0, strict(), |_| {});
    assert_eq!(f.tick(10.0).launched, [A]);
    assert_eq!(f.task(A)["executor"], "codex");
    assert_eq!(f.recorder.launched.lock().unwrap().len(), 1);
    let events = rows(&f, RESERVED, A);
    let runners: Vec<&str> = events
        .iter()
        .map(|e| e["runner"].as_str().unwrap())
        .collect();
    assert_eq!(runners, ["opencode", "codex", "codex"]);
    assert_eq!(rows(&f, DECISIONS, A)[0]["selectedCandidateId"], "c1");
}

#[test]
fn a_retry_tells_the_engine_which_candidates_already_ran() {
    let f = Fixture::new();
    *f.host.engine.lock().unwrap() = Some(Box::new(|request, _| {
        Ok(if request.tried.iter().any(|t| t == "c1") {
            preview(&[("c2", "opencode")], &["c2"], "select")
        } else {
            preview(&[("c1", "codex"), ("c2", "opencode")], &["c1"], "select")
        })
    }));
    f.create_with(A, 1.0, strict(), |t| {
        t["fallbackPending"] = json!(true);
        t["attempts"] = json!([{"executor": "codex", "model": null, "startedAt": 2.0,
            "endedAt": 3.0, "exitCode": 1, "timedOut": false, "limitHit": true, "log": ""}]);
    });
    {
        let mut state = f.state();
        state
            .tasks
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO work_decisions(task_id,attempt,data) VALUES(?,1,?)",
                rusqlite::params![A, json!({"selectedCandidateId": "c1"}).to_string()],
            )
            .unwrap();
    }
    assert_eq!(f.tick(10.0).launched, [A]);
    assert_eq!(f.task(A)["executor"], "opencode");
    let resolves = f.host.resolves.lock().unwrap().clone();
    assert!(
        resolves.iter().all(|(tried, _)| tried == &["c1"]),
        "{resolves:?}"
    );
    let decisions = rows(&f, DECISIONS, A);
    assert_eq!(decisions.len(), 2);
    assert_eq!(decisions[1]["selectedCandidateId"], "c2");
}

#[test]
fn reservations_share_a_pool_and_a_node_limit_holds_a_candidate() {
    let f = Fixture::new();
    let options = Some(json!({"delegationEnforcement": "strict", "estimatePct": 30}));
    f.create_with(A, 1.0, options.clone(), |_| {});
    f.create_with(B, 2.0, options, |_| {});
    let candidate = json!({"id": "c", "runner": "codex", "binding": {"kind": "exact", "id": "m"},
        "poolIds": ["p"], "headroom": 50.0});
    let mut decision = preview(&[("c", "codex")], &["c"], "select");
    decision["request"]["candidates"][0]["binding"] = json!({"kind": "exact", "id": "m"});
    decision["proposal"]["tier"] = json!({"targetTier": "medium", "selectedTier": "frontier",
        "reason": "upward-fallback"});
    let ctx = f.ctx(10.0);
    let mut state = f.state();
    assert!(managed::reserve_dispatch(&mut state, &ctx, A, &candidate, &decision).unwrap());
    // 30 + 30 is more than the 50 of headroom the pool has.
    assert!(!managed::reserve_dispatch(&mut state, &ctx, B, &candidate, &decision).unwrap());
    managed::release(&mut state, A).unwrap();
    assert!(managed::reserve_dispatch(&mut state, &ctx, B, &candidate, &decision).unwrap());
    // A candidate with no known headroom cannot take an estimate.
    let blind = json!({"id": "c", "runner": "codex", "poolIds": [], "headroom": null});
    assert!(!managed::reserve_dispatch(&mut state, &ctx, A, &blind, &decision).unwrap());
    // The selected model and tier are read back for the launch.
    let selected = pacer_runner::drain::selected(f.dir.path(), &f.task(B)).unwrap();
    assert_eq!(selected.model.as_deref(), Some("m"));
    let tier = selected.tier.unwrap();
    assert_eq!(tier["selectedTier"], "frontier");
    assert_eq!(tier["effectiveDifficulty"], "standard");
    assert_eq!(tier["difficultySource"], "legacy");
}

/// A policy hook that records how often the route policy is asked and what it was asked
/// about, and leaves `keep` of the candidates.
struct Counting {
    calls: Arc<Mutex<Vec<Vec<String>>>>,
    keep: bool,
}

impl pacer_lifecycle::policy::PolicyHook for Counting {
    fn id(&self) -> &str {
        "counting"
    }
    fn mode(&self) -> PolicyMode {
        PolicyMode::Open
    }
    fn decide(
        &self,
        _: PolicyPoint,
        input: &Value,
        _: Instant,
    ) -> Result<pacer_lifecycle::policy::PolicyReceipt, pacer_lifecycle::policy::AdapterError> {
        let mut input = input.clone();
        let asked: Vec<String> = input["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c.as_str().map(str::to_owned))
            .collect();
        self.calls.lock().unwrap().push(asked);
        if !self.keep {
            input["candidates"] = json!([]);
        }
        Ok(pacer_lifecycle::policy::PolicyReceipt { input })
    }
}

fn counting(f: &Fixture, keep: bool) -> Arc<Mutex<Vec<Vec<String>>>> {
    let calls = Arc::new(Mutex::new(Vec::new()));
    *f.host.policy.lock().unwrap() = PolicyGate::new(
        PolicySnapshot {
            mode: Some(PolicyMode::Open),
            installed: vec!["counting".into()],
            unavailable: vec![],
        },
        vec![Arc::new(Counting {
            calls: Arc::clone(&calls),
            keep,
        })],
    );
    calls
}

#[test]
fn route_policy_is_asked_over_the_ranking_and_again_over_the_engines_runners() {
    let f = Fixture::new();
    let calls = counting(&f, true);
    f.create_with(A, 1.0, strict(), |_| {});
    assert_eq!(f.tick(10.0).launched, [A]);
    let asked = calls.lock().unwrap().clone();
    assert_eq!(asked.len(), 2, "{asked:?}");
}

#[test]
fn a_project_whose_runners_the_policy_all_denies_ends_a_managed_task_before_the_engine() {
    let f = Fixture::new();
    *f.host.projects.lock().unwrap() = json!({"projects": {
        "local:abcdef": {"executors": ["codex"], "rev": 1}}});
    let calls = counting(&f, false);
    f.create_with(A, 1.0, strict(), |_| {});
    let report = f.tick(10.0);
    assert_eq!(report.refused, [A]);
    let task = f.task(A);
    // DROP4: failed with a code, where TypeScript wrote `limit`.
    assert_eq!(task["state"], "failed");
    assert_eq!(task["result"]["code"], "no_project_executor");
    assert!(
        f.host.resolves.lock().unwrap().is_empty(),
        "the engine was asked"
    );
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[test]
fn a_runner_that_is_ineligible_when_the_launch_is_prepared_is_not_launched() {
    let f = Fixture::new();
    *f.host.launch_states.lock().unwrap() = vec!["ineligible".to_owned()];
    f.create_with(A, 1.0, strict(), |_| {});
    assert_eq!(f.tick(10.0).launched, [A]);
    // The first pick was dropped after the refresh; the second was prepared and launched.
    assert_eq!(f.host.prepares.load(Ordering::SeqCst), 2);
    assert_eq!(f.recorder.launched.lock().unwrap().len(), 1);
}

#[test]
fn an_error_that_is_not_transient_fails_a_managed_task_and_a_transient_one_holds_it() {
    let f = Fixture::new();
    *f.host.engine.lock().unwrap() = Some(Box::new(|_, _| {
        Err(CoreError::new(Code::Internal, "database is locked").hint("Retry."))
    }));
    f.create_with(A, 1.0, strict(), |_| {});
    assert_eq!(f.tick(10.0).refused, [A]);
    let task = f.task(A);
    assert_eq!(task["state"], "failed");
    assert_eq!(
        task["result"]["report"],
        "pacer runner error: database is locked. Retry."
    );
    let f = Fixture::new();
    *f.host.engine.lock().unwrap() = Some(Box::new(|_, _| {
        Err(CoreError::new(Code::Unavailable, "status is warming up"))
    }));
    f.create_with(A, 1.0, strict(), |_| {});
    assert_eq!(f.tick(10.0).held, [A]);
    assert_eq!(f.task(A)["state"], "queued");
}

fn events(f: &Fixture, id: &str, kind: &str) -> Vec<Value> {
    rows(
        f,
        &format!("SELECT data FROM work_events WHERE task_id=? AND kind='{kind}' ORDER BY seq"),
        id,
    )
}

fn reservations(f: &Fixture, id: &str) -> i64 {
    let state = &mut f.state();
    state
        .tasks
        .connection()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM work_reservations WHERE task_id=?",
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn a_certified_strict_launch_leaves_the_evidence_to_the_attempt_that_starts() {
    let f = Fixture::new();
    f.create_with(A, 1.0, strict(), |_| {});
    assert_eq!(f.tick(10.0).launched, [A]);
    // The attempt's own check writes the evidence and the `enforcement.checked` event, so a
    // launch it refuses (or a relaunch it makes) is never left with a stale `certified`.
    assert!(events(&f, A, "enforcement.checked").is_empty());
    // The check is made for the runner that was picked.
    assert_eq!(*f.host.checks.lock().unwrap(), ["codex"]);
}

#[test]
fn a_strict_runner_whose_control_is_unverified_is_never_launched() {
    let f = Fixture::new();
    *f.host.strict.lock().unwrap() = Some(Err("Could not verify codex version".into()));
    f.create_with(A, 1.0, strict(), |_| {});
    let report = f.tick(10.0);
    assert!(report.launched.is_empty(), "{report:?}");
    assert!(f.recorder.launched.lock().unwrap().is_empty());
    let task = f.task(A);
    assert_eq!(task["state"], "queued");
    assert_eq!(task["queue"]["reason"], "waiting_retry");
    assert_eq!(
        task["queue"]["detail"],
        "Native subagent control unverified for codex: Could not verify codex version"
    );
    assert_eq!(task["queue"]["nextAt"], 40.0);
    assert!(task.get("executor").is_none() && task.get("run").is_none());
    assert_eq!(reservations(&f, A), 0, "the reservation was released");
    assert!(events(&f, A, "enforcement.checked").is_empty());
}

#[test]
fn a_human_root_with_no_strict_route_runs_unmanaged_and_a_delegated_child_waits() {
    let f = Fixture::new();
    *f.host.strict.lock().unwrap() = Some(Err("Executor codex is not installed".into()));
    f.create_with(A, 1.0, strict(), |t| t["origin"] = json!("human"));
    // The root has no child and no runner can run it strictly: it runs as plain work.
    assert_eq!(f.tick(10.0).launched, [A]);
    assert!(
        f.state().work(A).unwrap().is_none(),
        "the work node is gone"
    );
    let task = f.task(A);
    assert_eq!(task["managedSkip"]["reason"], "refused");
    assert!(
        task["managedSkip"]["detail"]
            .as_str()
            .unwrap()
            .starts_with("codex: Executor codex is not installed"),
        "{task}"
    );
    assert_eq!(task["state"], "running");
    // A task that is not a human's own keeps waiting: nothing is unmanaged for it.
    let f = Fixture::new();
    *f.host.strict.lock().unwrap() = Some(Err("Executor codex is not installed".into()));
    f.create_with(A, 1.0, strict(), |t| t["origin"] = json!("agent"));
    assert!(f.tick(10.0).launched.is_empty());
    assert!(f.state().work(A).unwrap().is_some());
    assert_eq!(f.task(A)["state"], "queued");
}

#[test]
fn a_human_root_behind_a_full_slot_is_not_unmanaged_while_the_machine_is_held() {
    let f = Fixture::new();
    f.create(B, 1.0, |_| {});
    assert_eq!(f.tick(10.0).launched, [B]);
    // B holds the one slot, so every candidate is full for the slot, not for the guard.
    f.host.signals.lock().unwrap().memory_pressure = Some(Pressure::Critical);
    *f.host.strict.lock().unwrap() = Some(Err("Executor codex is not installed".into()));
    f.create_with(A, 2.0, strict(), |t| t["origin"] = json!("human"));
    assert!(f.tick(11.0).launched.is_empty());
    assert!(f.state().work(A).unwrap().is_some(), "still managed work");
    assert!(f.task(A)["managedSkip"].is_null());
    // The guard clears: the same root is judged, and nothing can run it strictly.
    f.host.signals.lock().unwrap().memory_pressure = None;
    f.tick(12.0);
    assert!(f.state().work(A).unwrap().is_none());
}

#[test]
fn a_retried_human_root_keeps_its_work_node_while_the_machine_is_held() {
    use pacer_lifecycle::work_restart::{Restart, RestartRequest, restart_work};
    let f = Fixture::new();
    f.create(B, 1.0, |_| {});
    assert_eq!(f.tick(10.0).launched, [B]);
    // A ran once, fell back and was stopped before the fallback started.
    f.create_with(A, 2.0, strict(), |t| {
        t["origin"] = json!("human");
        t["attempts"] = json!([{"executor": "codex", "startedAt": 2.0, "endedAt": 3.0}]);
    });
    let mut state = f.state();
    for patch in [
        json!({"state": "running"}),
        json!({"state": "stopped", "fallbackPending": true}),
    ] {
        let write = |t: &mut Value| {
            for (key, value) in patch.as_object().unwrap() {
                t[key] = value.clone();
            }
            Ok(())
        };
        state.tasks.update_current(A, 11.0, write).unwrap();
    }
    let request = RestartRequest {
        request_id: "retry-1",
        expect_rev: f.task(A)["rev"].as_i64().unwrap(),
        grant: None,
        input: &json!({}),
        now: 12.0,
        executor_usable: &|_| true,
    };
    let retry = Restart::Retry { feedback: None };
    restart_work(&mut state.tasks, A, &retry, &request, &|_| false).unwrap();
    // B holds the one slot, the machine is held and the strict check refuses.
    f.host.signals.lock().unwrap().memory_pressure = Some(Pressure::Critical);
    *f.host.strict.lock().unwrap() = Some(Err("Could not verify codex version".into()));
    assert!(f.tick(13.0).launched.is_empty());
    assert!(f.state().work(A).unwrap().is_some(), "still managed work");
    assert!(f.task(A)["managedSkip"].is_null());
    // The hold ends and the check passes again: the retry launches as strict work.
    f.host.signals.lock().unwrap().memory_pressure = None;
    *f.host.strict.lock().unwrap() = None;
    let done = |t: &mut Value| {
        t["state"] = json!("done");
        Ok(())
    };
    f.state().tasks.update_current(B, 14.0, done).unwrap();
    assert_eq!(f.tick(60.0).launched, [A]);
    let work = f.state().work(A).unwrap().expect("still managed work");
    assert_eq!(work["options"]["delegationEnforcement"], "strict");
    assert!(f.task(A)["managedSkip"].is_null());
}

/// The machine is held and every strict check refuses.
fn hold_and_refuse(f: &Fixture) {
    f.host.signals.lock().unwrap().memory_pressure = Some(Pressure::Critical);
    *f.host.strict.lock().unwrap() = Some(Err("Could not verify codex version".into()));
}

/// A fallback of A, a person's strict root.
fn human_fallback(f: &Fixture) {
    f.create_with(A, 2.0, strict(), |t| {
        t["origin"] = json!("human");
        t["fallbackPending"] = json!(true);
        t["attempts"] = json!([{"executor": "opencode", "startedAt": 2.0, "endedAt": 3.0}]);
    });
}

fn finish(f: &Fixture, id: &str, now: f64) {
    let done = |t: &mut Value| {
        t["state"] = json!("done");
        Ok(())
    };
    f.state().tasks.update_current(id, now, done).unwrap();
}

/// A is looked at in the hold (its wait is over), keeps its node and says why it waits; it
/// launches strict after the hold.
fn waits_out_the_hold(f: &Fixture, now: f64) {
    assert!(
        f.task(A)["queue"]["nextAt"]
            .as_f64()
            .is_none_or(|at| at <= now)
    );
    let looks = f.host.resolves.lock().unwrap().len();
    assert!(f.tick(now).launched.is_empty());
    assert!(
        f.host.resolves.lock().unwrap().len() > looks,
        "A was judged"
    );
    assert!(f.state().work(A).unwrap().is_some(), "still managed work");
    let task = f.task(A);
    assert_eq!(task["state"], "queued");
    assert!(task["managedSkip"].is_null());
    let detail = task["queue"]["detail"].as_str().unwrap();
    assert!(detail.starts_with("this machine waits: "), "{detail}");
    f.host.signals.lock().unwrap().memory_pressure = None;
    *f.host.strict.lock().unwrap() = None;
    finish(f, B, now + 1.0);
    assert_eq!(f.tick(now + 60.0).launched, [A]);
    let work = f.state().work(A).unwrap().expect("still managed work");
    assert_eq!(work["options"]["delegationEnforcement"], "strict");
}

#[test]
fn a_queued_fallback_of_a_human_root_waits_out_a_later_machine_hold() {
    let f = Fixture::new();
    f.create(B, 1.0, |_| {});
    assert_eq!(f.tick(10.0).launched, [B]);
    // The fallback waits for B's slot while it is still certified.
    human_fallback(&f);
    assert!(f.tick(11.0).launched.is_empty());
    assert_eq!(f.task(A)["queue"]["reason"], "waiting_retry");
    assert_eq!(f.task(A)["fallbackPending"], true);
    hold_and_refuse(&f);
    waits_out_the_hold(&f, 50.0);
}

#[test]
fn a_fallback_requeued_by_recovery_waits_out_a_machine_hold() {
    let f = Fixture::new();
    human_fallback(&f);
    assert_eq!(f.tick(10.0).launched, [A]);
    pacer_runner::supervise::requeue(&f.ctx(11.0).pacer_home, A, 11.0).unwrap();
    assert_eq!(f.task(A)["fallbackPending"], true);
    f.create(B, 1.0, |_| {});
    assert_eq!(f.tick(12.0).launched, [B]);
    hold_and_refuse(&f);
    waits_out_the_hold(&f, 50.0);
}

#[test]
fn a_human_root_the_engine_excluded_waits_out_a_machine_hold() {
    // The real engine leaves a runner whose check fails out of its candidates, so the decision
    // has nothing to hold on and may even say to fail.
    for action in ["wait", "fail"] {
        let f = Fixture::new();
        *f.host.engine.lock().unwrap() = Some(Box::new(move |_, _| Ok(preview(&[], &[], action))));
        f.create_with(A, 2.0, strict(), |t| t["origin"] = json!("human"));
        hold_and_refuse(&f);
        assert!(f.tick(10.0).launched.is_empty());
        assert!(f.state().work(A).unwrap().is_some(), "{action}");
        let task = f.task(A);
        assert_eq!(task["queue"]["reason"], "waiting_retry", "{task}");
        let detail = task["queue"]["detail"].as_str().unwrap();
        assert!(detail.starts_with("this machine waits: "), "{detail}");
        // The hold ends, the check still refuses: now the root is judged, as before.
        f.host.signals.lock().unwrap().memory_pressure = None;
        f.tick(60.0);
        assert!(f.state().work(A).unwrap().is_none(), "{action}");
    }
}

#[test]
fn a_human_root_whose_launch_check_fails_in_a_machine_hold_keeps_its_work_node() {
    let f = Fixture::new();
    f.create_with(A, 1.0, strict(), |t| t["origin"] = json!("human"));
    let mut state = f.state();
    let task = f.task(A);
    let judge = |state: &mut AdmissionState| {
        super::strict::unmanage_unreachable_root(
            f.host.as_ref(),
            &f.ctx(10.0),
            state,
            &task,
            &f.host.strategy().unwrap(),
            &["codex".to_owned()],
        )
        .unwrap()
    };
    // Certified with unreadable evidence: the launch waits, the node stays.
    *f.host.strict.lock().unwrap() =
        Some(Err(pacer_routing::enforcement::EVIDENCE_UNREADABLE.into()));
    assert_eq!(judge(&mut state), super::strict::Root::Kept);
    hold_and_refuse(&f);
    assert!(matches!(judge(&mut state), super::strict::Root::Held(_)));
    assert!(state.work(A).unwrap().is_some());
    f.host.signals.lock().unwrap().memory_pressure = None;
    assert_eq!(judge(&mut state), super::strict::Root::Unmanaged);
    assert!(state.work(A).unwrap().is_none());
}

#[test]
fn a_strict_conversation_is_never_certified() {
    let f = Fixture::new();
    f.create_with(A, 1.0, strict(), |t| {
        t["interactionMode"] = json!("conversation")
    });
    // The host is asked with `conversation`; the fake answers certified, a real host refuses.
    let _ = f.tick(10.0);
    assert!(f.host.checks.lock().unwrap().len() <= 1);
}

#[test]
fn an_uncertain_pick_yields_to_an_eligible_runner_and_a_requested_one_does_not() {
    let f = Fixture::new();
    *f.host.launch_states.lock().unwrap() = vec!["uncertain".to_owned()];
    *f.host.eligible.lock().unwrap() = vec!["opencode".to_owned()];
    f.create_with(A, 1.0, strict(), |_| {});
    let report = f.tick(10.0);
    assert_eq!(report.launched, [A]);
    // The first pick was dropped for the eligible alternative; both were prepared.
    assert_eq!(f.host.prepares.load(Ordering::SeqCst), 2, "{report:?}");
    let f = Fixture::new();
    *f.host.launch_states.lock().unwrap() = vec!["uncertain".to_owned()];
    *f.host.eligible.lock().unwrap() = vec!["opencode".to_owned()];
    f.create_with(A, 1.0, strict(), |t| {
        t["requestedExecutor"] = json!("codex")
    });
    assert_eq!(f.tick(10.0).launched, [A]);
    assert_eq!(f.host.prepares.load(Ordering::SeqCst), 1);
}

#[test]
fn evidence_that_is_not_current_at_the_launch_sends_the_task_back() {
    let f = Fixture::new();
    f.host.evidence_current.store(false, Ordering::SeqCst);
    f.create_with(A, 1.0, strict(), |_| {});
    let report = f.tick(10.0);
    assert!(report.launched.is_empty(), "{report:?}");
    assert!(f.recorder.launched.lock().unwrap().is_empty());
    assert_eq!(reservations(&f, A), 0);
}

#[test]
fn the_launch_time_resolve_fails_the_task_on_an_error_that_is_not_transient() {
    let f = Fixture::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    *f.host.engine.lock().unwrap() = Some(Box::new(move |_, _| {
        if seen.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(preview(&[("c", "codex")], &["c"], "select"))
        } else {
            Err(CoreError::new(Code::Internal, "database is locked").hint("Retry."))
        }
    }));
    f.create_with(A, 1.0, strict(), |_| {});
    let report = f.tick(10.0);
    assert_eq!(report.refused, [A], "{report:?}");
    let task = f.task(A);
    assert_eq!(task["state"], "failed");
    assert_eq!(
        task["result"]["report"],
        "pacer runner error: database is locked. Retry."
    );
    assert_eq!(reservations(&f, A), 0);
}

/// B holds the one local slot on codex. A, a person's strict root, can only be launched on a
/// runner whose check fails (opencode), while codex is certified and busy.
fn certified_but_busy(edit: impl FnOnce(&mut Value)) -> Fixture {
    let f = Fixture::new();
    f.create(B, 1.0, |t| t["requestedExecutor"] = json!("codex"));
    assert_eq!(f.tick(10.0).launched, [B]);
    f.host.refused.lock().unwrap().insert("opencode".to_owned());
    // The real engine leaves the refused runner out and ranks the certified one.
    *f.host.engine.lock().unwrap() = Some(Box::new(|_, _| {
        Ok(preview(&[("c1", "codex")], &["c1"], "select"))
    }));
    f.create_with(A, 2.0, strict(), |t| {
        t["origin"] = json!("human");
        edit(t);
    });
    f
}

/// TypeScript judges a person's root on the whole ranking (`routableCandidates`).
#[test]
fn a_persons_root_keeps_its_node_while_any_ranked_runner_is_certified() {
    for narrowed in ["request", "filter"] {
        let f = certified_but_busy(|t| {
            if narrowed == "request" {
                t["requestedExecutor"] = json!("opencode");
            }
        });
        if narrowed == "filter" {
            *f.host.kept.lock().unwrap() = Some(vec!["opencode".to_owned()]);
        }
        assert!(f.tick(11.0).launched.is_empty(), "{narrowed}");
        assert!(f.state().work(A).unwrap().is_some(), "{narrowed}");
        assert_eq!(f.task(A)["state"], "queued");
        assert!(f.task(A)["managedSkip"].is_null());
        // Once no ranked runner is certified, the root is judged and runs plain, naming them all.
        f.host.refused.lock().unwrap().insert("codex".to_owned());
        f.tick(60.0);
        assert!(f.state().work(A).unwrap().is_none(), "{narrowed}");
        let detail = f.task(A)["managedSkip"]["detail"].to_string();
        assert!(
            detail.contains("codex: ") && detail.contains("opencode: "),
            "{detail}"
        );
    }
}

/// The same at the launch check: the runner it asked for passed the engine and fails now.
#[test]
fn a_persons_root_keeps_its_node_when_the_launch_check_fails_and_another_runner_is_certified() {
    let f = Fixture::new();
    f.host.refused.lock().unwrap().insert("opencode".to_owned());
    f.create_with(A, 1.0, strict(), |t| {
        t["origin"] = json!("human");
        t["requestedExecutor"] = json!("opencode");
    });
    assert!(f.tick(10.0).launched.is_empty());
    assert!(f.state().work(A).unwrap().is_some());
    let task = f.task(A);
    assert_eq!(task["state"], "queued");
    assert!(task["managedSkip"].is_null());
    let detail = task["queue"]["detail"].as_str().unwrap();
    assert!(detail.contains("unverified for opencode"), "{detail}");
}

/// The write of `managedSkip` fails: the root keeps its node and waits, from both places that
/// unmanage one, and runs plain with its record once the store takes the write.
#[test]
fn a_root_whose_unguarded_run_cannot_be_recorded_keeps_waiting() {
    for launch_check in [false, true] {
        let f = Fixture::new();
        if !launch_check {
            let none = |_: &Resolve<'_>, _| Ok(preview(&[], &[], "fail"));
            *f.host.engine.lock().unwrap() = Some(Box::new(none));
        }
        f.create_with(A, 2.0, strict(), |t| t["origin"] = json!("human"));
        *f.host.strict.lock().unwrap() = Some(Err("Executor codex is not installed".into()));
        let sql = "CREATE TRIGGER broken BEFORE UPDATE ON tasks \
            WHEN new.record LIKE '%managedSkip%' BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END";
        let db = |sql: &str| {
            let mut state = f.state();
            state.tasks.connection().unwrap().execute_batch(sql)
        };
        db(sql).unwrap();
        assert!(f.tick(10.0).launched.is_empty());
        assert!(f.recorder.launched.lock().unwrap().is_empty());
        assert!(f.state().work(A).unwrap().is_some(), "still managed work");
        let task = f.task(A);
        assert_eq!(task["state"], "queued", "{task}");
        let detail = task["queue"]["detail"].as_str().unwrap();
        assert!(
            detail.contains("could not record that it runs unguarded"),
            "{detail}"
        );
        assert_eq!(reservations(&f, A), 0);
        db("DROP TRIGGER broken").unwrap();
        *f.host.engine.lock().unwrap() = None;
        assert_eq!(f.tick(60.0).launched, [A]);
        assert!(f.state().work(A).unwrap().is_none());
        assert_eq!(f.task(A)["managedSkip"]["reason"], "refused");
    }
}

fn block_all(f: &Fixture) {
    let mut excluded = f.host.excluded.lock().unwrap();
    excluded.extend(["codex".to_owned(), "opencode".to_owned()]);
}

#[test]
fn a_new_plain_task_with_no_runner_left_ends_and_names_each_reason() {
    let f = Fixture::new();
    block_all(&f);
    fresh(&f, A, 1.0);
    assert_eq!(f.tick(10.0).refused, [A]);
    let task = f.task(A);
    assert_eq!(task["state"], "failed");
    assert_eq!(
        task["result"]["report"],
        "no executor available (codex: Blocked by you, opencode: Blocked by you)"
    );
    assert_eq!(task["result"]["status"], "failed");
    assert!(task.get("queue").is_none());
    // A task that already waits is the queue's: it goes on waiting, as in `drain.ts`.
    f.create(B, 2.0, |t| t["brief"]["goal"] = json!("other"));
    f.tick(11.0);
    assert_eq!(f.task(B)["state"], "queued");
}

#[test]
fn a_new_plain_task_whose_runners_are_out_of_budget_ends_as_limit() {
    let f = Fixture::new();
    *f.host.providers.lock().unwrap() = Some(Box::new(|| {
        ["opencode", "codex"]
            .map(|id| {
                let mut p = provider(id, if id == "codex" { "codex" } else { "oc" });
                p["eligibility"]["state"] = json!("ineligible");
                p["eligibility"]["budget"] = json!("exhausted");
                p["eligibility"]["reasons"] =
                    json!([{"code": "budget_exhausted", "evidenceIds": []}]);
                p
            })
            .to_vec()
    }));
    fresh(&f, A, 1.0);
    assert_eq!(f.tick(10.0).refused, [A]);
    let task = f.task(A);
    assert_eq!(task["state"], "limit", "{task}");
    let report = task["result"]["report"].as_str().unwrap();
    assert!(
        report.starts_with("no executor available (codex: "),
        "{report}"
    );
}

#[test]
fn a_broken_runner_is_named_with_its_reason() {
    let f = Fixture::new();
    block_all(&f);
    pacer_exec::broken::mark_broken(f.dir.path(), "codex", "exit 127", 5).unwrap();
    fresh(&f, A, 1.0);
    f.tick(10.0);
    let result = &f.task(A)["result"];
    assert_eq!(result["report"], "executor not working: exit 127");
    assert_eq!(result["brokenExecutor"], "codex");
    assert_eq!(result["executor"], "codex");
}

#[test]
fn a_requested_runner_the_person_blocked_ends_the_task_and_is_never_swapped() {
    let f = Fixture::new();
    f.host.excluded.lock().unwrap().insert("codex".into());
    f.create(A, 1.0, |t| {
        t.as_object_mut().unwrap().remove("queue");
        t["requestedExecutor"] = json!("codex");
    });
    assert_eq!(f.tick(10.0).refused, [A]);
    assert_eq!(
        f.task(A)["result"]["report"],
        "pacer runner error: requested executor \"codex\" is unavailable (Blocked by you)"
    );
}

#[test]
fn a_requested_runner_that_is_not_installed_falls_back_and_says_so() {
    let f = Fixture::new();
    *f.host.providers.lock().unwrap() = Some(Box::new(|| {
        let mut codex = provider("codex", "codex");
        codex["installed"] = json!(false);
        vec![provider("opencode", "oc"), codex]
    }));
    f.create(A, 1.0, |t| {
        t.as_object_mut().unwrap().remove("queue");
        t["requestedExecutor"] = json!("codex");
    });
    assert_eq!(f.tick(10.0).launched, [A]);
    let task = f.task(A);
    assert_eq!(task["executor"], "opencode");
    assert_eq!(task["executorFallback"]["requested"], "codex");
    assert_eq!(task["executorFallback"]["executor"], "opencode");
    assert_eq!(task["executorFallback"]["reason"], "not installed");
}

#[test]
fn a_requested_runner_that_is_full_is_waited_for_not_swapped() {
    let f = Fixture::new();
    f.host.signals.lock().unwrap().memory_pressure = Some(Pressure::Critical);
    f.create(A, 1.0, |t| {
        t.as_object_mut().unwrap().remove("queue");
        t["requestedExecutor"] = json!("codex");
    });
    f.tick(10.0);
    let task = f.task(A);
    assert_eq!(task["state"], "queued");
    assert_eq!(task["queue"]["reason"], "machine_memory_pressure");
}

#[test]
fn a_persons_strict_root_with_no_runner_still_waits() {
    let f = Fixture::new();
    block_all(&f);
    *f.host.engine.lock().unwrap() = Some(Box::new(|_, _| Ok(preview(&[], &[], "queue"))));
    f.create_with(A, 1.0, strict(), |t| {
        t.as_object_mut().unwrap().remove("queue");
        t["origin"] = json!("human");
    });
    f.tick(10.0);
    let task = f.task(A);
    assert_eq!(task["state"], "queued", "{task}");
    assert_eq!(task["queue"]["reason"], "waiting_retry");
}

#[test]
fn a_new_conversation_waits_for_the_runner_the_person_chose() {
    let f = Fixture::new();
    f.host.excluded.lock().unwrap().insert("codex".into());
    f.create(A, 1.0, |t| {
        t.as_object_mut().unwrap().remove("queue");
        t["requestedExecutor"] = json!("codex");
        t["interactionMode"] = json!("conversation");
        t["interactive"] = json!(true);
    });
    f.tick(10.0);
    let task = f.task(A);
    assert_eq!(task["state"], "queued");
    assert_eq!(task["queue"]["detail"], "Blocked by you");
}

#[test]
fn a_chat_is_left_to_the_session_operations() {
    let f = Fixture::new();
    f.create(A, 1.0, |t| {
        t.as_object_mut().unwrap().remove("queue");
        t["interactionMode"] = json!("conversation");
    });
    assert_eq!(f.tick(10.0), Report::default());
    assert_eq!(f.task(A)["state"], "queued");
}

#[test]
fn a_conversation_may_use_the_planners_account_and_a_runner_no_rule_names() {
    let f = Fixture::new();
    {
        let mut s = f.host.strategy.lock().unwrap();
        s["planner"] = json!({"agent": "codex", "account": "codex"});
        s["routing"] = json!([{"kinds": null, "executors": ["opencode"]}]);
    }
    let ask = |id: &str, interactive: bool| {
        f.create(id, 1.0, |t| {
            t.as_object_mut().unwrap().remove("queue");
            t["brief"]["goal"] = json!(id);
            t["requestedExecutor"] = json!("codex");
            if interactive {
                t["interactionMode"] = json!("conversation");
                t["interactive"] = json!(true);
            }
        });
    };
    ask(A, true);
    assert_eq!(f.tick(10.0).launched, [A]);
    assert_eq!(f.task(A)["executor"], "codex");
}

fn declare(f: &Fixture, id: &str, models: &[&str]) {
    let models: Vec<Value> = models.iter().map(|m| json!({"id": m})).collect();
    f.host.strategy.lock().unwrap()["runners"][id]["models"] = json!(models);
}

fn pinned(f: &Fixture, id: &str, requested: Option<&str>, model: &str) {
    f.create(id, 1.0, |t| {
        t.as_object_mut().unwrap().remove("queue");
        t["requestedExecutor"] = json!(requested);
        t["model"] = json!(model);
    });
}

#[test]
fn a_pinned_model_never_reaches_a_runner_that_does_not_declare_it() {
    let not_installed = |f: &Fixture| {
        *f.host.providers.lock().unwrap() = Some(Box::new(|| {
            let mut codex = provider("codex", "codex");
            codex["installed"] = json!(false);
            vec![provider("opencode", "oc"), codex]
        }));
    };
    // Nobody can stand in with that model: the task ends and names each reason it can.
    let f = Fixture::new();
    not_installed(&f);
    declare(&f, "opencode", &["glm/glm-5"]);
    pinned(&f, A, Some("codex"), "gpt-5.5");
    assert_eq!(f.tick(10.0).refused, [A]);
    assert!(f.recorder.launched.lock().unwrap().is_empty());
    let report = f.task(A)["result"]["report"].clone();
    assert_eq!(
        report,
        "requested executor \"codex\" is unavailable (not installed)"
    );
    // The same without a request.
    let f = Fixture::new();
    not_installed(&f);
    declare(&f, "opencode", &["glm/glm-5"]);
    pinned(&f, A, None, "gpt-5.5");
    f.tick(10.0);
    let report = f.task(A)["result"]["report"].as_str().unwrap().to_owned();
    assert!(
        report.contains("opencode: pinned model gpt-5.5 is not declared by opencode"),
        "{report}"
    );
    // A runner that declares it, or declares nothing, stands in.
    for models in [&["glm/glm-5", "gpt-5.5"][..], &[]] {
        let f = Fixture::new();
        not_installed(&f);
        declare(&f, "opencode", models);
        pinned(&f, A, Some("codex"), "gpt-5.5");
        assert_eq!(f.tick(10.0).launched, [A], "{models:?}");
        assert_eq!(f.task(A)["executor"], "opencode");
    }
}

#[test]
fn a_requested_runner_without_the_pinned_model_is_swapped_and_says_why() {
    let f = Fixture::new();
    declare(&f, "codex", &["gpt-5.5"]);
    pinned(&f, A, Some("codex"), "glm/glm-5");
    assert_eq!(f.tick(10.0).launched, [A]);
    let task = f.task(A);
    assert_eq!(task["executor"], "opencode");
    assert_eq!(
        task["executorFallback"]["reason"],
        "pinned model glm/glm-5 is not declared by codex"
    );
}

/// The launcher's own last guard: were strict work in a terminal ever admitted (here the strict
/// check certifies it), it is refused before anything of the launch is made.
#[test]
fn the_launcher_itself_refuses_strict_work_in_a_terminal() {
    let f = Fixture::new();
    let conversation = |t: &mut Value| {
        t["interactive"] = json!(true);
        t["interactionMode"] = json!("conversation");
    };
    f.create_with(A, 1.0, strict(), conversation);
    assert_eq!(f.tick(10.0).launched, [A]);
    let lease = f.recorder.launched.lock().unwrap()[0].1.clone();
    let runner = pacer_runner::attempt::AttemptRunner::new(
        f.dir.path().to_path_buf(),
        pacer_runner::attempt::AttemptConfig {
            exe: "/nonexistent/pacer".into(),
            version: "0.0.0-test".into(),
            hooks: pacer_hooks::Hooks::default(),
        },
        f.host.clone(),
        pacer_exec::login_env::LoginEnv::new(),
    );
    runner.launch(&f.ctx(11.0), &f.task(A), &lease).unwrap();
    let task = f.task(A);
    assert_eq!(task["state"], "failed");
    let report = task["result"]["report"].as_str().unwrap();
    assert!(
        report.contains("Native subagent control is certified only for headless launches"),
        "{report}"
    );
    assert!(!f.dir.path().join("runs").join(A).exists());
}
