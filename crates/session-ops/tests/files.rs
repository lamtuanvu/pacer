//! `session.file.read` private-state and file-type rules (`src/session/files.ts`, `openat.ts`).
#![allow(clippy::unwrap_used)]

use pacer_foundation::Ctx;
use pacer_foundation::api::Code;
use pacer_session_ops::files::read_session_file;
use serde_json::json;
use std::collections::HashMap;
use std::fs;

const TASK: &str = "t-20261027-120000-abcd";
const OTHER: &str = "t-20261027-120001-beef";

struct Fixture {
    dir: tempfile::TempDir,
    ctx: Ctx,
}

/// `workdir_rel` is relative to the pacer home, or to the home directory when it starts with `~/`.
fn fixture(workdir_rel: &str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(dir.path()).unwrap();
    let pacer_home = home.join(".pacer");
    let workdir = match workdir_rel.strip_prefix("~/") {
        Some(rel) => home.join(rel),
        None => pacer_home.join(workdir_rel),
    };
    fs::create_dir_all(&workdir).unwrap();
    fs::create_dir_all(pacer_home.join("tasks")).unwrap();
    let task = json!({
        "id": TASK, "rev": 1, "state": "running", "createdAt": 1,
        "brief": {"goal": "view", "repo": workdir.to_string_lossy()},
        "attempts": [],
        "run": {
            "attempt": 1, "workdir": workdir.to_string_lossy(),
            "dir": pacer_home.join("runs").join(TASK).join("1").to_string_lossy(),
            "host": null, "mode": "current"
        }
    });
    fs::write(
        pacer_home.join("tasks").join(format!("{TASK}.json")),
        serde_json::to_vec(&task).unwrap(),
    )
    .unwrap();
    pacer_store::TaskStore::open(&pacer_home)
        .unwrap()
        .reconcile_json()
        .unwrap();
    let mut env = HashMap::new();
    env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
    let ctx = Ctx::with(home, pacer_home, env, 1.0);
    Fixture { dir, ctx }
}

impl Fixture {
    fn workdir(&self, rel: &str) -> std::path::PathBuf {
        match rel.strip_prefix("~/") {
            Some(rel) => self.ctx.home.join(rel),
            None => self.ctx.pacer_home.join(rel),
        }
    }
    fn read(&self, reference: &str) -> Result<serde_json::Value, (Code, String)> {
        read_session_file(&self.ctx, TASK, 1.0, reference).map_err(|e| (e.code, e.message))
    }
}

fn own() -> String {
    format!("worktrees/repo-0123abcd/{TASK}")
}

#[test]
fn own_task_worktree_is_readable() {
    let f = fixture(&own());
    fs::write(f.workdir(&own()).join("README.md"), "# Hi\n").unwrap();
    let out = f.read("README.md").unwrap();
    assert_eq!(out["text"], "# Hi\n");
    assert_eq!(out["kind"], "markdown");
}

#[test]
fn other_pacer_state_is_refused() {
    let private = "Private Pacer state cannot be previewed".to_owned();
    // Another task id shape under the real worktrees dir but a bad repo tag.
    for rel in [
        format!("worktrees/repo/{TASK}"),
        format!("worktrees/repo-0123abc/{TASK}"),
        format!("worktrees/repo-0123abcd/{OTHER}x"),
        "worktrees/repo-0123abcd".to_owned(),
        format!("state/worktrees/repo-0123abcd/{TASK}"),
        "runs".to_owned(),
    ] {
        let f = fixture(&rel);
        fs::write(f.workdir(&rel).join("README.md"), "secret").unwrap();
        assert_eq!(
            f.read("README.md"),
            Err((Code::NotAllowed, private.clone())),
            "{rel}"
        );
    }
}

#[test]
fn symlink_out_of_the_workspace_is_refused() {
    let f = fixture(&own());
    let outside = f.dir.path().join("outside.txt");
    fs::write(&outside, "outside").unwrap();
    std::os::unix::fs::symlink(&outside, f.workdir(&own()).join("link.txt")).unwrap();
    let err = f.read("link.txt").unwrap_err();
    assert_eq!(err.0, Code::NotAllowed);
}

#[test]
fn non_regular_files_are_refused() {
    let f = fixture("~/repo");
    let root = f.workdir("~/repo");
    fs::write(root.join("ok.txt"), "fine").unwrap();
    assert_eq!(f.read("ok.txt").unwrap()["text"], "fine");
    fs::create_dir(root.join("dir")).unwrap();
    let fifo = root.join("pipe");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    let sock = root.join("sock");
    let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let want = (
        Code::NotAllowed,
        "File is unavailable or cannot be previewed".to_owned(),
    );
    for name in ["dir", "pipe", "sock"] {
        assert_eq!(f.read(name), Err(want.clone()), "{name}");
    }
}
