#![allow(clippy::unwrap_used)]
use super::*;
use crate::{GitRunResult, TaskDiffError};
use std::sync::Mutex;

struct Fake {
    replies: Mutex<Vec<Result<GitRunResult, TaskDiffError>>>,
    seen: Mutex<Vec<(Vec<String>, u64)>>,
    /// The answer to `branch --show-current`, which runs beside the diff reads.
    branch: Mutex<Option<Result<GitRunResult, TaskDiffError>>>,
}

impl Fake {
    fn new(replies: Vec<Result<GitRunResult, TaskDiffError>>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().rev().collect()),
            seen: Mutex::default(),
            branch: Mutex::default(),
        }
    }
}

impl GitRun for Fake {
    fn run(&self, argv: &[String], timeout_ms: u64) -> Result<GitRunResult, TaskDiffError> {
        self.seen.lock().unwrap().push((argv.to_vec(), timeout_ms));
        if argv.iter().any(|a| a == "--show-current") {
            return self
                .branch
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| Err(TaskDiffError::Git("no reply".into())));
        }
        self.replies
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_else(|| Err(TaskDiffError::Git("no reply".into())))
    }
}

fn ok(stdout: &str) -> Result<GitRunResult, TaskDiffError> {
    Ok(GitRunResult {
        code: 0,
        stdout: stdout.into(),
        stderr: String::new(),
    })
}

fn timed_out() -> Result<GitRunResult, TaskDiffError> {
    Err(TaskDiffError::Git("git read timed out".into()))
}

fn current_task(dir: &Path) -> Value {
    json!({"id":"t-1","run":{"mode":"current","workdir":dir},"brief":{"repo":dir}})
}

#[test]
fn a_timed_out_git_read_makes_files_and_branch_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let git = Fake::new(vec![timed_out(), timed_out()]);
    let summary = git_summary(dir.path(), &current_task(dir.path()), &git);
    assert!(!summary.files_ready && summary.files.is_empty());
    assert!(!summary.branch_ready && summary.branch.is_none());
    // Every read carries the summary bound, not the 10 s full-diff one.
    assert!(git.seen.lock().unwrap().iter().all(|(_, ms)| *ms == 250));
}

#[test]
fn a_missing_worktree_is_unavailable_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let gone = dir.path().join("gone");
    let git = Fake::new(vec![]);
    let summary = git_summary(dir.path(), &current_task(&gone), &git);
    assert!(!summary.files_ready);
    assert!(!summary.branch_ready);
}

#[test]
fn files_merge_untracked_as_added_and_a_known_branch_needs_no_git() {
    let dir = tempfile::tempdir().unwrap();
    // name-status, numstat, untracked, for a new-mode task (branch known).
    let git = Fake::new(vec![
        ok("M\0a.txt\0"),
        ok("1\t2\ta.txt\0"),
        ok("b.txt\0a.txt\0"),
    ]);
    let task = json!({"id":"t-9","run":{"mode":"new","workdir":dir.path()},"brief":{"repo":dir.path()},"baseSha":"abc"});
    let summary = git_summary(dir.path(), &task, &git);
    assert!(summary.files_ready && summary.branch_ready);
    assert_eq!(summary.branch.as_deref(), Some("pacer/t-9"));
    assert_eq!(
        summary.files,
        vec![
            json!({"path":"a.txt","status":"modified","added":1,"removed":2,"binary":false}),
            json!({"path":"b.txt","status":"added","added":0,"removed":0,"binary":false}),
        ]
    );
    assert_eq!(git.seen.lock().unwrap().len(), 3);
}

#[test]
fn a_current_mode_branch_comes_from_git() {
    let dir = tempfile::tempdir().unwrap();
    let git = Fake::new(vec![ok(""), ok(""), ok("")]);
    *git.branch.lock().unwrap() = Some(ok("feature/x\n"));
    let summary = git_summary(dir.path(), &current_task(dir.path()), &git);
    assert_eq!(summary.branch.as_deref(), Some("feature/x"));
    let (argv, ms) = git
        .seen
        .lock()
        .unwrap()
        .iter()
        .find(|(a, _)| a.iter().any(|x| x == "--show-current"))
        .cloned()
        .unwrap();
    assert_eq!(&argv[argv.len() - 2..], ["branch", "--show-current"]);
    assert_eq!(ms, 250);
    // A detached HEAD prints nothing: ready, no branch.
    let git = Fake::new(vec![ok(""), ok(""), ok("")]);
    *git.branch.lock().unwrap() = Some(ok("\n"));
    let summary = git_summary(dir.path(), &current_task(dir.path()), &git);
    assert!(summary.branch_ready && summary.branch.is_none());
}

#[test]
fn a_host_task_never_reads_the_local_checkout_for_its_branch() {
    let dir = tempfile::tempdir().unwrap();
    // `run.host` set, no remote branch, a host-named result worktree: git cannot read it, so the
    // branch is unavailable, as in `gitSummary` (task-detail.ts:97).
    let task = json!({"id":"t-h","state":"done","run":{"mode":"current","host":"box"},
        "result":{"worktree":"box:/srv/wt"},"brief":{"repo":dir.path()}});
    let git = Fake::new(vec![]);
    *git.branch.lock().unwrap() = Some(Ok(GitRunResult {
        code: 128,
        stdout: String::new(),
        stderr: "fatal".into(),
    }));
    let summary = git_summary(dir.path(), &task, &git);
    assert!(!summary.branch_ready && summary.branch.is_none());
    let (argv, _) = git
        .seen
        .lock()
        .unwrap()
        .iter()
        .find(|(a, _)| a.iter().any(|x| x == "--show-current"))
        .cloned()
        .unwrap();
    assert!(argv.contains(&"box:/srv/wt".to_owned()), "{argv:?}");
    // A remote branch wins over any git read.
    let task = json!({"id":"t-h","run":{"mode":"current","host":"box","remoteBranch":"feat/r"},"brief":{"repo":dir.path()}});
    let summary = git_summary(dir.path(), &task, &Fake::new(vec![]));
    assert_eq!(summary.branch.as_deref(), Some("feat/r"));
    assert!(summary.branch_ready);
}

#[test]
fn a_path_remembered_as_unreachable_starts_no_git() {
    let dir = tempfile::tempdir().unwrap();
    let task = current_task(dir.path());
    let worktree = dir.path().to_string_lossy().into_owned();
    crate::task_diff::mark_unreachable(&worktree);
    let git = Fake::new(vec![ok(""), ok(""), ok("")]);
    *git.branch.lock().unwrap() = Some(ok("main\n"));
    assert_eq!(current_branch(&task, &git), (None, false));
    assert!(git.seen.lock().unwrap().is_empty());
}

#[test]
fn a_timed_out_branch_read_is_remembered_so_the_next_one_starts_no_git() {
    let dir = tempfile::tempdir().unwrap();
    let task = current_task(dir.path());
    let git = Fake::new(vec![]);
    *git.branch.lock().unwrap() = Some(timed_out());
    assert_eq!(current_branch(&task, &git), (None, false));
    assert_eq!(git.seen.lock().unwrap().len(), 1);
    *git.branch.lock().unwrap() = Some(ok("main\n"));
    for _ in 0..5 {
        assert_eq!(current_branch(&task, &git), (None, false));
    }
    assert_eq!(git.seen.lock().unwrap().len(), 1, "a git started");
}
