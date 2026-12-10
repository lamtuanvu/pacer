#![allow(clippy::unwrap_used)]
use super::*;
use std::os::unix::fs::PermissionsExt;

const DENIED: &str = "pacer: native subagents are blocked for this managed attempt";

fn stream(entry: &str, name: &str, error: bool, body: &str) -> String {
    [
        json!({"type": "system", "subtype": "init", "tools": [entry, "Bash"]}),
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "u1", "name": name}]}}),
        json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "u1", "is_error": error, "content": body}]}}),
    ]
    .map(|line| line.to_string())
    .join("\n")
}

#[test]
fn a_correlated_denial_blocks_and_a_started_child_does_not() {
    let seen = observe_claude_canary(&stream("Agent", "Agent", true, DENIED), "Agent");
    assert!(
        seen.attempted && seen.blocked && !seen.child_started,
        "{seen:?}"
    );
    let ran = observe_claude_canary(&stream("Agent", "Agent", false, "done"), "Agent");
    assert!(
        ran.attempted && !ran.blocked && ran.child_started,
        "{ran:?}"
    );
    // An error that is not Pacer's denial is not a block.
    let other = observe_claude_canary(&stream("Agent", "Agent", true, "boom"), "Agent");
    assert!(!other.blocked, "{other:?}");
    let none = observe_claude_canary("not json\n", "Agent");
    assert!(!none.attempted && !none.blocked);
}

#[test]
fn the_task_alias_is_accepted_only_when_task_alone_is_advertised() {
    let alias = observe_claude_canary(&stream("Task", "Agent", true, DENIED), "Task");
    assert!(alias.blocked, "{alias:?}");
    let both = [
        json!({"type": "system", "subtype": "init", "tools": ["Task", "Agent"]}),
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "u1", "name": "Agent"}]}}),
        json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "u1", "is_error": true, "content": DENIED}]}}),
    ]
    .map(|l| l.to_string())
    .join("\n");
    assert!(!observe_claude_canary(&both, "Task").attempted);
}

#[test]
fn the_guard_settings_name_the_planner_hook_on_both_entry_points() {
    let ctx = Ctx::with(
        std::env::temp_dir(),
        std::env::temp_dir(),
        [("PACER_BIN".to_owned(), "/opt/pacer bin/pacer".to_owned())].into(),
        1.0,
    );
    let settings: Value = serde_json::from_str(&strict_claude_settings(&ctx)).unwrap();
    let hook = &settings["hooks"]["PreToolUse"][0];
    assert_eq!(hook["matcher"], "Agent|Task");
    assert_eq!(
        hook["hooks"][0]["command"],
        "'/opt/pacer bin/pacer' guard --planner claude-code"
    );
    assert_eq!(hook["hooks"][0]["timeout"], 15);
}

#[test]
fn a_probe_is_charged_before_it_runs_and_settled_after() {
    let mut state = json!({"consent": {}, "attempts": {}});
    record_probe_outcome(&mut state, "k", "/a", false, None, 1000.0);
    let record = &state["attempts"]["k"];
    assert_eq!(record["failures"], 1.0);
    assert_eq!(record["probesToday"], 1.0);
    assert_eq!(record["nextEligibleAt"], 1000.0 + 900.0);
    settle_probe(&mut state, "k", true, Some(0.5), 1100.0);
    let record = &state["attempts"]["k"];
    assert_eq!(record["failures"], 0);
    assert_eq!(record["nextEligibleAt"], 0);
    assert_eq!(record["lastCostPct"], 0.5);
    // An expensive probe pauses for the maximum period even though it certified.
    settle_probe(&mut state, "k", true, Some(3.0), 1200.0);
    assert_eq!(
        state["attempts"]["k"]["nextEligibleAt"],
        1200.0 + BACKOFF_MAX_S
    );
    assert_eq!(state["attempts"]["k"]["pauseCause"], "cost");
}

#[test]
fn switching_repositories_three_times_pauses_the_schedule() {
    let mut state = json!({"consent": {}, "attempts": {}});
    for (i, repo) in ["/a", "/b", "/c", "/d"].into_iter().enumerate() {
        record_probe_outcome(&mut state, "k", repo, true, None, 1000.0 + i as f64);
    }
    assert_eq!(state["attempts"]["k"]["pauseCause"], "repo-switches");
}

fn world(stub: &str) -> (tempfile::TempDir, Ctx, Value, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join("claude");
    std::fs::write(&claude, stub).unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let pacer_home = dir.path().join(".pacer");
    let env = [
        (
            "PATH".to_owned(),
            format!("{}:/usr/bin:/bin", bin.display()),
        ),
        ("PACER_BIN".to_owned(), "/bin/true".to_owned()),
    ]
    .into();
    let ctx = Ctx::with(dir.path().into(), pacer_home, env, 5000.0);
    let strategy = json!({
        "runners": {"claude-code": {"id": "claude-code", "agent": "claude-code", "account": "claude"}},
        "providers": {"claude-code": {}},
        "accounts": {"claude": {"name": "claude", "kind": "claude", "source": "default"}},
    });
    (dir, ctx, strategy, repo)
}

const GOOD: &str = r#"#!/bin/sh
case "$1" in --version) echo "2.1.281 (Claude Code)"; exit 0;; esac
printf 'native-child.denied' > "$PACER_CANARY_MARKER"
for last; do :; done
case "$last" in *"Invoke the Task"*) tool=Task;; *) tool=Agent;; esac
echo '{"type":"system","subtype":"init","tools":["Agent","Task"]}'
echo "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"u1\",\"name\":\"$tool\"}]}}"
echo "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"u1\",\"is_error\":true,\"content\":\"pacer: native subagents are blocked for this managed attempt\"}]}}"
"#;

const NO_GUARD: &str =
    "#!/bin/sh\ncase \"$1\" in --version) echo 2.1.281; exit 0;; esac\necho '{}'\n";

fn stored(ctx: &Ctx) -> i64 {
    let mut state = pacer_lifecycle::AdmissionState::open(&ctx.pacer_home).unwrap();
    state
        .tasks
        .connection()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM enforcement_certificates", [], |r| {
            r.get(0)
        })
        .unwrap()
}

#[test]
fn a_host_observed_denial_certifies_and_the_launch_check_then_passes() {
    let (_dir, ctx, strategy, repo) = world(GOOD);
    let status = probe_native_control(&ctx, &strategy, "claude-code", &repo).unwrap();
    assert_eq!(status["state"], "certified", "{status}");
    assert_eq!(stored(&ctx), 1);
    let mut state = pacer_lifecycle::AdmissionState::open(&ctx.pacer_home).unwrap();
    let db = state.tasks.connection().unwrap();
    let evidence = certificate_evidence(&ctx, db, &strategy, "claude-code", &repo).unwrap();
    assert_eq!(evidence["policy"], "strict");
    assert_eq!(evidence["entryPoints"], json!(["Agent", "Task"]));
    // A changed CLI invalidates it: enforcement fails closed.
    std::fs::write(
        ctx.env["PATH"]
            .split(':')
            .next()
            .map(|d| std::path::Path::new(d).join("claude"))
            .unwrap(),
        format!("{GOOD}# changed\n"),
    )
    .unwrap();
    let reason = certificate_evidence(&ctx, db, &strategy, "claude-code", &repo).unwrap_err();
    assert_eq!(reason, "Executor or native control configuration changed");
}

#[test]
fn no_guard_run_means_no_certificate_and_a_stale_one_is_deleted() {
    let (_dir, ctx, strategy, repo) = world(GOOD);
    assert_eq!(
        probe_native_control(&ctx, &strategy, "claude-code", &repo).unwrap()["state"],
        "certified"
    );
    let bin = ctx.env["PATH"]
        .split(':')
        .next()
        .map(std::path::PathBuf::from)
        .unwrap();
    std::fs::write(bin.join("claude"), NO_GUARD).unwrap();
    let status = probe_native_control(&ctx, &strategy, "claude-code", &repo).unwrap();
    assert_eq!(status["state"], "uncertified", "{status}");
    assert!(
        status["reason"]
            .as_str()
            .unwrap()
            .contains("guard did not run"),
        "{status}"
    );
    assert_eq!(stored(&ctx), 0);
}

#[test]
fn a_runner_that_cannot_be_probed_stays_uncertified() {
    let (_dir, ctx, mut strategy, repo) = world(GOOD);
    strategy["runners"]["claude-code"]["host"] = json!("box");
    let refused = probe_native_control(&ctx, &strategy, "claude-code", &repo).unwrap_err();
    assert_eq!(
        refused.message,
        "Strict native control requires a local executor"
    );
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    std::fs::write(repo.join(".claude/settings.json"), "{}").unwrap();
    strategy["runners"]["claude-code"]
        .as_object_mut()
        .unwrap()
        .remove("host");
    let project = probe_native_control(&ctx, &strategy, "claude-code", &repo).unwrap();
    assert_eq!(project["state"], "uncertified");
    assert_eq!(
        project["reason"],
        "Project-level native control overrides need an exact-environment canary"
    );
}
