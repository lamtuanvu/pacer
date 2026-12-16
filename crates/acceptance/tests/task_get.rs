#![allow(clippy::unwrap_used)]
//! S1.18c1: native `task.get` composes the TypeScript enrichment of
//! `src/core/task-detail.ts` (`taskDetailEnrichment`, lines 120-160, and `gitSummary`, 90-118)
//! with the core off: git files and branch, `work` (replacing `managedSkip`), the retry options
//! and `policyError`, and `current_attempt`. Tokens and the activity tail are S1.18c2, so
//! `derived` still marks them. Stubs only; `HOME` and `PACER_HOME` are temporary.
use pacer_acceptance::{Mode, Opts, Sandbox, Service};
use pacer_lifecycle::{AdmissionState, work_grants};
use pacer_repos::{RepoInfo, create_task_worktree};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\n  codex: {}\nrouting:\n  - default: [claude-code, codex]\n";

fn sandbox() -> Sandbox {
    Sandbox::new(Opts {
        mode: Mode::CoreOff,
        strategy_yaml: Some(STRATEGY.into()),
    })
}

fn id(n: usize) -> String {
    format!("t-20261029-100000-{n:04x}")
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A failed task that ran on `claude-code` in a real worktree of the sandbox repository.
fn seed_failed(sb: &Sandbox, n: usize, run: Value, extra: Value) {
    let settled = now() - 3_600.0;
    let mut task = json!({
        "id": id(n), "rev": 2, "state": "failed", "createdAt": settled - 60.0, "settledAt": settled,
        "kind": "feature", "executor": "claude-code",
        "brief": {"repo": sb.repo(), "goal": "g"},
        "attempts": [{"startedAt": settled - 60.0, "endedAt": settled, "executor": "claude-code", "exitCode": 1}],
        "run": run,
    });
    for (k, v) in extra.as_object().unwrap() {
        task[k] = v.clone();
    }
    let path = sb.pacer_home().join(format!("tasks/{}.json", id(n)));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(&task).unwrap()).unwrap();
}

fn worktree(sb: &Sandbox, n: usize) -> PathBuf {
    let info = RepoInfo {
        top: sb.repo().to_string_lossy().into_owned(),
        sub: String::new(),
    };
    create_task_worktree(&sb.pacer_home(), &info, &id(n), "HEAD")
        .unwrap()
        .path
}

fn get(sb: &Sandbox, service: &Service, task: &str) -> Value {
    let reply = sb.http(service, "task.get", json!({"id": task}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()["result"].clone()
}

fn open_state(sb: &Sandbox) -> AdmissionState {
    AdmissionState::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{}", e.0))
}

#[test]
fn files_and_branch_of_a_new_worktree_task() {
    let sb = sandbox();
    let wt = worktree(&sb, 1);
    seed_failed(
        &sb,
        1,
        json!({"mode": "new", "workdir": wt}),
        json!({"baseBranch": "HEAD"}),
    );
    // A modified tracked file, a staged new file and an untracked one.
    fs::write(wt.join("README.md"), "edited\n").unwrap();
    fs::write(wt.join("staged.txt"), "one\ntwo\n").unwrap();
    git(&wt, &["add", "staged.txt"]);
    fs::write(wt.join("loose.txt"), "x\n").unwrap();
    let service = sb.serve();
    let detail = get(&sb, &service, &id(1));
    // `gitSummary`: `knownBranch` is `pacer/<id>` for a new worktree; files are the summary
    // diff plus untracked as `added` with no counts (task-detail.ts:106-109).
    assert_eq!(detail["branch"], format!("pacer/{}", id(1)));
    assert_eq!(detail["derived"]["branch"], "ready");
    assert_eq!(detail["derived"]["files"], "ready");
    let files = detail["files"].as_array().unwrap();
    let find = |p: &str| files.iter().find(|f| f["path"] == p).cloned();
    let readme = find("README.md").unwrap();
    assert_eq!(readme["status"], "modified");
    assert_eq!(readme["binary"], false);
    assert!(readme["added"].as_u64().unwrap() >= 1);
    assert_eq!(
        find("staged.txt").unwrap(),
        json!({"path": "staged.txt", "status": "added", "added": 2, "removed": 0, "binary": false})
    );
    assert_eq!(
        find("loose.txt").unwrap(),
        json!({"path": "loose.txt", "status": "added", "added": 0, "removed": 0, "binary": false})
    );
    assert_eq!(files.len(), 3, "{files:?}");
    // Parts not composed until S1.18c2 stay marked, and the retired fields are absent.
    assert_eq!(detail["derived"]["tokens"], "unavailable");
    assert_eq!(detail["derived"]["timeline"], "partial");
    assert!(detail.get("tokens").is_none());
    assert!(detail["attempts"][0].get("recording").is_none());
    assert!(detail.get("current_attempt").is_none());
    assert!(!sb.marker_present(), "the core tripwire ran");
}

#[test]
fn a_current_mode_task_reads_the_branch_from_git() {
    let sb = sandbox();
    seed_failed(
        &sb,
        2,
        json!({"mode": "current", "workdir": sb.repo()}),
        json!({"startSha": "HEAD"}),
    );
    let service = sb.serve();
    let detail = get(&sb, &service, &id(2));
    // `git branch --show-current` (task-detail.ts:111).
    let branch = git(&sb.repo(), &["branch", "--show-current"]);
    assert_eq!(detail["branch"], json!(branch));
    assert_eq!(detail["derived"]["branch"], "ready");
    assert_eq!(detail["derived"]["files"], "ready");
}

#[test]
fn a_missing_worktree_is_unavailable_not_an_error() {
    let sb = sandbox();
    let gone = sb.scratch("gone-worktree").join("nowhere");
    seed_failed(
        &sb,
        3,
        json!({"mode": "current", "workdir": gone}),
        json!({}),
    );
    let service = sb.serve();
    let detail = get(&sb, &service, &id(3));
    // `.catch(() => ({files: [], filesState: "unavailable"}))` (task-detail.ts:105-110).
    assert_eq!(detail["files"], json!([]));
    assert_eq!(detail["derived"]["files"], "unavailable");
    assert_eq!(detail["branch"], Value::Null);
    assert_eq!(detail["derived"]["branch"], "unavailable");
    assert_eq!(detail["id"], id(3));
}

#[test]
fn retry_options_match_the_retry_options_op_and_a_policy_error_is_reported() {
    let sb = sandbox();
    seed_failed(
        &sb,
        4,
        json!({"mode": "current", "workdir": sb.repo()}),
        json!({}),
    );
    let service = sb.serve();
    let detail = get(&sb, &service, &id(4));
    // `optionsFor`: every configured executor but the one that ran (task-detail.ts:34-44).
    let reply = sb.http(&service, "task.retry_options", json!({"id": id(4)}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let direct = reply.json()["result"].clone();
    assert_eq!(detail["retryOptions"], direct);
    let options = detail["retryOptions"].as_array().unwrap();
    assert_eq!(options.len(), 1, "{options:?}");
    assert_eq!(options[0]["id"], "codex");
    assert_eq!(detail["derived"]["retryOptions"], "cached");
    assert!(detail.get("policyError").is_none());
    // A corrupt project policy never falls back to global routing: `policyError` carries the
    // message and the options are empty (task-detail.ts:127-131).
    fs::write(sb.pacer_home().join("project-strategies.json"), "{").unwrap();
    let broken = get(&sb, &service, &id(4));
    assert_eq!(broken["policyError"], "Invalid project strategies");
    assert_eq!(broken["retryOptions"], json!([]));
    assert_eq!(broken["derived"]["retryOptions"], "cached");
}

fn hello(sb: &Sandbox) -> pacer_acceptance::Rpc {
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    rpc
}

#[test]
fn a_delegated_child_has_work_and_drops_managed_skip() {
    let sb = sandbox();
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let reply = rpc.call(
        "dispatch.submit",
        json!({"goal": "write the changelog entry", "repo": repo,
            "options": {"allowDelegation": true, "maxDepth": 3, "maxConcurrent": 6, "maxDescendants": 8}}),
    );
    let root = reply["result"]["task_id"].as_str().unwrap().to_owned();
    drop(rpc);
    {
        let mut state = open_state(&sb);
        state
            .tasks
            .update_current(&root, now(), |task| {
                task["state"] = json!("running");
                task["executor"] = json!("codex");
                task["attemptStartedAt"] = json!(1234.5);
                task["pendingAttempt"] =
                    json!({"model": "m1", "usageAtStart": {"account": "codex"}});
                task["managedSkip"] = json!({"reason": "root skip", "extra": 1});
                Ok(())
            })
            .unwrap();
    }
    let token = {
        let mut state = open_state(&sb);
        let db = state.tasks.connection().unwrap();
        work_grants::issue_work_grant(db, &root, 1, now()).unwrap()
    };
    // The store already exists, so this one goes in through it.
    open_state(&sb)
        .tasks
        .insert(
            &json!({"id": id(5), "rev": 1, "state": "failed", "createdAt": 1, "brief": {"repo": sb.repo(), "goal": "g"},
                "attempts": [], "managedSkip": {"reason": "plain", "extra": 1}}),
            now(),
        )
        .unwrap();
    let service = sb.serve();
    let child_reply = sb.http_with_token(
        &service,
        &token,
        "dispatch.child",
        json!({"goal": "child", "requestId": "c-1"}),
    );
    assert_eq!(child_reply.status, 200, "{}", child_reply.body);
    let child = child_reply.json()["result"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    {
        let mut state = open_state(&sb);
        state
            .tasks
            .update_current(&child, now(), |task| {
                task["managedSkip"] = json!({"reason": "child skip"});
                Ok(())
            })
            .unwrap();
    }
    // `work` is `{rootId, parentId, depth, allowDelegation, userStarted?}` and `managedSkip`
    // is dropped when `work` exists (task-detail.ts:138, :140).
    let top = get(&sb, &service, &root);
    assert_eq!(top["work"]["rootId"], root);
    assert_eq!(top["work"]["parentId"], Value::Null);
    assert_eq!(top["work"]["depth"], 0);
    assert_eq!(top["work"]["allowDelegation"], true);
    assert!(top.get("managedSkip").is_none(), "{top}");
    // `current_attempt` as `task.list` rows carry it.
    assert_eq!(top["current_attempt"]["executor"], "codex");
    assert_eq!(top["current_attempt"]["account"], "codex");
    assert_eq!(top["current_attempt"]["model"], "m1");
    assert_eq!(top["current_attempt"]["started_at"], 1234.5);
    let leaf = get(&sb, &service, &child);
    assert_eq!(leaf["work"]["rootId"], root);
    assert_eq!(leaf["work"]["parentId"], root);
    assert_eq!(leaf["work"]["depth"], 1);
    assert!(leaf["work"].get("userStarted").is_none());
    assert!(leaf.get("managedSkip").is_none(), "{leaf}");
    // A task with no work node keeps its `managedSkip` (task-detail.ts:140).
    let plain = get(&sb, &service, &id(5));
    assert_eq!(plain["managedSkip"], json!({"reason": "plain"}));
    assert!(plain.get("work").is_none());
}
