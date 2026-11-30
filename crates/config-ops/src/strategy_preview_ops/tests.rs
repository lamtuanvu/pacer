#![allow(clippy::unwrap_used)]
use super::*;
use std::fs;

const BASE: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\n  codex: {}\npacing: {policy: priority, order: [claude-code, codex]}\n";

fn home() -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("strategy.yaml"), BASE).unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().into(),
        Default::default(),
        1.0,
    );
    (dir, ctx)
}

fn parts() -> OpFuture<'static> {
    let rows = json!({"accounts": [], "providers": []});
    Box::pin(async move { Ok(json!({"current": rows, "draft": rows})) })
}

#[tokio::test]
async fn every_former_forward_class_is_answered_natively() {
    let (_dir, ctx) = home();
    let draft = |set: Value| json!({"draft": {"from": "default", "set": set}});
    // Valid drafts that change provider inputs are answered here.
    for set in [
        json!({"pacing.order": ["codex", "claude-code"]}),
        json!({"pacing.planner_reserve": 40}),
        json!({"planner": "codex"}),
    ] {
        let params = draft(set.clone());
        assert!(matches!(
            preview_draft(&ctx.pacer_home, &params["draft"]),
            DraftPreview::Valid { .. }
        ));
        assert!(
            strategy_preview(&ctx, params, parts()).await.is_ok(),
            "{set}"
        );
    }
    // Runtime-only YAML readings no longer forward: the base strategy is loaded natively.
    for text in [
        "planner: [x\n",
        "",
        "\tplanner: claude-code\n",
        "<<: {a: 1}\n",
        "a: &k {b: 1}\nc: *k\n",
        "a:\n  __proto__: {}\n",
    ] {
        fs::write(ctx.pacer_home.join("strategy.yaml"), text).unwrap();
        let error = strategy_preview(&ctx, draft(json!({})), parts())
            .await
            .unwrap_err();
        assert_eq!(error.code, Code::InvalidInput, "{text:?}");
        assert_eq!(error.hint.as_deref(), Some(STRATEGY_HINT));
    }
    // An absolute active name is joined under the home, the way Node resolves it.
    fs::write(ctx.pacer_home.join("strategy.yaml"), BASE).unwrap();
    fs::write(ctx.pacer_home.join("active"), "/nonexistent/work").unwrap();
    let error = strategy_preview(&ctx, draft(json!({})), parts())
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::InvalidInput);
    assert!(error.message.contains("no strategy found at "));
}

#[tokio::test]
async fn unloadable_base_strategies_are_invalid_input_with_the_strategy_hint() {
    let (dir, ctx) = home();
    fs::remove_file(dir.path().join("strategy.yaml")).unwrap();
    let pending = || -> OpFuture<'static> { Box::pin(async { panic!("rows requested") }) };
    let error = strategy_preview(&ctx, json!({"draft": {"from": "default"}}), pending())
        .await
        .unwrap_err();
    assert_eq!(
        (error.code, error.message, error.hint.as_deref()),
        (
            Code::InvalidInput,
            format!(
                "no strategy found at {}",
                dir.path().join("strategy.yaml").display()
            ),
            Some(STRATEGY_HINT)
        )
    );
    fs::write(dir.path().join("strategy.yaml"), "planner: claude-code\n").unwrap();
    let error = strategy_preview(&ctx, json!({"draft": {"from": "default"}}), pending())
        .await
        .unwrap_err();
    assert!(error.message.starts_with("invalid strategy "));
    assert_eq!(error.hint.as_deref(), Some(STRATEGY_HINT));
}

#[tokio::test]
async fn preview_reports_yaml_summary_and_problems() {
    let (_dir, ctx) = home();
    let out = strategy_preview(
        &ctx,
        json!({"draft": {"from": "default", "set": {"pacing.order": ["codex", "claude-code"]}}}),
        parts(),
    )
    .await
    .unwrap();
    assert_eq!(out["ok"], true);
    assert!(out["yaml"].as_str().unwrap().ends_with('\n'));
    assert!(out["summary"].as_str().unwrap().starts_with("Codex first"));
    let missing = strategy_preview(&ctx, json!({"draft": {"from": "gone"}}), parts())
        .await
        .unwrap();
    assert_eq!(
        (&missing["ok"], &missing["errors"], &missing["yaml"]),
        (
            &json!(false),
            &json!(["unknown strategy \"gone\""]),
            &json!("")
        )
    );
    assert_eq!(missing["ranking"]["draft"], json!([]));
    assert_eq!(
        strategy_preview(&ctx, json!({}), parts())
            .await
            .err()
            .unwrap()
            .message,
        "draft: Invalid input: expected object, received undefined"
    );
}

#[test]
fn broker_params_carry_only_the_draft() {
    let draft = json!({"from": "default", "set": {"planner": "codex"}});
    assert_eq!(
        broker_params(&json!({"draft": draft, "extra": 1})),
        json!({"draft": draft})
    );
    for params in [
        json!({}),
        json!(null),
        json!({"draft": []}),
        json!({"draft": "x"}),
    ] {
        assert_eq!(broker_params(&params), json!({}));
    }
}

#[tokio::test]
async fn each_strategy_ranks_over_its_own_parts() {
    let (_dir, ctx) = home();
    let row = |id: &str| {
        json!({"id": id, "account": id.trim_end_matches("-code"), "usage": "quota", "windows": [],
            "binding": null, "verdict": "OK", "agent": id, "installed": true, "stale": false,
            "eligibility": {"state": "eligible", "reasons": []}})
    };
    let current = json!({"accounts": [], "providers": [row("claude-code"), row("codex")]});
    let draft =
        json!({"accounts": [], "providers": [row("claude-code"), row("codex"), row("cursor")]});
    let both = json!({"current": current, "draft": draft});
    let reply = |parts: Value| -> OpFuture<'static> { Box::pin(async move { Ok(parts) }) };
    // A saved strategy with another account is a draft source whose provider rows differ.
    fs::create_dir(ctx.pacer_home.join("strategies")).unwrap();
    fs::write(
        ctx.pacer_home.join("strategies/wide.yaml"),
        BASE.replace(
            "  codex: {kind: codex}\n",
            "  codex: {kind: codex}\n  cursor: {kind: cursor}\n",
        )
        .replace("  codex: {}\n", "  codex: {}\n  cursor: {}\n"),
    )
    .unwrap();
    let request = json!({"draft": {"from": "wide", "set": {"pacing.order": ["cursor", "codex", "claude-code"]}}});
    let out = strategy_preview(&ctx, request.clone(), reply(both))
        .await
        .unwrap();
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["ranking"]["current"], json!(["codex"]), "{out}");
    assert_eq!(out["ranking"]["draft"], json!(["cursor", "codex"]), "{out}");
    // A draft whose status fails after validation reports the bridge's errors.
    let failed = strategy_preview(
        &ctx,
        request.clone(),
        reply(json!({"current": current, "errors": ["boom"]})),
    )
    .await
    .unwrap();
    assert_eq!(
        (&failed["ok"], &failed["errors"], &failed["summary"]),
        (&json!(false), &json!(["boom"]), &json!(""))
    );
    assert_eq!(failed["routing"]["draft"], json!([]));
    assert!(!failed["yaml"].as_str().unwrap().is_empty());
    for parts in [
        json!({"accounts": [], "providers": []}),
        json!({"current": current}),
    ] {
        let error = strategy_preview(&ctx, request.clone(), reply(parts))
            .await
            .unwrap_err();
        assert_eq!(
            (error.code, error.message.as_str()),
            (Code::Unavailable, "invalid usage broker response")
        );
    }
}
