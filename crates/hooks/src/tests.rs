use super::*;
use std::collections::HashSet;
use std::sync::Mutex;

fn t(id: &str) -> TaskRef {
    TaskRef::new(id)
}
fn end() -> RunEnd {
    RunEnd {
        task: t("a"),
        run_id: "r1".into(),
        outcome: TerminalState::Completed,
    }
}
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[tokio::test]
async fn defaults_are_noops() {
    let h = Hooks::default();
    assert!(!h.drain.is_workflow_executor_task(&t("a")));
    assert_eq!(h.runner.pin_planner(&t("a")), None);
    assert_eq!(h.runner.planner_eligible(&t("a"), "claude"), Ok(()));
    assert!(!h.review.needs_run_branch_merge(&t("a")));
    assert_eq!(
        h.review.merge_on_accept(&t("a")).await,
        MergeOutcome::NotApplicable
    );
    for a in [
        HoldAction::Dismiss,
        HoldAction::Archive,
        HoldAction::Clean,
        HoldAction::Retention,
        HoldAction::SendBack,
    ] {
        assert_eq!(h.cleanup_holds.review_hold(&t("a"), a), None);
    }
    assert!(h.list_filter.visible(&t("a"), false));
    assert!(h.list_filter.hidden(&[t("a")], false).is_empty());
    let req = RunGrantRequest {
        task: t("a"),
        run_id: "r".into(),
        turn_id: "u".into(),
        deadline_ms: 1,
    };
    assert_eq!(h.grants.issue_run_grant(&req), None);
    h.grants.revoke_run_grant("u");
    h.grants.revoke_for_run("r");
    h.grants.revoke_orphans();
    let tg = GrantTarget::default();
    assert_eq!(
        h.grants.authorize("prg_x", "task.get", &tg),
        GrantDecision::Defer
    );
    assert_eq!(
        h.grants.can_read_run(&CallerRef::default(), "r"),
        GrantDecision::Defer
    );
    h.notify_run_ended(&end()).await;
    assert_eq!(
        h.messages
            .start_turn_if_idle(&t("a"), &TurnOpts::default())
            .await,
        Delivery::NoSession
    );
}

#[test]
fn noop_grant_never_allows_a_run_bearer() {
    // With the no-op hook, a run bearer resolves to the core's verdict only
    // when the core knows the kind; an unknown kind is denied.
    let d = NoopGrant.authorize("prg", "x", &GrantTarget::default());
    assert_ne!(d, GrantDecision::Allow);
    assert!(!resolve_grant(true, false, &d));
    assert!(resolve_grant(true, true, &d));
    assert!(!resolve_grant(false, true, &d));
}

#[test]
fn grant_precedence() {
    // Core denial beats hook Allow.
    assert!(!resolve_grant(false, true, &GrantDecision::Allow));
    assert!(resolve_grant(true, true, &GrantDecision::Allow));
    // Hook Deny always denies.
    assert!(!resolve_grant(
        true,
        true,
        &GrantDecision::Deny("no".into())
    ));
    // Defer from an unknown bearer kind is a deny.
    assert!(!resolve_grant(true, false, &GrantDecision::Defer));
}

struct Custom(Mutex<Vec<String>>);
impl DrainHook for Custom {
    fn is_workflow_executor_task(&self, task: &TaskRef) -> bool {
        task.step_marker.is_some() || task.retry_of.is_some()
    }
}
impl RunnerHook for Custom {
    fn pin_planner(&self, _: &TaskRef) -> Option<PlannerPin> {
        Some(PlannerPin {
            planner: "codex".into(),
        })
    }
    fn planner_eligible(&self, _: &TaskRef, p: &str) -> Result<(), WaitReason> {
        if p == "codex" {
            Ok(())
        } else {
            Err(WaitReason {
                detail: "waiting for planner".into(),
            })
        }
    }
}
impl ReviewHook for Custom {
    fn needs_run_branch_merge(&self, task: &TaskRef) -> bool {
        task.id != "plain"
    }
    fn merge_on_accept<'a>(&'a self, task: &'a TaskRef) -> HookFuture<'a, MergeOutcome> {
        Box::pin(async move {
            match task.id.as_str() {
                "conflict" => MergeOutcome::Conflict {
                    resolution_task: Some("res".into()),
                },
                "refuse" => MergeOutcome::Refused("held".into()),
                _ => MergeOutcome::Merged,
            }
        })
    }
}
impl CleanupHoldsHook for Custom {
    fn review_hold(&self, _: &TaskRef, a: HoldAction) -> Option<String> {
        matches!(a, HoldAction::Dismiss | HoldAction::SendBack).then(|| "held".to_string())
    }
}
impl ListFilterHook for Custom {
    fn visible(&self, task: &TaskRef, include: bool) -> bool {
        include || task.step_marker.is_none()
    }
}
impl GrantHook for Custom {
    fn issue_run_grant(&self, req: &RunGrantRequest) -> Option<IssuedGrant> {
        Some(IssuedGrant {
            kind: "run".into(),
            env: vec![
                SecretEnv::new("PACER_RUN_GRANT", "s3cret"),
                SecretEnv::new("PACER_RUN_ID", req.run_id.clone()),
            ],
        })
    }
    fn revoke_run_grant(&self, turn: &str) {
        lock(&self.0).push(format!("revoke:{turn}"));
    }
    fn authorize(&self, k: &str, _: &str, target: &GrantTarget) -> GrantDecision {
        match (k, &target.run_id) {
            ("prg", Some(_)) => GrantDecision::Allow,
            _ => GrantDecision::Deny("no".into()),
        }
    }
}
impl RunEndHook for Custom {
    fn on_run_ended<'a>(&'a self, e: &'a RunEnd) -> HookFuture<'a, ()> {
        Box::pin(async move { lock(&self.0).push(format!("run:{}", e.run_id)) })
    }
}
impl MessageTurnHooks for Custom {
    fn on_run_ended<'a>(&'a self, e: &'a RunEnd) -> HookFuture<'a, ()> {
        Box::pin(async move { lock(&self.0).push(format!("msg:{}", e.run_id)) })
    }
    fn start_turn_if_idle<'a>(
        &'a self,
        _: &'a TaskRef,
        o: &'a TurnOpts,
    ) -> HookFuture<'a, Delivery> {
        Box::pin(async move {
            if o.automatic {
                Delivery::Queued
            } else {
                Delivery::TurnStarted
            }
        })
    }
}

#[tokio::test]
async fn custom_impls_are_invoked() {
    let c = Arc::new(Custom(Mutex::new(Vec::new())));
    let h = Hooks {
        drain: c.clone(),
        runner: c.clone(),
        review: c.clone(),
        cleanup_holds: c.clone(),
        list_filter: c.clone(),
        grants: c.clone(),
        run_end: c.clone(),
        messages: c.clone(),
    };
    let mut step = t("s");
    step.step_marker = Some("m".into());
    let mut retry = t("r");
    retry.retry_of = Some("s".into());
    assert!(h.drain.is_workflow_executor_task(&step));
    assert!(h.drain.is_workflow_executor_task(&retry));
    assert!(!h.drain.is_workflow_executor_task(&t("p")));
    assert_eq!(
        h.runner.pin_planner(&t("a")),
        Some(PlannerPin {
            planner: "codex".into()
        })
    );
    assert_eq!(
        h.runner
            .planner_eligible(&t("a"), "claude")
            .map_err(|w| w.detail),
        Err("waiting for planner".into())
    );
    assert!(h.review.needs_run_branch_merge(&t("a")));
    assert!(!h.review.needs_run_branch_merge(&t("plain")));
    assert_eq!(
        h.review.merge_on_accept(&t("a")).await,
        MergeOutcome::Merged
    );
    assert_eq!(
        h.review.merge_on_accept(&t("conflict")).await,
        MergeOutcome::Conflict {
            resolution_task: Some("res".into())
        }
    );
    assert_eq!(
        h.review.merge_on_accept(&t("refuse")).await,
        MergeOutcome::Refused("held".into())
    );
    assert_eq!(
        h.cleanup_holds
            .review_hold(&t("a"), HoldAction::SendBack)
            .as_deref(),
        Some("held")
    );
    assert_eq!(
        h.cleanup_holds.review_hold(&t("a"), HoldAction::Clean),
        None
    );
    assert!(!h.list_filter.visible(&step, false));
    assert!(h.list_filter.visible(&step, true));
    let hidden = h.list_filter.hidden(&[step.clone(), t("p")], false);
    assert_eq!(hidden, HashSet::from(["s".to_string()]));
    let req = RunGrantRequest {
        task: t("a"),
        run_id: "r1".into(),
        turn_id: "u1".into(),
        deadline_ms: 9,
    };
    let g = h
        .grants
        .issue_run_grant(&req)
        .unwrap_or_else(|| unreachable!());
    assert_eq!(g.kind, "run");
    assert_eq!(g.env.len(), 2);
    assert!(!format!("{g:?}").contains("s3cret"));
    h.grants.revoke_run_grant("u1");
    let with_run = GrantTarget {
        run_id: Some("r1".into()),
        task_id: None,
    };
    assert_eq!(
        h.grants.authorize("prg", "x", &with_run),
        GrantDecision::Allow
    );
    assert_eq!(
        h.grants.authorize("prg", "x", &GrantTarget::default()),
        GrantDecision::Deny("no".into())
    );
    let auto = TurnOpts {
        automatic: true,
        ..TurnOpts::default()
    };
    assert_eq!(
        h.messages.start_turn_if_idle(&t("a"), &auto).await,
        Delivery::Queued
    );
    assert_eq!(
        h.messages
            .start_turn_if_idle(&t("a"), &TurnOpts::default())
            .await,
        Delivery::TurnStarted
    );
    h.notify_run_ended(&end()).await;
    let log = lock(&c.0).clone();
    assert_eq!(log, vec!["revoke:u1", "run:r1", "msg:r1"]);
}

fn server(name: &str) -> Result<McpServerSpec, ProfileError> {
    McpServerSpec::new(
        name,
        "pacer",
        vec!["mcp".into(), "--assistant".into()],
        vec![SecretEnv::new("PACER_GRANT", "pag_secret")],
    )
}
fn ask() -> AskProfile {
    let s = server("pacer").unwrap_or_else(|_| unreachable!());
    AskProfile::new(s, vec!["task_list".into(), "snapshot_get".into()])
        .unwrap_or_else(|_| unreachable!())
}

#[test]
fn autonomous_injects_nothing() {
    let l = DriverLaunch::autonomous();
    assert!(l.mcp_servers().is_empty());
    assert_eq!(l.mode, LaunchMode::Attempt);
    assert!(l.allows_without_prompt("Bash"));
}

#[test]
fn ask_profile_is_fail_closed_and_direct() {
    let l = DriverLaunch::ask_direct(ask());
    assert_eq!(l.mode, LaunchMode::Direct);
    assert_eq!(l.mcp_servers().len(), 1);
    assert!(l.allows_without_prompt("mcp__pacer__task_list"));
    assert!(!l.allows_without_prompt("mcp__pacer__task_delete"));
    assert!(!l.allows_without_prompt("Bash"));
    assert!(!l.allows_without_prompt("Read"));
    assert!(!l.allows_without_prompt("mcp__other__task_list"));
    assert!(!l.allows_without_prompt("mcp__pacerx__task_list"));
    assert!(!l.allows_without_prompt("mcp__pacer__"));
    assert!(!l.allows_without_prompt("mcp__pacer"));
    assert!(!format!("{l:?}").contains("pag_secret"));
}

#[test]
fn ask_isolation_is_fully_closed() {
    let i = ask().isolation();
    assert!(i.dont_ask && i.disable_hooks && i.no_setting_sources);
    assert!(i.strict_mcp && i.minimal_env && i.empty_run_dir);
}

#[test]
fn ask_profile_is_driver_neutral() {
    let p = ask();
    assert_eq!(p.server_name(), "pacer");
    assert!(p.allows("pacer", "snapshot_get"));
    assert!(!p.allows("pacer", "other"));
    assert!(!p.allows("x", "snapshot_get"));
}

#[test]
fn names_are_validated() {
    for bad in ["", "a__b", "a b", "a.b", "a/b", "__"] {
        assert_eq!(
            server(bad).err(),
            Some(ProfileError::BadServerName(bad.into())),
            "{bad}"
        );
    }
    assert!(server("Pacer-1_x").is_ok());
    let s = server("pacer").unwrap_or_else(|_| unreachable!());
    assert_eq!(
        AskProfile::new(s.clone(), vec![]).err(),
        Some(ProfileError::NoTools)
    );
    assert_eq!(
        AskProfile::new(s, vec!["a__b".into()]).err(),
        Some(ProfileError::BadToolName("a__b".into()))
    );
}
