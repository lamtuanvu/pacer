#![allow(clippy::unwrap_used)]
//! R57: partial or failed work already on its base becomes `resolved`, checked at most every 60 s.
mod support;
use pacer_cleanup::{Resolver, resolution_reason};
use serde_json::json;
use std::fs;
use support::{Fx, NOW, git, id};

fn partial(fx: &Fx, n: usize, extra: serde_json::Value) -> (String, std::path::PathBuf) {
    let tid = id(n);
    let wt = fx.worktree(&tid);
    let mut e = json!({"state": "partial", "review": null, "worktree": wt});
    for (k, v) in extra.as_object().unwrap() {
        e[k] = v.clone();
    }
    fx.task(&tid, &wt, e);
    (tid, wt)
}

/// A squash merge: the base gets the same bytes in a commit of its own, as a pull request does.
fn squash(fx: &Fx, tid: &str) {
    git(
        &fx.repo,
        &["merge", "-q", "--squash", &format!("pacer/{tid}")],
    );
    git(&fx.repo, &["commit", "-q", "-m", "squash"]);
}

#[test]
fn a_removed_worktree_resolves() {
    let fx = Fx::new();
    let (tid, wt) = partial(&fx, 1, json!({}));
    git(
        &fx.repo,
        &["worktree", "remove", "--force", "--", wt.to_str().unwrap()],
    );
    let task = fx.read(&tid);
    assert_eq!(
        resolution_reason(&fx.ctx, &task).as_deref(),
        Some("worktree removed")
    );
    let out = Resolver::new().resolve_task(&fx.ctx, &task);
    assert_eq!(out["resolved"], "worktree removed");
    assert_eq!(fx.read(&tid)["resolved"], "worktree removed");
}

#[test]
fn changes_already_on_the_base_resolve_and_others_do_not() {
    let fx = Fx::new();
    let (tid, wt) = partial(&fx, 2, json!({}));
    fs::write(wt.join("b.txt"), "two\n").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-q", "-m", "work"]);
    // Not on main yet.
    assert_eq!(resolution_reason(&fx.ctx, &fx.read(&tid)), None);
    squash(&fx, &tid);
    assert_eq!(
        resolution_reason(&fx.ctx, &fx.read(&tid)).as_deref(),
        Some("already on main")
    );
    // An uncommitted edit that differs from the base keeps it open.
    fs::write(wt.join("b.txt"), "changed\n").unwrap();
    assert_eq!(resolution_reason(&fx.ctx, &fx.read(&tid)), None);
}

#[test]
fn a_verdict_is_a_resolution() {
    let fx = Fx::new();
    let (tid, _) = partial(&fx, 3, json!({"review": {"verdict": "accepted"}}));
    assert_eq!(
        resolution_reason(&fx.ctx, &fx.read(&tid)).as_deref(),
        Some("reviewed")
    );
}

#[test]
fn a_task_is_compared_at_most_every_sixty_seconds() {
    let fx = Fx::new();
    let (tid, wt) = partial(&fx, 4, json!({}));
    fs::write(wt.join("b.txt"), "two\n").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-q", "-m", "work"]);
    let resolver = Resolver::new();
    assert!(
        resolver
            .resolve_task(&fx.ctx, &fx.read(&tid))
            .get("resolved")
            .is_none()
    );
    squash(&fx, &tid);
    assert!(
        resolver
            .resolve_task(&fx.ctx, &fx.read(&tid))
            .get("resolved")
            .is_none(),
        "throttled"
    );
    let later = pacer_foundation::Ctx::with(
        fx.ctx.home.clone(),
        fx.ctx.pacer_home.clone(),
        Default::default(),
        NOW + 61.0,
    );
    assert_eq!(
        resolver.resolve_task(&later, &fx.read(&tid))["resolved"],
        "already on main"
    );
}

#[test]
fn only_partial_and_failed_tasks_are_resolved() {
    let fx = Fx::new();
    let (tid, wt) = partial(&fx, 5, json!({"state": "done"}));
    git(
        &fx.repo,
        &["worktree", "remove", "--force", "--", wt.to_str().unwrap()],
    );
    let out = Resolver::new().resolve_task(&fx.ctx, &fx.read(&tid));
    assert!(out.get("resolved").is_none());
}
