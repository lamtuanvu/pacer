#![allow(clippy::unwrap_used)]
//! `autoCleanTask` and the sweep switch (W1 worktree part, W2, FIX20): `execution.auto_clean:
//! false` keeps every worktree on every door, and a kept worktree says why in the activity log.
mod support;
use pacer_cleanup::{auto_clean_enabled, auto_clean_sweep, auto_clean_task};
use pacer_store::{ActivityOptions, read_activity};
use serde_json::json;
use std::fs;
use support::{Fx, id};

fn texts(fx: &Fx, tid: &str) -> Vec<String> {
    read_activity(
        &fx.ctx,
        &ActivityOptions {
            task_id: Some(tid),
            ..Default::default()
        },
    )
    .unwrap()
    .entries
    .iter()
    .map(|e| e["text"].as_str().unwrap().to_owned())
    .collect()
}

#[test]
fn a_verdict_cleans_the_worktree_unless_auto_clean_is_off() {
    let fx = Fx::new();
    assert!(auto_clean_enabled(&fx.ctx).unwrap(), "no strategy: on");
    let (on, off) = (id(1), id(2));
    let (a, b) = (fx.worktree(&on), fx.worktree(&off));
    fx.task(&on, &a, json!({}));
    fx.task(&off, &b, json!({}));
    auto_clean_task(&fx.ctx, &on);
    assert!(!a.exists());
    fx.strategy("  auto_clean: false\n");
    assert!(!auto_clean_enabled(&fx.ctx).unwrap());
    auto_clean_task(&fx.ctx, &off);
    assert!(b.exists(), "W2: auto_clean false keeps the worktree");
    assert!(auto_clean_sweep(&fx.ctx, &|| false).unwrap().is_none());
    assert!(b.exists());
    fx.strategy("  auto_clean: true\n");
    let swept = auto_clean_sweep(&fx.ctx, &|| false).unwrap().unwrap();
    assert_eq!(swept.removed, vec![off]);
    assert!(!b.exists());
}

#[test]
fn k1_a_kept_worktree_is_logged_with_its_reason() {
    let fx = Fx::new();
    let tid = id(3);
    let wt = fx.worktree(&tid);
    fx.task(&tid, &wt, json!({}));
    fs::write(wt.join("a.txt"), "edited\n").unwrap();
    auto_clean_task(&fx.ctx, &tid);
    assert!(wt.exists());
    assert_eq!(
        texts(&fx, &tid),
        vec!["Kept worktree: uncommitted changes; use --force"]
    );
}

#[test]
fn an_unreadable_strategy_is_an_error_not_a_silent_yes() {
    let fx = Fx::new();
    fs::write(fx.ctx.pacer_home.join("strategy.yaml"), "planner: [\n").unwrap();
    assert!(auto_clean_enabled(&fx.ctx).is_err());
    assert!(auto_clean_sweep(&fx.ctx, &|| false).is_err());
}

#[test]
fn a_sweep_asked_to_stop_stops_between_tasks() {
    let fx = Fx::new();
    let tid = id(4);
    let wt = fx.worktree(&tid);
    fx.task(&tid, &wt, json!({}));
    let swept = auto_clean_sweep(&fx.ctx, &|| true).unwrap().unwrap();
    assert!(swept.removed.is_empty() && wt.exists());
}

#[test]
fn a_retry_holds_every_ancestor_clean_lock_while_it_runs() {
    let fx = Fx::new();
    let (parent, child) = (id(1), id(2));
    let (a, b) = (fx.worktree(&parent), fx.worktree(&child));
    fx.task(&parent, &a, json!({"retriedBy": child}));
    fx.task(&child, &b, json!({"retryOf": parent}));
    let ids = pacer_cleanup::retry_lock_ids(&fx.ctx, &child);
    assert_eq!(ids, vec![parent.clone(), child.clone()]);
    // Inside, both locks are taken: a second, short-timeout claim on the parent's fails.
    let value = pacer_cleanup::with_clean_locks(&fx.ctx, &ids, || {
        let held = pacer_foundation::lock::with_lock(
            &fx.ctx,
            &format!("clean-{parent}"),
            pacer_foundation::lock::LockOptions {
                timeout: std::time::Duration::from_millis(150),
                ..Default::default()
            },
            || (),
        );
        assert!(held.is_err(), "the ancestor's lock was not held");
        7
    })
    .unwrap();
    assert_eq!(value, 7);
    // Released afterwards.
    assert!(pacer_cleanup::with_clean_locks(&fx.ctx, &ids, || ()).is_ok());
}

#[test]
fn a_cyclic_retry_chain_ends_the_lock_walk() {
    let fx = Fx::new();
    let (a, b, c) = (id(1), id(2), id(3));
    let (wa, wb, wc) = (fx.worktree(&a), fx.worktree(&b), fx.worktree(&c));
    // a -> b -> c -> a, and c -> b would also loop.
    fx.task(&a, &wa, json!({"retryOf": b}));
    fx.task(&b, &wb, json!({"retryOf": c}));
    fx.task(&c, &wc, json!({"retryOf": a}));
    let ids = pacer_cleanup::retry_lock_ids(&fx.ctx, &a);
    assert_eq!(ids, vec![a, b, c]);
}
