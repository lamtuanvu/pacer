#![allow(clippy::unwrap_used)]
//! R55 on temporary repositories: what the sweep removes, keeps and never touches (K1, W1
//! worktree part), including the `--force` and symlink paths.
mod support;
use pacer_cleanup::{CleanOpts, clean, clean_task};
use serde_json::json;
use std::{fs, os::unix::fs::symlink};
use support::{Fx, git, id};

const FORCE: CleanOpts = CleanOpts {
    dry_run: false,
    force: true,
};
const DRY: CleanOpts = CleanOpts {
    dry_run: true,
    force: false,
};

fn reason(r: &pacer_cleanup::CleanResult) -> String {
    r.kept.first().map(|k| k.reason.clone()).unwrap_or_default()
}

#[test]
fn a_clean_reviewed_worktree_is_removed_and_its_branch_kept() {
    let fx = Fx::new();
    let tid = id(1);
    let wt = fx.worktree(&tid);
    fx.task(&tid, &wt, json!({}));
    let runs = fx.ctx.pacer_home.join("runs").join(&tid);
    fs::create_dir_all(runs.join("1")).unwrap();
    fs::write(runs.join("1/diff.json"), "{}").unwrap();
    fs::write(runs.join("1/log.txt"), "x").unwrap();
    fs::write(runs.join("stray.txt"), "x").unwrap();
    let r = clean(&fx.ctx, CleanOpts::default());
    assert_eq!(r.removed, vec![tid.clone()], "{:?}", r.kept);
    assert!(!wt.exists());
    assert!(git(&fx.repo, &["branch", "--list", &format!("pacer/{tid}")]).contains("pacer/"));
    assert!(runs.join("1/diff.json").exists(), "review evidence stays");
    assert!(!runs.join("1/log.txt").exists() && !runs.join("stray.txt").exists());
}

#[test]
fn k1_uncommitted_changes_keep_the_worktree_until_force() {
    let fx = Fx::new();
    let tid = id(2);
    let wt = fx.worktree(&tid);
    fx.task(&tid, &wt, json!({}));
    fs::write(wt.join("a.txt"), "edited\n").unwrap();
    let r = clean_task(&fx.ctx, &tid, CleanOpts::default());
    assert!(r.removed.is_empty());
    assert_eq!(reason(&r), "uncommitted changes; use --force");
    assert!(wt.join("a.txt").exists());
    let r = clean_task(&fx.ctx, &tid, FORCE);
    assert_eq!(r.removed, vec![tid.clone()], "{:?}", r.kept);
    assert!(!wt.exists());
    assert!(!git(&fx.repo, &["branch", "--list", &format!("pacer/{tid}")]).is_empty());
}

#[test]
fn dry_run_removes_nothing_and_reports_sizes() {
    let fx = Fx::new();
    let tid = id(3);
    let wt = fx.worktree(&tid);
    fx.task(&tid, &wt, json!({}));
    fs::write(wt.join("big.bin"), vec![0u8; 4096]).unwrap();
    git(&wt, &["add", "big.bin"]);
    git(&wt, &["commit", "-q", "-m", "big"]);
    let r = clean(&fx.ctx, DRY);
    assert_eq!(r.removed, vec![tid.clone()]);
    assert!(wt.exists());
    let (_, bytes) = r.worktree_bytes.iter().find(|(i, _)| *i == tid).unwrap();
    assert!(*bytes >= 4096, "{bytes}");
}

#[test]
fn tasks_without_a_verdict_or_with_an_open_question_are_left_alone() {
    let fx = Fx::new();
    let (a, b, c) = (id(4), id(5), id(6));
    for (tid, extra) in [
        (&a, json!({"review": null})),
        (
            &b,
            json!({"state": "needs_input", "question": {"text": "?"}}),
        ),
        (&c, json!({"state": "running"})),
    ] {
        let wt = fx.worktree(tid);
        fx.task(tid, &wt, extra);
    }
    let r = clean(&fx.ctx, CleanOpts::default());
    assert!(r.removed.is_empty() && r.kept.is_empty(), "{r:?}");
    for tid in [&a, &b, &c] {
        let workdir = fx.read(tid)["run"]["workdir"].as_str().unwrap().to_owned();
        assert!(std::path::Path::new(&workdir).exists(), "{tid}");
    }
}

#[test]
fn a_retry_chain_waits_for_its_last_successor() {
    let fx = Fx::new();
    let (parent, child) = (id(7), id(8));
    let wt = fx.worktree(&parent);
    fx.task(&parent, &wt, json!({"retriedBy": child}));
    fx.task(
        &child,
        &wt,
        json!({"review": null, "state": "running", "retryOf": parent}),
    );
    let r = clean_task(&fx.ctx, &parent, CleanOpts::default());
    assert!(r.removed.is_empty() && wt.exists());
}

#[test]
fn another_task_using_the_checkout_keeps_it() {
    let fx = Fx::new();
    let (a, b) = (id(9), id(10));
    let wt = fx.worktree(&a);
    fx.task(&a, &wt, json!({}));
    fx.task(
        &b,
        &wt,
        json!({"review": null, "state": "running", "worktree": wt}),
    );
    let r = clean_task(&fx.ctx, &a, CleanOpts::default());
    assert_eq!(
        reason(&r),
        "worktree is shared with an active or unreviewed task"
    );
    assert!(wt.exists());
}

#[test]
fn a_workdir_outside_the_worktrees_folder_is_never_touched() {
    let fx = Fx::new();
    let tid = id(11);
    let outside = fx.dir.path().join("elsewhere");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "x").unwrap();
    fx.task(&tid, &outside, json!({}));
    let r = clean_task(&fx.ctx, &tid, FORCE);
    assert!(r.removed.is_empty() && r.kept.is_empty());
    assert!(outside.join("keep.txt").exists());
}

#[test]
fn a_symlinked_task_directory_is_refused_and_its_target_survives() {
    let fx = Fx::new();
    let tid = id(12);
    let wt = fx.worktree(&tid);
    let tag = wt.parent().unwrap().to_path_buf();
    let victim = fx.dir.path().join("victim");
    fs::create_dir_all(&victim).unwrap();
    fs::write(victim.join("precious.txt"), "x").unwrap();
    fs::remove_dir_all(&wt).unwrap();
    symlink(&victim, &wt).unwrap();
    fx.task(&tid, &wt, json!({}));
    let r = clean_task(&fx.ctx, &tid, FORCE);
    assert!(r.removed.is_empty());
    assert_eq!(
        reason(&r),
        "worktree path is not this task's worktree; not deleted"
    );
    assert!(victim.join("precious.txt").exists());
    // The same for a symlinked repo-tag directory.
    let moved = fx.dir.path().join("moved-tag");
    fs::remove_file(&wt).unwrap();
    fs::rename(&tag, &moved).unwrap();
    symlink(&moved, &tag).unwrap();
    let r = clean_task(&fx.ctx, &tid, FORCE);
    assert!(r.removed.is_empty(), "{r:?}");
    assert!(moved.exists());
}

#[test]
fn forced_delete_without_the_repository_never_follows_links_out() {
    let fx = Fx::new();
    let tid = id(13);
    let wt = fx.worktree(&tid);
    let outside = fx.dir.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("precious.txt"), "x").unwrap();
    symlink(&outside, wt.join("link")).unwrap();
    fx.task(&tid, &wt, json!({}));
    fs::remove_dir_all(&fx.repo).unwrap();
    let r = clean_task(&fx.ctx, &tid, CleanOpts::default());
    assert_eq!(
        reason(&r),
        "source repository is missing; use --force to delete the worktree"
    );
    assert!(wt.exists());
    let r = clean_task(&fx.ctx, &tid, FORCE);
    assert_eq!(r.removed, vec![tid], "{:?}", r.kept);
    assert!(!wt.exists());
    assert!(outside.join("precious.txt").exists());
    let leftovers: Vec<_> = fx
        .worktrees()
        .read_dir()
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".pacer-delete-")
        })
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn a_symlinked_worktrees_folder_refuses_the_direct_delete() {
    let fx = Fx::new();
    let tid = id(14);
    let wt = fx.worktree(&tid);
    let real = fx.dir.path().join("disk2");
    fs::rename(fx.worktrees(), &real).unwrap();
    symlink(&real, fx.worktrees()).unwrap();
    fx.task(&tid, &wt, json!({}));
    fs::remove_dir_all(&fx.repo).unwrap();
    let r = clean_task(&fx.ctx, &tid, FORCE);
    assert_eq!(reason(&r), "worktrees folder is a symlink; not deleted");
    assert!(real.join(wt.strip_prefix(fx.worktrees()).unwrap()).exists());
}

#[test]
fn an_unfinished_forced_cleanup_is_reported_never_deleted() {
    let fx = Fx::new();
    let leftover = fx.worktrees().join(".pacer-delete-t-x-0123456789abcdef");
    fs::create_dir_all(&leftover).unwrap();
    let r = clean(&fx.ctx, CleanOpts::default());
    assert!(
        reason(&r).starts_with("unfinished forced cleanup; not deleted, remove "),
        "{r:?}"
    );
    assert!(leftover.exists());
}

#[test]
fn a_gone_worktree_still_gets_its_run_files_pruned() {
    let fx = Fx::new();
    let tid = id(15);
    let wt = fx.worktree(&tid);
    fx.task(&tid, &wt, json!({}));
    git(
        &fx.repo,
        &["worktree", "remove", "--force", "--", wt.to_str().unwrap()],
    );
    let runs = fx.ctx.pacer_home.join("runs").join(&tid);
    fs::create_dir_all(&runs).unwrap();
    fs::write(runs.join("log.txt"), "x").unwrap();
    let r = clean_task(&fx.ctx, &tid, CleanOpts::default());
    assert_eq!(r.removed, vec![tid]);
    assert!(!runs.exists());
}

#[test]
fn remote_worktrees_are_not_cleaned_here() {
    let fx = Fx::new();
    let tid = id(16);
    let wt = fx.worktree(&tid);
    fx.task(
        &tid,
        &wt,
        json!({"run": {"mode": "new", "workdir": wt, "host": "box"}}),
    );
    let r = clean_task(&fx.ctx, &tid, FORCE);
    assert!(r.removed.is_empty() && wt.exists());
    assert!(reason(&r).contains("not cleaned by this service yet"));
}

#[test]
fn a_task_with_unreadable_messages_is_kept() {
    let fx = Fx::new();
    let tid = id(17);
    let wt = fx.worktree(&tid);
    // Resolved without a verdict and able to take a turn: its worktree depends on its messages.
    fx.task(
        &tid,
        &wt,
        json!({"review": null, "resolved": "reviewed", "run": {"mode": "new", "workdir": wt, "executor": "codex"}}),
    );
    pacer_store::TaskStore::open(&fx.ctx.pacer_home)
        .unwrap()
        .connection()
        .unwrap()
        .execute_batch("CREATE TABLE messages(id TEXT)")
        .unwrap();
    let r = clean_task(&fx.ctx, &tid, CleanOpts::default());
    assert!(r.removed.is_empty() && wt.exists(), "{r:?}");
    assert!(
        reason(&r).starts_with("could not read messages: "),
        "{}",
        reason(&r)
    );
}

#[cfg(feature = "test-seams")]
#[test]
fn a_clean_past_its_deadline_keeps_the_worktree() {
    use pacer_cleanup::{auto_clean_bounded, bounded::slow_resolve};
    let fx = Fx::new();
    let tid = id(18);
    let wt = fx.worktree(&tid);
    fx.task(&tid, &wt, json!({}));
    slow_resolve(600);
    let late = auto_clean_bounded(
        &fx.ctx,
        std::slice::from_ref(&tid),
        std::time::Duration::from_millis(100),
    );
    assert_eq!(late, vec![tid.clone()]);
    // The abandoned work finishes its slow resolve, sees the deadline and deletes nothing.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    slow_resolve(0);
    assert!(wt.exists());
    let texts: Vec<String> = pacer_store::read_activity(
        &fx.ctx,
        &pacer_store::ActivityOptions {
            task_id: Some(&tid),
            ..Default::default()
        },
    )
    .unwrap()
    .entries
    .iter()
    .map(|e| e["text"].as_str().unwrap().to_owned())
    .collect();
    assert!(
        texts.contains(&"Kept worktree: cleanup timed out; worktree may be kept".to_owned()),
        "{texts:?}"
    );
    let once = texts.iter().filter(|t| t.contains("timed out")).count();
    assert_eq!(once, 1, "{texts:?}");
    // With time to spare it cleans as before.
    let late = auto_clean_bounded(&fx.ctx, &[tid], std::time::Duration::from_secs(30));
    assert!(late.is_empty() && !wt.exists());
}

#[cfg(feature = "test-seams")]
#[test]
fn a_still_hung_path_is_probed_by_one_thread_only() {
    use pacer_cleanup::bounded::{PROBES_STARTED, canonicalize, slow_resolve};
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hung-mount").to_string_lossy().into_owned();
    slow_resolve(1500);
    let started = || {
        PROBES_STARTED
            .lock()
            .unwrap()
            .iter()
            .filter(|p| **p == path)
            .count()
    };
    assert!(canonicalize(&path, Duration::from_millis(50)).is_err());
    let second = canonicalize(&path, Duration::from_millis(50)).unwrap_err();
    assert!(second.to_string().contains("still hung"), "{second}");
    assert_eq!(started(), 1);
    std::thread::sleep(Duration::from_millis(2000));
    slow_resolve(0);
    // The probe returned, so the path may be probed again.
    let _ = canonicalize(&path, Duration::from_secs(5));
    assert_eq!(started(), 2);
}

/// A settled task that ran on a remote host and sits only in a legacy `tasks/<id>.json` (the
/// one-time import has not run) still stays forwarded, read-only; an imported copy of the same
/// id is the store's to answer.
#[test]
fn an_unimported_legacy_remote_task_counts_as_remote_work() {
    let home = tempfile::tempdir().unwrap();
    let tasks = home.path().join("tasks");
    fs::create_dir_all(&tasks).unwrap();
    assert!(!pacer_cleanup::remote_work_present(home.path()).unwrap());
    let legacy = |state: &str, run: serde_json::Value| json!({"id": id(30), "rev": 1, "state": state, "run": run});
    // Not settled, or local: nothing remote.
    for task in [
        legacy("running", json!({"host": "box"})),
        legacy("done", json!({"mode": "new", "workdir": "/w"})),
    ] {
        fs::write(tasks.join(format!("{}.json", id(30))), task.to_string()).unwrap();
        assert!(!pacer_cleanup::remote_work_present(home.path()).unwrap());
    }
    // A corrupt copy is the importer's to report.
    fs::write(tasks.join("broken.json"), "{").unwrap();
    assert!(!pacer_cleanup::remote_work_present(home.path()).unwrap());
    fs::write(
        tasks.join(format!("{}.json", id(30))),
        legacy("done", json!({"host": "box"})).to_string(),
    )
    .unwrap();
    assert!(pacer_cleanup::remote_work_present(home.path()).unwrap());
    let before = fs::read(tasks.join(format!("{}.json", id(30)))).unwrap();
    assert!(
        !home.path().join("state").exists(),
        "the check wrote nothing"
    );
    assert_eq!(
        fs::read(tasks.join(format!("{}.json", id(30)))).unwrap(),
        before
    );
}
