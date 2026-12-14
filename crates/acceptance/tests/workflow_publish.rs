#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
//! Publication over the authenticated core-off HTTP door; local Git and stub gh only.
use pacer_acceptance::{Opts, Sandbox, Service};
use pacer_foundation::Ctx;
use pacer_workflow_run::{branch, db};
use serde_json::{Value, json};
use std::{collections::HashMap, fs, path::Path, process::Command};
const DEF: &str = "id: publication\nversion: 1\nsteps:\n  approve:\n    type: human\n    decision: must\n    approves: publish\n    question: {text: Publish?, kind: yes_no}\n  end:\n    type: end\nedges:\n  - [approve, end]\n";
fn git(sb: &Sandbox, dir: &Path, args: &[&str]) -> String {
    let out = Command::new("/usr/bin/git")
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
fn ok(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = sb.http(s, op, p);
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}
fn ctx(sb: &Sandbox) -> Ctx {
    pacer_workflow_run::set_git_helper_executable(
        std::env::var_os("PACER_ACCEPTANCE_PACER")
            .expect("pinned binary")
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
fn setup(draft: bool) -> (Sandbox, Service, String) {
    let mut sb = Sandbox::new(Opts::core_off());
    for tool in [
        "claude",
        "codex",
        "opencode",
        "cursor-agent",
        "ssh",
        "launchctl",
        "systemctl",
    ] {
        sb.stub_script(tool, "#!/bin/sh\nexit 97\n");
    }
    let fx = sb.scratch("publish");
    sb.set_env("PUB_FIXTURE", fx.to_str().unwrap()); // Must never reach publish children.
    sb.stub_script("gh",&format!(r##"#!/bin/sh
set -eu
fx='{}'
test -z "${{PACER_HOME:-}}"
test -z "${{PUB_FIXTURE:-}}"
test "${{GIT_TERMINAL_PROMPT}}" = 0
printf '%s\n' "$*" >> "$fx/gh.log"
case "$1 $2" in
  'pr view') cat "$fx/view.json" ;;
  'pr list')
    case " $* " in *' --state open '*) cat "$fx/open.json";;
      *) if test -f "$fx/created"; then printf '[{{"url":"https://example.invalid/pr/1"}}]'; else printf '[]'; fi;; esac ;;
  'pr create')
    if test -f "$fx/refuse-create"; then exit 43; fi
    cat > "$fx/body"
    printf 'create\n' >> "$fx/creates"
    touch "$fx/created"
    if test -f "$fx/crash"; then exit 1; fi
    printf 'https://example.invalid/pr/1\n' ;;
  *) exit 99 ;;
esac
"##,fx.display()));
    fs::write(fx.join("open.json"), "[]").unwrap();
    sb.stub_script(
        "git",
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}/git.log'\nexec /usr/bin/git \"$@\"\n",
            fx.display()
        ),
    );
    let s = sb.serve();
    ok(&sb, &s, "workflow.add", json!({"source":DEF}));
    let mut p = json!({"workflow":"publication","repo":sb.repo(),"brief":"fixture"});
    if draft {
        p["publish"] = json!("draft");
    }
    let run = ok(&sb, &s, "run.start", p);
    let id = run["id"].as_str().unwrap().to_owned();
    let c = ctx(&sb);
    let conn = db::open(&c).unwrap();
    let run = db::require_run(&conn, &id).unwrap();
    let run = branch::ensure_run_branch(&c, &conn, &run).unwrap();
    git(
        &sb,
        &sb.repo(),
        &["checkout", run.branch.as_deref().unwrap()],
    );
    git(
        &sb,
        &sb.repo(),
        &["commit", "--allow-empty", "-m", "run work"],
    );
    git(&sb, &sb.repo(), &["checkout", "main"]);
    (sb, s, id)
}
fn run(sb: &Sandbox, s: &Service, id: &str) -> Value {
    ok(sb, s, "run.get", json!({"id":id}))["run"].clone()
}
fn publish(sb: &Sandbox, s: &Service, id: &str, draft: bool) -> pacer_acceptance::HttpReply {
    let r = run(sb, s, id);
    sb.http(s,"run.publish",json!({"id":id,"expect_rev":r["rev"],"draft":draft,"title":"A publication","body":"body with $(literal) and `ticks`\n"}))
}
fn approve(sb: &Sandbox, s: &Service, id: &str) {
    let r = run(sb, s, id);
    ok(
        sb,
        s,
        "run.answer",
        json!({"id":id,"step":"approve","answer":"yes","expect_rev":r["rev"]}),
    );
}
fn view(sb: &Sandbox, id: &str, state: &str, draft: bool, head: Option<&str>) {
    let c = ctx(sb);
    let db = db::open(&c).unwrap();
    let r = db::require_run(&db, id).unwrap();
    let tip = git(
        sb,
        &sb.repo(),
        &["rev-parse", &format!("refs/heads/{}", r.branch.unwrap())],
    );
    let mut v = json!({"url":"https://example.invalid/pr/1","state":state,"isDraft":draft});
    if let Some(head) = head {
        v["headRefOid"] = json!(if head == "current" {
            tip.as_str()
        } else {
            head
        });
    }
    fs::write(sb.scratch("publish").join("view.json"), v.to_string()).unwrap();
}
#[test]
fn approval_debt_reopens_and_publish_is_explicit_and_idempotent() {
    let (sb, s, id) = setup(false);
    let denied = publish(&sb, &s, &id, false);
    assert_ne!(denied.status, 200);
    assert!(denied.body.contains("approval"), "{}", denied.body);
    approve(&sb, &s, &id);
    let held = run(&sb, &s, &id);
    assert_eq!(held["status"], "waiting");
    let c = ctx(&sb);
    let conn = db::open(&c).unwrap();
    let rows = db::steps_of_run(&conn, &id).unwrap();
    assert!(rows.iter().any(|r| {
        r.key.attempt == 2
            && r.status == "waiting"
            && r.trigger
                .as_deref()
                .unwrap_or("")
                .starts_with("publish-hold:")
    }));
    let reply = publish(&sb, &s, &id, false);
    assert_eq!(reply.status, 200, "{}", reply.body);
    let fx = sb.scratch("publish");
    assert_eq!(
        fs::read_to_string(fx.join("body")).unwrap(),
        "body with $(literal) and `ticks`\n"
    );
    let log = fs::read_to_string(fx.join("git.log")).unwrap();
    let pushes = log
        .lines()
        .filter(|l| l.contains(" push "))
        .collect::<Vec<_>>();
    assert_eq!(pushes.len(), 1);
    let branch = reply.json()["result"]["run"]["branch"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(pushes[0].ends_with(&format!(
        "push origin refs/heads/{branch}:refs/heads/{branch}"
    )));
    assert!(!pushes[0].contains("force"));
    view(&sb, &id, "OPEN", false, Some("current"));
    assert_eq!(publish(&sb, &s, &id, false).status, 200);
    assert_eq!(
        fs::read_to_string(fx.join("creates"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    approve(&sb, &s, &id);
    assert_eq!(run(&sb, &s, &id)["status"], "done");
}
#[test]
fn draft_opt_in_refuses_ready_pr_and_recovers_create_failure() {
    let (sb, s, id) = setup(true);
    let fx = sb.scratch("publish");
    fs::write(
        fx.join("open.json"),
        r#"[{"url":"https://example.invalid/ready","state":"OPEN","isDraft":false}]"#,
    )
    .unwrap();
    let r = publish(&sb, &s, &id, true);
    assert_ne!(r.status, 200);
    assert!(r.body.contains("draft opt-in"), "{}", r.body);
    let log = fs::read_to_string(fx.join("git.log")).unwrap();
    assert!(!log.lines().any(|l| l.contains(" push ")));
    fs::write(fx.join("open.json"), "[]").unwrap();
    fs::write(fx.join("crash"), "").unwrap();
    let r = publish(&sb, &s, &id, true);
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        fs::read_to_string(fx.join("creates"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert!(
        fs::read_to_string(fx.join("gh.log"))
            .unwrap()
            .contains("--draft")
    );
    view(&sb, &id, "OPEN", true, Some("current"));
    assert_eq!(publish(&sb, &s, &id, true).status, 200);
    assert_eq!(
        fs::read_to_string(fx.join("creates"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}
#[test]
fn stored_pr_closed_merged_and_stale_tip_are_refused() {
    let (sb, s, id) = setup(false);
    approve(&sb, &s, &id);
    assert_eq!(publish(&sb, &s, &id, false).status, 200);
    for state in ["CLOSED", "MERGED"] {
        view(
            &sb,
            &id,
            state,
            false,
            Some("1111111111111111111111111111111111111111"),
        );
        let r = publish(&sb, &s, &id, false);
        assert_ne!(r.status, 200);
        assert!(r.body.contains(&state.to_ascii_lowercase()), "{}", r.body);
    }
    view(&sb, &id, "MERGED", false, Some("current"));
    assert_eq!(publish(&sb, &s, &id, false).status, 200);
    let c = ctx(&sb);
    let conn = db::open(&c).unwrap();
    let branch = db::require_run(&conn, &id).unwrap().branch.unwrap();
    let wt = branch::integration_path(&c, sb.repo().to_str().unwrap(), &id);
    git(&sb, &wt, &["commit", "--allow-empty", "-m", "later"]);
    view(
        &sb,
        &id,
        "OPEN",
        false,
        Some("1111111111111111111111111111111111111111"),
    );
    let r = publish(&sb, &s, &id, false);
    assert_ne!(r.status, 200);
    assert!(
        r.body.contains("different run branch tip"),
        "{} branch={branch}",
        r.body
    );
}
#[test]
fn executor_publish_is_refused_before_git() {
    let (mut sb, s, id) = setup(true);
    // A separate service with executor identity exercises the public role gate.
    drop(s);
    sb.set_env("PACER_ROLE", "executor");
    let s = sb.serve();
    let r = sb.http(
        &s,
        "run.publish",
        json!({"id":id,"expect_rev":1,"draft":true,"title":"No","body":""}),
    );
    assert_ne!(r.status, 200);
    assert!(
        r.body.contains("executor") || r.body.contains("not_allowed"),
        "{}",
        r.body
    );
}

#[test]
fn failed_push_keeps_hold_and_pre_push_hook_can_refuse() {
    let (sb, s, id) = setup(false);
    approve(&sb, &s, &id);
    let hook = sb.repo().join(".git/hooks/pre-push");
    fs::write(&hook,"#!/bin/sh\ntest -z \"${PACER_HOME:-}\" || exit 98\necho fixture-hook-refusal >&2\nexit 1\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    let r = publish(&sb, &s, &id, false);
    assert_ne!(r.status, 200);
    assert!(
        r.body.contains("fixture-hook-refusal") || r.body.contains("failed to push"),
        "{}",
        r.body
    );
    assert_eq!(run(&sb, &s, &id)["status"], "waiting");
    let c = ctx(&sb);
    let db = db::open(&c).unwrap();
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM workflow_decisions WHERE run_id=? AND kind='published'",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    fs::remove_file(hook).unwrap();
    assert_eq!(publish(&sb, &s, &id, false).status, 200);
}

#[test]
fn superseded_child_debt_requires_approved_replacement_publication() {
    let (sb, s, id) = setup(false);
    let c = ctx(&sb);
    let db = db::open(&c).unwrap();
    let picker = "id: picks\nversion: 1\nsteps:\n  choose:\n    type: choose_workflow\n    from: [publication]\n  end:\n    type: end\nedges:\n  - [choose, end]\n";
    ok(&sb, &s, "workflow.add", json!({"source":picker}));
    drop(s);
    db.execute(
        "UPDATE workflow_runs SET workflow='picks' WHERE id=?",
        [&id],
    )
    .unwrap();
    for child in ["run_old", "run_new"] {
        db.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,parent_run_id,parent_step) SELECT ?,'publication',1,repo,brief,title,'failed','{}',1,created_at,updated_at,id,'choose' FROM workflow_runs WHERE id=?",rusqlite::params![child,id]).unwrap();
    }
    for (attempt, child) in [(1, "run_old"), (2, "run_new")] {
        db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,result,started_at,advanced_at) VALUES (?,'choose',?,'','failed',?,1,1)",rusqlite::params![id,attempt,json!({"childRunId":child}).to_string()]).unwrap();
    }
    db::record_decision(
        &db,
        &pacer_workflow_run::model::StepKey {
            run_id: "run_old".into(),
            step_id: "approve".into(),
            attempt: 1,
            branch: String::new(),
        },
        "person",
        "publish_approved",
        "yes",
        &format!("tip={}", "a".repeat(40)),
        1.0,
    )
    .unwrap();
    let patch = pacer_workflow_run::db::RunPatch {
        status: Some("done".into()),
        ..Default::default()
    };
    assert_eq!(
        db::patch_run(&db, &id, None, &patch, 2.0).unwrap_err().code,
        pacer_foundation::api::Code::NotAllowed
    );
    let key = pacer_workflow_run::model::StepKey {
        run_id: "run_new".into(),
        step_id: "approve".into(),
        attempt: 1,
        branch: String::new(),
    };
    db::record_decision(
        &db,
        &key,
        "engine",
        "published",
        "url",
        &format!("tip={} draft=true", "b".repeat(40)),
        3.0,
    )
    .unwrap();
    assert!(
        db::patch_run(&db, &id, None, &patch, 4.0).is_err(),
        "draft-only replacement cannot discharge old approval"
    );
    db::record_decision(
        &db,
        &key,
        "person",
        "publish_approved",
        "yes",
        &format!("tip={}", "b".repeat(40)),
        5.0,
    )
    .unwrap();
    assert_eq!(
        db::patch_run(&db, &id, None, &patch, 6.0).unwrap().status,
        "done"
    );
}

#[test]
fn cleanup_deletes_only_local_requested_and_merged_branches() {
    let (sb, s, id) = setup(false);
    let r = run(&sb, &s, &id);
    let live = sb.http(
        &s,
        "run.cleanup",
        json!({"id":id,"expect_rev":r["rev"],"delete_branch":true}),
    );
    assert_ne!(live.status, 200);
    assert!(live.body.contains("terminal run"), "{}", live.body);
    let c = ctx(&sb);
    let conn = db::open(&c).unwrap();
    let row = db::require_run(&conn, &id).unwrap();
    let branch_name = row.branch.clone().unwrap();
    let integration =
        branch::with_merge_lock(&c, &id, || branch::integration_under_lock(&c, &conn, &row))
            .unwrap();
    assert!(integration.exists());
    git(
        &sb,
        &sb.repo(),
        &[
            "push",
            "origin",
            &format!("refs/heads/{branch_name}:refs/heads/{branch_name}"),
        ],
    );
    let tip = git(&sb, &sb.repo(), &["rev-parse", &branch_name]);
    let remote_before = git(
        &sb,
        &sb.origin(),
        &["for-each-ref", "--format=%(refname) %(objectname)"],
    );
    ok(&sb, &s, "run.stop", json!({"id":id,"expect_rev":r["rev"]}));
    let start = std::time::Instant::now();
    while integration.exists() && start.elapsed() < std::time::Duration::from_secs(5) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        !integration.exists(),
        "terminal settle must remove integration worktree"
    );
    assert_eq!(
        git(&sb, &sb.repo(), &["rev-parse", &branch_name]),
        tip,
        "terminal settle retains run branch"
    );
    git(&sb, &sb.repo(), &["branch", "pacer/t-merged", &branch_name]);
    git(
        &sb,
        &sb.repo(),
        &["checkout", "-b", "pacer/t-unmerged", "main"],
    );
    git(
        &sb,
        &sb.repo(),
        &["commit", "--allow-empty", "-m", "unmerged work"],
    );
    git(&sb, &sb.repo(), &["checkout", "main"]);
    for (step, task) in [("merged", "t-merged"), ("unmerged", "t-unmerged")] {
        conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at,ended_at,advanced_at) VALUES (?,?,1,'',?,'done',1,1,1)",rusqlite::params![id,step,task]).unwrap();
    }
    let r = run(&sb, &s, &id);
    let stale = sb.http(
        &s,
        "run.cleanup",
        json!({"id":id,"expect_rev":1,"delete_branch":true}),
    );
    assert_ne!(stale.status, 200);
    assert!(stale.body.contains("conflict"));
    conn.execute("UPDATE workflow_runs SET meaningful_at=1 WHERE id=?", [&id])
        .unwrap();
    let cleaned = ok(
        &sb,
        &s,
        "run.cleanup",
        json!({"id":id,"expect_rev":r["rev"],"delete_branch":true}),
    );
    assert!(db::require_run(&conn, &id).unwrap().meaningful_at.unwrap() > 1.0);
    assert_eq!(cleaned["deleted_branch"], branch_name);
    assert_eq!(cleaned["deleted_tip"], tip);
    assert_eq!(cleaned["ahead"], 1);
    let branches = git(
        &sb,
        &sb.repo(),
        &["for-each-ref", "--format=%(refname)", "refs/heads"],
    );
    assert!(!branches.contains(&format!("refs/heads/{branch_name}")));
    assert!(!branches.contains("refs/heads/pacer/t-merged"));
    assert!(branches.contains("refs/heads/pacer/t-unmerged"));
    assert_eq!(
        git(
            &sb,
            &sb.origin(),
            &["for-each-ref", "--format=%(refname) %(objectname)"]
        ),
        remote_before
    );
    assert!(db::require_run(&conn, &id).unwrap().branch.is_none());
}

#[test]
fn retry_after_push_without_pr_creates_exactly_one_pr() {
    let (sb, s, id) = setup(true);
    let fx = sb.scratch("publish");
    fs::write(fx.join("refuse-create"), "").unwrap();
    let failed = publish(&sb, &s, &id, true);
    assert_ne!(failed.status, 200);
    assert!(
        failed.body.contains("gh pr create exit 43"),
        "{}",
        failed.body
    );
    let c = ctx(&sb);
    let conn = db::open(&c).unwrap();
    let run = db::require_run(&conn, &id).unwrap();
    assert!(run.pr_url.is_none());
    assert_eq!(
        git(
            &sb,
            &sb.origin(),
            &["rev-parse", run.branch.as_deref().unwrap()]
        ),
        git(
            &sb,
            &sb.repo(),
            &["rev-parse", run.branch.as_deref().unwrap()]
        )
    );
    fs::remove_file(fx.join("refuse-create")).unwrap();
    assert_eq!(publish(&sb, &s, &id, true).status, 200);
    view(&sb, &id, "OPEN", true, Some("current"));
    assert_eq!(publish(&sb, &s, &id, true).status, 200);
    assert_eq!(
        fs::read_to_string(fx.join("creates"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}
#[test]
fn publication_helper_without_child_registration_never_executes_git() {
    use std::{io::Write, os::unix::fs::PermissionsExt, process::Stdio};
    let (sb, _s, id) = setup(true);
    let fx = sb.scratch("ungated");
    let tripwire = fx.join("executed");
    let script = fx.join("git");
    fs::write(
        &script,
        format!("#!/bin/sh\n: > '{}'\nexit 99\n", tripwire.display()),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let control = Command::new(&script)
        .env_clear()
        .env("HOME", sb.home())
        .env("PACER_HOME", sb.pacer_home())
        .env("PACER_LOGIN_ENV", "off")
        .env("PATH", &fx)
        .output()
        .unwrap();
    assert_eq!(control.status.code(), Some(99));
    assert!(
        tripwire.exists(),
        "the Git tripwire must work even with no system tools on PATH"
    );
    fs::remove_file(&tripwire).unwrap();
    let mut child = Command::new(std::env::var_os("PACER_ACCEPTANCE_PACER").unwrap())
        .args([
            "_workflow-git",
            &std::process::id().to_string(),
            &id,
            "publish-push",
        ])
        .env_clear()
        .env("HOME", sb.home())
        .env("PACER_HOME", sb.pacer_home())
        .env("PACER_LOGIN_ENV", "off")
        .env("PATH", &fx)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&[1]).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(!tripwire.exists());
}

#[test]
fn cleanup_without_delete_never_deletes_its_run_branch() {
    let (sb, s, id) = setup(false);
    let r = run(&sb, &s, &id);
    ok(&sb, &s, "run.stop", json!({"id":id,"expect_rev":r["rev"]}));
    let c = ctx(&sb);
    let conn = db::open(&c).unwrap();
    let row = db::require_run(&conn, &id).unwrap();
    let branch = row.branch.as_deref().unwrap();
    let task = branch.strip_prefix("pacer/").unwrap();
    // Defensive stored-data case: even a task row naming this exact branch cannot delete it.
    conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at,advanced_at) VALUES (?,'self',1,'',?,'done',1,1)",rusqlite::params![id,task]).unwrap();
    let cleaned = ok(
        &sb,
        &s,
        "run.cleanup",
        json!({"id":id,"expect_rev":row.rev,"delete_branch":false}),
    );
    assert!(cleaned["deleted_branch"].is_null());
    assert_eq!(
        git(&sb, &sb.repo(), &["rev-parse", branch]),
        git(
            &sb,
            &sb.repo(),
            &["rev-parse", &format!("refs/heads/{branch}")]
        )
    );
    assert_eq!(
        db::require_run(&conn, &id).unwrap().branch.as_deref(),
        Some(branch)
    );
}

#[test]
fn legacy_approval_requires_floored_time_strictly_after_tip() {
    let (sb, s, id) = setup(false);
    let c = ctx(&sb);
    let conn = db::open(&c).unwrap();
    let row = db::require_run(&conn, &id).unwrap();
    let time = git(
        &sb,
        &sb.repo(),
        &["log", "-1", "--format=%ct", row.branch.as_deref().unwrap()],
    )
    .parse::<f64>()
    .unwrap();
    let key = pacer_workflow_run::model::StepKey {
        run_id: id.clone(),
        step_id: "approve".into(),
        attempt: 1,
        branch: String::new(),
    };
    db::record_decision(
        &conn,
        &key,
        "person",
        "publish_approved",
        "yes",
        "legacy approval",
        time + 0.9,
    )
    .unwrap();
    let r = publish(&sb, &s, &id, false);
    assert_ne!(r.status, 200);
    assert!(r.body.contains("older than"), "{}", r.body);
    db::record_decision(
        &conn,
        &key,
        "person",
        "publish_approved",
        "yes",
        "legacy approval",
        time + 1.0,
    )
    .unwrap();
    assert_eq!(publish(&sb, &s, &id, false).status, 200);
}
#[test]
fn stored_pr_uses_remote_tip_only_when_head_is_absent() {
    let (sb, s, id) = setup(false);
    approve(&sb, &s, &id);
    assert_eq!(publish(&sb, &s, &id, false).status, 200);
    let count = || {
        fs::read_to_string(sb.scratch("publish").join("git.log"))
            .unwrap()
            .lines()
            .filter(|l| l.contains(" push "))
            .count()
    };
    assert_eq!(count(), 1);
    view(&sb, &id, "OPEN", false, None);
    assert_eq!(publish(&sb, &s, &id, false).status, 200);
    assert_eq!(count(), 1);
    view(
        &sb,
        &id,
        "OPEN",
        false,
        Some("1111111111111111111111111111111111111111"),
    );
    assert_eq!(publish(&sb, &s, &id, false).status, 200);
    assert_eq!(count(), 2);
}

#[test]
fn maximum_body_is_delivered_completely_over_nonblocking_stdin() {
    let (sb, s, id) = setup(false);
    approve(&sb, &s, &id);
    let r = run(&sb, &s, &id);
    let body = "x".repeat(60 * 1024);
    let reply = sb.http(
        &s,
        "run.publish",
        json!({"id":id,"expect_rev":r["rev"],"draft":false,"title":"Maximum body","body":body}),
    );
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(
        fs::read_to_string(sb.scratch("publish").join("body")).unwrap(),
        body
    );
}

#[test]
fn concurrent_publications_share_one_push_and_pr() {
    let (sb, s, id) = setup(false);
    approve(&sb, &s, &id);
    view(&sb, &id, "OPEN", false, Some("current"));
    let r = run(&sb, &s, &id);
    let p = json!({"id":id,"expect_rev":r["rev"],"draft":false,"title":"Concurrent publication","body":"one PR"});
    let barrier = std::sync::Barrier::new(3);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            let (sb, s, p, barrier) = (&sb, &s, p.clone(), &barrier);
            scope.spawn(move || {
                barrier.wait();
                let value = ok(sb, s, "run.publish", p);
                assert_eq!(value["pr_url"], "https://example.invalid/pr/1");
            });
        }
        barrier.wait();
    });
    let fx = sb.scratch("publish");
    assert_eq!(
        fs::read_to_string(fx.join("creates"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(fx.join("git.log"))
            .unwrap()
            .lines()
            .filter(|l| l.contains(" push "))
            .count(),
        1
    );
}

#[test]
fn stored_pr_can_be_confirmed_after_local_branch_cleanup() {
    let (sb, s, id) = setup(false);
    approve(&sb, &s, &id);
    assert_eq!(publish(&sb, &s, &id, false).status, 200);
    view(&sb, &id, "MERGED", false, Some("current"));
    let r = run(&sb, &s, &id);
    ok(&sb, &s, "run.stop", json!({"id":id,"expect_rev":r["rev"]}));
    let r = run(&sb, &s, &id);
    ok(
        &sb,
        &s,
        "run.cleanup",
        json!({"id":id,"expect_rev":r["rev"],"delete_branch":true}),
    );
    let confirmed = publish(&sb, &s, &id, false);
    assert_eq!(confirmed.status, 200, "{}", confirmed.body);
    assert_eq!(
        confirmed.json()["result"]["pr_url"],
        "https://example.invalid/pr/1"
    );
    let fx = sb.scratch("publish");
    let mut pr: Value =
        serde_json::from_str(&fs::read_to_string(fx.join("view.json")).unwrap()).unwrap();
    pr["state"] = json!("OPEN");
    pr.as_object_mut().unwrap().remove("headRefOid");
    fs::write(fx.join("view.json"), pr.to_string()).unwrap();
    let absent = publish(&sb, &s, &id, false);
    assert_eq!(absent.status, 400, "{}", absent.body);
    assert!(absent.body.contains("no branch"));
    assert_eq!(
        fs::read_to_string(fx.join("creates"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn nonfinite_git_tip_time_never_authorizes_a_legacy_approval() {
    let (sb, s, id) = setup(false);
    let c = ctx(&sb);
    let db = db::open(&c).unwrap();
    let key = pacer_workflow_run::model::StepKey {
        run_id: id.clone(),
        step_id: "approve".into(),
        attempt: 1,
        branch: String::new(),
    };
    db::record_decision(
        &db,
        &key,
        "person",
        "publish_approved",
        "yes",
        "legacy approval",
        c.now,
    )
    .unwrap();
    sb.stub_script("git","#!/bin/sh\ncase \" $* \" in *' log -1 --format=%ct '*) echo NaN; exit 0;; esac\nexec /usr/bin/git \"$@\"\n");
    let refused = publish(&sb, &s, &id, false);
    assert_eq!(refused.status, 503, "{}", refused.body);
    assert!(refused.body.contains("cannot read branch tip time"));
    assert!(!sb.scratch("publish").join("created").exists());
}
#[test]
fn cleanup_refuses_a_live_run_without_waiting_for_its_merge_lock() {
    struct Release(Option<std::sync::mpsc::Sender<()>>);
    impl Drop for Release {
        fn drop(&mut self) {
            if let Some(send) = self.0.take() {
                let _ = send.send(());
            }
        }
    }
    let (sb, s, id) = setup(false);
    let r = run(&sb, &s, &id);
    let c = ctx(&sb);
    let (ready_send, ready) = std::sync::mpsc::channel();
    let (release_send, release) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let id_ref = &id;
        scope.spawn(move || {
            branch::with_merge_lock(&c, id_ref, || {
                ready_send.send(()).unwrap();
                let _ = release.recv();
                Ok(())
            })
            .unwrap()
        });
        let guard = Release(Some(release_send));
        ready
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let response = sb.http(
            &s,
            "run.cleanup",
            json!({"id":id,"expect_rev":r["rev"],"delete_branch":true}),
        );
        assert_eq!(response.status, 403, "{}", response.body);
        assert!(response.body.contains("terminal run"));
        drop(guard);
    });
}

// A legacy generated child retains accepted commits on its own branch. Hold owner
// setup in failure across both requests and ticks, then release it without restart.
fn owner_setup_failure_blocks_publication(request: &str) {
    let draft = request == "draft";
    let (sb, service, id) = setup(draft);
    let def = "id: legacy-publication\nversion: 1\nsteps:\n  approve:\n    type: human\n    decision: must\n    approves: publish\n    question: {text: Publish?, kind: yes_no}\n  plan:\n    type: generate\n    prompt: Plan\n    limits: {step_types: [human], max_steps: 8}\n  after:\n    type: human\n    decision: must\n    question: {text: Wait?, kind: yes_no}\n  end:\n    type: end\nedges:\n  - [approve, plan]\n  - [plan, after]\n  - [after, end]\n";
    ok(&sb, &service, "workflow.add", json!({"source":def}));
    drop(service);
    let c = ctx(&sb);
    let mut conn = db::open(&c).unwrap();
    let owner = db::require_run(&conn, &id).unwrap().branch.unwrap();
    git(&sb, &sb.repo(), &["checkout", "-b", "legacy-child", &owner]);
    fs::write(sb.repo().join("generated.txt"), "accepted child work\n").unwrap();
    git(&sb, &sb.repo(), &["add", "generated.txt"]);
    git(
        &sb,
        &sb.repo(),
        &["commit", "-m", "accepted generated work"],
    );
    let child_tip = git(&sb, &sb.repo(), &["rev-parse", "HEAD"]);
    git(&sb, &sb.repo(), &["checkout", "main"]);
    let tx = conn.transaction().unwrap();
    tx.execute(
        "UPDATE workflow_runs SET workflow='legacy-publication',status='waiting' WHERE id=?",
        [&id],
    )
    .unwrap();
    tx.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,parent_run_id,parent_step,branch,base_ref,base_sha) SELECT 'run_legacy','legacy-publication',1,repo,brief,title,'done','{}',1,created_at,updated_at,id,'plan','legacy-child',base_ref,base_sha FROM workflow_runs WHERE id=?", [&id]).unwrap();
    tx.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,result) VALUES (?,'plan',1,'','waiting',1,?)", rusqlite::params![id,json!({"childRunId":"run_legacy"}).to_string()]).unwrap();
    tx.commit().unwrap();
    let marker = sb.pacer_home().join(".test-owner-setup-failure");
    fs::write(&marker, "fail").unwrap();
    let service = sb.serve();
    let response = if request == "answer" {
        let r = run(&sb, &service, &id);
        sb.http(
            &service,
            "run.answer",
            json!({"id":id,"step":"approve","answer":"yes","expect_rev":r["rev"]}),
        )
    } else {
        publish(&sb, &service, &id, draft)
    };
    assert_eq!(response.status, 503, "{}", response.body);
    assert!(
        response.body.contains("transient owner setup failure"),
        "{}",
        response.body
    );
    // Reconciliation must keep retrying rather than settling the generate row.
    std::thread::sleep(std::time::Duration::from_secs(3));
    let plan = || {
        db::steps_of_run(&conn, &id)
            .unwrap()
            .into_iter()
            .find(|r| r.key.step_id == "plan")
            .unwrap()
    };
    assert_eq!(plan().status, "waiting");
    assert!(
        plan().result.unwrap()["adoptError"]
            .as_str()
            .unwrap()
            .contains("transient owner setup failure")
    );
    assert!(
        db::require_run(&conn, "run_legacy")
            .unwrap()
            .branch
            .is_some()
    );
    let approvals: i64 = conn.query_row("SELECT count(*) FROM workflow_decisions WHERE run_id=? AND kind IN ('publish_approved','published')", [&id], |r| r.get(0)).unwrap();
    assert_eq!(approvals, 0);
    assert_eq!(
        git(
            &sb,
            &sb.repo(),
            &["ls-remote", "origin", &format!("refs/heads/{owner}")]
        ),
        ""
    );
    let log = fs::read_to_string(sb.scratch("publish").join("git.log")).unwrap();
    assert!(
        !log.lines()
            .any(|line| line.split_whitespace().any(|word| word == "push")),
        "{log}"
    );
    assert!(!sb.scratch("publish").join("created").exists());
    fs::remove_file(&marker).unwrap();
    for _ in 0..200 {
        if plan().status == "done" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(plan().status, "done");
    assert!(plan().result.unwrap().get("adoptError").is_none());
    assert!(
        db::require_run(&conn, "run_legacy")
            .unwrap()
            .branch
            .is_none()
    );
    git(
        &sb,
        &sb.repo(),
        &["merge-base", "--is-ancestor", &child_tip, &owner],
    );
    approve(&sb, &service, &id);
    assert_eq!(publish(&sb, &service, &id, draft).status, 200);
    let remote_tip = git(
        &sb,
        &sb.repo(),
        &["ls-remote", "origin", &format!("refs/heads/{owner}")],
    );
    let remote_tip = remote_tip.split_whitespace().next().unwrap();
    git(
        &sb,
        &sb.repo(),
        &["merge-base", "--is-ancestor", &child_tip, remote_tip],
    );
}
#[test]
fn publish_preserves_owner_setup_failure() {
    owner_setup_failure_blocks_publication("publish");
}
#[test]
fn draft_publish_preserves_owner_setup_failure() {
    owner_setup_failure_blocks_publication("draft");
}
#[test]
fn publish_approval_preserves_owner_setup_failure() {
    owner_setup_failure_blocks_publication("answer");
}
