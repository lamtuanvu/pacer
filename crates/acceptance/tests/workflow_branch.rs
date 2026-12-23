#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
//! Run branch integration over the public core-off HTTP door, with local git fixtures.
use pacer_acceptance::{Opts, Sandbox, Service};
use pacer_foundation::Ctx;
use pacer_workflow_run::{branch, db};
use serde_json::{Value, json};
use std::{collections::HashMap, fs, path::Path, process::Command, time::Duration};

const DEF: &str = "id: merges\nversion: 1\nsteps:\n  gate:\n    type: human\n    decision: must\n    question: {text: Proceed?, kind: yes_no}\n  a:\n    type: agent\n    kind: feature\n    prompt: first\n  hold:\n    type: human\n    decision: must\n    question: {text: Continue?, kind: yes_no}\n  b:\n    type: agent\n    kind: feature\n    prompt: second\n  end:\n    type: end\nedges:\n  - [gate, a]\n  - [a, hold]\n  - [hold, b]\n  - [b, end]\n";
fn ok(sb: &Sandbox, service: &Service, op: &str, p: Value) -> Value {
    let reply = sb.http(service, op, p);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}
fn git(sb: &Sandbox, dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", sb.home())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@localhost")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().into()
}
fn ctx(sb: &Sandbox) -> Ctx {
    pacer_workflow_run::set_git_helper_executable(
        std::env::var_os("PACER_ACCEPTANCE_PACER")
            .expect("pinned native binary")
            .into(),
    );
    Ctx::with(
        sb.home(),
        sb.pacer_home(),
        HashMap::from([
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ]),
        1_800_000_000.0,
    )
}
fn setup() -> (Sandbox, Service, String) {
    setup_base(None)
}
fn setup_base(base: Option<&str>) -> (Sandbox, Service, String) {
    let sb = Sandbox::new(Opts::core_off());
    for tool in [
        "launchctl",
        "systemctl",
        "claude",
        "codex",
        "opencode",
        "gh",
        "ssh",
    ] {
        sb.stub_script(tool, "#!/bin/sh\nexit 99\n");
    }
    if let Some(base) = base {
        fs::write(sb.pacer_home().join("strategy.yaml"), format!("planner: claude-code\naccounts:\n  claude: {{kind: claude}}\nrunners:\n  claude-code: {{}}\nexecution:\n  base_branch: {base}\n")).unwrap();
    }
    let service = sb.serve();
    ok(&sb, &service, "workflow.add", json!({"source": DEF}));
    let run = ok(
        &sb,
        &service,
        "run.start",
        json!({"workflow": "merges", "repo": sb.repo(), "brief": "merge fixtures"}),
    );
    let id = run["id"].as_str().unwrap().to_owned();
    let c = ctx(&sb);
    let conn = db::open(&c).unwrap();
    let run = db::require_run(&conn, &id).unwrap();
    assert!(run.branch.is_none());
    branch::ensure_run_branch(&c, &conn, &run).unwrap();
    (sb, service, id)
}
fn task(sb: &Sandbox, run: &str, step: &str, suffix: &str, file: &str, text: &str) -> String {
    branch_task(sb, run, step, "", suffix, file, text)
}
fn branch_task(
    sb: &Sandbox,
    run: &str,
    step: &str,
    branch: &str,
    suffix: &str,
    file: &str,
    text: &str,
) -> String {
    let id = format!("t-20261213-120000-{suffix}");
    let base = git(sb, &sb.repo(), &["rev-parse", "HEAD"]);
    let wt = sb.scratch(&format!("wt-{suffix}")).join("tree");
    git(
        sb,
        &sb.repo(),
        &[
            "worktree",
            "add",
            "-b",
            &format!("pacer/{id}"),
            wt.to_str().unwrap(),
            &base,
        ],
    );
    fs::write(wt.join(file), text).unwrap();
    git(sb, &wt, &["add", file]);
    git(sb, &wt, &["commit", "-m", "task change"]);
    pacer_store::TaskStore::open(sb.pacer_home()).unwrap().insert(&json!({"id": id, "rev": 1, "createdAt": 1_800_000_000, "title": "fixture code", "brief": {"goal": "fixture", "repo": sb.repo()}, "kind": "feature", "state": "done", "attempts": [], "worktree": wt, "baseSha": base, "workflowStep": true}), 1_800_000_000.0).unwrap();
    let conn = db::open(&ctx(sb)).unwrap();
    conn.execute("INSERT INTO workflow_steps(run_id, step_id, attempt, branch, task_id, status, result, started_at) VALUES (?, ?, 1, ?, ?, 'waiting', '{}', 1800000000)", rusqlite::params![run, step, branch, id]).unwrap();
    id
}
fn stored(sb: &Sandbox, id: &str) -> Value {
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .read(id)
        .unwrap()
        .unwrap()
}
fn run_branch(sb: &Sandbox, id: &str) -> String {
    db::require_run(&db::open(&ctx(sb)).unwrap(), id)
        .unwrap()
        .branch
        .unwrap()
}

#[test]
fn accepted_branches_merge_serially_and_keep_both_changes() {
    let (sb, service, run) = setup();
    let a = task(&sb, &run, "a", "aa01", "a.txt", "one\n");
    let b = task(&sb, &run, "b", "bb01", "b.txt", "two\n");
    std::thread::scope(|scope| {
        for id in [&a, &b] {
            let (sb, service) = (&sb, &service);
            scope.spawn(move || {
                let reply = ok(
                    sb,
                    service,
                    "task.review",
                    json!({"id": id, "verdict": "accept"}),
                );
                assert_eq!(reply["task"]["review"]["accepted"], true, "{reply}");
            });
        }
    });
    let branch = run_branch(&sb, &run);
    for id in [&a, &b] {
        git(
            &sb,
            &sb.repo(),
            &[
                "merge-base",
                "--is-ancestor",
                &format!("pacer/{id}"),
                &branch,
            ],
        );
    }
    let wt = branch::integration_path(&ctx(&sb), sb.repo().to_str().unwrap(), &run);
    assert_eq!(fs::read_to_string(wt.join("a.txt")).unwrap(), "one\n");
    assert_eq!(fs::read_to_string(wt.join("b.txt")).unwrap(), "two\n");
    assert_eq!(
        git(&sb, &sb.repo(), &["rev-parse", "--abbrev-ref", "HEAD"]),
        "main"
    );
    drop(service);
}
/// `pacer review --accept` on a branch that no longer merges: exit 1, the conflict line with the
/// resolution task, and under `--json` the operation's answer on one line.
#[test]
fn cli_review_reports_a_merge_conflict_with_its_resolution_task() {
    let (mut sb, service, run) = setup();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let a = task(&sb, &run, "a", "aa09", "README.md", "first\n");
    let b = task(&sb, &run, "b", "bb09", "README.md", "second\n");
    let first = sb.cli(&["review", &a, "--accept"]);
    assert_eq!(first.code, 0, "{}", first.stderr);
    assert_eq!(first.stdout, format!("{a} reviewed\n"));
    let conflict = sb.cli(&["review", &b, "--accept"]);
    assert_eq!(conflict.code, 1, "{}", conflict.stderr);
    assert!(stored(&sb, &b)["review"].is_null());
    let resolution = {
        let line = conflict.stdout.trim_end();
        let prefix = format!("{b} merge conflict  ");
        assert!(line.starts_with(&prefix), "{line}");
        line[prefix.len()..].to_owned()
    };
    assert!(pacer_store::is_task_id(&resolution), "{resolution}");
    assert_eq!(stored(&sb, &resolution)["state"], "needs_input");
    let json = sb.cli(&["review", &b, "--accept", "--json"]);
    assert_eq!(json.code, 1, "{}", json.stderr);
    assert_eq!(json.stdout.trim_end().lines().count(), 1, "{}", json.stdout);
    let answer: Value = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(answer["merge"], "conflict", "{answer}");
    assert_eq!(answer["resolution_task"], resolution.as_str(), "{answer}");
    drop(service);
}
#[test]
fn conflicting_accept_has_no_verdict_reuses_record_and_aborts_merge() {
    let (sb, service, run) = setup();
    let a = task(&sb, &run, "a", "aa02", "README.md", "first\n");
    let b = task(&sb, &run, "b", "bb02", "README.md", "second\n");
    ok(
        &sb,
        &service,
        "task.review",
        json!({"id": a, "verdict": "accept"}),
    );
    let conflict = ok(
        &sb,
        &service,
        "task.review",
        json!({"id": b, "verdict": "accept"}),
    );
    assert_eq!(conflict["merge"], "conflict", "{conflict}");
    assert_eq!(conflict["accepted"], false);
    assert!(stored(&sb, &b)["review"].is_null());
    let resolution = conflict["resolution_task"].as_str().unwrap();
    assert_eq!(stored(&sb, resolution)["state"], "needs_input");
    let again = ok(
        &sb,
        &service,
        "task.review",
        json!({"id": b, "verdict": "accept"}),
    );
    assert_eq!(again["resolution_task"], resolution);
    let wt = branch::integration_path(&ctx(&sb), sb.repo().to_str().unwrap(), &run);
    assert!(git(&sb, &wt, &["status", "--porcelain"]).is_empty());
    assert_no_merge(&sb, &wt);
    // Resolve on the original task branch; accepting it closes the record.
    let bw = stored(&sb, &b)["worktree"].as_str().unwrap().to_owned();
    git(
        &sb,
        Path::new(&bw),
        &["merge", "-s", "ours", "--no-edit", &run_branch(&sb, &run)],
    );
    ok(
        &sb,
        &service,
        "task.review",
        json!({"id": b, "verdict": "accept"}),
    );
    assert_eq!(stored(&sb, &b)["review"]["accepted"], true);
    assert_eq!(stored(&sb, resolution)["dismissed"], true);
    drop(service);
}
#[test]
fn sync_base_checks_revision_merges_local_tip_and_lock_wait_is_bounded() {
    let (sb, service, run) = setup();
    fs::write(sb.repo().join("base.txt"), "new base\n").unwrap();
    git(&sb, &sb.repo(), &["add", "base.txt"]);
    git(&sb, &sb.repo(), &["commit", "-m", "base moved"]);
    let get = ok(&sb, &service, "run.get", json!({"id": run}));
    let rev = get["run"]["rev"].as_i64().unwrap();
    assert_eq!(
        sb.http(
            &service,
            "run.sync_base",
            json!({"id": run, "expect_rev": rev - 1})
        )
        .status,
        409
    );
    let synced = ok(
        &sb,
        &service,
        "run.sync_base",
        json!({"id": run, "expect_rev": rev}),
    );
    assert_eq!(synced["ok"], true, "{synced}");
    assert_eq!(
        git(
            &sb,
            &sb.repo(),
            &["show", &format!("{}:base.txt", run_branch(&sb, &run))]
        ),
        "new base"
    );
    let c = ctx(&sb);
    branch::with_merge_lock(&c, &run, || {
        let e = branch::with_merge_lock_timeout(&c, &run, Duration::from_millis(30), || Ok(()))
            .unwrap_err();
        assert_eq!(e.code, pacer_foundation::api::Code::Unavailable);
        Ok(())
    })
    .unwrap();
    drop(service);
}

#[test]
fn dirty_code_work_is_refused_before_any_verdict_or_merge() {
    let (sb, service, run) = setup();
    let id = task(&sb, &run, "a", "aa03", "code.txt", "committed\n");
    let wt = stored(&sb, &id)["worktree"].as_str().unwrap().to_owned();
    fs::write(Path::new(&wt).join("untracked.txt"), "unfinished").unwrap();
    let branch = run_branch(&sb, &run);
    let before = git(&sb, &sb.repo(), &["rev-parse", &branch]);
    let reply = sb.http(
        &service,
        "task.review",
        json!({"id": id, "verdict": "accept"}),
    );
    assert_eq!(reply.status, 400, "{}", reply.body);
    assert!(reply.body.contains("uncommitted changes"));
    assert!(stored(&sb, &id)["review"].is_null());
    assert_eq!(git(&sb, &sb.repo(), &["rev-parse", &branch]), before);
    drop(service);
}

fn report_code_result(sb: &mut Sandbox, run: &str, id: &str, dirty: bool) {
    let c = ctx(sb);
    let conn = db::open(&c).unwrap();
    // Seed the worker boundary: the entry decision has already completed, and the final
    // code worker is running. The operation itself and subsequent engine ticks are real.
    conn.execute("UPDATE workflow_steps SET status = 'done', advanced_at = 1800000000 WHERE run_id = ? AND step_id = 'gate'", [run]).unwrap();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store
        .transition(id, 1, c.now, pacer_store::Transition::ResumeTurn, |t| {
            t["state"] = json!("queued")
        })
        .unwrap();
    store
        .transition(id, 2, c.now, pacer_store::Transition::Reserve, |t| {
            t["state"] = json!("running")
        })
        .unwrap();
    conn.execute("UPDATE workflow_steps SET status = 'running', result = NULL WHERE run_id = ? AND task_id = ?", rusqlite::params![run, id]).unwrap();
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", id);
    let mut rpc = sb.stdio();
    assert!(rpc.call("hello", json!({"protocol": 3}))["error"].is_null());
    let wt = stored(sb, id)["worktree"].as_str().unwrap().to_owned();
    let stray = Path::new(&wt).join("unfinished");
    if dirty {
        fs::write(&stray, "dirty").unwrap();
        let reply = rpc.call("step.result", json!({"result": {"ok": true}}));
        assert_eq!(reply["error"]["data"]["code"], "invalid_input", "{reply}");
        assert!(
            db::step_by_task(&conn, id)
                .unwrap()
                .unwrap()
                .result
                .is_none()
        );
        fs::remove_file(&stray).unwrap();
    }
    let reply = rpc.call("step.result", json!({"result": {"ok": true}}));
    assert!(reply["error"].is_null(), "{reply}");
    assert!(rpc.call("step.result", json!({"result": {"ok": false}}))["error"].is_object());
    let refused = rpc.call("run.sync_base", json!({"id": run, "expect_rev": 1}));
    assert_eq!(refused["error"]["data"]["code"], "not_allowed", "{refused}");
    drop(rpc);
    sb.unset_env("PACER_ROLE");
    sb.unset_env("PACER_TASK_ID");
    let rev = stored(sb, id)["rev"].as_i64().unwrap();
    store
        .transition(id, rev, c.now + 1.0, pacer_store::Transition::Settle, |t| {
            t["state"] = json!("done")
        })
        .unwrap();
}
fn wait_step(sb: &Sandbox, service: &Service, run: &str, id: &str, state: &str) -> Value {
    assert!(
        sb.wait_until(Duration::from_secs(15), || {
            db::step_by_task(&db::open(&ctx(sb)).unwrap(), id)
                .unwrap()
                .is_some_and(|row| row.status == state)
        }),
        "step never {state}: {}",
        ok(sb, service, "run.get", json!({"id": run}))
    );
    ok(sb, service, "run.get", json!({"id": run}))
}
#[test]
fn a_reported_code_step_waits_until_accepted_then_advances_once_across_restart() {
    let (mut sb, service, run) = setup();
    let id = task(&sb, &run, "b", "aa04", "code.txt", "committed\n");
    report_code_result(&mut sb, &run, &id, true);
    let waiting = wait_step(&sb, &service, &run, &id, "waiting");
    assert_eq!(waiting["run"]["status"], "waiting");
    assert!(
        !waiting["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["stepId"] == "end")
    );
    let conn = db::open(&ctx(&sb)).unwrap();
    let due: i64 = conn.query_row("SELECT count(*) FROM workflow_wakeups WHERE run_id = ? AND cause = 'review_due' AND done_at IS NULL", [&run], |r| r.get(0)).unwrap();
    assert_eq!(due, 1);
    drop(service);
    let service = sb.serve();
    assert_eq!(
        db::step_by_task(&conn, &id).unwrap().unwrap().status,
        "waiting"
    );
    ok(
        &sb,
        &service,
        "task.review",
        json!({"id": id, "verdict": "accept"}),
    );
    let done = wait_step(&sb, &service, &run, &id, "done");
    assert_eq!(done["run"]["status"], "done", "{done}");
    let row = db::step_by_task(&conn, &id).unwrap().unwrap();
    assert_eq!(row.result, Some(json!({"ok": true})));
    assert!(row.advanced_at.is_some());
    assert_eq!(conn.query_row("SELECT count(*) FROM workflow_wakeups WHERE run_id = ? AND cause = 'review_due' AND done_at IS NULL", [&run], |r| r.get::<_, i64>(0)).unwrap(), 0);
    drop(service);
}
#[test]
fn rejected_code_step_fails_its_review_and_does_not_advance() {
    let (mut sb, service, run) = setup();
    let id = task(&sb, &run, "b", "aa05", "code.txt", "committed\n");
    report_code_result(&mut sb, &run, &id, false);
    wait_step(&sb, &service, &run, &id, "waiting");
    ok(
        &sb,
        &service,
        "task.review",
        json!({"id": id, "verdict": "reject"}),
    );
    let failed = wait_step(&sb, &service, &run, &id, "failed");
    assert_eq!(failed["run"]["status"], "waiting", "{failed}");
    let row = db::step_by_task(&db::open(&ctx(&sb)).unwrap(), &id)
        .unwrap()
        .unwrap();
    assert_eq!(row.error.as_deref(), Some("review rejected"));
    assert!(
        !failed["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["stepId"] == "end")
    );
    drop(service);
}

#[test]
fn base_conflict_is_deduplicated_and_a_resolution_must_contain_the_base_commit() {
    let (sb, service, run) = setup();
    let id = task(&sb, &run, "b", "aa06", "README.md", "run version\n");
    ok(
        &sb,
        &service,
        "task.review",
        json!({"id": id, "verdict": "accept"}),
    );
    fs::write(sb.repo().join("README.md"), "base version\n").unwrap();
    git(&sb, &sb.repo(), &["add", "README.md"]);
    git(&sb, &sb.repo(), &["commit", "-m", "base change"]);
    let run_state = ok(&sb, &service, "run.get", json!({"id": run}));
    let rev = run_state["run"]["rev"].clone();
    let conflict = ok(
        &sb,
        &service,
        "run.sync_base",
        json!({"id": run, "expect_rev": rev}),
    );
    assert_eq!(conflict["ok"], false, "{conflict}");
    let resolution = conflict["resolution_task"].as_str().unwrap();
    let again = ok(
        &sb,
        &service,
        "run.sync_base",
        json!({"id": run, "expect_rev": rev}),
    );
    assert_eq!(again["resolution_task"], resolution);
    fs::write(sb.repo().join("README.md"), "newer base version\n").unwrap();
    git(&sb, &sb.repo(), &["add", "README.md"]);
    git(&sb, &sb.repo(), &["commit", "-m", "base moved again"]);
    let sha = git(&sb, &sb.repo(), &["rev-parse", "HEAD"]);
    let replacement = ok(
        &sb,
        &service,
        "run.sync_base",
        json!({"id": run, "expect_rev": rev}),
    );
    assert_ne!(replacement["resolution_task"], resolution);
    assert_eq!(stored(&sb, resolution)["dismissed"], true);
    let resolution = replacement["resolution_task"].as_str().unwrap();
    let refused = sb.http(
        &service,
        "task.review",
        json!({"id": resolution, "verdict": "accept"}),
    );
    assert_eq!(refused.status, 403, "{}", refused.body);
    assert!(stored(&sb, resolution)["review"].is_null());
    let wt = sb.scratch("base-resolution").join("tree");
    git(
        &sb,
        &sb.repo(),
        &[
            "worktree",
            "add",
            "-b",
            &format!("pacer/{resolution}"),
            wt.to_str().unwrap(),
            &run_branch(&sb, &run),
        ],
    );
    git(&sb, &wt, &["merge", "-s", "ours", "--no-edit", &sha]);
    let accepted = ok(
        &sb,
        &service,
        "task.review",
        json!({"id": resolution, "verdict": "accept"}),
    );
    assert_eq!(accepted["task"]["review"]["accepted"], true, "{accepted}");
    assert_eq!(stored(&sb, resolution)["state"], "done");
    let live = ok(&sb, &service, "run.get", json!({"id": run}));
    assert!(live["run"]["conflict"].is_null(), "{live}");
    let integration = branch::integration_path(&ctx(&sb), sb.repo().to_str().unwrap(), &run);
    assert!(git(&sb, &integration, &["status", "--porcelain"]).is_empty());
    drop(service);
}

#[test]
fn head_base_stays_on_captured_branch_after_checkout_changes() {
    let (sb, service, run) = setup_base(Some("HEAD"));
    fs::write(sb.repo().join("base.txt"), "main tip").unwrap();
    git(&sb, &sb.repo(), &["add", "base.txt"]);
    git(&sb, &sb.repo(), &["commit", "-m", "main moved"]);
    let main = git(&sb, &sb.repo(), &["rev-parse", "HEAD"]);
    git(&sb, &sb.repo(), &["checkout", "-b", "other"]);
    fs::write(sb.repo().join("other.txt"), "other tip").unwrap();
    git(&sb, &sb.repo(), &["add", "other.txt"]);
    git(&sb, &sb.repo(), &["commit", "-m", "other moved"]);
    let rev = ok(&sb, &service, "run.get", json!({"id": run}))["run"]["rev"].clone();
    let synced = ok(
        &sb,
        &service,
        "run.sync_base",
        json!({"id": run, "expect_rev": rev}),
    );
    assert_eq!(synced["ok"], true);
    let live = db::require_run(&db::open(&ctx(&sb)).unwrap(), &run).unwrap();
    assert_eq!(live.base_ref.as_deref(), Some("main"));
    git(
        &sb,
        &sb.repo(),
        &["merge-base", "--is-ancestor", &main, &run_branch(&sb, &run)],
    );
    assert!(
        git(
            &sb,
            &sb.repo(),
            &["ls-tree", "--name-only", &run_branch(&sb, &run)]
        )
        .lines()
        .all(|name| name != "other.txt")
    );
}

#[test]
fn accepted_merged_work_advances_with_later_dirty_retained_worktree() {
    let (mut sb, service, run) = setup();
    let id = task(&sb, &run, "b", "aa07", "code.txt", "committed\n");
    report_code_result(&mut sb, &run, &id, false);
    wait_step(&sb, &service, &run, &id, "waiting");
    drop(service);
    // Complete acceptance with the service stopped, so the next scan cannot win the race.
    let c = ctx(&sb);
    let mut conn = db::open(&c).unwrap();
    let row = db::require_run(&conn, &run).unwrap();
    branch::with_merge_lock(&c, &run, || {
        branch::merge_task_under_lock(&c, &mut conn, &row, &stored(&sb, &id))
    })
    .unwrap();
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .update_current(&id, c.now, |t| {
            t["review"] = json!({"accepted": true, "at": c.now});
            Ok(())
        })
        .unwrap();
    let wt = stored(&sb, &id)["worktree"].as_str().unwrap().to_owned();
    fs::write(Path::new(&wt).join("later-untracked"), "later edit").unwrap();
    let service = sb.serve();
    wait_step(&sb, &service, &run, &id, "done");
    assert_eq!(
        fs::read_to_string(Path::new(&wt).join("later-untracked")).unwrap(),
        "later edit"
    );
}

fn child_identity(pid: i32) -> String {
    let out = Command::new("/bin/ps")
        .args(["-o", "stat=,lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .env("TZ", "UTC0")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}
struct MergeChild {
    pid: i32,
    identity: String,
}
impl MergeChild {
    fn alive(&self) -> bool {
        let now = child_identity(self.pid);
        !now.is_empty()
            && !now.starts_with('Z')
            && now
                .split_whitespace()
                .skip(1)
                .eq(self.identity.split_whitespace().skip(1))
    }
    fn signal(&self, signal: nix::sys::signal::Signal) {
        if self.alive() {
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(self.pid), signal).unwrap();
        }
    }
}
impl Drop for MergeChild {
    fn drop(&mut self) {
        self.signal(nix::sys::signal::Signal::SIGKILL);
    }
}
#[test]
fn crash_during_merge_preserves_child_ownership_until_it_exits() {
    let (mut sb, service, run) = setup();
    let id = task(&sb, &run, "b", "aa08", "code.txt", "committed\n");
    report_code_result(&mut sb, &run, &id, false);
    wait_step(&sb, &service, &run, &id, "waiting");
    drop(service);
    let marker = sb.scratch("merge-child").join("pid");
    sb.stub_script("git", &format!("#!/bin/sh\nmarker='{}'\nfor arg in \"$@\"; do\nif [ \"$arg\" = merge ] && [ ! -f \"$marker\" ]; then\n echo $$ > \"$marker.tmp\" && mv \"$marker.tmp\" \"$marker\"\n kill -STOP $$\nfi\ndone\nexec /usr/bin/git \"$@\"\n", marker.display()));
    let mut service = sb.serve();
    let child = std::thread::scope(|scope| {
        let (sb_ref, service_ref, id_ref) = (&sb, &service, &id);
        let request = scope.spawn(move || {
            sb_ref.http(
                service_ref,
                "task.review",
                json!({"id": id_ref, "verdict": "accept"}),
            )
        });
        // The stub publishes its pid atomically (temp file + mv), but still wait until the marker
        // parses as a pid rather than merely exists. The guard is built before anything that can
        // panic, so a failed wait or assertion cannot leak the stopped stub.
        let mut pid: Option<i32> = None;
        let seen = sb.wait_until(Duration::from_secs(15), || {
            pid = fs::read_to_string(&marker)
                .ok()
                .and_then(|text| text.trim().parse().ok());
            pid.is_some()
        });
        let child = pid.map(|pid| MergeChild {
            pid,
            identity: child_identity(pid),
        });
        assert!(seen, "the stub never published its pid");
        let child = child.unwrap();
        // Kill only the service, retaining its stopped Git child on platforms without PDEATHSIG.
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(service.pid as i32),
            nix::sys::signal::Signal::SIGKILL,
        )
        .unwrap();
        let _ = request.join();
        child
    });
    service.child_mut().wait().unwrap();
    drop(service);
    let lock = sb.pacer_home().join(format!("orca/run-merge-{run}.lock"));
    let record = fs::read_to_string(&lock).unwrap();
    assert!(
        record.contains(&format!("\nchild\t{}\t", child.pid)),
        "child absent from lock: {record}"
    );
    let service = sb.serve();
    #[cfg(target_os = "linux")]
    assert!(sb.wait_until(Duration::from_secs(5), || !child.alive()));
    if child.alive() {
        let result =
            branch::with_merge_lock_timeout(&ctx(&sb), &run, Duration::from_millis(30), || Ok(()));
        assert!(
            result.is_err(),
            "reclaimed while previous Git child could write"
        );
        assert_eq!(
            db::step_by_task(&db::open(&ctx(&sb)).unwrap(), &id)
                .unwrap()
                .unwrap()
                .status,
            "waiting"
        );
        child.signal(nix::sys::signal::Signal::SIGCONT);
        assert!(sb.wait_until(Duration::from_secs(10), || !child.alive()));
    }
    ok(
        &sb,
        &service,
        "task.review",
        json!({"id": id, "verdict": "accept"}),
    );
    wait_step(&sb, &service, &run, &id, "done");
    git(
        &sb,
        &sb.repo(),
        &[
            "merge-base",
            "--is-ancestor",
            &format!("pacer/{id}"),
            &run_branch(&sb, &run),
        ],
    );
}

fn assert_no_merge(sb: &Sandbox, wt: &Path) {
    let out = Command::new("git")
        .arg("-C")
        .arg(wt)
        .args(["rev-parse", "--verify", "MERGE_HEAD"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", sb.home())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "unfinished merge: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}
#[test]
fn merge_head_oracle_detects_an_unfinished_linked_worktree_merge() {
    let (sb, service, run) = setup();
    let c = ctx(&sb);
    let conn = db::open(&c).unwrap();
    let row = db::require_run(&conn, &run).unwrap();
    let wt = branch::with_merge_lock(&c, &run, || branch::integration_under_lock(&c, &conn, &row))
        .unwrap();
    let merge_head = git(&sb, &wt, &["rev-parse", "--git-path", "MERGE_HEAD"]);
    let sha = git(&sb, &wt, &["rev-parse", "HEAD"]);
    fs::write(&merge_head, format!("{sha}\n")).unwrap();
    assert!(
        std::panic::catch_unwind(|| assert_no_merge(&sb, &wt)).is_err(),
        "oracle missed real MERGE_HEAD"
    );
    fs::remove_file(merge_head).unwrap();
    assert_no_merge(&sb, &wt);
    drop(service);
}

#[test]
fn git_helper_refuses_unregistered_matching_parent_even_after_release() {
    use std::{io::Write, process::Stdio};
    let sb = Sandbox::new(Opts::core_off());
    let marker = sb.scratch("helper-git").join("ran");
    sb.stub_script(
        "git",
        &format!(
            "#!/bin/sh\necho ran > '{}'\nexec /usr/bin/git \"$@\"\n",
            marker.display()
        ),
    );
    for (parent, release) in [
        (std::process::id(), None),
        (std::process::id(), Some(0)),
        (std::process::id() + 1, Some(1)),
        (std::process::id(), Some(1)),
    ] {
        let mut child = Command::new(std::env::var_os("PACER_ACCEPTANCE_PACER").unwrap())
            .args([
                "_workflow-git",
                &parent.to_string(),
                "run_unregistered",
                "-c",
                "alias.run=!echo unauthorized-git-ran",
                "run",
            ])
            .env_clear()
            .env("HOME", sb.home())
            .env("PACER_HOME", sb.pacer_home())
            .env("PACER_LOGIN_ENV", "off")
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", sb.stubs_dir().display()),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(byte) = release {
            // A refused parent may have already closed stdin.
            let _ = child.stdin.as_mut().unwrap().write_all(&[byte]);
        }
        drop(child.stdin.take());
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success(), "{parent} {release:?}");
        assert!(out.stdout.is_empty(), "Git ran without authorization");
        assert!(!marker.exists(), "Git ran before authorization");
    }
}

#[test]
fn registered_git_helper_accepts_only_operations_and_clears_git_overrides() {
    use std::{io::Write, process::Stdio};
    let (sb, service, run) = setup();
    drop(service);
    let c = ctx(&sb);
    let marker = sb.scratch("registered-helper").join("ran");
    sb.stub_script(
        "git",
        &format!(
            "#!/bin/sh\necho ran >> '{}'\nexec /usr/bin/git \"$@\"\n",
            marker.display()
        ),
    );
    for (request, register, success) in [
        (vec!["integration-create"], false, false),
        (vec!["-c", "alias.run=!echo bad", "run"], true, false),
        (vec!["merge", "--help"], true, false),
        (vec!["integration-create", "-C", "/invalid"], true, false),
        (vec!["integration-create"], true, true),
    ] {
        branch::with_merge_lock(&c, &run, || {
            let mut child = Command::new(std::env::var_os("PACER_ACCEPTANCE_PACER").unwrap())
                .args(["_workflow-git", &std::process::id().to_string(), &run])
                .args(&request)
                .env_clear()
                .env("HOME", sb.home())
                .env("PACER_HOME", sb.pacer_home())
                .env("PACER_LOGIN_ENV", "off")
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin", sb.stubs_dir().display()),
                )
                .env("GIT_DIR", "/invalid")
                .env("GIT_CONFIG_COUNT", "invalid")
                .env("GIT_CONFIG_PARAMETERS", "invalid")
                .env("GIT_CONFIG_GLOBAL", "/invalid")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            if register {
                pacer_foundation::lock::record_child(&c, &format!("run-merge-{run}"), child.id())
                    .unwrap();
            }
            child.stdin.take().unwrap().write_all(&[1]).unwrap();
            let out = child.wait_with_output().unwrap();
            assert_eq!(
                out.status.success(),
                success,
                "{request:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(marker.exists(), success, "Git execution: {request:?}");
            Ok(())
        })
        .unwrap();
    }
    let top = git(&sb, &sb.repo(), &["rev-parse", "--show-toplevel"]);
    assert!(branch::integration_path(&c, &top, &run).exists());
}

// Both transports terminate in upload-pack on the sandbox's bare origin: no network.
fn authenticated_base_fetch(https: bool, askpass: bool) {
    let (sb, service, run) = setup();
    drop(service);
    let marker = sb.scratch("auth-fetch").join("authenticated");
    let errors = sb.scratch("auth-fetch").join("errors");
    let transports = sb.scratch("git-transports");
    std::os::unix::fs::symlink(
        sb.stubs_dir().join("git-remote-https"),
        transports.join("git-remote-https"),
    )
    .unwrap();
    let mut c = ctx(&sb);
    c.env.insert(
        "PATH".into(),
        format!("{}:/usr/bin:/bin", sb.stubs_dir().display()),
    );
    c.env.insert("USER".into(), "fixture-user".into());
    c.env
        .insert("SSH_AUTH_SOCK".into(), "fixture-agent-socket".into());
    for (key, value) in [
        ("GIT_DIR", "/invalid"),
        ("GIT_CONFIG_PARAMETERS", "invalid"),
        ("GIT_CONFIG_GLOBAL", "/invalid"),
        ("GIT_EXEC_PATH", "/invalid"),
    ] {
        c.env.insert(key.into(), value.into());
    }
    // A private Git wrapper supplies only the local HTTPS transport implementation.
    // It also observes the environment after BOTH service/helper boundaries.
    sb.stub_script(
        "git",
        &format!(
            r#"#!/bin/sh
set -eu
[ -z "${{GIT_DIR+x}}" ] && [ -z "${{GIT_CONFIG_PARAMETERS+x}}" ]
[ "${{GIT_CONFIG_GLOBAL-}}" != /invalid ] && [ -z "${{GIT_EXEC_PATH+x}}" ]
[ "$GIT_TERMINAL_PROMPT" = 0 ]
PATH=/usr/bin:/bin GIT_SSH='{}' exec /usr/bin/git --exec-path='{}' "$@" 2>>'{}'
"#,
            sb.stubs_dir().join("ssh").display(),
            transports.display(),
            errors.display()
        ),
    );
    if askpass {
        sb.stub_script(
            "askpass-fixture",
            &format!(
                r#"#!/bin/sh
set -eu
echo askpass >> '{}'
case "$*" in
  *Username*) echo fixture ;;
  *) echo fixture-secret ;;
esac
"#,
                marker.display()
            ),
        );
        let program = sb.stubs_dir().join("askpass-fixture").display().to_string();
        c.env.insert("GIT_ASKPASS".into(), program.clone());
        c.env.insert("SSH_ASKPASS".into(), program);
        c.env.insert("SSH_ASKPASS_REQUIRE".into(), "force".into());
    }
    if https {
        sb.stub_script(
            "git-credential-fixture",
            &format!(
                r#"#!/bin/sh
set -eu
[ "$1" = get ] || exit 0
cat >/dev/null
printf 'username=fixture\npassword=fixture-secret\n'
echo credential >> '{}'
"#,
                marker.display()
            ),
        );
        if !askpass {
            fs::write(
                sb.home().join(".gitconfig"),
                format!(
                    "[credential]\n\thelper = {}\n",
                    sb.stubs_dir().join("git-credential-fixture").display()
                ),
            )
            .unwrap();
        }
        sb.stub_script(
            "git-remote-https",
            &format!(
                r#"#!/bin/sh
set -eu
while IFS= read -r command; do
  case "$command" in
    capabilities) printf 'connect\n\n' ;;
    'connect git-upload-pack')
      credential=$(printf 'protocol=https\nhost=fixture.invalid\n\n' | /usr/bin/git credential fill)
      case "$credential" in *'password=fixture-secret'*) ;; *) exit 92 ;; esac
      printf '\n'
      exec /usr/bin/git-upload-pack '{}'
      ;;
    *) exit 93 ;;
  esac
done
"#,
                sb.origin().display()
            ),
        );
        git(
            &sb,
            &sb.repo(),
            &[
                "remote",
                "set-url",
                "origin",
                "https://fixture.invalid/repo.git",
            ],
        );
    } else {
        sb.stub_script(
            "ssh",
            &format!(
                r#"#!/bin/sh
set -eu
[ "${{SSH_AUTH_SOCK-}}" = fixture-agent-socket ]
if [ "{}" = true ]; then
  [ "${{SSH_ASKPASS_REQUIRE-}}" = force ]
  [ "${{SSH_ASKPASS-}}" = '{}' ]
  printf '%s\n' "$SSH_ASKPASS" "$SSH_ASKPASS_REQUIRE" >> '{}'
  [ "$("$SSH_ASKPASS" passphrase)" = fixture-secret ]
fi
case "$*" in *git-upload-pack*) ;; *) exit 94 ;; esac
echo ssh >> '{}'
exec /usr/bin/git-upload-pack '{}'
"#,
                askpass,
                sb.stubs_dir().join("askpass-fixture").display(),
                marker.display(),
                marker.display(),
                sb.origin().display()
            ),
        );
        c.env.insert(
            "GIT_SSH_COMMAND".into(),
            sb.stubs_dir().join("ssh").display().to_string(),
        );
        git(
            &sb,
            &sb.repo(),
            &[
                "remote",
                "set-url",
                "origin",
                "fixture@fixture.invalid:repo.git",
            ],
        );
        // Avoid Git's ssh variant probe; this setting must survive sanitization.
        c.env.insert("GIT_SSH_VARIANT".into(), "ssh".into());
    }
    let conn = db::open(&c).unwrap();
    conn.execute(
        "UPDATE workflow_runs SET base_ref = 'origin/main' WHERE id = ?",
        [&run],
    )
    .unwrap();
    let rev = db::require_run(&conn, &run).unwrap().rev;
    git(
        &sb,
        &sb.repo(),
        &["update-ref", "-d", "refs/remotes/origin/main"],
    );
    let result = branch::sync_base(&c, &run, rev)
        .unwrap_or_else(|e| panic!("{e:?}: {}", fs::read_to_string(&errors).unwrap_or_default()));
    assert_eq!(result["ok"], true, "{result}");
    assert!(marker.exists(), "authentication path was not exercised");
    assert_eq!(
        git(&sb, &sb.repo(), &["rev-parse", "origin/main"]),
        git(&sb, &sb.repo(), &["rev-parse", "main"])
    );
}

#[test]
fn base_fetch_preserves_ssh_agent_and_rejects_inherited_git_redirection() {
    authenticated_base_fetch(false, false);
}

#[test]
fn base_fetch_preserves_global_https_credential_helper() {
    authenticated_base_fetch(true, false);
}

#[test]
fn base_fetch_preserves_inherited_https_askpass() {
    authenticated_base_fetch(true, true);
}

#[test]
fn base_fetch_preserves_forced_ssh_askpass() {
    authenticated_base_fetch(false, true);
}

#[test]
fn merge_signoff_is_repo_opt_in_for_accept_and_sync_base() {
    let (sb, service, run) = setup();
    let first = task(&sb, &run, "a", "5a01", "a.txt", "first\n");
    ok(
        &sb,
        &service,
        "task.review",
        json!({"id":first,"verdict":"accept"}),
    );
    let branch = run_branch(&sb, &run);
    let message = git(&sb, &sb.repo(), &["log", "-1", "--format=%B", &branch]);
    assert!(!message.contains("Signed-off-by:"), "{message}");
    fs::create_dir_all(sb.repo().join(".pacer")).unwrap();
    fs::write(
        sb.repo().join(".pacer/workflow.json"),
        r#"{"merge_signoff":true}"#,
    )
    .unwrap();
    let second = task(&sb, &run, "b", "5a02", "b.txt", "second\n");
    ok(
        &sb,
        &service,
        "task.review",
        json!({"id":second,"verdict":"accept"}),
    );
    let message = git(&sb, &sb.repo(), &["log", "-1", "--format=%B", &branch]);
    assert!(
        message.contains("Signed-off-by: pacer <pacer@localhost>"),
        "{message}"
    );
    fs::write(sb.repo().join("base-signoff.txt"), "base moved\n").unwrap();
    git(&sb, &sb.repo(), &["add", "base-signoff.txt"]);
    git(&sb, &sb.repo(), &["commit", "-m", "base moved"]);
    let get = ok(&sb, &service, "run.get", json!({"id":run}));
    let synced = ok(
        &sb,
        &service,
        "run.sync_base",
        json!({"id":run,"expect_rev":get["run"]["rev"]}),
    );
    assert_eq!(synced["ok"], true, "{synced}");
    let message = git(&sb, &sb.repo(), &["log", "-1", "--format=%B", &branch]);
    assert!(
        message.contains("Signed-off-by: pacer <pacer@localhost>"),
        "{message}"
    );
    fs::write(
        sb.repo().join(".pacer/workflow.json"),
        r#"{"merge_signoff":"true"}"#,
    )
    .unwrap();
    fs::write(sb.repo().join("base-signoff.txt"), "base moved again\n").unwrap();
    git(&sb, &sb.repo(), &["add", "base-signoff.txt"]);
    git(&sb, &sb.repo(), &["commit", "-m", "base moved again"]);
    let get = ok(&sb, &service, "run.get", json!({"id":run}));
    ok(
        &sb,
        &service,
        "run.sync_base",
        json!({"id":run,"expect_rev":get["run"]["rev"]}),
    );
    let message = git(&sb, &sb.repo(), &["log", "-1", "--format=%B", &branch]);
    assert!(!message.contains("Signed-off-by:"), "{message}");
}

/// Seed the shared-state shape left by TS: the generate child is already complete,
/// with accepted commits on its own branch, while the parent is still waiting.
fn legacy_generated(conflict: bool) -> (Sandbox, String, String) {
    let (sb, service, id) = setup();
    let def = "id: legacy\nversion: 1\nsteps:\n  gate:\n    type: human\n    decision: must\n    question: {text: Wait?, kind: yes_no}\n  plan:\n    type: generate\n    prompt: Plan\n    limits: {step_types: [agent, human], max_steps: 8}\n  next:\n    type: agent\n    kind: feature\n    prompt: Use generated commits\n  end:\n    type: end\nedges:\n  - [gate, plan]\n  - [plan, next]\n  - [next, end]\n";
    ok(&sb, &service, "workflow.add", json!({"source":def}));
    drop(service);
    fs::write(sb.pacer_home().join("strategy.yaml"), "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n").unwrap();
    let c = ctx(&sb);
    let mut conn = db::open(&c).unwrap();
    let parent = db::require_run(&conn, &id).unwrap();
    let owner = parent.branch.as_deref().unwrap();
    let base = git(&sb, &sb.repo(), &["rev-parse", "main"]);
    git(&sb, &sb.repo(), &["checkout", "-b", "legacy-child", &base]);
    fs::write(sb.repo().join("README.md"), "accepted generated work\n").unwrap();
    git(&sb, &sb.repo(), &["add", "README.md"]);
    git(&sb, &sb.repo(), &["commit", "-m", "accepted child work"]);
    let tip = git(&sb, &sb.repo(), &["rev-parse", "HEAD"]);
    if conflict {
        git(&sb, &sb.repo(), &["checkout", owner]);
        fs::write(sb.repo().join("README.md"), "owner work\n").unwrap();
        git(&sb, &sb.repo(), &["add", "README.md"]);
        git(&sb, &sb.repo(), &["commit", "-m", "owner work"]);
    }
    git(&sb, &sb.repo(), &["checkout", "main"]);
    let tx = conn.transaction().unwrap();
    tx.execute(
        "UPDATE workflow_runs SET workflow='legacy',status='waiting' WHERE id=?",
        [&id],
    )
    .unwrap();
    tx.execute(
        "UPDATE workflow_steps SET status='done',advanced_at=1 WHERE run_id=?",
        [&id],
    )
    .unwrap();
    tx.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,parent_run_id,parent_step,branch,base_ref,base_sha) SELECT 'run_legacy','legacy',1,repo,brief,title,'done','{}',1,created_at,updated_at,id,'plan','legacy-child','main',? FROM workflow_runs WHERE id=?", rusqlite::params![base,id]).unwrap();
    tx.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,result) VALUES (?,'plan',1,'','waiting',1,?)",rusqlite::params![id,json!({"childRunId":"run_legacy"}).to_string()]).unwrap();
    // Capture the durable adoption marker at successor admission, rather than merely
    // checking it later (which would miss the original ordering bug).
    tx.execute_batch("CREATE TABLE legacy_admission (task_id TEXT, child_branch TEXT);
        CREATE TRIGGER legacy_admission AFTER INSERT ON tasks
        WHEN json_extract(NEW.record, '$.workflowStep') = 1
        BEGIN
          INSERT INTO legacy_admission SELECT NEW.id, branch FROM workflow_runs WHERE id='run_legacy';
        END;").unwrap();
    tx.commit().unwrap();
    (sb, id, tip)
}
fn legacy_step(sb: &Sandbox, id: &str, step: &str) -> Option<pacer_workflow_run::model::StepRow> {
    db::steps_of_run(&db::open(&ctx(sb)).unwrap(), id)
        .unwrap()
        .into_iter()
        .find(|r| r.key.step_id == step)
}
fn successor_base(sb: &Sandbox, task: &str) -> String {
    let conn = db::open(&ctx(sb)).unwrap();
    let pending: Option<String> = conn
        .query_row(
            "SELECT child_branch FROM legacy_admission WHERE task_id=?",
            [task],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        pending.is_none(),
        "successor admitted before child adoption"
    );
    stored(sb, task)["brief"]["base"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn wait_successor(sb: &Sandbox, id: &str) -> String {
    for _ in 0..200 {
        if let Some(task) = legacy_step(sb, id, "next").and_then(|r| r.task_id) {
            return task;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "generated parent did not delegate its successor: {:?} {:?}",
        db::require_run(&db::open(&ctx(sb)).unwrap(), id).unwrap(),
        db::steps_of_run(&db::open(&ctx(sb)).unwrap(), id).unwrap()
    );
}
#[test]
fn legacy_generated_commits_are_adopted_before_successor_delegation() {
    let (sb, id, tip) = legacy_generated(false);
    let service = sb.serve();
    let task = wait_successor(&sb, &id);
    let base = successor_base(&sb, &task);
    // The successor was admitted only after adoption and uses the owner containing it.
    git(
        &sb,
        &sb.repo(),
        &["merge-base", "--is-ancestor", &tip, &base],
    );
    assert_eq!(
        git(&sb, &sb.repo(), &["show", &format!("{base}:README.md")]),
        "accepted generated work"
    );
    assert_eq!(legacy_step(&sb, &id, "plan").unwrap().status, "done");
    assert!(
        db::require_run(&db::open(&ctx(&sb)).unwrap(), "run_legacy")
            .unwrap()
            .branch
            .is_none()
    );
    drop(service);
}
#[test]
fn conflicting_legacy_generated_branch_waits_and_retries_without_restart() {
    let (sb, id, tip) = legacy_generated(true);
    let service = sb.serve();
    for _ in 0..200 {
        if legacy_step(&sb, &id, "plan").unwrap().result.unwrap()["adoptError"].is_string() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // At least two ticks must leave the step and successor untouched.
    std::thread::sleep(Duration::from_secs(3));
    let step = legacy_step(&sb, &id, "plan").unwrap();
    assert_eq!(step.status, "waiting");
    assert!(
        step.result.unwrap()["adoptError"]
            .as_str()
            .unwrap()
            .contains("conflict")
    );
    assert!(legacy_step(&sb, &id, "next").is_none());
    assert_eq!(
        db::require_run(&db::open(&ctx(&sb)).unwrap(), &id)
            .unwrap()
            .status,
        "waiting"
    );
    // Resolve the source against the owner's current tip; the same service retries.
    let owner = run_branch(&sb, &id);
    git(&sb, &sb.repo(), &["checkout", "legacy-child"]);
    git(
        &sb,
        &sb.repo(),
        &["merge", "-s", "ours", "--no-edit", &owner],
    );
    git(&sb, &sb.repo(), &["checkout", "main"]);
    let task = wait_successor(&sb, &id);
    let base = successor_base(&sb, &task);
    git(
        &sb,
        &sb.repo(),
        &["merge-base", "--is-ancestor", &tip, &base],
    );
    let step = legacy_step(&sb, &id, "plan").unwrap();
    assert_eq!(step.status, "done");
    assert!(step.result.unwrap().get("adoptError").is_none());
    drop(service);
}

/// A two-branch code fan-out under review with the given `join:`: both branches parked as a
/// reported code branch parks, behind a gate that is already answered.
fn fan_review(join: &str) -> (Sandbox, Service, String, String, String) {
    let (sb, service, _) = setup();
    let def = format!(
        "id: fanmerge\nversion: 1\nsteps:\n  gate:\n    type: human\n    decision: must\n    question: {{text: Proceed?, kind: yes_no}}\n  f:\n    type: fanout\n    branches: [x, y]\n    each:\n      type: agent\n      kind: feature\n      prompt: change {{{{branch}}}}\n    join: {join}\n  end:\n    type: end\nedges:\n  - [gate, f]\n  - [f, end]\n"
    );
    ok(&sb, &service, "workflow.add", json!({"source": def}));
    let run = ok(
        &sb,
        &service,
        "run.start",
        json!({"workflow": "fanmerge", "repo": sb.repo(), "brief": "fan merges"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let c = ctx(&sb);
    let conn = db::open(&c).unwrap();
    let row = db::require_run(&conn, &run).unwrap();
    branch::ensure_run_branch(&c, &conn, &row).unwrap();
    conn.execute("DELETE FROM workflow_steps WHERE run_id = ?", [&run])
        .unwrap();
    let x = branch_task(&sb, &run, "f", "x", "ab01", "x.txt", "x\n");
    let y = branch_task(&sb, &run, "f", "y", "ab02", "y.txt", "y\n");
    (sb, service, run, x, y)
}
fn joins(sb: &Sandbox, run: &str) -> i64 {
    db::open(&ctx(sb))
        .unwrap()
        .query_row(
            "SELECT count(*) FROM workflow_steps WHERE run_id = ? AND step_id = 'f' AND branch = ''",
            [run],
            |r| r.get(0),
        )
        .unwrap()
}
fn reached_end(sb: &Sandbox, service: &Service, run: &str) -> bool {
    ok(sb, service, "run.get", json!({"id": run}))["run"]["status"] == "done"
}
fn accept(sb: &Sandbox, service: &Service, run: &str, task: &str) {
    ok(
        sb,
        service,
        "task.review",
        json!({"id": task, "verdict": "accept"}),
    );
    wait_step(sb, service, run, task, "done");
}

/// N6b-7: a reviewed fan-out branch is joined (`joinFanout`), not advanced on its own. Under
/// `join: all`, accepting the first branch leaves the join open and the run where it is; accepting
/// the second writes the one join row and the run carries on.
#[test]
fn accepted_fan_out_branches_join_once_under_join_all_with_review() {
    let (sb, service, run, x, y) = fan_review("all");
    accept(&sb, &service, &run, &x);
    assert_eq!(
        joins(&sb, &run),
        0,
        "one accepted branch does not join the other"
    );
    assert!(
        !reached_end(&sb, &service, &run),
        "the run stays put after the first accept"
    );
    accept(&sb, &service, &run, &y);
    assert!(
        sb.wait_until(Duration::from_secs(15), || joins(&sb, &run) == 1),
        "the join row is written once both are accepted"
    );
    assert!(sb.wait_until(Duration::from_secs(15), || reached_end(&sb, &service, &run)));
    assert_eq!(joins(&sb, &run), 1);
    drop(service);
}

/// The same under `join: any` and `join: {quorum: 2}`: `any` joins on the first accepted branch
/// (and the second one does not join again); a quorum of two waits for both.
#[test]
fn accepted_fan_out_branches_join_by_any_and_quorum_with_review() {
    let (sb, service, run, x, y) = fan_review("any");
    accept(&sb, &service, &run, &x);
    assert!(
        sb.wait_until(Duration::from_secs(15), || joins(&sb, &run) == 1),
        "any joins on the first accepted branch"
    );
    assert!(sb.wait_until(Duration::from_secs(15), || reached_end(&sb, &service, &run)));
    // The late verdict may be refused or taken; either way it does not join a second time.
    let _ = sb.http(
        &service,
        "task.review",
        json!({"id": y, "verdict": "accept"}),
    );
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(joins(&sb, &run), 1, "the second accept does not join again");
    drop(service);

    let (sb, service, run, x, y) = fan_review("{quorum: 2}");
    accept(&sb, &service, &run, &x);
    assert_eq!(joins(&sb, &run), 0);
    assert!(
        !reached_end(&sb, &service, &run),
        "one of two is short of the quorum"
    );
    accept(&sb, &service, &run, &y);
    assert!(sb.wait_until(Duration::from_secs(15), || joins(&sb, &run) == 1));
    assert!(sb.wait_until(Duration::from_secs(15), || reached_end(&sb, &service, &run)));
    drop(service);
}

/// Under `join: settled` a rejected branch settles at review, but an attempt that already has its
/// join row is only closed (`fanoutJoined`): the join is not decided twice.
#[test]
fn a_settled_reject_after_the_join_only_closes_the_branch() {
    let (sb, service, run, x, _y) = fan_review("settled");
    let conn = db::open(&ctx(&sb)).unwrap();
    conn.execute(
        "INSERT INTO workflow_steps(run_id, step_id, attempt, branch, status, result, started_at, advanced_at) VALUES (?, 'f', 1, '', 'done', '{\"sentinel\":true}', 1800000000, 1800000000)",
        [&run],
    )
    .unwrap();
    ok(
        &sb,
        &service,
        "task.review",
        json!({"id": x, "verdict": "reject"}),
    );
    wait_step(&sb, &service, &run, &x, "failed");
    let row = db::step_by_task(&conn, &x).unwrap().unwrap();
    assert_eq!(row.error.as_deref(), Some("review rejected"));
    assert!(row.advanced_at.is_some(), "the rejected branch is closed");
    assert_eq!(joins(&sb, &run), 1, "no second join row");
    let result: String = conn
        .query_row(
            "SELECT result FROM workflow_steps WHERE run_id = ? AND step_id = 'f' AND branch = ''",
            [&run],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        result, "{\"sentinel\":true}",
        "the join row was not rewritten"
    );
    drop(service);
}
