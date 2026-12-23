#![allow(clippy::unwrap_used)]
//! Native delegate admission against a real store and a fake host (D2-D6, D9, D10, D13).
use pacer_foundation::Ctx;
use pacer_lifecycle::{
    AdmissionError, AdmissionState,
    admit::{AdmitError, AdmitHost, DelegateRequest, admit},
    policy::{
        AdapterError, PolicyGate, PolicyHook, PolicyMode, PolicyPoint, PolicyReceipt,
        PolicySnapshot,
    },
};
use serde_json::{Value, json};
use std::{cell::Cell, sync::Arc, time::Instant};

struct Host {
    strategy: Value,
    projects: Value,
    paused: bool,
    gate: PolicyGate,
    unverified: bool,
    counter: Cell<u32>,
}

impl Host {
    fn new() -> Self {
        Self {
            strategy: json!({"providers": {"codex": {}, "claude": {}}, "planner": {"agent": "other", "account": "other"}, "accounts": {},
                "runners": {"codex": {"id": "codex", "agent": "codex", "account": "default", "host": null},
                            "claude": {"id": "claude", "agent": "claude", "account": "default", "host": null}}}),
            projects: json!({"version": 1, "projects": {}}),
            paused: false,
            gate: PolicyGate::default(),
            unverified: false,
            counter: Cell::new(0),
        }
    }
}

impl AdmitHost for Host {
    fn strategy(&self) -> Result<Value, AdmissionError> {
        Ok(self.strategy.clone())
    }
    fn projects(&self) -> Result<Value, AdmissionError> {
        Ok(self.projects.clone())
    }
    fn registered(&self, path: &str) -> Option<Value> {
        let mut repo = json!({"key": "github.com/acme/app", "path": path, "label": "repo"});
        if self.unverified {
            repo["identityUnverified"] = json!(true);
        }
        Some(repo)
    }
    fn exclusions(&self, _: &Value) -> Value {
        json!({})
    }
    fn paused(&self) -> bool {
        self.paused
    }
    fn policy(&self) -> PolicyGate {
        self.gate.clone()
    }
    fn new_task_id(&self, _: f64) -> String {
        self.counter.set(self.counter.get() + 1);
        format!("t-20261210-120000-{:04x}", self.counter.get())
    }
    fn machine_id(&self) -> Option<String> {
        None
    }
    fn default_title(&self, goal: &str) -> String {
        goal.chars().take(40).collect()
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    ctx: Ctx,
    repo: String,
    state: AdmissionState,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let ctx = Ctx::with(home.clone(), home.clone(), Default::default(), 1_000.0);
    let state = AdmissionState::open(&home).unwrap();
    Fixture {
        _dir: dir,
        ctx,
        repo: repo.display().to_string(),
        state,
    }
}

fn bind(f: &Fixture, params: Value) -> Value {
    let mut params = params;
    if params["repo"] == "$R" {
        params["repo"] = json!(f.repo);
    }
    params
}

fn run(
    f: &mut Fixture,
    host: &Host,
    params: Value,
) -> Result<pacer_lifecycle::admit::Admitted, AdmitError> {
    let params = bind(f, params);
    admit(
        &f.ctx,
        &mut f.state,
        host,
        DelegateRequest::new(params, f.repo.clone()),
    )
}

#[test]
fn creates_a_queued_task_and_warns_when_difficulty_is_missing() {
    let mut f = fixture();
    let host = Host::new();
    let out = run(&mut f, &host, json!({"goal": "write docs", "repo": "$R"})).unwrap();
    assert_eq!(out.task["state"], "queued");
    assert!(out.task.get("queue").is_none());
    assert_eq!(out.warnings[0]["code"], "difficulty_missing");
    assert_eq!(out.task["difficultySource"], "unspecified");
    let stored = f
        .state
        .read(out.task["id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(stored["brief"]["goal"], "write docs");
    let given = run(
        &mut f,
        &host,
        json!({"goal": "other", "repo": "$R", "difficulty": "simple"}),
    )
    .unwrap();
    assert!(given.warnings.is_empty());
}

#[test]
fn d2_d3_request_id_is_idempotent_for_the_same_brief_and_conflicts_otherwise() {
    let mut f = fixture();
    let host = Host::new();
    let p = bind(&f, json!({"goal": "one", "repo": "$R", "request_id": "r1"}));
    let first = run(&mut f, &host, p.clone()).unwrap();
    let second = run(&mut f, &host, p).unwrap();
    assert!(second.replay);
    assert_eq!(first.task["id"], second.task["id"]);
    let err = run(
        &mut f,
        &host,
        json!({"goal": "two", "repo": "$R", "request_id": "r1"}),
    )
    .unwrap_err();
    match err {
        AdmitError::Conflict { message, hint } => {
            assert_eq!(message, "request_id was already used for a different brief");
            assert_eq!(hint.as_deref(), Some("use a new request_id for a new task"));
        }
        other => panic!("{other:?}"),
    }
    // Outside the 600 s window the key is free again.
    f.ctx.now += 601.0;
    let third = run(
        &mut f,
        &host,
        json!({"goal": "two", "repo": "$R", "request_id": "r1"}),
    )
    .unwrap();
    assert!(!third.replay);
}

#[test]
fn d4_unknown_executor_lists_the_configured_ones_and_creates_nothing() {
    let mut f = fixture();
    let host = Host::new();
    let err = run(
        &mut f,
        &host,
        json!({"goal": "g", "repo": "$R", "executor": "nope"}),
    )
    .unwrap_err();
    let AdmitError::Invalid { message, .. } = err else {
        panic!("{err:?}")
    };
    assert!(
        message.contains("unknown executor \"nope\" (configured:"),
        "{message}"
    );
    assert!(message.contains("codex"), "{message}");
    assert!(
        f.state
            .tasks
            .list_active_and_recent(f64::MAX)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn d5_d6_duplicate_brief_conflicts_unless_forced_or_stopping() {
    let mut f = fixture();
    let host = Host::new();
    let p = bind(&f, json!({"goal": "same brief", "repo": "$R"}));
    let first = run(&mut f, &host, p.clone()).unwrap();
    let err = run(&mut f, &host, p.clone()).unwrap_err();
    let AdmitError::Conflict { message, .. } = err else {
        panic!("{err:?}")
    };
    assert!(
        message.starts_with("same brief is already active in "),
        "{message}"
    );
    assert_eq!(
        f.state
            .tasks
            .list_active_and_recent(f64::MAX)
            .unwrap()
            .len(),
        1
    );
    let forced = admit(&f.ctx, &mut f.state, &host, {
        let mut r = DelegateRequest::new(p.clone(), f.repo.clone());
        r.force = true;
        r
    })
    .unwrap();
    assert_ne!(forced.task["id"], first.task["id"]);
    // D6: with every live copy stopping, the same brief is accepted.
    let id = first.task["id"].as_str().unwrap().to_owned();
    let other = forced.task["id"].as_str().unwrap().to_owned();
    for id in [id, other] {
        f.state
            .tasks
            .update_current(&id, 1_000.0, |t| {
                t["stopPending"] = json!({"at": 1_000.0});
                Ok(())
            })
            .unwrap();
    }
    run(&mut f, &host, p).unwrap();
}

#[test]
fn d8_paused_queues_with_a_reason_and_a_position() {
    let mut f = fixture();
    let mut host = Host::new();
    host.paused = true;
    let a = run(&mut f, &host, json!({"goal": "a", "repo": "$R"})).unwrap();
    let b = run(&mut f, &host, json!({"goal": "b", "repo": "$R"})).unwrap();
    assert_eq!(a.task["queue"]["reason"], "paused");
    assert_eq!(a.task["queue"]["position"], 1);
    assert_eq!(b.task["queue"]["position"], 2);
}

#[test]
fn d9_strict_policy_with_an_unverified_repo_is_invalid_input() {
    let mut f = fixture();
    let mut host = Host::new();
    host.projects = json!({"version": 1, "projects": {"github.com/acme/app": {"executors": ["codex#default@local"], "rev": 1}}});
    host.unverified = true;
    let err = run(&mut f, &host, json!({"goal": "g", "repo": "$R"})).unwrap_err();
    let AdmitError::Invalid { message, .. } = err else {
        panic!("{err:?}")
    };
    assert!(
        message.starts_with("Cannot establish repository identity"),
        "{message}"
    );
}

#[test]
fn d10_policy_forbidding_the_executor_is_not_allowed() {
    let mut f = fixture();
    let mut host = Host::new();
    host.projects = json!({"version": 1, "projects": {"github.com/acme/app": {"executors": ["codex#default@local"], "rev": 1}}});
    let err = run(
        &mut f,
        &host,
        json!({"goal": "g", "repo": "$R", "executor": "claude"}),
    )
    .unwrap_err();
    let AdmitError::NotAllowed { message, .. } = err else {
        panic!("{err:?}")
    };
    assert_eq!(
        message,
        "claude is forbidden by project policy for github.com/acme/app"
    );
    run(
        &mut f,
        &host,
        json!({"goal": "g", "repo": "$R", "executor": "codex"}),
    )
    .unwrap();
}

struct Veto;
impl PolicyHook for Veto {
    fn id(&self) -> &str {
        "vetoer"
    }
    fn mode(&self) -> PolicyMode {
        PolicyMode::Closed
    }
    fn decide(&self, _: PolicyPoint, _: &Value, _: Instant) -> Result<PolicyReceipt, AdapterError> {
        Err(AdapterError::Veto("no work today".into()))
    }
}

#[test]
fn d13_closed_mode_with_an_installed_policy_is_unavailable_and_open_mode_warns() {
    let mut f = fixture();
    let mut host = Host::new();
    host.gate = PolicyGate::new(
        PolicySnapshot {
            mode: Some(PolicyMode::Closed),
            installed: vec!["guard".into()],
            unavailable: vec![],
        },
        vec![],
    );
    let err = run(&mut f, &host, json!({"goal": "g", "repo": "$R"})).unwrap_err();
    assert_eq!(
        err,
        AdmitError::Unavailable("policy plugin unavailable in this build".into())
    );
    assert!(
        f.state
            .tasks
            .list_active_and_recent(f64::MAX)
            .unwrap()
            .is_empty()
    );
    host.gate.snapshot.mode = Some(PolicyMode::Open);
    let out = run(&mut f, &host, json!({"goal": "g", "repo": "$R"})).unwrap();
    assert_eq!(out.policy_warnings.len(), 1);
    // An explicit veto beats everything and names the plugin.
    host.gate = PolicyGate::new(
        PolicySnapshot {
            mode: Some(PolicyMode::Open),
            installed: vec!["vetoer".into()],
            unavailable: vec![],
        },
        vec![Arc::new(Veto)],
    );
    let err = run(&mut f, &host, json!({"goal": "h", "repo": "$R"})).unwrap_err();
    let AdmitError::NotAllowed { message, hint } = err else {
        panic!("{err:?}")
    };
    assert_eq!(message, "no work today");
    assert_eq!(hint.as_deref(), Some("plugin vetoer"));
}

struct Down;
impl PolicyHook for Down {
    fn id(&self) -> &str {
        "down"
    }
    fn mode(&self) -> PolicyMode {
        PolicyMode::Closed
    }
    fn decide(&self, _: PolicyPoint, _: &Value, _: Instant) -> Result<PolicyReceipt, AdapterError> {
        Err(AdapterError::Unavailable("it did not start".into()))
    }
}

#[test]
fn s2_13_a_hook_that_cannot_be_reached_is_unavailable_in_closed_mode_and_a_warning_in_open() {
    let mut f = fixture();
    let mut host = Host::new();
    let gate = |mode| {
        PolicyGate::new(
            PolicySnapshot {
                mode: Some(mode),
                installed: vec!["down".into()],
                unavailable: vec![],
            },
            vec![Arc::new(Down)],
        )
    };
    host.gate = gate(PolicyMode::Closed);
    let err = run(&mut f, &host, json!({"goal": "g", "repo": "$R"})).unwrap_err();
    assert_eq!(
        err,
        AdmitError::Unavailable("policy plugin down is unavailable (it did not start)".into())
    );
    assert!(
        f.state
            .tasks
            .list_active_and_recent(f64::MAX)
            .unwrap()
            .is_empty()
    );
    // The closed hook decides even when the snapshot says open: nothing allows by default.
    host.gate = gate(PolicyMode::Open);
    assert!(run(&mut f, &host, json!({"goal": "g", "repo": "$R"})).is_err());
}

#[test]
fn a_repo_that_changes_during_admission_conflicts() {
    let mut f = fixture();
    let mut host = Host::new();
    struct Swap(String);
    impl PolicyHook for Swap {
        fn id(&self) -> &str {
            "swap"
        }
        fn mode(&self) -> PolicyMode {
            PolicyMode::Open
        }
        fn decide(
            &self,
            _: PolicyPoint,
            i: &Value,
            _: Instant,
        ) -> Result<PolicyReceipt, AdapterError> {
            // The old directory keeps its inode alive, so the new one cannot reuse it.
            std::fs::rename(&self.0, format!("{}.old", self.0)).unwrap();
            std::fs::create_dir(&self.0).unwrap();
            Ok(PolicyReceipt { input: i.clone() })
        }
    }
    host.gate = PolicyGate::new(
        PolicySnapshot {
            mode: Some(PolicyMode::Open),
            installed: vec!["swap".into()],
            unavailable: vec![],
        },
        vec![Arc::new(Swap(f.repo.clone()))],
    );
    let err = run(&mut f, &host, json!({"goal": "g", "repo": "$R"})).unwrap_err();
    let AdmitError::Conflict { message, .. } = &err else {
        panic!("{err:?}")
    };
    assert!(message.contains("Repository changed"), "{message}");
    assert!(
        f.state
            .tasks
            .list_active_and_recent(f64::MAX)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_before_create_refusal_under_the_lock_creates_nothing_and_keeps_its_class() {
    let mut f = fixture();
    let host = Host::new();
    let params = bind(&f, json!({"goal": "write docs", "repo": "$R"}));
    let mut request = DelegateRequest::new(params, f.repo.clone());
    request.before_create = Some(Box::new(|_| {
        Err(AdmissionError(
            "Child cannot make progress with the available executor slots and model policy; increase capacity or use another executor".into(),
        ))
    }));
    let error = admit(&f.ctx, &mut f.state, &host, request).unwrap_err();
    assert!(
        matches!(&error, AdmitError::NotAllowed { message, .. } if message.starts_with("Child cannot make progress")),
        "{error:?}"
    );
    assert!(
        f.state
            .tasks
            .list_active_and_recent(f64::MAX)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_persons_retry_is_refused_when_the_work_node_of_the_retried_task_cannot_be_read() {
    let mut f = fixture();
    let host = Host::new();
    let first = run(&mut f, &host, json!({"goal": "one", "repo": "$R"})).unwrap();
    let mut of = first.task.clone();
    of["id"] = json!("t-20261210-120000-aaaa");
    of["brief"]["goal"] = json!("two");
    let strict = json!({"delegationEnforcement": "strict"});
    f.state.create(&of, Some(&strict), None, 1.0).unwrap();
    let retry = |f: &mut Fixture, goal: &str| {
        let params = bind(f, json!({"goal": goal, "repo": "$R"}));
        let mut request = DelegateRequest::new(params, f.repo.clone());
        request.origin = Some("human".into());
        request.retry_of = Some("t-20261210-120000-aaaa".into());
        admit(&f.ctx, &mut f.state, &host, request)
    };
    // Readable: judged, and this host can judge no runner, so the record says it is plain.
    let plain = retry(&mut f, "three").unwrap();
    assert_eq!(plain.task["managedSkip"]["reason"], "unavailable");
    // Unreadable: refused, not run as plain work without a word.
    let db = f.state.tasks.connection().unwrap();
    db.execute("UPDATE work_nodes SET options='not json'", [])
        .unwrap();
    assert!(retry(&mut f, "four").is_err());
}

/// Each kind of `dispatch` block, parsed as the service parses it, and whether it makes a plain
/// delegate managed work (`managedDispatchConfigured`).
const DISPATCH_BLOCKS: [(&str, bool); 20] = [
    ("", false),
    ("dispatch: {}", false),
    ("dispatch: {tierTargets: {}}", false),
    (
        "dispatch: {tierTargets: {simple: small, standard: medium, complex: frontier}}",
        false,
    ),
    ("dispatch: {tierTargets: {simple: medium}}", false),
    (
        "dispatch: {engine: ladder, engineFallback: queue, timeoutMs: 1000, onNoMatch: queue, reservePct: 0, comfortablePct: 20.0}",
        false,
    ),
    (
        "dispatch: {learning: {enabled: false, minSamples: 20, maxAgeDays: 90}, discovery: {enabled: false, runners: [], models: []}}",
        false,
    ),
    ("dispatch: {learning: {}, discovery: {}}", false),
    (
        "dispatch: {steps: [{id: capable-with-headroom}, {id: usable-fallback, capacity: usable}]}",
        false,
    ),
    ("dispatch: {engine: 'plugin:abc'}", true),
    ("dispatch: {engineFallback: ladder}", true),
    ("dispatch: {timeoutMs: 999}", true),
    ("dispatch: {learning: {enabled: true}}", true),
    ("dispatch: {discovery: {runners: [codex]}}", true),
    ("dispatch: {reservePct: 5}", true),
    ("dispatch: {comfortablePct: 30}", true),
    ("dispatch: {onNoMatch: fail}", true),
    ("dispatch: {steps: [{id: only}]}", true),
    (
        "dispatch: {steps: [{id: usable-fallback, capacity: usable}, {id: capable-with-headroom}]}",
        true,
    ),
    (
        "dispatch: {tierTargets: {simple: medium}, reservePct: 5}",
        true,
    ),
];

fn dispatch_block(yaml: &str) -> Value {
    let text = format!(
        "planner: codex\naccounts:\n  codex: {{kind: codex, usage: unmetered, usage_source: unmetered}}\nrunners:\n  codex: {{}}\nrouting:\n  - default: [codex]\n{yaml}\n"
    );
    let path = std::path::Path::new("strategy.yaml");
    pacer_config::strategy::parse_strategy(&text, path, "default").unwrap()["dispatch"].clone()
}

fn admitted_node(yaml: &str, origin: &str, params: Value) -> (Value, Option<Value>) {
    let mut f = fixture();
    let mut host = Host::new();
    host.strategy["dispatch"] = dispatch_block(yaml);
    let mut request = DelegateRequest::new(bind(&f, params), f.repo.clone());
    request.origin = Some(origin.into());
    let task = admit(&f.ctx, &mut f.state, &host, request).unwrap().task;
    let work = f.state.work(task["id"].as_str().unwrap()).unwrap();
    (task, work.map(|w| w["options"].clone()))
}

#[test]
fn only_a_dispatch_block_that_configures_dispatch_makes_a_plain_delegate_managed() {
    for (yaml, configured) in DISPATCH_BLOCKS {
        for origin in ["human", "external:local", "claude-code:abc123"] {
            let brief =
                json!({"goal": "one", "repo": "$R", "difficulty": "complex", "model": "m1"});
            let (task, options) = admitted_node(yaml, origin, brief);
            let at = format!("{yaml} {origin}");
            assert_eq!(options.is_some(), configured, "{at}");
            // Not configured: a person's task is judged as user-started work, and this host can
            // certify no runner, so its record says it is plain. Nobody else's is judged.
            let judged = !configured && origin == "human";
            assert_eq!(task["managedSkip"].is_object(), judged, "{at}");
            if let Some(options) = options {
                assert_eq!(options["delegationEnforcement"], "strict", "{at}");
                assert_eq!(options["allowDelegation"], false, "{at}");
                assert_eq!(options["difficulty"], "complex", "{at}");
                assert_eq!(options["model"], "m1", "{at}");
            }
        }
    }
    // Neither given: the defaults of the work options.
    let brief = json!({"goal": "one", "repo": "$R"});
    let (_, options) = admitted_node("dispatch: {reservePct: 5}", "external:local", brief);
    let options = options.unwrap();
    assert_eq!(options["difficulty"], "standard");
    assert!(options.get("model").is_none_or(Value::is_null));
}

#[test]
fn a_child_is_registered_under_its_parent_whatever_the_strategy_configures() {
    for yaml in ["", "dispatch: {tierTargets: {simple: medium}}"] {
        let mut f = fixture();
        let mut host = Host::new();
        host.strategy["dispatch"] = dispatch_block(yaml);
        let brief = json!({"goal": "root", "repo": "$R", "dispatch": {"allowDelegation": true}});
        let root = run(&mut f, &host, brief).unwrap().task;
        let root = root["id"].as_str().unwrap().to_owned();
        let running = |t: &mut Value| {
            t["state"] = json!("running");
            Ok(())
        };
        f.state.tasks.update_current(&root, 1.0, running).unwrap();
        let brief = json!({"goal": "child", "repo": "$R", "difficulty": "simple"});
        let mut request = DelegateRequest::new(bind(&f, brief), f.repo.clone());
        request.work_parent = Some(root.clone());
        let child = admit(&f.ctx, &mut f.state, &host, request).unwrap().task;
        let node = f.state.work(child["id"].as_str().unwrap()).unwrap();
        let node = node.unwrap();
        assert_eq!(node["parentId"], root.as_str(), "{yaml}");
        assert_eq!(node["options"]["difficulty"], "simple", "{yaml}");
    }
}

#[test]
fn an_interactive_delegate_is_a_conversation_and_a_child_never_is() {
    let mut f = fixture();
    let host = Host::new();
    let ask = json!({"goal": "sit", "repo": "$R", "interactive": true});
    let task = run(&mut f, &host, ask.clone()).unwrap().task;
    assert_eq!(task["state"], "queued");
    assert_eq!(task["interactive"], true);
    assert_eq!(task["interactionMode"], "conversation");
    assert_eq!(task["conversation"], json!({"activity": "starting"}));
    let plain = json!({"goal": "alone", "repo": "$R", "interactive": false});
    let plain = run(&mut f, &host, plain).unwrap().task;
    assert_eq!(plain["interactive"], false);
    assert!(plain.get("interactionMode").is_none());
    // A person's own terminal is not strict work (`userStartedWork`).
    let mine = json!({"goal": "mine", "repo": "$R", "interactive": true});
    let mut request = DelegateRequest::new(bind(&f, mine), f.repo.clone());
    request.origin = Some("human".into());
    let mine = admit(&f.ctx, &mut f.state, &host, request).unwrap().task;
    assert!(mine.get("managedSkip").is_none());
    assert!(
        f.state
            .work(mine["id"].as_str().unwrap())
            .unwrap()
            .is_none()
    );
    // Work under a grant runs headless, whatever its request says.
    let root = json!({"goal": "root", "repo": "$R", "dispatch": {"allowDelegation": true}});
    let root = run(&mut f, &host, root).unwrap().task;
    let mut request = DelegateRequest::new(bind(&f, ask), f.repo.clone());
    request.work_parent = root["id"].as_str().map(str::to_owned);
    let refused = admit(&f.ctx, &mut f.state, &host, request).unwrap_err();
    assert!(
        matches!(refused, AdmitError::NotAllowed { .. }),
        "{refused:?}"
    );
    assert_eq!(
        f.state
            .tasks
            .list(&pacer_store::TaskFilter::default())
            .unwrap()
            .len(),
        4
    );
}
