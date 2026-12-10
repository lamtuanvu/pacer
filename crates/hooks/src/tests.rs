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
        outcome: "done".into(),
    }
}

#[test]
fn defaults_are_noops() {
    let h = Hooks::default();
    assert!(!h.drain.is_workflow_executor_task(&t("a")));
    assert_eq!(h.runner.pin_planner(&t("a")), None);
    assert!(h.runner.planner_eligible(&t("a"), "claude"));
    assert_eq!(
        h.review.merge_on_accept(&t("a")),
        MergeOutcome::NotApplicable
    );
    for a in [
        HoldAction::Dismiss,
        HoldAction::Archive,
        HoldAction::Clean,
        HoldAction::Retention,
    ] {
        assert_eq!(h.cleanup_holds.review_hold(&t("a"), a), None);
    }
    assert!(h.list_filter.hidden(&[t("a")]).is_empty());
    assert_eq!(h.grants.issue_run_grant(&t("a")), None);
    assert_eq!(h.grants.authorize("pwg", "task.get"), GrantDecision::Defer);
    assert_eq!(h.grants.can_read_run("c", "r"), GrantDecision::Defer);
    h.notify_run_ended(&end());
    assert!(!h.messages.start_turn_if_idle(&t("a")));
}

struct Custom(Mutex<Vec<String>>);
impl DrainHook for Custom {
    fn is_workflow_executor_task(&self, task: &TaskRef) -> bool {
        task.step_marker.is_some()
    }
}
impl RunnerHook for Custom {
    fn pin_planner(&self, _: &TaskRef) -> Option<PlannerPin> {
        Some(PlannerPin {
            planner: "codex".into(),
        })
    }
    fn planner_eligible(&self, _: &TaskRef, p: &str) -> bool {
        p == "codex"
    }
}
impl ReviewHook for Custom {
    fn merge_on_accept(&self, _: &TaskRef) -> MergeOutcome {
        MergeOutcome::Merged
    }
}
impl CleanupHoldsHook for Custom {
    fn review_hold(&self, _: &TaskRef, a: HoldAction) -> Option<String> {
        (a == HoldAction::Dismiss).then(|| "held".to_string())
    }
}
impl ListFilterHook for Custom {
    fn hidden(&self, tasks: &[TaskRef]) -> HashSet<String> {
        tasks
            .iter()
            .filter(|x| x.step_marker.is_some())
            .map(|x| x.id.clone())
            .collect()
    }
}
impl GrantHook for Custom {
    fn issue_run_grant(&self, _: &TaskRef) -> Option<IssuedGrant> {
        Some(IssuedGrant {
            kind: "run".into(),
            secret: "s3cret".into(),
        })
    }
    fn authorize(&self, k: &str, _: &str) -> GrantDecision {
        if k == "prg" {
            GrantDecision::Allow
        } else {
            GrantDecision::Deny("no".into())
        }
    }
}
impl RunEndHook for Custom {
    fn on_run_ended(&self, e: &RunEnd) {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(format!("run:{}", e.run_id));
    }
}
impl MessageTurnHooks for Custom {
    fn on_run_ended(&self, e: &RunEnd) {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(format!("msg:{}", e.run_id));
    }
    fn start_turn_if_idle(&self, _: &TaskRef) -> bool {
        true
    }
}

#[test]
fn custom_impls_are_invoked() {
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
    assert!(h.drain.is_workflow_executor_task(&step));
    assert!(!h.drain.is_workflow_executor_task(&t("p")));
    assert_eq!(
        h.runner.pin_planner(&t("a")),
        Some(PlannerPin {
            planner: "codex".into()
        })
    );
    assert!(!h.runner.planner_eligible(&t("a"), "claude"));
    assert_eq!(h.review.merge_on_accept(&t("a")), MergeOutcome::Merged);
    assert_eq!(
        h.cleanup_holds
            .review_hold(&t("a"), HoldAction::Dismiss)
            .as_deref(),
        Some("held")
    );
    assert_eq!(
        h.cleanup_holds.review_hold(&t("a"), HoldAction::Clean),
        None
    );
    let hidden = h.list_filter.hidden(&[step.clone(), t("p")]);
    assert_eq!(hidden, HashSet::from(["s".to_string()]));
    let g = h
        .grants
        .issue_run_grant(&t("a"))
        .unwrap_or_else(|| unreachable!());
    assert_eq!(g.kind, "run");
    assert!(!format!("{g:?}").contains("s3cret"));
    assert_eq!(h.grants.authorize("prg", "x"), GrantDecision::Allow);
    assert_eq!(
        h.grants.authorize("pwg", "x"),
        GrantDecision::Deny("no".into())
    );
    assert!(h.messages.start_turn_if_idle(&t("a")));
    h.notify_run_ended(&end());
    let log = c.0.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert_eq!(log, vec!["run:r1", "msg:r1"]);
}

fn server() -> McpServerSpec {
    McpServerSpec {
        name: "pacer".into(),
        command: "pacer".into(),
        args: vec!["mcp".into(), "--assistant".into()],
        env: vec![SecretEnv::new("PACER_GRANT", "pag_secret")],
    }
}

#[test]
fn autonomous_injects_nothing() {
    let l = DriverLaunch::autonomous();
    assert!(l.mcp_servers().is_empty());
    assert_eq!(l.mode, LaunchMode::Attempt);
    assert!(l.allows_tool("Bash"));
}

#[test]
fn ask_profile_is_fail_closed_and_direct() {
    let l = DriverLaunch::ask_direct(server());
    assert_eq!(l.mode, LaunchMode::Direct);
    assert_eq!(l.mcp_servers().len(), 1);
    assert!(l.allows_tool("mcp__pacer__task_list"));
    assert!(!l.allows_tool("Bash"));
    assert!(!l.allows_tool("Read"));
    assert!(!l.allows_tool("mcp__other__x"));
    assert!(!l.allows_tool("mcp__pacerx__x"));
    let dbg = format!("{l:?}");
    assert!(!dbg.contains("pag_secret"));
}
