#![allow(clippy::unwrap_used)]
//! Disk release as a task settles (#1538, `src/tasks/settle.ts`): build output and a clean worktree
//! go before any review, the diff is saved first and the branch keeps the commits, anything that
//! may still be in use keeps its worktree, and the sweep prunes old run logs.
mod support;
use pacer_cleanup::{
    auto_clean_sweep,
    settle::{auto_settle_task, prune_run_logs, settle_task},
};
use pacer_store::{ActivityOptions, read_activity};
use serde_json::json;
use std::fs;
use support::{Fx, NOW, git, id};

fn ignoring_target(fx: &Fx) {
    fs::write(fx.repo.join(".gitignore"), "target/\nnode_modules/\n").unwrap();
    git(&fx.repo, &["add", "."]);
    git(&fx.repo, &["commit", "-q", "-m", "ignore build output"]);
}

fn fill_target(wt: &std::path::Path) {
    fs::create_dir_all(wt.join("target/debug")).unwrap();
    fs::write(
        wt.join("target/CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    )
    .unwrap();
    fs::write(wt.join("target/debug/big.o"), vec![0u8; 4096]).unwrap();
    fs::create_dir_all(wt.join("web/node_modules/x")).unwrap();
    fs::write(wt.join("web/node_modules/x/i.js"), "1").unwrap();
}

fn lines(fx: &Fx, tid: &str) -> Vec<String> {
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
fn an_unreviewed_clean_task_gives_up_its_worktree_and_keeps_its_branch_and_diff() {
    let fx = Fx::new();
    ignoring_target(&fx);
    let tid = id(1);
    let base = git(&fx.repo, &["rev-parse", "HEAD"]).trim().to_owned();
    let wt = fx.worktree(&tid);
    fs::write(wt.join("b.txt"), "two\n").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-q", "-m", "work"]);
    fill_target(&wt);
    fx.task(&tid, &wt, json!({"review": null, "baseSha": base}));
    auto_settle_task(&fx.ctx, &tid, None, true);
    assert!(!wt.exists(), "the clean worktree is removed");
    assert!(git(&fx.repo, &["branch", "--list", &format!("pacer/{tid}")]).contains(&tid));
    let diff = fx
        .ctx
        .pacer_home
        .join("runs")
        .join(&tid)
        .join("1/diff.json");
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(diff).unwrap()).unwrap();
    assert!(
        saved["patch"].as_str().unwrap().contains("b.txt"),
        "{saved}"
    );
    let said = lines(&fx, &tid).join("\n");
    assert!(
        said.contains("Settled: deleted build output (target, web/node_modules)"),
        "{said}"
    );
    assert!(
        said.contains(&format!(
            "removed the clean worktree; branch pacer/{tid} keeps its commits"
        )),
        "{said}"
    );
}

#[test]
fn build_output_goes_but_a_worktree_with_uncommitted_files_stays() {
    let fx = Fx::new();
    ignoring_target(&fx);
    let tid = id(2);
    let wt = fx.worktree(&tid);
    fill_target(&wt);
    fs::write(wt.join("notes.txt"), "mine\n").unwrap();
    fx.task(&tid, &wt, json!({"review": null}));
    let result = settle_task(&fx.ctx, &tid, None).unwrap().unwrap();
    assert_eq!(result.build_output, ["target", "web/node_modules"]);
    assert!(!result.worktree_removed);
    assert_eq!(
        result.kept.as_deref(),
        Some("uncommitted, untracked or ignored files")
    );
    assert!(wt.join("notes.txt").exists() && !wt.join("target").exists());
}

#[test]
fn an_ignored_file_other_than_build_output_keeps_the_worktree() {
    let fx = Fx::new();
    fs::write(fx.repo.join(".gitignore"), "target/\n.env\n").unwrap();
    git(&fx.repo, &["add", "."]);
    git(&fx.repo, &["commit", "-q", "-m", "ignore"]);
    let tid = id(3);
    let wt = fx.worktree(&tid);
    fs::write(wt.join(".env"), "KEY=1\n").unwrap();
    fx.task(&tid, &wt, json!({"review": null}));
    let result = settle_task(&fx.ctx, &tid, None).unwrap().unwrap();
    assert!(!result.worktree_removed);
    assert!(wt.join(".env").exists());
}

#[test]
fn a_task_another_one_still_uses_or_that_is_not_final_keeps_everything() {
    let fx = Fx::new();
    ignoring_target(&fx);
    let (shared, running) = (id(4), id(5));
    let wt = fx.worktree(&shared);
    fill_target(&wt);
    fx.task(&shared, &wt, json!({"review": null}));
    // A running task whose run is in the same checkout holds it.
    fx.task(&running, &wt, json!({"review": null, "state": "running"}));
    assert_eq!(settle_task(&fx.ctx, &shared, None).unwrap(), None);
    assert!(wt.join("target").exists());
    // A task that has not settled is not touched.
    assert_eq!(settle_task(&fx.ctx, &running, None).unwrap(), None);
    assert!(wt.exists());
}

#[test]
fn a_detached_head_keeps_the_worktree() {
    let fx = Fx::new();
    let tid = id(6);
    let wt = fx.worktree(&tid);
    git(&wt, &["checkout", "-q", "--detach"]);
    fx.task(&tid, &wt, json!({"review": null}));
    let result = settle_task(&fx.ctx, &tid, None).unwrap().unwrap();
    assert_eq!(result.kept.as_deref(), Some("HEAD is detached"));
    assert!(wt.exists());
}

#[test]
fn auto_clean_false_turns_settling_off() {
    let fx = Fx::new();
    let tid = id(7);
    let wt = fx.worktree(&tid);
    fx.task(&tid, &wt, json!({"review": null}));
    fx.strategy("  auto_clean: false\n");
    auto_settle_task(&fx.ctx, &tid, None, true);
    assert!(wt.exists());
}

#[test]
fn the_sweep_settles_unreviewed_tasks_and_prunes_old_run_logs() {
    let fx = Fx::new();
    let (a, b, c) = (id(8), id(9), id(10));
    let wt = fx.worktree(&a);
    fx.task(&a, &wt, json!({"review": null}));
    for (task, at) in [(&b, 70_000.0), (&c, 60_000.0)] {
        fx.task(
            task,
            &fx.worktrees().join("none"),
            json!({"settledAt": NOW - at, "run": null}),
        );
    }
    for task in [&a, &b, &c] {
        let dir = fx.ctx.pacer_home.join("runs").join(task).join("1");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("diff.json"), "{}").unwrap();
        fs::write(dir.join("stderr"), "log").unwrap();
    }
    fx.strategy("  run_log_max: 2\n");
    assert!(auto_clean_sweep(&fx.ctx, &|| false).unwrap().is_some());
    assert!(!wt.exists(), "a: settled by the sweep");
    // Newest two keep their logs: a settled at NOW - 80000, b at -70000, c at -60000 => a is the oldest.
    let log = |task: &str| {
        fx.ctx
            .pacer_home
            .join("runs")
            .join(task)
            .join("1/stderr")
            .exists()
    };
    assert!(log(&b) && log(&c) && !log(&a));
    assert!(
        fx.ctx
            .pacer_home
            .join("runs")
            .join(&a)
            .join("1/diff.json")
            .exists(),
        "diff.json stays"
    );
}

#[test]
fn run_logs_are_pruned_by_age_and_zero_turns_a_limit_off() {
    let fx = Fx::new();
    let (old, recent, running) = (id(11), id(12), id(13));
    fx.task(&old, &fx.worktrees().join("none"), json!({"createdAt": NOW - 30.0 * 86_400.0, "settledAt": NOW - 20.0 * 86_400.0, "attempts": [], "run": null}));
    fx.task(&recent, &fx.worktrees().join("none"), json!({"createdAt": NOW - 30.0 * 86_400.0, "settledAt": NOW - 86_400.0, "attempts": [], "run": null}));
    fx.task(
        &running,
        &fx.worktrees().join("none"),
        json!({"state": "running", "run": null}),
    );
    for task in [&old, &recent, &running] {
        let dir = fx.ctx.pacer_home.join("runs").join(task).join("1");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("stderr"), "log").unwrap();
    }
    // A folder that is no task's is never pruned.
    fs::create_dir_all(fx.ctx.pacer_home.join("runs/assistant-turn")).unwrap();
    assert_eq!(prune_run_logs(&fx.ctx, 0, 0), Vec::<String>::new());
    assert_eq!(prune_run_logs(&fx.ctx, 7, 0), vec![old.clone()]);
    assert!(fx.ctx.pacer_home.join("runs").join(&recent).exists());
    assert!(fx.ctx.pacer_home.join("runs").join(&running).exists());
    assert!(fx.ctx.pacer_home.join("runs/assistant-turn").exists());
}

#[test]
fn a_claimed_or_driving_takeover_keeps_the_checkout_its_pty_starts_in() {
    let fx = Fx::new();
    for (n, state) in [(7, "starting"), (8, "driving"), (9, "handing_back")] {
        let tid = id(n);
        let wt = fx.worktree(&tid);
        fx.task(
            &tid,
            &wt,
            json!({"review": null, "takeover": {"state": state}}),
        );
        assert!(
            settle_task(&fx.ctx, &tid, None).unwrap().is_none(),
            "{state}"
        );
        assert!(wt.exists(), "{state}");
    }
}

#[test]
fn run_log_limits_default_and_fall_back_whole_when_a_value_is_invalid() {
    use pacer_cleanup::settle::run_log_limits;
    let fx = Fx::new();
    assert_eq!(run_log_limits(&fx.ctx.pacer_home), (7, 200));
    fx.strategy("  run_log_days: 30\n  run_log_max: 0\n");
    assert_eq!(run_log_limits(&fx.ctx.pacer_home), (30, 0));
    // TypeScript refuses the whole section for a fraction, a negative or a too-large value.
    for bad in [
        "  run_log_days: 1.5\n  run_log_max: 5\n",
        "  run_log_days: -1\n  run_log_max: 5\n",
        "  run_log_days: 3651\n  run_log_max: 5\n",
    ] {
        fx.strategy(bad);
        assert_eq!(run_log_limits(&fx.ctx.pacer_home), (7, 200), "{bad}");
    }
}
