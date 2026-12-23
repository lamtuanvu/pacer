#![allow(clippy::unwrap_used)]
//! S1.18c1: native `task.get` composes the TypeScript enrichment of
//! `src/core/task-detail.ts` (`taskDetailEnrichment`, lines 120-160, and `gitSummary`, 90-118)
//! with the core off: git files and branch, `work` (replacing `managedSkip`), the retry options
//! and `policyError`, and `current_attempt`. S1.18c2 adds the token roll-up and the activity
//! tail of the timeline (`rollupTokens`, `timelineFor`). Stubs only; `HOME` and `PACER_HOME` are
//! temporary.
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

/// Both git reads answer within their 250 ms bound on a small repository, so one retry is the
/// most a scheduling hiccup earns. Both parts are read from the same response, and the miss is
/// printed so a creeping latency shows (a bound the host routinely misses is a finding).
fn get_ready(sb: &Sandbox, service: &Service, task: &str) -> Value {
    let ready = |d: &Value| d["derived"]["files"] == "ready" && d["derived"]["branch"] == "ready";
    let detail = get(sb, service, task);
    if ready(&detail) {
        return detail;
    }
    eprintln!(
        "MISS: {task} was not ready on the first read: {}",
        detail["derived"]
    );
    get(sb, service, task)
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
    let detail = get_ready(&sb, &service, &id(1));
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
    // Tokens are composed (an unknown reading for the attempt), and the retired fields are absent.
    assert_eq!(detail["derived"]["tokens"], "ready");
    assert_eq!(detail["derived"]["timeline"], "partial");
    assert_eq!(detail["tokens"]["unknownAttempts"], 1);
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
    let detail = get_ready(&sb, &service, &id(2));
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
                task["origin"] = json!("human");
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
    // A human-started root is flagged (`userStartedRoot`, tasks.ts); its child never is.
    assert_eq!(top["work"]["userStarted"], true);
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

/// A tracked file in the sandbox repository, so a worktree can rename and delete.
fn commit_in_repo(sb: &Sandbox, file: &str) {
    fs::write(sb.repo().join(file), "one\ntwo\nthree\nfour\nfive\n").unwrap();
    git(&sb.repo(), &["add", file]);
    git(
        &sb.repo(),
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "-m",
            "add file",
        ],
    );
}

#[test]
fn renamed_and_deleted_files_and_a_remote_branch_win_at_the_task_level() {
    let sb = sandbox();
    commit_in_repo(&sb, "keep.txt");
    let wt = worktree(&sb, 6);
    seed_failed(
        &sb,
        6,
        json!({"mode": "new", "workdir": wt, "remoteBranch": "feat/remote"}),
        json!({"baseBranch": "HEAD"}),
    );
    git(&wt, &["rm", "-q", "README.md"]);
    git(&wt, &["mv", "keep.txt", "moved.txt"]);
    let service = sb.serve();
    let detail = get_ready(&sb, &service, &id(6));
    // `run.remoteBranch` beats `pacer/<id>` (task-detail.ts:101).
    assert_eq!(detail["branch"], "feat/remote");
    let files = detail["files"].as_array().unwrap();
    let status = |p: &str| {
        files
            .iter()
            .find(|f| f["path"] == p)
            .map(|f| f["status"].clone())
    };
    assert_eq!(status("README.md"), Some(json!("deleted")), "{files:?}");
    assert_eq!(status("moved.txt"), Some(json!("renamed")), "{files:?}");
    assert!(status("keep.txt").is_none(), "{files:?}");
}

#[test]
fn a_stored_snapshot_answers_for_a_removed_worktree() {
    let sb = sandbox();
    let gone = sb.scratch("snap-gone").join("nowhere");
    seed_failed(
        &sb,
        7,
        json!({"mode": "current", "workdir": gone}),
        json!({}),
    );
    // `runs/<id>/<attempt>/diff.json` (diff.ts snapshot fallback).
    let dir = sb.pacer_home().join("runs").join(id(7)).join("1");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("diff.json"),
        json!({"base": "abc", "worktree": gone, "patch": "", "untracked": ["n.txt"],
            "files": [{"path": "a.rs", "status": "modified", "added": 3, "removed": 1, "binary": false}]})
        .to_string(),
    )
    .unwrap();
    let service = sb.serve();
    let detail = get(&sb, &service, &id(7));
    assert_eq!(detail["derived"]["files"], "ready");
    let paths: Vec<_> = detail["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].clone())
        .collect();
    assert_eq!(paths, vec![json!("a.rs"), json!("n.txt")]);
}

#[test]
fn a_host_task_has_no_local_branch() {
    let sb = sandbox();
    seed_failed(
        &sb,
        8,
        json!({"mode": "current", "host": "box"}),
        json!({"result": {"worktree": "box:/srv/wt", "executor": "claude-code"}}),
    );
    let service = sb.serve();
    let detail = get(&sb, &service, &id(8));
    // `gitSummary` reads the host worktree, which git cannot open: unavailable, never this
    // machine's checkout (task-detail.ts:97).
    assert_eq!(detail["branch"], Value::Null);
    assert_eq!(detail["derived"]["branch"], "unavailable");
}

/// While a path is remembered as unreachable, `task.get` starts no git at all: a hung mount
/// costs the one stuck git of the first read, not one per re-read.
#[test]
fn a_hung_path_is_not_asked_again() {
    let sb = sandbox();
    seed_failed(
        &sb,
        11,
        json!({"mode": "current", "workdir": sb.repo()}),
        json!({}),
    );
    let count = sb.scratch("git-spawns").join("count");
    sb.stub_script(
        "git",
        &format!(
            "#!/bin/sh\n[ \"$1\" = --warm-up ] && exit 0\necho x >> '{}'\ntrap '' TERM INT\nsleep 60\n",
            count.display()
        ),
    );
    // macOS checks a new script for longer than the 250 ms branch read when it first runs.
    assert_eq!(sb.run_on_path("git", &["--warm-up"]).code, 0);
    assert!(!count.exists());
    let service = sb.serve();
    let spawns = || fs::read_to_string(&count).map_or(0, |t| t.lines().count());
    get(&sb, &service, &id(11));
    let after_first = spawns();
    // The diff read and the branch read start together, so at most two.
    assert!((1..=2).contains(&after_first), "{after_first}");
    for _ in 0..10 {
        let detail = get(&sb, &service, &id(11));
        assert_eq!(detail["derived"]["files"], "unavailable");
        assert_eq!(detail["derived"]["branch"], "unavailable");
    }
    assert_eq!(spawns(), after_first, "a remembered path started a git");
}

/// A git that ignores TERM and never answers, and a worktree that is a real directory: the call
/// still answers inside its budget, with the parts marked unavailable.
#[test]
fn a_git_that_never_answers_cannot_hang_task_get() {
    let sb = sandbox();
    seed_failed(
        &sb,
        9,
        json!({"mode": "current", "workdir": sb.repo()}),
        json!({}),
    );
    sb.stub_script("git", "#!/bin/sh\ntrap '' TERM INT\nsleep 60\n");
    let service = sb.serve();
    let start = std::time::Instant::now();
    let detail = get(&sb, &service, &id(9));
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(detail["files"], json!([]));
    assert_eq!(detail["derived"]["files"], "unavailable");
    assert_eq!(detail["derived"]["branch"], "unavailable");
    // Asking again does not queue behind the first.
    let again = std::time::Instant::now();
    get(&sb, &service, &id(9));
    assert!(again.elapsed() < std::time::Duration::from_secs(5));
}

#[test]
fn the_stdio_door_answers_the_same_detail() {
    let sb = sandbox();
    seed_failed(
        &sb,
        10,
        json!({"mode": "current", "workdir": sb.repo()}),
        json!({}),
    );
    let mut rpc = hello(&sb);
    let ready = |r: &Value| {
        r["result"]["derived"]["files"] == "ready" && r["result"]["derived"]["branch"] == "ready"
    };
    let mut reply = rpc.call("task.get", json!({"id": id(10)}));
    if !ready(&reply) {
        eprintln!("MISS: stdio read not ready: {}", reply["result"]["derived"]);
        reply = rpc.call("task.get", json!({"id": id(10)}));
    }
    let detail = &reply["result"];
    assert_eq!(detail["id"], id(10), "{reply}");
    assert_eq!(detail["derived"]["files"], "ready");
    assert_eq!(detail["derived"]["retryOptions"], "cached");
    assert_eq!(
        detail["branch"],
        json!(git(&sb.repo(), &["branch", "--show-current"])),
        "{reply}"
    );
    assert_eq!(detail["retryOptions"][0]["id"], "codex", "{reply}");
}

/// A task with three attempts: tokens on the record, tokens only in the `attempt_usage` index,
/// and a second measured record. The expected roll-up is what `src/tokens/rollup.ts`
/// (`rollupTokens(itemsOf(attempts))`) returns for the same three attempts (run with bun).
#[test]
fn tokens_and_the_activity_tail_match_the_typescript_rollup() {
    let sb = sandbox();
    let t = |extra: Value| {
        let mut base = json!({"coverage": "unknown", "input": null, "cacheRead": null,
            "cacheWrite": null, "output": null, "reasoning": null, "total": null, "turns": null,
            "source": "executor-text", "selfReported": false, "extractor": "x", "capturedAt": 1});
        for (k, v) in extra.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    };
    let settled = now() - 3_600.0;
    let attempt = |n: f64, exec: &str, model: &str, extra: Value| {
        let mut a = json!({"startedAt": settled - 600.0 + n, "endedAt": settled - 500.0 + n,
            "executor": exec, "model": model, "exitCode": 0, "routing": {"chosen": exec, "why": "w"}});
        for (k, v) in extra.as_object().unwrap() {
            a[k] = v.clone();
        }
        a
    };
    let own = t(
        json!({"coverage": "measured", "input": 100, "cacheRead": 50, "cacheWrite": 10, "output": 40, "total": 200}),
    );
    let second = t(
        json!({"coverage": "measured", "input": 5, "cacheRead": 0, "cacheWrite": 0, "output": 5, "total": 10}),
    );
    seed_failed(
        &sb,
        20,
        json!({}),
        json!({"attempts": [
            attempt(0.0, "claude-code", "m1", json!({"actualModel": "m1-actual", "usageAtStart": {"account": "work"}, "tokens": own})),
            attempt(1.0, "codex#team", "m2", json!({})),
            attempt(2.0, "claude-code", "m1", json!({"actualModel": "m1-actual", "usageAtStart": {"account": "work"}, "tokens": second})),
        ]}),
    );
    {
        let mut state = open_state(&sb);
        state
            .tasks
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO attempt_usage(task_id,attempt,root_id,executor,account,model,extractor,ended_at,coverage,input,total,source,self_reported,captured_at) VALUES(?1,2,?1,'codex#team','team','m2','codex@1',1,'partial',30,30,'executor-text',0,1)",
                [id(20)],
            )
            .unwrap();
    }
    // Activity: two entries of this task (written out of order), one of another task.
    let line = |n: usize, task: &str, at: f64, text: &str| {
        json!({"id": format!("a{n}"), "at": at, "kind": "message", "level": "info", "text": text, "taskId": task}).to_string()
    };
    let log = [
        line(1, &id(20), settled + 20.0, "later note"),
        line(2, &id(21), settled + 10.0, "other task"),
        line(3, &id(20), settled - 550.0, "early note"),
    ]
    .join("\n");
    fs::create_dir_all(sb.pacer_home().join("state")).unwrap();
    fs::write(
        sb.pacer_home().join("state/activity.jsonl"),
        format!("{log}\n"),
    )
    .unwrap();
    let service = sb.serve();
    let detail = get(&sb, &service, &id(20));
    let tokens = &detail["tokens"];
    assert_eq!(detail["derived"]["tokens"], "ready");
    assert_eq!(
        (
            tokens["total"].as_u64(),
            tokens["input"].as_u64(),
            tokens["cacheRead"].as_u64()
        ),
        (Some(240), Some(135), Some(50))
    );
    assert_eq!(tokens["cacheWrite"], 10);
    assert_eq!(tokens["output"], 45);
    assert_eq!(
        tokens["reported"],
        json!({"input": true, "output": true, "cacheRead": true, "cacheWrite": true})
    );
    assert_eq!(
        tokens["complete"],
        json!({"input": true, "output": false, "cacheRead": false, "cacheWrite": false})
    );
    assert_eq!(
        (
            tokens["measuredAttempts"].as_u64(),
            tokens["partialAttempts"].as_u64(),
            tokens["unknownAttempts"].as_u64()
        ),
        (Some(2), Some(1), Some(0))
    );
    assert_eq!(tokens["lowerBound"], true);
    assert_eq!(tokens["planner"], json!({"coverage": "unknown"}));
    assert_eq!(tokens["decision"], json!({"coverage": "unknown"}));
    let groups = tokens["byExecutor"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(
        (
            &groups[0]["agent"],
            &groups[0]["account"],
            &groups[0]["model"],
            &groups[0]["attempts"],
            &groups[0]["total"]
        ),
        (
            &json!("claude-code"),
            &json!("work"),
            &json!("m1-actual"),
            &json!(2),
            &json!(210)
        )
    );
    assert_eq!(
        groups[0]["complete"],
        json!({"input": true, "output": true, "cacheRead": true, "cacheWrite": true})
    );
    assert_eq!(
        (
            &groups[1]["agent"],
            &groups[1]["account"],
            &groups[1]["model"],
            &groups[1]["total"]
        ),
        (&json!("codex"), &json!("team"), &json!("m2"), &json!(30))
    );
    assert_eq!(
        groups[1]["reported"],
        json!({"input": true, "output": false, "cacheRead": false, "cacheWrite": false})
    );
    // Per-attempt tokens: the record's own, the index row's, the second record.
    let attempts = detail["attempts"].as_array().unwrap();
    assert_eq!(attempts[0]["tokens"]["total"], 200);
    assert_eq!(attempts[1]["tokens"]["coverage"], "partial");
    assert_eq!(attempts[1]["tokens"]["input"], 30);
    assert_eq!(attempts[1]["tokens"]["output"], Value::Null);
    assert_eq!(attempts[2]["tokens"]["total"], 10);
    // Timeline: the task's activity entries only, merged in time order with the store rows.
    let timeline = detail["timeline"].as_array().unwrap();
    let texts: Vec<&str> = timeline
        .iter()
        .map(|e| e["text"].as_str().unwrap())
        .collect();
    assert!(
        texts.contains(&"early note") && texts.contains(&"later note"),
        "{texts:?}"
    );
    assert!(!texts.contains(&"other task"), "{texts:?}");
    let times: Vec<f64> = timeline.iter().map(|e| e["at"].as_f64().unwrap()).collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]), "{times:?}");
    assert_eq!(texts.last(), Some(&"later note"));
    for entry in timeline {
        assert_eq!(entry.as_object().unwrap().len(), 2);
    }
    assert_eq!(detail["derived"]["timeline"], "partial");
}
