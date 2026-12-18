#![allow(clippy::unwrap_used)]
//! M3 A12, core off: a task a workflow review waits on (`reviewHolds` in `src/workflow/review.ts`)
//! is kept by `task.dismiss`, `task.prune`, `task.clean` and `host.clean`, with the TypeScript
//! texts; a finished or cancelled run releases it; workflow state that cannot be read keeps it
//! too. Tasks no workflow holds behave as before.
use pacer_acceptance::{Opts, Rpc, Sandbox};
use pacer_repos::{RepoInfo, create_task_worktree};
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

const STRATEGY: &str =
    "planner: claude-code\naccounts:\n  claude-code: {kind: claude}\nhosts:\n  box: {ssh: box}\n";
const DEF: &str = r#"{"steps":{"build":{"type":"agent","kind":"feature"},"look":{"type":"agent","kind":"research"}}}"#;
const HELD: usize = 1;
const FREE: usize = 2;

fn id(n: usize) -> String {
    format!("t-20261029-100000-{n:04x}")
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn sandbox() -> Sandbox {
    sandbox_with(false)
}

/// `auto_clean` removes settled worktrees at once; the tests that look at
/// what cleanup keeps turn it off and call `task.clean` themselves.
fn sandbox_with(auto_clean: bool) -> Sandbox {
    let sb = Sandbox::new(Opts {
        strategy_yaml: Some(format!(
            "{STRATEGY}execution:\n  auto_clean: {auto_clean}\n"
        )),
        ..Opts::core_off()
    });
    sb.stub_script("ssh", "#!/bin/sh\nexit 127\n");
    sb
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// A real local worktree.
    Local,
    /// No worktree: retention may archive it.
    Bare,
    /// A run on host `box`.
    Remote,
}

/// A task settled 30 days ago with no verdict, so a workflow can hold it. `dismissed` makes it
/// settled for cleanup and retention; without it `task.dismiss` has work to do.
fn seed(sb: &Sandbox, n: usize, kind: Kind, dismissed: bool) -> PathBuf {
    let tid = id(n);
    let info = RepoInfo {
        top: sb.repo().to_string_lossy().into_owned(),
        sub: String::new(),
    };
    let wt = if kind == Kind::Local {
        create_task_worktree(&sb.pacer_home(), &info, &tid, "HEAD")
            .unwrap()
            .path
    } else {
        sb.pacer_home().join("none").join(&tid)
    };
    let settled = now() - 30.0 * 86_400.0;
    let mut task = json!({
        "id": tid, "rev": 2, "state": "done", "createdAt": settled - 60.0, "settledAt": settled,
        "brief": {"repo": sb.repo(), "goal": "g"},
        "attempts": [{"startedAt": settled - 60.0, "endedAt": settled}], "executor": "codex",
        "run": {"mode": "new", "workdir": wt},
    });
    if dismissed {
        task["dismissed"] = json!(true);
    }
    if kind == Kind::Remote {
        task["run"] = json!({"mode": "new", "host": "box", "remoteWorktree": "/r/wt", "attempt": 1,
            "remoteDir": format!("/r/.pacer-remote/runs/{tid}/1")});
    }
    let path = sb.pacer_home().join(format!("tasks/{tid}.json"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(&task).unwrap()).unwrap();
    wt
}

/// The workflow tables with one run: its `status`, its `conflict` column text and a step of task
/// `step_task` that waits on review.
fn workflow(sb: &Sandbox, status: &str, conflict: Option<&str>, step_task: Option<usize>) {
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    let db = store.connection().unwrap();
    db.execute_batch(
        "CREATE TABLE workflow_steps(run_id TEXT, step_id TEXT, task_id TEXT, branch TEXT, status TEXT, result TEXT);
         CREATE TABLE workflow_runs(id TEXT, workflow TEXT, version INTEGER, status TEXT, conflict TEXT);
         CREATE TABLE workflow_defs(id TEXT, version INTEGER, def TEXT);",
    )
    .unwrap();
    db.execute("INSERT INTO workflow_defs VALUES ('w', 1, ?1)", [DEF])
        .unwrap();
    db.execute(
        "INSERT INTO workflow_runs VALUES ('r', 'w', 1, ?1, ?2)",
        rusqlite::params![status, conflict],
    )
    .unwrap();
    if let Some(n) = step_task {
        db.execute(
            "INSERT INTO workflow_steps VALUES ('r', 'build', ?1, '', 'waiting', '{}')",
            [id(n)],
        )
        .unwrap();
    }
}

/// One `pacer api --stdio` session: no workflow loop, no sweep, so a seeded run stays as written.
fn stdio(sb: &Sandbox) -> Rpc {
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    rpc
}

fn call(_sb: &Sandbox, rpc: &mut Rpc, op: &str, params: Value) -> Value {
    rpc.call(op, params)
}

fn ok(sb: &Sandbox, rpc: &mut Rpc, op: &str, params: Value) -> Value {
    let body = call(sb, rpc, op, params);
    assert!(body["error"].is_null(), "{op}: {body}");
    body["result"].clone()
}

fn task(sb: &Sandbox, rpc: &mut Rpc, n: usize) -> Value {
    ok(sb, rpc, "task.get", json!({"id": id(n)}))
}

fn dismissed(sb: &Sandbox, rpc: &mut Rpc, n: usize) -> bool {
    ok(sb, rpc, "task.get", json!({"id": id(n)}))["dismissed"] == json!(true)
}

fn host_clean(sb: &Sandbox, rpc: &mut Rpc) -> Value {
    let job = ok(sb, rpc, "host.clean", json!({"alias": "box"}));
    let jid = job["job"]["id"].as_str().unwrap();
    let mut last = Value::Null;
    assert!(
        sb.wait_until(std::time::Duration::from_secs(15), || {
            last = ok(sb, rpc, "job.get", json!({"id": jid}));
            last["state"] != "running"
        }),
        "job did not settle: {last}"
    );
    last
}

fn refusal(n: usize) -> String {
    format!(
        "{} cannot be dismissed: a workflow review is waiting on it. Accept, reject or send it back first.",
        id(n)
    )
}

fn branch_exists(sb: &Sandbox, n: usize) -> bool {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(sb.repo())
        .args(["branch", "--list", &format!("pacer/{}", id(n))])
        .output()
        .unwrap();
    !out.stdout.is_empty()
}

/// Dismiss refuses the whole batch with the TypeScript text, naming the first held id.
fn assert_dismiss_refused(sb: &Sandbox, rpc: &mut Rpc, held: usize, free: usize) {
    let body = call(
        sb,
        rpc,
        "task.dismiss",
        json!({"ids": [id(free), id(held)]}),
    );
    assert_eq!(body["error"]["data"]["code"], "not_allowed", "{body}");
    assert_eq!(body["error"]["message"], refusal(held), "{body}");
    assert!(!dismissed(sb, rpc, free), "the batch changed nothing");
    assert!(!dismissed(sb, rpc, held));
}

#[test]
fn a_step_waiting_for_review_holds_its_task_against_dismiss_prune_clean_and_host_clean() {
    let sb = sandbox_with(true);
    // Dismiss: a running run holds HELD, FREE is any other task.
    let (held_wt, free_wt) = (
        seed(&sb, HELD, Kind::Local, false),
        seed(&sb, FREE, Kind::Local, false),
    );
    workflow(&sb, "running", None, Some(HELD));
    let mut rpc = stdio(&sb);
    assert_dismiss_refused(&sb, &mut rpc, HELD, FREE);
    assert!(held_wt.exists());
    // A task no workflow holds is dismissed on its own.
    let done = ok(&sb, &mut rpc, "task.dismiss", json!({"ids": [id(FREE)]}));
    assert_eq!(done["dismissed"], json!([id(FREE)]));
    assert!(
        !free_wt.exists(),
        "auto clean still removes an unheld worktree"
    );
    assert!(held_wt.exists() && branch_exists(&sb, HELD));
    drop(rpc);
}

#[test]
fn clean_and_prune_keep_a_held_task_and_take_the_others() {
    let sb = sandbox();
    // `clean` and `prune` act on settled tasks: dismissed, no verdict.
    let (held_wt, free_wt) = (
        seed(&sb, HELD, Kind::Local, true),
        seed(&sb, FREE, Kind::Local, true),
    );
    let (held_bare, free_bare) = (
        seed(&sb, 3, Kind::Bare, true),
        seed(&sb, 4, Kind::Bare, true),
    );
    workflow(&sb, "waiting", None, Some(HELD));
    TaskStore::open(sb.pacer_home())
        .unwrap()
        .connection()
        .unwrap()
        .execute(
            "INSERT INTO workflow_steps VALUES ('r', 'build', ?1, '', 'waiting', '{}')",
            [id(3)],
        )
        .unwrap();
    let mut rpc = stdio(&sb);
    let dry = ok(&sb, &mut rpc, "task.clean", json!({"dry_run": true}));
    assert_eq!(dry["removed"], json!([id(FREE)]), "{dry}");
    let cleaned = ok(&sb, &mut rpc, "task.clean", json!({}));
    assert_eq!(cleaned["removed"], json!([id(FREE)]), "{cleaned}");
    assert!(
        held_wt.exists() && branch_exists(&sb, HELD),
        "the held worktree stays"
    );
    assert!(!free_wt.exists());
    let _ = (held_bare, free_bare);
    let pruned = ok(&sb, &mut rpc, "task.prune", json!({"dry_run": true}));
    let ids: Vec<&str> = pruned["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    // The cleaned task has no worktree left and goes; the held one is not archived.
    assert!(
        ids.contains(&id(4).as_str()) && ids.contains(&id(FREE).as_str()),
        "{pruned}"
    );
    assert!(!ids.contains(&id(3).as_str()), "{pruned}");
    ok(&sb, &mut rpc, "task.prune", json!({}));
    assert_eq!(task(&sb, &mut rpc, 4)["archived"], true);
    assert!(
        task(&sb, &mut rpc, 3).get("archived").is_none(),
        "the held task is not archived"
    );
    drop(rpc);
}

#[test]
fn an_open_conflict_holds_both_of_its_tasks_and_host_clean_reports_the_hold() {
    let sb = sandbox();
    seed(&sb, HELD, Kind::Remote, true);
    seed(&sb, FREE, Kind::Remote, true);
    seed(&sb, 3, Kind::Bare, false);
    seed(&sb, 4, Kind::Bare, false);
    let conflict = json!([{"taskId": id(HELD), "resolutionTaskId": id(3)}]).to_string();
    workflow(&sb, "running", Some(&conflict), None);
    let mut rpc = stdio(&sb);
    // The resolution record is held as well as the conflicting task.
    assert_dismiss_refused(&sb, &mut rpc, 3, 4);
    // host.clean keeps the held task with the TypeScript reason; the free one is not given it.
    let job = host_clean(&sb, &mut rpc);
    let detail = job["error"]["message"].as_str().unwrap_or_default();
    let held = format!("{}: a workflow review is waiting on it", id(HELD));
    let free = format!(
        "{}: remote cleanup needs a configured host, checkout and run",
        id(FREE)
    );
    assert!(detail.contains(&held), "{job}");
    assert!(
        detail.contains(&free),
        "the unheld task has its own reason: {job}"
    );
    let preview = ok(
        &sb,
        &mut rpc,
        "host.clean",
        json!({"alias": "box", "dry_run": true}),
    );
    assert!(
        preview["worktrees"]
            .as_array()
            .unwrap()
            .iter()
            .all(|w| w["fate"] != "will remove"),
        "{preview}"
    );
    drop(rpc);
}

#[test]
fn a_finished_or_cancelled_run_releases_the_hold() {
    for status in ["done", "cancelled", "failed"] {
        let sb = sandbox_with(true);
        let wt = seed(&sb, HELD, Kind::Local, false);
        workflow(&sb, status, None, Some(HELD));
        let mut rpc = stdio(&sb);
        let done = ok(&sb, &mut rpc, "task.dismiss", json!({"ids": [id(HELD)]}));
        assert_eq!(done["dismissed"], json!([id(HELD)]), "{status}");
        assert!(!wt.exists(), "{status}: the worktree is cleaned");
        drop(rpc);
    }
}

#[test]
fn a_verdict_or_a_retry_releases_the_hold_and_a_failed_task_is_never_held() {
    let sb = sandbox();
    seed(&sb, HELD, Kind::Bare, false);
    for (n, extra) in [
        (2, json!({"review": {"at": 1.0}})),
        (3, json!({"retriedBy": id(5)})),
        (4, json!({"state": "failed"})),
    ] {
        seed(&sb, n, Kind::Bare, false);
        let path = sb.pacer_home().join(format!("tasks/{}.json", id(n)));
        let mut task: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for (k, v) in extra.as_object().unwrap() {
            task[k] = v.clone();
        }
        fs::write(path, task.to_string()).unwrap();
    }
    seed(&sb, 5, Kind::Bare, false);
    workflow(&sb, "running", None, Some(HELD));
    for n in [2, 3, 4] {
        TaskStore::open(sb.pacer_home())
            .unwrap()
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO workflow_steps VALUES ('r', 'build', ?1, '', 'waiting', '{}')",
                [id(n)],
            )
            .unwrap();
    }
    let mut rpc = stdio(&sb);
    let done = ok(
        &sb,
        &mut rpc,
        "task.dismiss",
        json!({"ids": [id(2), id(3), id(4)]}),
    );
    assert_eq!(done["dismissed"], json!([id(2), id(3), id(4)]), "{done}");
    assert_dismiss_refused(&sb, &mut rpc, HELD, 5);
    drop(rpc);
}

#[test]
fn workflow_state_that_cannot_be_read_keeps_the_task() {
    for (conflict, case) in [("{\"a\":1}", "not a list"), ("not json", "garbage")] {
        let sb = sandbox_with(true);
        let wt = seed(&sb, HELD, Kind::Local, false);
        let settled = seed(&sb, FREE, Kind::Bare, true);
        let _ = settled;
        workflow(&sb, "running", Some(conflict), None);
        let mut rpc = stdio(&sb);
        let body = call(&sb, &mut rpc, "task.dismiss", json!({"ids": [id(HELD)]}));
        assert_eq!(
            body["error"]["data"]["code"], "not_allowed",
            "{case}: {body}"
        );
        assert_eq!(body["error"]["message"], refusal(HELD), "{case}");
        assert!(wt.exists(), "{case}");
        let cleaned = ok(&sb, &mut rpc, "task.clean", json!({}));
        assert!(
            !cleaned["removed"].to_string().contains(&id(HELD)),
            "{case}: {cleaned}"
        );
        let pruned = ok(&sb, &mut rpc, "task.prune", json!({}));
        assert_eq!(
            pruned["tasks"],
            json!([]),
            "{case}: nothing is archived: {pruned}"
        );
        assert!(wt.exists() && branch_exists(&sb, HELD), "{case}");
        drop(rpc);
    }
}

#[test]
fn tasks_no_workflow_names_behave_as_before() {
    let sb = sandbox_with(true);
    let wt = seed(&sb, FREE, Kind::Local, false);
    let mut rpc = stdio(&sb);
    let done = ok(
        &sb,
        &mut rpc,
        "task.dismiss",
        json!({"ids": [id(FREE), "t-20261029-100000-ffff"]}),
    );
    assert_eq!(done["dismissed"], json!([id(FREE)]));
    assert_eq!(done["unknown"], json!(["t-20261029-100000-ffff"]));
    assert!(!wt.exists());
    drop(rpc);
}
