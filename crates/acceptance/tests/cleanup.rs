#![allow(clippy::unwrap_used)]
//! S1.12 scenarios with the core off: K1 (a dirty worktree is kept), K2 (an old reviewed task
//! is archived, `restore` reverses it), W1's worktree part (a verdict-settled task loses its
//! worktree and keeps its branch), W2 (`auto_clean: false` on the stdio door) and P7 for
//! `archive/**`.
use pacer_acceptance::{Mode, Opts, Sandbox, Service};
use pacer_foundation::Ctx;
use pacer_repos::{RepoInfo, create_task_worktree};
use pacer_store::{ActivityOptions, read_activity};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude-code: {kind: claude}\n";

fn sandbox(execution: &str) -> Sandbox {
    Sandbox::new(Opts {
        mode: Mode::CoreOff,
        strategy_yaml: Some(format!("{STRATEGY}execution:\n{execution}")),
    })
}

fn id(n: usize) -> String {
    format!("t-20261029-100000-{n:04x}")
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// A settled task whose run used a real worktree of the sandbox repository.
fn seed(sb: &Sandbox, n: usize, extra: Value) -> PathBuf {
    let tid = id(n);
    let info = RepoInfo {
        top: sb.repo().to_string_lossy().into_owned(),
        sub: String::new(),
    };
    let wt = create_task_worktree(&sb.pacer_home(), &info, &tid, "HEAD")
        .unwrap()
        .path;
    let settled = now() - 3_600.0;
    let mut task = json!({
        "id": tid, "rev": 2, "state": "done", "createdAt": settled - 60.0, "settledAt": settled,
        "brief": {"repo": sb.repo(), "goal": "g"},
        "attempts": [{"startedAt": settled - 60.0, "endedAt": settled}], "executor": "codex",
        "run": {"mode": "new", "workdir": wt},
    });
    for (k, v) in extra.as_object().unwrap() {
        task[k] = v.clone();
    }
    let path = sb.pacer_home().join(format!("tasks/{tid}.json"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(&task).unwrap()).unwrap();
    wt
}

fn branch_exists(sb: &Sandbox, n: usize) -> bool {
    let out = Command::new("git")
        .arg("-C")
        .arg(sb.repo())
        .args(["branch", "--list", &format!("pacer/{}", id(n))])
        .output()
        .unwrap();
    !out.stdout.is_empty()
}

fn result(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn texts(sb: &Sandbox, n: usize) -> Vec<String> {
    let ctx = Ctx::with(sb.home(), sb.pacer_home(), HashMap::new(), now());
    let tid = id(n);
    read_activity(
        &ctx,
        &ActivityOptions {
            task_id: Some(&tid),
            ..Default::default()
        },
    )
    .unwrap()
    .entries
    .iter()
    .filter_map(|e| e["text"].as_str().map(str::to_owned))
    .collect()
}

#[test]
fn w2_dismiss_with_auto_clean_false_keeps_the_worktree_on_the_stdio_door() {
    let sb = sandbox("  auto_clean: false\n");
    let wt = seed(&sb, 1, json!({}));
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("task.dismiss", json!({"ids": [id(1)]}));
    assert_eq!(reply["result"]["dismissed"], json!([id(1)]), "{reply}");
    assert!(wt.exists(), "W2: auto_clean false keeps the worktree");
    assert!(branch_exists(&sb, 1));
    assert_eq!(rpc.finish(), Some(0));
    assert!(!sb.marker_present());
}

#[test]
fn w1_and_k1_dismiss_removes_a_clean_worktree_and_keeps_a_dirty_one() {
    let sb = sandbox("  auto_clean: true\n");
    let clean = seed(&sb, 1, json!({}));
    let dirty = seed(&sb, 2, json!({}));
    fs::write(dirty.join("README.md"), "edited\n").unwrap();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("task.dismiss", json!({"ids": [id(1), id(2)]}));
    assert_eq!(
        reply["result"]["dismissed"],
        json!([id(1), id(2)]),
        "{reply}"
    );
    assert!(!clean.exists());
    assert!(branch_exists(&sb, 1), "the branch stays");
    assert!(dirty.exists());
    assert!(
        texts(&sb, 2).contains(&"Kept worktree: uncommitted changes; use --force".to_owned()),
        "{:?}",
        texts(&sb, 2)
    );
    assert_eq!(rpc.finish(), Some(0));
    assert!(!sb.marker_present());
}

#[test]
fn the_service_sweeps_and_archives_k1_k2_p7() {
    let mut sb = sandbox("  auto_clean: true\n");
    // Reads of other ops go through the plugin registry, which notes a core link it cannot make.
    sb.allow_core_reach("plugin core link");
    let review = json!({"review": {"at": now() - 60.0}, "resolved": "reviewed"});
    let clean = seed(&sb, 1, review.clone());
    let dirty = seed(&sb, 2, review);
    fs::write(dirty.join("README.md"), "edited\n").unwrap();
    // K2: settled 15 days ago, reviewed, no worktree, with a log to compress.
    let old = now() - 15.0 * 86_400.0;
    let path = sb.pacer_home().join(format!("tasks/{}.json", id(3)));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        json!({
            "id": id(3), "rev": 2, "state": "done", "createdAt": old - 60.0, "settledAt": old,
            "brief": {"repo": sb.repo(), "goal": "g"}, "attempts": [{"startedAt": old - 60.0, "endedAt": old}],
            "executor": "codex", "review": {"at": old + 60.0},
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        sb.pacer_home().join(format!("tasks/{}.log", id(3))),
        "line\n".repeat(100),
    )
    .unwrap();

    let service = sb.serve();
    let swept = sb.wait_until(Duration::from_secs(30), || {
        !clean.exists()
            && sb.http(&service, "task.get", json!({"id": id(3)})).json()["result"]["archived"]
                == json!(true)
    });
    assert!(swept, "sweep and retention did not both run");
    assert!(dirty.exists(), "K1: uncommitted changes keep the worktree");
    assert!(branch_exists(&sb, 1));

    // P7: archive/** is private.
    let archive = sb.pacer_home().join("archive");
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let mut stack = vec![archive.clone()];
    let mut files = 0;
    while let Some(dir) = stack.pop() {
        assert_eq!(mode(&dir), 0o700, "{}", dir.display());
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                stack.push(entry.path());
            } else {
                files += 1;
                assert_eq!(mode(&entry.path()), 0o600, "{}", entry.path().display());
            }
        }
    }
    assert!(files > 0);

    let restored = result(&sb, &service, "task.restore", json!({"id": id(3)}));
    assert_eq!(restored["task_id"], id(3), "{restored}");
    assert_ne!(
        result(&sb, &service, "task.get", json!({"id": id(3)}))["archived"],
        json!(true)
    );
    assert!(!sb.marker_present());
}
