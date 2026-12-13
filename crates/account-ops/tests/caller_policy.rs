//! Paid-setting authorization uses the same session identity at both boundaries.
#![allow(clippy::unwrap_used)]
use pacer_account_ops::caller_policy::executor_session_by_role;
use pacer_foundation::Ctx;
use std::collections::HashMap;

#[test]
fn executor_identity_covers_roles_grants_worktrees_and_orca_lanes() {
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = Ctx::with(
        dir.path().join("home"),
        dir.path().join("pacer"),
        HashMap::new(),
        1.0,
    );
    std::fs::create_dir_all(&ctx.pacer_home).unwrap();
    std::fs::write(
        ctx.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n",
    )
    .unwrap();
    let ordinary = dir.path();
    let task = ctx
        .pacer_home
        .join("worktrees/repo/t-20261214-120000-abcd/src");
    assert!(!executor_session_by_role(&ctx, ordinary));
    assert!(executor_session_by_role(&ctx, &task));
    assert!(!executor_session_by_role(
        &ctx,
        &ctx.pacer_home.join("worktrees/repo/not-a-task")
    ));
    for (key, value) in [
        ("PACER_ROLE", "executor"),
        ("PACER_WORK_GRANT", "pwg_fixture"),
    ] {
        ctx.env.insert(key.into(), value.into());
        assert!(executor_session_by_role(&ctx, ordinary));
        ctx.env.remove(key);
    }
    ctx.env.insert("PACER_ROLE".into(), "executor".into());
    ctx.env
        .insert("PACER_RUN_GRANT".into(), "prg_fixture".into());
    assert!(executor_session_by_role(&ctx, ordinary));
    ctx.env.clear();
    ctx.env.insert("PACER_ROLE".into(), "orchestrator".into());
    assert!(!executor_session_by_role(&ctx, &task));
    ctx.env.clear();
    let lane = dir
        .path()
        .join("orca/workspaces/repo/pacer-t-20261214-120000-abcd-claude-code/src");
    assert!(executor_session_by_role(&ctx, &lane));
    let other = dir
        .path()
        .join("orca/workspaces/repo/pacer-t-20261214-120000-abcd-unknown/src");
    assert!(!executor_session_by_role(&ctx, &other));
}
