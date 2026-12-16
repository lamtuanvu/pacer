#![allow(clippy::unwrap_used)]
use super::*;
use crate::{GitRunResult, TaskDiffError};
use std::cell::RefCell;

struct Fake {
    replies: RefCell<Vec<Result<GitRunResult, TaskDiffError>>>,
    seen: RefCell<Vec<(Vec<String>, u64)>>,
}

impl Fake {
    fn new(replies: Vec<Result<GitRunResult, TaskDiffError>>) -> Self {
        Self {
            replies: RefCell::new(replies.into_iter().rev().collect()),
            seen: RefCell::default(),
        }
    }
}

impl GitRun for Fake {
    fn run(&self, argv: &[String], timeout_ms: u64) -> Result<GitRunResult, TaskDiffError> {
        self.seen.borrow_mut().push((argv.to_vec(), timeout_ms));
        self.replies
            .borrow_mut()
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
    assert!(git.seen.borrow().iter().all(|(_, ms)| *ms == 250));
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
    assert_eq!(git.seen.borrow().len(), 3);
}

#[test]
fn a_current_mode_branch_comes_from_git() {
    let dir = tempfile::tempdir().unwrap();
    let git = Fake::new(vec![ok(""), ok(""), ok(""), ok("feature/x\n")]);
    let summary = git_summary(dir.path(), &current_task(dir.path()), &git);
    assert_eq!(summary.branch.as_deref(), Some("feature/x"));
    let (argv, ms) = git.seen.borrow().last().cloned().unwrap();
    assert_eq!(&argv[argv.len() - 2..], ["branch", "--show-current"]);
    assert_eq!(ms, 250);
    // A detached HEAD prints nothing: ready, no branch.
    let git = Fake::new(vec![ok(""), ok(""), ok(""), ok("\n")]);
    let summary = git_summary(dir.path(), &current_task(dir.path()), &git);
    assert!(summary.branch_ready && summary.branch.is_none());
}

#[test]
fn work_overlay_reads_the_node_and_the_human_root() {
    let db = Connection::open_in_memory().unwrap();
    let task = json!({"id":"r","origin":"human"});
    assert!(work_overlay(&db, &task).is_none());
    db.execute_batch(
        "CREATE TABLE work_nodes(task_id TEXT PRIMARY KEY, parent_id TEXT, root_id TEXT NOT NULL, depth INTEGER NOT NULL, options TEXT NOT NULL);
         INSERT INTO work_nodes VALUES('r',NULL,'r',0,'{\"allowDelegation\":true}');
         INSERT INTO work_nodes VALUES('c','r','r',1,'{}');",
    )
    .unwrap();
    assert_eq!(
        work_overlay(&db, &task).unwrap(),
        json!({"rootId":"r","parentId":null,"depth":0,"allowDelegation":true,"userStarted":true})
    );
    // A child is never a user-started root; no allowDelegation is no key.
    let child = json!({"id":"c","origin":"human"});
    assert_eq!(
        work_overlay(&db, &child).unwrap(),
        json!({"rootId":"r","parentId":"r","depth":1})
    );
    assert!(work_overlay(&db, &json!({"id":"x"})).is_none());
}
