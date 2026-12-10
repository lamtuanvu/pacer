#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S1.7 scenarios on the sandbox repository and its bare origin: E8 (a dirty repository with
//! `worktree: current`) and the verify part of E7 (the evidence a failed turn with changes
//! leaves). The service has no caller for these yet, so they run the libraries directly; the
//! end-to-end rows run at the S1.9 join.
use pacer_acceptance::{Opts, Sandbox};
use pacer_exec::verify::verify_repo;
use pacer_repos::{
    BaseBrief, Mode, PlacementTask, RepoInfo, Requested, WorktreeMode, create_task_worktree,
    placement_refusal, remove_task_worktree, resolve_placement, resolve_worktree_base,
    task_worktree_path, worktree_dirty,
};
use std::{collections::HashMap, fs, time::Duration};

fn env() -> HashMap<String, String> {
    let mut env = HashMap::new();
    env.insert("PATH".to_owned(), std::env::var("PATH").unwrap_or_default());
    env
}

fn auto_task<'a>() -> PlacementTask<'a> {
    PlacementTask {
        research: false,
        requested: Requested::Auto,
        reason: None,
        goal: Some("fix the bug"),
        context: None,
        scope: None,
    }
}

#[test]
fn e8_a_dirty_repository_with_worktree_current_is_refused() {
    let sb = Sandbox::new(Opts::core_off());
    let repo = sb.repo();
    let top = repo.to_str().unwrap();
    assert_eq!(worktree_dirty(top), Some(false));
    let clean = resolve_placement(&auto_task(), WorktreeMode::Current, false, false);
    assert_eq!(placement_refusal(&clean, false, false, false), None);

    fs::write(repo.join("README.md"), "edited\n").unwrap();
    let dirty = worktree_dirty(top) == Some(true);
    assert!(dirty);
    let placed = resolve_placement(&auto_task(), WorktreeMode::Current, false, dirty);
    assert_eq!(
        (placed.mode, placed.why.as_str()),
        (Mode::Current, "strategy default")
    );
    assert_eq!(
        placement_refusal(&placed, false, false, dirty),
        Some("current worktree has uncommitted changes")
    );
    // The default strategy isolates the task instead, from origin, without the edit.
    let isolated = resolve_placement(&auto_task(), WorktreeMode::NewChild, false, dirty);
    assert_eq!(isolated.mode, Mode::New);
    assert_eq!(placement_refusal(&isolated, false, false, dirty), None);
}

#[test]
fn e7_verify_a_task_worktree_with_changes_and_a_failing_acceptance() {
    let sb = Sandbox::new(Opts::core_off());
    let repo = sb.repo();
    let top = repo.to_str().unwrap().to_owned();
    // Base: nothing in the brief, no configuration: origin's default after a fetch.
    let base = resolve_worktree_base(&top, &BaseBrief::default(), None, false).unwrap();
    assert_eq!(base.base, "origin/main");
    let info = RepoInfo {
        top: top.clone(),
        sub: String::new(),
    };
    let w = create_task_worktree(&sb.pacer_home(), &info, "e7", &base.sha).unwrap();
    assert_eq!(w.path, task_worktree_path(&sb.pacer_home(), &top, "e7"));
    assert!(w.path.starts_with(sb.pacer_home().join("worktrees")));
    let workdir = w.workdir.to_str().unwrap();

    // The agent's turn failed after editing the README and adding a file.
    fs::write(w.path.join("README.md"), "edited by the agent\n").unwrap();
    fs::write(w.path.join("notes.txt"), "x").unwrap();
    let v = verify_repo(
        workdir,
        Some("echo '1 passed'; echo '2 failed' >&2; exit 1"),
        &env(),
        Duration::from_secs(60),
        false,
    );
    assert!(
        v.files.contains("README.md") && v.files.ends_with("untracked: notes.txt"),
        "{}",
        v.files
    );
    let a = v.acceptance.unwrap();
    assert!(!a.passed);
    assert_eq!(
        (a.exit_code, a.summary.as_deref()),
        (1, Some("1 passed \u{b7} 2 failed"))
    );

    // Removal keeps the branch for the retry.
    remove_task_worktree(&top, workdir, true).unwrap();
    assert!(!w.path.exists());
    assert!(
        sb.run_on_path(
            "git",
            &["-C", &top, "rev-parse", "--verify", "refs/heads/pacer/e7"]
        )
        .code
            == 0
    );
}
