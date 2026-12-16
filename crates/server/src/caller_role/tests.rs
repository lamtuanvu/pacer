#![allow(clippy::unwrap_used)]
use super::*;
use pacer_hooks::{GrantDecision, NoopGrant};
use serde_json::json;
use std::{cell::RefCell, collections::HashMap};

#[derive(Default)]
struct Fake {
    executor: bool,
    bearers: HashMap<String, Bearer>,
    scope: Vec<String>,
    participant: bool,
    asked: RefCell<Vec<String>>,
    steps: HashMap<String, StepRef>,
}

impl Ports for Fake {
    fn executor_session(&self) -> bool {
        self.executor
    }
    fn bearer(&self, token: &str) -> Option<Bearer> {
        self.bearers.get(token).cloned()
    }
    fn in_scope(&self, _: &str, id: &str, review: bool) -> bool {
        self.asked.borrow_mut().push(id.to_owned());
        let _ = review;
        self.scope.iter().any(|s| s == id)
    }
    fn run_participant(&self) -> bool {
        self.participant
    }
    fn step_of(&self, id: &str) -> Option<StepRef> {
        self.steps.get(id).cloned()
    }
}

fn token(prefix: &str) -> String {
    format!("{prefix}{}", "0123456789abcdef".repeat(4))
}

fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect()
}

fn check(
    fake: &Fake,
    env: &HashMap<String, String>,
    op: &str,
    params: Value,
) -> Result<(), CoreError> {
    Caller {
        env,
        ports: fake,
        grants: &NoopGrant,
    }
    .check(op, &params)
}

fn refused(result: Result<(), CoreError>) -> String {
    let error = result.unwrap_err();
    assert_eq!(error.code, Code::NotAllowed, "{}", error.message);
    error.message
}

#[test]
fn executor_role_cannot_delegate_onward_by_role_or_by_cwd() {
    for fake in [
        Fake::default(),
        Fake {
            executor: true,
            ..Fake::default()
        },
    ] {
        let e = if fake.executor {
            env(&[])
        } else {
            env(&[("PACER_ROLE", "executor")])
        };
        for op in LAUNCH_OPS {
            assert_eq!(
                refused(check(&fake, &e, op, json!({}))),
                EXECUTOR_DELEGATE_ERROR,
                "{op}"
            );
        }
        check(&fake, &e, "task.get", json!({})).unwrap();
    }
    // Not an executor: nothing is refused.
    check(&Fake::default(), &env(&[]), "task.delegate", json!({})).unwrap();
}

/// `task.clean` and `task.prune` delete worktrees and archives: for the person, never an executor
/// session (by role or by working directory), as in the TypeScript caller policy.
#[test]
fn executor_sessions_cannot_clean_or_prune_tasks() {
    for fake in [
        Fake::default(),
        Fake {
            executor: true,
            ..Fake::default()
        },
    ] {
        let e = if fake.executor {
            env(&[])
        } else {
            env(&[("PACER_ROLE", "executor")])
        };
        for op in ["task.clean", "task.prune"] {
            let message = refused(check(&fake, &e, op, json!({"dry_run": true})));
            assert!(
                message.contains("cleaning or pruning tasks"),
                "{op}: {message}"
            );
        }
    }
    for op in ["task.clean", "task.prune"] {
        check(&Fake::default(), &env(&[]), op, json!({"dry_run": true})).unwrap();
    }
}

#[test]
fn executor_review_is_limited_and_ask_is_its_own_task() {
    let fake = Fake {
        executor: true,
        ..Fake::default()
    };
    let e = env(&[("PACER_TASK_ID", "t-20261210-120000-aaaa")]);
    assert_eq!(
        refused(check(
            &fake,
            &e,
            "task.review",
            json!({"id": "x", "verdict": "accept"})
        )),
        TASK_REVIEW_REFUSAL
    );
    assert_eq!(
        refused(check(
            &fake,
            &e,
            "task.review",
            json!({"id": "x", "verdict": "send_back"})
        )),
        TASK_REVIEW_VARIANTS_REFUSAL
    );
    check(
        &fake,
        &e,
        "task.ask",
        json!({"id": "t-20261210-120000-aaaa"}),
    )
    .unwrap();
    assert_eq!(
        refused(check(&fake, &e, "task.ask", json!({"id": "t-other"}))),
        "pacer ask works only inside a delegated task"
    );
    assert!(
        refused(check(&fake, &e, "dispatch.explain", json!({}))).contains("route explanations")
    );
    assert!(
        refused(check(&fake, &e, "config.set", json!({"key": "planner"})))
            .contains("changing the planner")
    );
    check(
        &fake,
        &e,
        "config.set",
        json!({"key": "execution.auto_clean"}),
    )
    .unwrap();
}

#[test]
fn fix21_dispatch_submit_and_retry_need_a_grant_over_the_api() {
    let fake = Fake {
        executor: true,
        ..Fake::default()
    };
    for op in ["dispatch.submit", "dispatch.retry"] {
        assert_eq!(
            refused(check(&fake, &env(&[]), op, json!({}))),
            GRANT_REQUIRED,
            "{op}"
        );
    }
    // A planner session is unaffected.
    check(&Fake::default(), &env(&[]), "dispatch.submit", json!({})).unwrap();
}

#[test]
fn work_grant_review_needs_a_strict_descendant_in_scope() {
    let t = token("pwg_");
    let mut fake = Fake {
        executor: true,
        scope: vec!["t-child".into()],
        ..Fake::default()
    };
    fake.bearers.insert(
        t.clone(),
        Bearer {
            kind: BearerKind::Work,
            task_id: "t-parent".into(),
            scope_id: String::new(),
        },
    );
    let e = env(&[("PACER_WORK_GRANT", &t), ("PACER_ROLE", "executor")]);
    check(
        &fake,
        &e,
        "task.review",
        json!({"id": "t-child", "verdict": "accept"}),
    )
    .unwrap();
    assert_eq!(
        refused(check(
            &fake,
            &e,
            "task.review",
            json!({"id": "t-parent", "verdict": "accept"})
        )),
        TASK_REVIEW_REFUSAL
    );
    assert_eq!(
        refused(check(
            &fake,
            &e,
            "task.review",
            json!({"id": "t-child", "verdict": "retry"})
        )),
        TASK_REVIEW_VARIANTS_REFUSAL
    );
    assert_eq!(
        refused(check(&fake, &e, "dispatch.submit", json!({}))),
        "Operation is not allowed by this work grant"
    );
    // API-5: the manual cleanup sweep is for a person, never for a work grant.
    assert_eq!(
        refused(check(&fake, &e, "task.clean", json!({"force": true}))),
        "Operation is not allowed by this work grant"
    );
    assert_eq!(
        refused(check(
            &fake,
            &e,
            "dispatch.retry",
            json!({"id": "t-elsewhere"})
        )),
        "Operation is outside the delegated subtree"
    );
    check(&fake, &e, "dispatch.child", json!({})).unwrap();
    // A task id in the env that disagrees with the grant is refused.
    let e = env(&[("PACER_WORK_GRANT", &t), ("PACER_TASK_ID", "t-other")]);
    assert_eq!(
        refused(check(&fake, &e, "task.get", json!({"id": "t-child"}))),
        "Credential does not match the task identity"
    );
}

#[test]
fn unknown_or_expired_bearers_are_refused_and_never_fall_through() {
    let fake = Fake {
        executor: true,
        ..Fake::default()
    };
    for (var, text) in [
        ("PACER_WORK_GRANT", "Expired or revoked work grant"),
        ("PACER_RUN_GRANT", "Expired or revoked run grant"),
    ] {
        let e = env(&[(
            var,
            &token(if var == "PACER_WORK_GRANT" {
                "pwg_"
            } else {
                "prg_"
            }),
        )]);
        assert_eq!(refused(check(&fake, &e, "run.get", json!({}))), text);
    }
    let e = env(&[("PACER_ASSISTANT_GRANT", "garbage")]);
    assert_eq!(
        refused(check(&fake, &e, "assistant.tool", json!({"turnId": "x"}))),
        "Invalid assistant grant"
    );
}

#[test]
fn assistant_grant_runs_assistant_tool_for_its_own_turn_only() {
    let t = token("pag_");
    let mut fake = Fake::default();
    fake.bearers.insert(
        t.clone(),
        Bearer {
            kind: BearerKind::Assistant,
            task_id: "turn-1".into(),
            scope_id: "c1".into(),
        },
    );
    let e = env(&[("PACER_ASSISTANT_GRANT", &t)]);
    check(&fake, &e, "assistant.tool", json!({"turnId": "turn-1"})).unwrap();
    assert_eq!(
        refused(check(
            &fake,
            &e,
            "assistant.tool",
            json!({"turnId": "turn-2"})
        )),
        "This assistant grant belongs to another turn."
    );
    assert_eq!(
        refused(check(&fake, &e, "task.get", json!({}))),
        "An assistant grant runs assistant.tool only."
    );
    let error = check(&fake, &e, "assistant.tool", json!({})).unwrap_err();
    assert_eq!(error.code, Code::InvalidInput);
}

#[test]
fn run_grant_and_orchestrator_are_limited_to_run_grant_ops() {
    let t = token("prg_");
    let mut fake = Fake::default();
    fake.bearers.insert(
        t.clone(),
        Bearer {
            kind: BearerKind::Run,
            task_id: "turn".into(),
            scope_id: "run_1".into(),
        },
    );
    let e = env(&[("PACER_RUN_GRANT", &t), ("PACER_ROLE", "orchestrator")]);
    check(&fake, &e, "step.result", json!({})).unwrap();
    check(&fake, &e, "run.list", json!({})).unwrap();
    assert!(
        refused(check(&fake, &e, "task.delegate", json!({}))).contains("only run-grant operations")
    );
    assert!(
        refused(check(&fake, &e, "task.clean", json!({}))).contains("only run-grant operations")
    );
    // An orchestrator with no live grant never becomes the operator.
    let e = env(&[("PACER_ROLE", "orchestrator")]);
    assert_eq!(
        refused(check(&fake, &e, "step.result", json!({}))),
        "PACER_ROLE=orchestrator requires a live PACER_RUN_GRANT"
    );
    assert!(refused(check(&fake, &e, "task.get", json!({}))).contains("only run-grant operations"));
}

struct Deny;
impl GrantHook for Deny {
    fn authorize(&self, _: &str, _: &str, _: &GrantTarget) -> GrantDecision {
        GrantDecision::Deny("no".into())
    }
}
struct Allow;
impl GrantHook for Allow {
    fn authorize(&self, _: &str, _: &str, _: &GrantTarget) -> GrantDecision {
        GrantDecision::Allow
    }
}

#[test]
fn a_hook_can_deny_a_live_grant_but_never_admit_a_dead_one() {
    let t = token("pwg_");
    let mut fake = Fake::default();
    fake.bearers.insert(
        t.clone(),
        Bearer {
            kind: BearerKind::Work,
            task_id: "t-p".into(),
            scope_id: String::new(),
        },
    );
    let e = env(&[("PACER_WORK_GRANT", &t)]);
    let with = |grants: &dyn GrantHook, fake: &Fake| {
        Caller {
            env: &e,
            ports: fake,
            grants,
        }
        .check("dispatch.child", &json!({}))
    };
    with(&NoopGrant, &fake).unwrap();
    with(&Allow, &fake).unwrap();
    assert!(with(&Deny, &fake).is_err());
    assert!(
        with(&Allow, &Fake::default()).is_err(),
        "Allow must not admit a grant the core does not know"
    );
}

#[test]
fn enforcement_identity_reads_a_run_and_reports_a_denial_only() {
    let t = token("pet_");
    let mut fake = Fake {
        participant: true,
        ..Fake::default()
    };
    fake.bearers.insert(
        t.clone(),
        Bearer {
            kind: BearerKind::Enforcement,
            task_id: "t-s".into(),
            scope_id: String::new(),
        },
    );
    let base = [
        ("PACER_ENFORCEMENT_TOKEN", t.as_str()),
        ("PACER_ROLE", "executor"),
        ("PACER_ENFORCEMENT_MODE", "strict"),
    ];
    // A read-op passes, any other op names the denial-only rule.
    let e = env(&base);
    Caller {
        env: &e,
        ports: &fake,
        grants: &NoopGrant,
    }
    .check("run.get", &json!({}))
    .unwrap();
    assert!(
        Caller {
            env: &e,
            ports: &fake,
            grants: &NoopGrant
        }
        .check("task.get", &json!({}))
        .is_err()
    );
    Caller {
        env: &e,
        ports: &fake,
        grants: &NoopGrant,
    }
    .check("dispatch.enforcement.denied", &json!({}))
    .unwrap();
}

#[test]
fn http_gate_distinguishes_a_dead_bearer_from_a_refused_op() {
    let t = token("pwg_");
    let mut fake = Fake::default();
    fake.bearers.insert(
        t.clone(),
        Bearer {
            kind: BearerKind::Work,
            task_id: "t-p".into(),
            scope_id: String::new(),
        },
    );
    // S5.3 finding 5: an unknown bearer is not "refused"; the caller answers 401.
    assert!(
        http_grant_gate(&fake, &NoopGrant, &token("pwg_"), "client.list", &json!({})).is_some()
    );
    assert!(
        http_grant_gate(&fake, &NoopGrant, &token("pet_"), "client.list", &json!({})).is_none()
    );
    let refused = http_grant_gate(&fake, &NoopGrant, &t, "client.list", &json!({}))
        .unwrap()
        .unwrap_err();
    assert_eq!(
        refused.message,
        "client operations are not available to a scoped grant"
    );
    http_grant_gate(&fake, &NoopGrant, &t, "dispatch.child", &json!({}))
        .unwrap()
        .unwrap();
}

#[path = "tests/store.rs"]
mod store_tests;

fn step_fake() -> (Fake, String, String) {
    let (own, other) = (token("pwg_"), token("pet_"));
    let mut fake = Fake::default();
    for (t, kind, task) in [
        (&own, BearerKind::Work, "t-step-a"),
        (&other, BearerKind::Enforcement, "t-step-b"),
    ] {
        fake.bearers.insert(
            t.clone(),
            Bearer {
                kind,
                task_id: task.into(),
                scope_id: String::new(),
            },
        );
    }
    for (task, step) in [("t-step-a", "a"), ("t-step-b", "b")] {
        fake.steps.insert(
            task.into(),
            StepRef {
                step_id: step.into(),
                attempt: 1,
                branch: String::new(),
            },
        );
    }
    (fake, own, other)
}

#[test]
fn a_step_worker_reports_on_its_own_step_with_its_attempt_credential() {
    let (fake, own, other) = step_fake();
    let worker = |task: &str, name: &str, token: &str| {
        env(&[
            ("PACER_ROLE", "executor"),
            ("PACER_TASK_ID", task),
            (name, token),
        ])
    };
    let mine = worker("t-step-a", "PACER_WORK_GRANT", &own);
    check(&fake, &mine, "step.result", json!({"result": {}})).unwrap();
    check(&fake, &mine, "question.ask", json!({"stepId": "a"})).unwrap();
    assert_eq!(
        refused(check(&fake, &mine, "question.ask", json!({"stepId": "b"}))),
        "A step worker may ask only about its own step"
    );
    // The enforcement identity of the other step verifies for that step only.
    let theirs = worker("t-step-b", "PACER_ENFORCEMENT_TOKEN", &other);
    check(&fake, &theirs, "step.result", json!({"result": {}})).unwrap();
    // Another step's credential, named as this task, is refused.
    let borrowed = worker("t-step-a", "PACER_ENFORCEMENT_TOKEN", &other);
    assert_eq!(
        refused(check(
            &fake,
            &borrowed,
            "step.result",
            json!({"result": {}})
        )),
        "Credential does not match the task identity"
    );
    // A credential of a task that runs no step widens nothing.
    let mut plain = step_fake().0;
    plain.steps.clear();
    assert_eq!(
        refused(check(&plain, &mine, "step.result", json!({"result": {}}))),
        "Operation is not allowed by this work grant"
    );
    // Without the executor session the credential does not make a step worker.
    let outside = env(&[("PACER_TASK_ID", "t-step-a"), ("PACER_WORK_GRANT", &own)]);
    assert_eq!(
        refused(check(&fake, &outside, "step.result", json!({"result": {}}))),
        "Operation is not allowed by this work grant"
    );
    // Verified workflow participants may read runs; the handler filters tree/project scope.
    check(&fake, &mine, "run.list", json!({})).unwrap();
    assert_eq!(
        refused(check(&plain, &mine, "run.list", json!({}))),
        "Operation is not allowed by this work grant"
    );
}

#[test]
fn a_step_credential_never_widens_a_run_grant_an_assistant_grant_or_the_orchestrator() {
    let (fake, own, _) = step_fake();
    let base = [
        ("PACER_ROLE", "executor"),
        ("PACER_TASK_ID", "t-step-a"),
        ("PACER_WORK_GRANT", own.as_str()),
    ];
    let with = |extra: &[(&str, &str)]| {
        let mut pairs: Vec<(&str, &str)> = base.to_vec();
        pairs.extend_from_slice(extra);
        env(&pairs)
    };
    // `branch: null` is not the unbranched step's branch.
    assert_eq!(
        refused(check(
            &fake,
            &with(&[]),
            "question.ask",
            json!({"branch": null})
        )),
        "A step worker may ask only about its own step"
    );
    let run_grant = token("prg_");
    assert_eq!(
        refused(check(
            &fake,
            &with(&[("PACER_RUN_GRANT", &run_grant)]),
            "step.result",
            json!({"result": {}})
        )),
        "Expired or revoked run grant"
    );
    let assistant = token("pag_");
    assert_eq!(
        refused(check(
            &fake,
            &with(&[("PACER_ASSISTANT_GRANT", &assistant)]),
            "step.result",
            json!({"result": {}})
        )),
        "Expired or revoked assistant grant"
    );
    let orchestrator = env(&[
        ("PACER_ROLE", "orchestrator"),
        ("PACER_TASK_ID", "t-step-a"),
        ("PACER_WORK_GRANT", own.as_str()),
    ]);
    assert_eq!(
        refused(check(
            &fake,
            &orchestrator,
            "step.result",
            json!({"result": {}})
        )),
        "PACER_ROLE=orchestrator requires a live PACER_RUN_GRANT"
    );
}
