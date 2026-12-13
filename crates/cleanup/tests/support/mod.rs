#![allow(clippy::unwrap_used, dead_code)]
//! Temporary repositories, homes and task records for the cleanup tests. Nothing here touches
//! a real home or repository.
use pacer_foundation::Ctx;
use pacer_repos::{RepoInfo, create_task_worktree};
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub const NOW: f64 = 2_000_000_000.0;

pub struct Fx {
    pub dir: tempfile::TempDir,
    pub repo: PathBuf,
    pub ctx: Ctx,
}

pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

pub fn id(n: usize) -> String {
    format!("t-20261029-100000-{n:04x}")
}

impl Fx {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let pacer_home = home.join(".pacer");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&pacer_home).unwrap();
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "t@example.test"]);
        git(&repo, &["config", "user.name", "t"]);
        fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let ctx = Ctx::with(home, pacer_home, HashMap::new(), NOW);
        Self { dir, repo, ctx }
    }

    pub fn worktrees(&self) -> PathBuf {
        self.ctx.pacer_home.join("worktrees")
    }

    pub fn strategy(&self, execution: &str) {
        fs::write(
            self.ctx.pacer_home.join("strategy.yaml"),
            format!("planner: claude-code\naccounts:\n  claude-code: {{kind: claude}}\nexecution:\n{execution}"),
        )
        .unwrap();
    }

    /// A real task worktree on `pacer/<id>`; returns its path.
    pub fn worktree(&self, id: &str) -> PathBuf {
        let info = RepoInfo {
            top: self.repo.to_string_lossy().into_owned(),
            sub: String::new(),
        };
        create_task_worktree(&self.ctx.pacer_home, &info, id, "HEAD")
            .unwrap()
            .path
    }

    /// A settled, reviewed task whose run used `workdir`.
    pub fn task(&self, id: &str, workdir: &Path, extra: Value) {
        let mut task = json!({
            "id": id, "rev": 1, "state": "done", "createdAt": NOW - 90_000.0, "settledAt": NOW - 80_000.0,
            "brief": {"repo": self.repo}, "attempts": [{"startedAt": NOW - 90_000.0, "endedAt": NOW - 80_000.0}],
            "run": {"mode": "new", "workdir": workdir}, "review": {"verdict": "accepted"},
        });
        for (k, v) in extra.as_object().unwrap() {
            task[k] = v.clone();
        }
        TaskStore::open(&self.ctx.pacer_home)
            .unwrap()
            .insert(&task, NOW - 80_000.0)
            .unwrap();
    }

    pub fn read(&self, id: &str) -> Value {
        TaskStore::open(&self.ctx.pacer_home)
            .unwrap()
            .read(id)
            .unwrap()
            .unwrap()
    }
}
