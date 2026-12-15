#![allow(clippy::unwrap_used)]
use super::*;
use pacer_foundation::Ctx;
use serde_json::json;
use std::collections::HashMap;
use tempfile::tempdir;

#[tokio::test]
async fn rejects_unknown_params() {
    let dir = tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let pacer_home = home.join(".pacer");
    std::fs::create_dir_all(&pacer_home).unwrap();
    std::fs::write(
        pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n",
    )
    .unwrap();
    let ctx = Ctx::with(home, pacer_home, HashMap::new(), 1.0);
    assert!(
        limits_check(&ctx, json!({"refresh": true}), json!({}))
            .await
            .is_err()
    );
    assert!(
        routing_status(&ctx, json!({"refresh": true}), json!({}))
            .await
            .is_err()
    );
    let parts = || -> OpFuture<'static> { Box::pin(async { Ok(json!({"providers": []})) }) };
    let error = routing_route(
        &ctx,
        json!({"kind": "nope", "goal": 1, "repo": ""}),
        parts(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.message,
        "kind: Invalid option: expected one of \"boilerplate\"|\"tests\"|\"docs\"|\"rename\"|\"migration\"|\"feature\"|\"debug\"|\"refactor\"|\"performance\"|\"unfamiliar-code\"|\"research\"; goal: Invalid input: expected string, received number; repo: Too small: expected string to have >=1 characters"
    );
    let route = routing_route(&ctx, json!({"extra": true}), parts())
        .await
        .unwrap();
    assert_eq!(route["kind"], Value::Null);
    assert_eq!(route["uncertain"], json!([]));
    let error = routing_route(&ctx, json!({"repo": "not/registered"}), parts())
        .await
        .unwrap_err();
    assert_eq!(
        error.message,
        "repo must be an absolute path or a registered repo key"
    );
}

#[tokio::test]
async fn route_classifies_goals_excludes_hosts_and_reports_difficulty_issues() {
    let (_dir, ctx) = route_ctx(LOCAL_HOSTED);
    let row = |id: &str, account: &str| {
        json!({"id": id, "account": account, "usage": "quota", "windows": [], "binding": null,
            "verdict": "AHEAD", "installed": true, "stale": false,
            "eligibility": {"state": "eligible", "reasons": [], "evaluatedAt": 1, "validUntil": null,
                "evidenceAgeS": null, "availability": "ready", "budget": "permitted", "spendingRisk": "unknown"}})
    };
    let parts = || -> OpFuture<'static> {
        let parts = json!({"providers": [row("claude-code", "claude"), row("codex", "codex"),
            row("codex@devbox", "codex")]});
        Box::pin(async move { Ok(parts) })
    };
    let route = routing_route(&ctx, json!({"goal": "fix the flaky parser"}), parts())
        .await
        .unwrap();
    assert_eq!(route["kind"], "debug");
    let route = routing_route(&ctx, json!({"goal": "ponder"}), parts())
        .await
        .unwrap();
    assert_eq!(route["kind"], Value::Null);
    let excluded = route["excluded"].as_array().unwrap();
    let remote = excluded.iter().find(|e| e["id"] == "codex@devbox").unwrap();
    assert_eq!(remote["reason"], "remote hosts not available");
    let error = routing_route(&ctx, json!({"difficulty": "hard"}), parts())
        .await
        .unwrap_err();
    assert_eq!(
        error.message,
        "difficulty: Invalid option: expected one of \"simple\"|\"standard\"|\"complex\""
    );
}

const LOCAL_HOSTED: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nhosts:\n  devbox: {ssh: devbox, repos: {}}\nrunners:\n  claude-code: {}\n  codex: {}\n  codex@devbox: {}\n";

#[test]
fn retry_id_errors_match_the_zod_schema() {
    let message = |params: Value| parse_retry_id(&params).unwrap_err().message;
    let undefined = "id: Invalid input: expected string, received undefined";
    assert_eq!(message(json!({})), undefined);
    assert_eq!(message(Value::Null), undefined);
    assert_eq!(
        message(json!({"id": 1})),
        "id: Invalid input: expected string, received number"
    );
    assert_eq!(
        message(json!([])),
        "params: Invalid input: expected object, received array"
    );
    assert_eq!(
        message(json!({"id": ""})),
        "id: Too small: expected string to have >=1 characters"
    );
    assert_eq!(
        message(json!({"id": "x".repeat(129)})),
        "id: Too big: expected string to have <=128 characters"
    );
    assert_eq!(
        parse_retry_id(&json!({"id": "t", "extra": 1})).unwrap(),
        "t"
    );
}

#[tokio::test]
async fn retry_options_for_an_unknown_task_names_it() {
    let dir = tempdir().unwrap();
    let pacer_home = dir.path().join(".pacer");
    std::fs::create_dir_all(&pacer_home).unwrap();
    let ctx = Ctx::with(dir.path().into(), pacer_home, HashMap::new(), 1.0);
    let missing = task_retry_options(&ctx, json!({"id": "t-20990101-000000-abcd"}), {
        Box::pin(async { Ok(json!({})) })
    })
    .await
    .unwrap_err();
    assert_eq!(missing.code, Code::UnknownTask);
    assert_eq!(missing.message, "unknown task t-20990101-000000-abcd");
}

fn route_ctx(strategy: &str) -> (tempfile::TempDir, Ctx) {
    let dir = tempdir().unwrap();
    let pacer_home = dir.path().join(".pacer");
    std::fs::create_dir_all(&pacer_home).unwrap();
    std::fs::write(pacer_home.join("strategy.yaml"), strategy).unwrap();
    let ctx = Ctx::with(dir.path().into(), pacer_home, HashMap::new(), 1.0);
    (dir, ctx)
}

#[test]
fn retry_options_fail_closed_when_the_snapshot_strategy_does_not_parse() {
    let strategy = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  c: {kind: cursor}\nrunners:\n  claude-code: {}\n  cursor: {}\n";
    let (_dir, ctx) = route_ctx(strategy);
    let broken = json!({
        "strategy": {"path": "/pacer/strategy.yaml", "name": "default", "text": ": : not a strategy ["},
        "providers": [{"id": "cursor", "account": "c"}, {"id": "claude-code", "account": "claude"}],
    });
    // The disk strategy still decides: cursor is refused, claude-code is untouched.
    let mut parts = broken.clone();
    apply_build_exclusions(&ctx, &mut parts).unwrap();
    assert_eq!(
        parts["providers"][0]["unavailableReason"],
        "cursor ACP not verified in this build"
    );
    assert!(parts["providers"][1].get("unavailableReason").is_none());
    // With no readable strategy anywhere, refuse instead of offering everything.
    std::fs::write(ctx.pacer_home.join("strategy.yaml"), ": : [").unwrap();
    let mut parts = broken;
    let error = apply_build_exclusions(&ctx, &mut parts).unwrap_err();
    assert_eq!(error.code, Code::InvalidInput);
    assert!(parts["providers"][0].get("unavailableReason").is_none());
}

/// The parts' strategy snapshot wins over a reload: the passed text decides
/// even when the file on disk changed after the TypeScript read, and a core
/// without the snapshot field falls back to the host's own read.
#[test]
fn parts_strategy_uses_the_snapshot_text_and_falls_back_to_disk() {
    let (_dir, ctx) = route_ctx(
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n",
    );
    let snapshot = json!({
        "strategy": {
            "path": "/pacer/strategy.yaml",
            "name": "default",
            "text": "planner: codex\naccounts:\n  codex: {kind: codex}\nrunners:\n  codex: {}\n",
        }
    });
    assert_eq!(
        parts_strategy(&ctx, &snapshot).unwrap()["runners"]["codex"]["agent"],
        "codex"
    );
    // Missing snapshot: the host's own read.
    assert_eq!(
        parts_strategy(&ctx, &json!({})).unwrap()["runners"]["claude-code"]["agent"],
        "claude-code"
    );
}
