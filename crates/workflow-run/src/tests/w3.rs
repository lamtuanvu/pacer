#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S6.W3: fan-out joins, branch skip and retry, held branches, `choose_workflow` child runs,
//! `run.choose` and the `workflows.router` default, against a real task store in a temporary
//! home with the engine tests' fake task layer.
use crate::engine::tests::{Fx, run_id};
use crate::model::StepRow;
use crate::{choose, db, service, tick};
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Value, json};

fn fan(join: &str, branches: &str) -> String {
    format!(
        "id: fan
version: 1
steps:
  f:
    type: fanout
    branches: [{branches}]
    each:
      type: agent
      kind: research
      prompt: look at {{{{branch}}}}
    join: {join}
  after:
    type: agent
    kind: research
    prompt: \"joined {{{{steps.f.result.done}}}}\"
  done:
    type: end
edges:
  - [f, after]
  - [after, done]
"
    )
}

const CHILD: &str = "id: child
version: 1
steps:
  q:
    type: human
    decision: must
    question:
      text: Fine?
      kind: yes_no
  done:
    type: end
edges:
  - [q, done]
";

fn picker(from: &str) -> String {
    format!(
        "id: pick
version: 1
steps:
  choose:
    type: choose_workflow
    from: [{from}]
  done:
    type: end
edges:
  - [choose, done]
"
    )
}

fn branch(fx: &Fx, run: &str, name: &str) -> StepRow {
    fx.steps(run)
        .into_iter()
        .filter(|s| s.key.step_id == "f" && s.key.branch == name)
        .max_by_key(|s| s.key.attempt)
        .unwrap()
}

fn joins(fx: &Fx, run: &str) -> Vec<StepRow> {
    fx.steps(run)
        .into_iter()
        .filter(|s| s.key.step_id == "f" && s.key.branch.is_empty())
        .collect()
}

/// The branch's task reports `result` (or nothing) and settles done; the tick takes it.
fn settle(fx: &Fx, run: &str, name: &str, result: Option<Value>) {
    let task = branch(fx, run, name).task_id.unwrap();
    if let Some(r) = result {
        fx.result(&task, r).unwrap();
    }
    fx.finish(&task, "done");
    fx.tick();
}

fn act(fx: &Fx, run: &str, name: Option<&str>, retry: bool) -> Result<Value, CoreError> {
    let rev = fx.run(run).rev;
    service::skip_or_retry(&fx.ctx, &fx.tasks, run, "f", name, rev, retry)
}

fn waking(fx: &Fx, run: &str, cause: &str) -> i64 {
    fx.conn()
        .query_row(
            "SELECT COUNT(*) FROM workflow_wakeups WHERE run_id = ? AND cause = ? AND done_at IS NULL",
            [run, cause],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn a_join_any_fires_once_when_one_branch_is_done_and_stops_the_others() {
    let fx = Fx::new();
    fx.add(&fan("any", "x, y, z"));
    let id = run_id(&fx.start("fan").unwrap());
    // Every branch row exists before any is delegated; one task per branch.
    assert_eq!(fx.tasks.calls(), 3);
    for (i, b) in ["x", "y", "z"].iter().enumerate() {
        let call = fx.tasks.call(i);
        assert_eq!(call["input"]["request_id"], format!("wf:{id}:f:1:{b}"));
        assert_eq!(call["input"]["title"], format!("fan · f · {b}"));
        let goal = call["input"]["goal"].as_str().unwrap().to_owned();
        assert!(goal.contains(&format!("look at {b}")), "{goal}");
    }
    let (y, z) = (
        branch(&fx, &id, "y").task_id.unwrap(),
        branch(&fx, &id, "z").task_id.unwrap(),
    );
    settle(&fx, &id, "x", Some(json!({"verdict": "pass"})));
    let join = joins(&fx, &id);
    assert_eq!(join.len(), 1);
    assert_eq!(join[0].status, "done");
    let result = join[0].result.clone().unwrap();
    assert_eq!(result["done"], 1);
    assert_eq!(result["verdict"], "pass");
    assert_eq!(result["branches"]["x"], json!({"verdict": "pass"}));
    assert_eq!(result["branches"]["y"], Value::Null);
    let stopped = fx.tasks.stopped.lock().unwrap().clone();
    assert!(stopped.contains(&y) && stopped.contains(&z), "{stopped:?}");
    // The successor started once, from the join's result.
    assert_eq!(fx.tasks.calls(), 4);
    let goal = fx.tasks.call(3)["input"]["goal"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        goal.contains("joined --- data") && goal.contains("from step f"),
        "{goal}"
    );
    assert!(goal.contains("\n1\n"), "{goal}");
    // The stopped branches settle later: nothing joins or starts again.
    fx.tick();
    assert_eq!(joins(&fx, &id).len(), 1);
    assert_eq!(fx.tasks.calls(), 4);
    assert_eq!(branch(&fx, &id, "y").status, "failed");
    fx.complete(&id, "after", json!({}));
    assert_eq!(fx.run(&id).status, "done");
}

#[test]
fn a_quorum_of_two_joins_after_two_done_despite_a_failed_branch() {
    let fx = Fx::new();
    fx.add(&fan("{ quorum: 2 }", "x, y, z"));
    let id = run_id(&fx.start("fan").unwrap());
    settle(&fx, &id, "x", None);
    assert_eq!(branch(&fx, &id, "x").status, "failed");
    assert_eq!(branch(&fx, &id, "x").advanced_at, None);
    assert!(joins(&fx, &id).is_empty());
    assert_eq!(fx.run(&id).status, "running");
    // A failed fan-out branch owes no failure wake: the join decides.
    assert_eq!(
        waking(&fx, &id, "step_failed") + waking(&fx, &id, "step_invalid"),
        0
    );
    settle(&fx, &id, "y", Some(json!({})));
    assert!(joins(&fx, &id).is_empty());
    settle(&fx, &id, "z", Some(json!({})));
    let join = joins(&fx, &id);
    assert_eq!(join.len(), 1);
    assert_eq!(join[0].result.as_ref().unwrap()["done"], 2);
    assert_eq!(join[0].result.as_ref().unwrap()["failed"], 1);
    // The joined failure is closed: it can be neither retried nor skipped any more.
    assert!(branch(&fx, &id, "x").advanced_at.is_some());
    let e = act(&fx, &id, Some("x"), true).unwrap_err();
    assert_eq!(e.message, "conflict: step f already joined");
    assert_eq!(fx.step(&id, "after").status, "running");
}

#[test]
fn a_join_all_fails_the_run_on_the_first_failed_branch() {
    let fx = Fx::new();
    fx.add(&fan("all", "x, y"));
    let id = run_id(&fx.start("fan").unwrap());
    settle(&fx, &id, "x", None);
    let run = fx.run(&id);
    assert_eq!(run.status, "failed");
    assert_eq!(run.reason.as_deref(), Some("step f no step result"));
    assert_eq!(joins(&fx, &id)[0].status, "failed");
    assert_eq!(branch(&fx, &id, "y").status, "stopped");
}

#[test]
fn skip_dismisses_one_branch_and_retry_restarts_only_that_branch() {
    let fx = Fx::new();
    fx.add(&fan("{ quorum: 2 }", "x, y, z, w"));
    let id = run_id(&fx.start("fan").unwrap());
    settle(&fx, &id, "x", None);
    settle(&fx, &id, "y", None);
    assert!(joins(&fx, &id).is_empty());
    let e = act(&fx, &id, None, false).unwrap_err();
    assert_eq!(e.code, Code::InvalidInput);
    assert!(
        e.message.contains("several open failures (x, y)"),
        "{}",
        e.message
    );
    // Skip x: dismissed, still failed, the join unchanged, nothing new starts.
    let before = fx.tasks.calls();
    let skipped = act(&fx, &id, Some("x"), false).unwrap();
    assert_eq!(skipped["action"]["mode"], "dismiss");
    assert_eq!(skipped["action"]["branch"], "x");
    let x = branch(&fx, &id, "x");
    assert_eq!(x.status, "failed");
    assert!(x.advanced_at.is_some());
    assert!(joins(&fx, &id).is_empty());
    assert_eq!(fx.tasks.calls(), before);
    let again = act(&fx, &id, Some("x"), true).unwrap_err();
    assert_eq!(again.code, Code::Conflict);
    // Retry y: one new attempt of y, the other rows untouched.
    let retried = act(&fx, &id, Some("y"), true).unwrap();
    assert_eq!(retried["action"]["mode"], "retry");
    assert_eq!(fx.tasks.calls(), before + 1);
    let y2 = branch(&fx, &id, "y");
    assert_eq!(y2.key.attempt, 2);
    assert_eq!(y2.status, "running");
    let trigger = format!("retry:1:{id}/f/y#2");
    assert_eq!(y2.trigger.as_deref(), Some(trigger.as_str()));
    assert_eq!(
        fx.tasks.call(before)["input"]["request_id"],
        format!("wf:{id}:f:2:y")
    );
    let rows = fx.steps(&id);
    assert_eq!(rows.iter().filter(|s| s.key.step_id == "f").count(), 5);
    // The retried branch and one more finish: the join fires once, for attempt 1.
    settle(&fx, &id, "y", Some(json!({"n": 2})));
    settle(&fx, &id, "z", Some(json!({})));
    let join = joins(&fx, &id);
    assert_eq!(join.len(), 1);
    assert_eq!(join[0].key.attempt, 1);
    let joined = join[0].result.clone().unwrap();
    assert_eq!(joined["branches"]["y"], json!({"n": 2}));
    // A quorum join stops nothing: w keeps running.
    assert_eq!(branch(&fx, &id, "w").status, "running");
}

#[test]
fn a_held_branch_holds_the_join_until_skipped_through_it() {
    let fx = Fx::new();
    fx.add(&fan("all", "x, y"));
    let id = run_id(&fx.start("fan").unwrap());
    settle(&fx, &id, "y", Some(json!({})));
    // The review gate (S6.W7) rejected x: it neither satisfies nor fails the join.
    fx.conn()
        .execute(
            "UPDATE workflow_steps SET status = 'failed', error = 'review rejected' WHERE run_id = ? AND branch = 'x'",
            [&id],
        )
        .unwrap();
    let x = branch(&fx, &id, "x");
    let mut effects = crate::engine::Effects::default();
    let mut conn = fx.conn();
    db::immediate(&mut conn, |tx| {
        let run = db::require_run(tx, &id)?;
        let def = crate::engine::load_def(tx, &run)?.unwrap();
        let Some(pacer_workflow::schema::StepDef::Fanout(f)) = def.steps.get("f") else {
            panic!("not a fan-out")
        };
        crate::fanout::join_tx(tx, &def, &x, f, 1000.0, &mut effects)
    })
    .unwrap();
    assert!(joins(&fx, &id).is_empty());
    let skipped = act(&fx, &id, Some("x"), false).unwrap();
    assert_eq!(skipped["action"]["mode"], "skip");
    assert_eq!(branch(&fx, &id, "x").result, Some(json!({"skipped": true})));
    assert_eq!(joins(&fx, &id)[0].status, "done");
}

#[test]
fn start_up_joins_a_fan_out_whose_join_was_lost() {
    let fx = Fx::new();
    fx.add(&fan("any", "x"));
    let id = run_id(&fx.start("fan").unwrap());
    // As the TypeScript service could leave it: the branch done, no join row.
    fx.conn()
        .execute(
            "UPDATE workflow_steps SET status = 'done', result = '{}' WHERE run_id = ? AND branch = 'x'",
            [&id],
        )
        .unwrap();
    tick::startup(&fx.ctx, &fx.tasks).unwrap();
    assert_eq!(joins(&fx, &id).len(), 1);
    assert_eq!(fx.step(&id, "after").status, "running");
}

fn grant(fx: &Fx, run: &str, expires: f64) -> String {
    // The admission state owns the grants table.
    pacer_lifecycle::AdmissionState::open(&fx.ctx.pacer_home).unwrap();
    let token = format!("prg_{}", "ab".repeat(32));
    let hash = pacer_lifecycle::work_grants::token_hash(&token);
    fx.conn()
        .execute(
            "INSERT OR REPLACE INTO work_grants(hash, task_id, attempt, expires, revoked, kind, conversation_id) VALUES (?, 'turn-1', 0, ?, 0, 'run', ?)",
            rusqlite::params![hash, expires, run],
        )
        .unwrap();
    token
}

#[test]
fn a_chosen_child_runs_under_the_root_and_its_end_finishes_the_choose_step() {
    let fx = Fx::new();
    fx.add(CHILD);
    fx.add(&picker("child"));
    let started = fx.start("pick").unwrap();
    let id = run_id(&started);
    assert_eq!(started["status"], "waiting");
    assert_eq!(fx.step(&id, "choose").status, "waiting");
    assert_eq!(waking(&fx, &id, "orchestrator_step"), 1);
    fx.conn()
        .execute(
            "UPDATE workflow_runs SET planner = 'codex', orchestrator_task_id = 't-orch', session_id = 's-1' WHERE id = ?",
            [&id],
        )
        .unwrap();
    // The grant check `run.choose` makes.
    let token = grant(&fx, &id, 2000.0);
    let conn = fx.conn();
    let granted = choose::verify_run_grant(&conn, &token, 1000.0);
    assert_eq!(granted.as_deref(), Some(id.as_str()));
    assert_eq!(choose::verify_run_grant(&conn, &token, 2001.0), None);
    assert_eq!(choose::verify_run_grant(&conn, "prg_short", 1000.0), None);
    let host = fx.host();
    let pick =
        |workflow: &str| choose::choose(&fx.ctx, &fx.tasks, &host, &id, "choose", workflow, "fits");
    let refused = pick("pick").unwrap_err();
    assert_eq!(refused.code, Code::NotAllowed);
    assert_eq!(
        refused.message,
        "workflow 'pick' is outside the allowed from list"
    );
    let child = pick("child").unwrap();
    assert_eq!(child.parent_run_id.as_deref(), Some(id.as_str()));
    assert_eq!(child.parent_step.as_deref(), Some("choose"));
    assert_eq!(child.planner.as_deref(), Some("codex"));
    assert_eq!(child.orchestrator_task_id.as_deref(), Some("t-orch"));
    assert_eq!(child.session_id.as_deref(), Some("s-1"));
    assert_eq!(child.title, "pick · child");
    assert!(child.budget.is_none());
    assert_eq!(db::root_run_id(&conn, &child.id).unwrap(), id);
    let stamped = fx.step(&id, "choose").result.unwrap();
    assert_eq!(stamped["childRunId"], child.id);
    let again = pick("child").unwrap_err();
    assert_eq!(
        again.message,
        format!("conflict: step choose already chose child {}", child.id)
    );
    let decisions = fx.count(
        "SELECT COUNT(*) FROM workflow_decisions WHERE run_id = ? AND kind = 'choose'",
        &id,
    );
    assert_eq!(decisions, 1);
    // The child's end finishes the step with the child's result; the router ends.
    let rev = fx.run(&child.id).rev;
    service::answer(&fx.ctx, &fx.tasks, &child.id, "q", "yes", None, rev).unwrap();
    assert_eq!(fx.run(&child.id).status, "done");
    let step = fx.step(&id, "choose");
    assert_eq!(step.status, "done");
    let result = step.result.unwrap();
    assert_eq!(result["status"], "done");
    assert_eq!(result["workflow"], "child");
    assert_eq!(result["reason"], "fits");
    assert_eq!(result["child"]["id"], child.id);
    assert_eq!(result["steps"]["q"], json!({"answer": "yes"}));
    assert_eq!(fx.run(&id).status, "done");
}

#[test]
fn a_child_failure_waits_for_retry_and_a_stop_of_the_parent_stops_the_child() {
    let fx = Fx::new();
    fx.add(CHILD);
    fx.add(&picker("child"));
    let id = run_id(&fx.start("pick").unwrap());
    let host = fx.host();
    let pick = || choose::choose(&fx.ctx, &fx.tasks, &host, &id, "choose", "child", "r");
    let child = pick().unwrap();
    let rev = fx.run(&child.id).rev;
    service::stop(&fx.ctx, &fx.tasks, &child.id, rev).unwrap();
    let step = fx.step(&id, "choose");
    assert_eq!(step.status, "failed");
    assert_eq!(step.error.as_deref(), Some("stopped"));
    assert_eq!(fx.run(&id).status, "waiting");
    assert_eq!(waking(&fx, &id, "step_failed"), 1);
    let rev = fx.run(&id).rev;
    service::skip_or_retry(&fx.ctx, &fx.tasks, &id, "choose", None, rev, true).unwrap();
    let retried = fx.step(&id, "choose");
    assert_eq!(
        (retried.key.attempt, retried.status.as_str()),
        (2, "waiting")
    );
    assert_eq!(waking(&fx, &id, "step_failed"), 0);
    let second = pick().unwrap();
    let rev = fx.run(&id).rev;
    service::stop(&fx.ctx, &fx.tasks, &id, rev).unwrap();
    assert_eq!(fx.run(&second.id).status, "stopped");
    assert_eq!(fx.step(&id, "choose").status, "stopped");
}

#[test]
fn a_choose_step_with_no_valid_choice_fails_the_step_with_a_reason() {
    let fx = Fx::new();
    fx.add(&picker("missing/one"));
    let started = fx.start("pick").unwrap();
    assert_eq!(started["status"], "waiting", "{started}");
    let id = run_id(&started);
    let step = fx.step(&id, "choose");
    assert_eq!(waking(&fx, &id, "step_failed"), 1);
    assert_eq!(step.status, "failed");
    assert_eq!(
        step.error.as_deref(),
        Some("no valid choice for step choose: unknown workflow 'missing/one'")
    );
}

#[test]
fn a_choice_the_start_gate_refuses_is_refused_with_its_reason() {
    let fx = Fx::new();
    fx.add(CHILD);
    fx.add("id: other\nversion: 1\nsteps:\n  done:\n    type: end\nedges: []\n");
    fx.add(&picker("child, other"));
    let id = run_id(&fx.start("pick").unwrap());
    fx.conn()
        .execute(
            "UPDATE workflow_defs SET disabled = 1 WHERE id = 'child'",
            [],
        )
        .unwrap();
    let host = fx.host();
    let pick = |w: &str| choose::choose(&fx.ctx, &fx.tasks, &host, &id, "choose", w, "r");
    let e = pick("child").unwrap_err();
    assert_eq!(e.code, Code::NotAllowed);
    assert_eq!(e.message, "workflow 'child@1' is disabled");
    let step = fx.step(&id, "choose");
    assert_eq!(
        (step.status.as_str(), step.result.clone()),
        ("waiting", None)
    );
    let children = fx.count(
        "SELECT COUNT(*) FROM workflow_runs WHERE parent_run_id = ?",
        &id,
    );
    assert_eq!(children, 0);
    // A child whose entry is its end finishes the step inside its own start.
    let other = pick("other").unwrap();
    assert_eq!(other.status, "done");
    let result = fx.step(&id, "choose").result.unwrap();
    assert_eq!(result["child"]["id"], other.id);
    assert_eq!(fx.run(&id).status, "done");
}

#[test]
fn workflow_auto_starts_the_configured_router() {
    let fx = Fx::new();
    let started = fx.start("auto").unwrap();
    assert_eq!(started["workflow"], "pacer-dev/router");
    assert_eq!(started["status"], "waiting");
    std::fs::write(
        fx.ctx.pacer_home.join("strategy.yaml"),
        "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\nworkflows:\n  router: nope/router\n",
    )
    .unwrap();
    let e = fx.start("auto").unwrap_err();
    assert_eq!(e.code, Code::NotFound, "{}", e.message);
    assert_eq!(
        e.message,
        "workflows.router 'nope/router' is not installed (run.start auto)"
    );
}

#[test]
fn stale_choose_claims_are_released_or_stamped_on_periodic_and_startup_passes() {
    let fx = Fx::new();
    fx.add(CHILD);
    fx.add(&picker("child"));
    let id = run_id(&fx.start("pick").unwrap());
    let conn = fx.conn();
    conn.execute(
        "UPDATE workflow_steps SET result = ? WHERE run_id = ? AND step_id = 'choose'",
        rusqlite::params![
            json!({"choosing": true, "choosingAt": fx.ctx.now - 61.0}).to_string(),
            id
        ],
    )
    .unwrap();
    drop(conn);
    fx.tick();
    assert!(fx.step(&id, "choose").result.is_none());
    let host = fx.host();
    let child = choose::choose(&fx.ctx, &fx.tasks, &host, &id, "choose", "child", "r").unwrap();
    let conn = fx.conn();
    conn.execute(
        "UPDATE workflow_steps SET result = ? WHERE run_id = ? AND step_id = 'choose'",
        rusqlite::params![
            json!({"choosing": true, "choosingAt": fx.ctx.now - 61.0, "workflow": "child"})
                .to_string(),
            id
        ],
    )
    .unwrap();
    drop(conn);
    tick::startup(&fx.ctx, &fx.tasks).unwrap();
    assert_eq!(
        fx.step(&id, "choose").result.unwrap()["childRunId"],
        child.id
    );
}

#[test]
fn choosing_in_a_paused_tree_does_not_claim_the_step() {
    let fx = Fx::new();
    fx.add(CHILD);
    fx.add(&picker("child"));
    let id = run_id(&fx.start("pick").unwrap());
    fx.conn()
        .execute(
            "UPDATE workflow_runs SET paused_reason = 'person' WHERE id = ?",
            [&id],
        )
        .unwrap();
    let host = fx.host();
    let error = choose::choose(&fx.ctx, &fx.tasks, &host, &id, "choose", "child", "r").unwrap_err();
    assert!(error.message.contains("paused"), "{}", error.message);
    assert!(fx.step(&id, "choose").result.is_none());
}

#[test]
fn branch_retry_limit_is_scoped_to_the_fanout_visit() {
    let fx = Fx::new();
    fx.add(&fan("all", "x, y"));
    let id = run_id(&fx.start("fan").unwrap());
    let mut base = branch(&fx, &id, "x");
    base.status = "failed".into();
    base.advanced_at = Some(fx.ctx.now);
    let mut rows = Vec::new();
    for attempt in 1..=4 {
        let mut row = base.clone();
        row.key.attempt = attempt;
        row.trigger = Some(format!("retry:1:{id}/f/x#{attempt}"));
        rows.push(row);
    }
    assert!(crate::fanout::retries_spent(&rows, rows.last().unwrap()));
    let mut second = base;
    second.key.attempt = 5;
    second.trigger = Some(format!("retry:2:{id}/f/x#5"));
    rows.push(second.clone());
    assert!(!crate::fanout::retries_spent(&rows, &second));
}

#[test]
fn missing_choice_can_be_retried_and_skipped() {
    let fx = Fx::new();
    fx.add(&picker("missing/one"));
    let id = run_id(&fx.start("pick").unwrap());
    let rev = fx.run(&id).rev;
    service::skip_or_retry(&fx.ctx, &fx.tasks, &id, "choose", None, rev, true).unwrap();
    let step = fx.step(&id, "choose");
    assert_eq!((step.key.attempt, step.status.as_str()), (2, "failed"));
    let rev = fx.run(&id).rev;
    service::skip_or_retry(&fx.ctx, &fx.tasks, &id, "choose", None, rev, false).unwrap();
    assert_eq!(fx.run(&id).status, "done");
}

#[test]
fn paused_intermediate_ancestor_refuses_choice() {
    let fx = Fx::new();
    fx.add(CHILD);
    fx.add(&picker("child, pick"));
    let root = run_id(&fx.start("pick").unwrap());
    let host = fx.host();
    let middle = choose::choose(&fx.ctx, &fx.tasks, &host, &root, "choose", "pick", "r").unwrap();
    let leaf =
        choose::choose(&fx.ctx, &fx.tasks, &host, &middle.id, "choose", "pick", "r").unwrap();
    fx.conn()
        .execute(
            "UPDATE workflow_runs SET paused_reason = 'person' WHERE id = ?",
            [&middle.id],
        )
        .unwrap();
    let error =
        choose::choose(&fx.ctx, &fx.tasks, &host, &leaf.id, "choose", "child", "r").unwrap_err();
    assert!(error.message.contains("paused"), "{}", error.message);
    assert!(fx.step(&leaf.id, "choose").result.is_none());
}

#[test]
fn concurrent_join_transactions_advance_once() {
    let fx = Fx::new();
    fx.add(&fan("any", "x, y"));
    let id = run_id(&fx.start("fan").unwrap());
    fx.conn().execute("UPDATE workflow_steps SET status = 'done', result = '{}' WHERE run_id = ? AND branch IN ('x', 'y')", [&id]).unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for name in ["x", "y"] {
            let barrier = &barrier;
            let fx = &fx;
            let id = &id;
            scope.spawn(move || {
                let mut conn = fx.conn();
                barrier.wait();
                db::immediate(&mut conn, |tx| {
                    let run = db::require_run(tx, id)?;
                    let def = crate::engine::load_def(tx, &run)?.unwrap();
                    let row = db::steps_of_run(tx, id)?
                        .into_iter()
                        .find(|r| r.key.branch == name)
                        .unwrap();
                    let Some(pacer_workflow::schema::StepDef::Fanout(fanout)) = def.steps.get("f")
                    else {
                        panic!("not fanout")
                    };
                    crate::fanout::join_tx(
                        tx,
                        &def,
                        &row,
                        fanout,
                        1000.0,
                        &mut crate::engine::Effects::default(),
                    )
                })
                .unwrap();
            });
        }
    });
    assert_eq!(joins(&fx, &id).len(), 1);
    assert_eq!(
        fx.steps(&id)
            .iter()
            .filter(|s| s.key.step_id == "after")
            .count(),
        1
    );
}

#[test]
fn failed_claim_release_is_recovered_by_stale_claim_pass() {
    let fx = Fx::new();
    fx.add(CHILD);
    fx.add(&picker("child"));
    let id = run_id(&fx.start("pick").unwrap());
    let conn = fx.conn();
    conn.execute_batch("CREATE TRIGGER disable_child_after_claim AFTER UPDATE OF result ON workflow_steps WHEN NEW.result IS NOT NULL AND json_extract(NEW.result, '$.choosing') = 1 BEGIN UPDATE workflow_defs SET disabled = 1 WHERE id = 'child'; END; CREATE TRIGGER refuse_claim_release BEFORE UPDATE OF result ON workflow_steps WHEN OLD.result IS NOT NULL AND json_extract(OLD.result, '$.choosing') = 1 AND NEW.result IS NULL BEGIN SELECT RAISE(FAIL, 'injected release failure'); END;").unwrap();
    drop(conn);
    let error =
        choose::choose(&fx.ctx, &fx.tasks, &fx.host(), &id, "choose", "child", "r").unwrap_err();
    assert!(error.message.contains("disabled"), "{}", error.message);
    assert_eq!(fx.step(&id, "choose").result.unwrap()["choosing"], true);
    let mut conn = fx.conn();
    conn.execute_batch(
        "DROP TRIGGER refuse_claim_release; DROP TRIGGER disable_child_after_claim;",
    )
    .unwrap();
    choose::reconcile_claims(&mut conn, fx.ctx.now + 61.0).unwrap();
    assert!(fx.step(&id, "choose").result.is_none());
}

#[test]
fn non_database_parent_settlement_error_keeps_child_terminal_write() {
    let fx = Fx::new();
    fx.add(CHILD);
    fx.add(&picker("child"));
    let parent = run_id(&fx.start("pick").unwrap());
    let child = choose::choose(
        &fx.ctx,
        &fx.tasks,
        &fx.host(),
        &parent,
        "choose",
        "child",
        "r",
    )
    .unwrap();
    let mut conn = fx.conn();
    let mut effects = crate::engine::Effects::default();
    db::immediate(&mut conn, |tx| {
        tx.execute(
            "UPDATE workflow_runs SET status = 'done' WHERE id = ?",
            [&child.id],
        )
        .unwrap();
        crate::engine::isolate_parent_settlement(tx, &child.id, &mut effects, |tx, _| {
            tx.execute(
                "UPDATE workflow_steps SET status = 'done' WHERE run_id = ? AND step_id = 'choose'",
                [&parent],
            )
            .unwrap();
            Err(CoreError::new(
                Code::InvalidInput,
                "injected parent failure",
            ))
        })
    })
    .unwrap();
    assert_eq!(fx.run(&child.id).status, "done");
    assert_eq!(fx.step(&parent, "choose").status, "waiting");
}
