#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The run state machine, one transition at a time, against a real task store in a temporary
//! home. The fake task layer creates and settles task records directly and answers a repeated
//! request id with the task it already made, as the admission does.
use super::*;
use crate::{db, root, service, tick};
use pacer_store::{TaskStore, Transition as T};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

pub(crate) struct Fake {
    pub(crate) delegated: Mutex<Vec<Value>>,
    pub(crate) stopped: Mutex<Vec<String>>,
    refuse: Mutex<Option<String>>,
    next: AtomicU32,
}

impl Fake {
    pub(crate) fn new() -> Self {
        Self {
            delegated: Mutex::new(vec![]),
            stopped: Mutex::new(vec![]),
            refuse: Mutex::new(None),
            next: AtomicU32::new(1),
        }
    }
    pub(crate) fn calls(&self) -> usize {
        self.delegated.lock().unwrap().len()
    }
    pub(crate) fn call(&self, i: usize) -> Value {
        self.delegated.lock().unwrap()[i].clone()
    }
}

impl StepTasks for Fake {
    fn delegate(&self, ctx: &Ctx, request: StepDelegation) -> Result<Value, CoreError> {
        self.delegated.lock().unwrap().push(json!({
            "input": request.input, "parent": request.work_parent, "extra": request.extra,
        }));
        if let Some(message) = self.refuse.lock().unwrap().clone() {
            return Err(CoreError::new(Code::NotAllowed, message));
        }
        let request_id = request.input["request_id"].as_str().unwrap().to_owned();
        let conn = db::open(ctx).unwrap();
        if let Some(prior) = db::task_by_request_id(&conn, &request_id).unwrap() {
            return Ok(prior);
        }
        let mut record = json!({
            "rev": 1, "id": self.new_task_id(ctx), "createdAt": ctx.now,
            "title": request.input["title"], "kind": request.input["kind"],
            "brief": {"goal": request.input["goal"], "repo": request.input["repo"]},
            "state": "queued", "attempts": [], "requestId": request_id,
        });
        for (k, v) in request.extra {
            record[k] = v;
        }
        TaskStore::open(&ctx.pacer_home)
            .unwrap()
            .create(&record, ctx.now)
            .unwrap();
        Ok(record)
    }
    fn stop(&self, ctx: &Ctx, task_id: &str) -> Result<(), CoreError> {
        self.stopped.lock().unwrap().push(task_id.to_owned());
        let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
        let task = store.read(task_id).unwrap().unwrap();
        if matches!(task["state"].as_str(), Some("queued" | "running")) {
            store
                .transition(
                    task_id,
                    task["rev"].as_i64().unwrap(),
                    ctx.now,
                    T::Stop,
                    |t| t["state"] = json!("stopped"),
                )
                .unwrap();
        }
        Ok(())
    }
    fn new_task_id(&self, _ctx: &Ctx) -> String {
        format!(
            "t-20261211-120000-{:04x}",
            self.next.fetch_add(1, Ordering::SeqCst)
        )
    }
}

const LINEAR: &str = "id: lin
version: 1
steps:
  a:
    type: agent
    kind: research
    prompt: first
  b:
    type: agent
    kind: research
    prompt: second {{steps.a.result.note}}
  c:
    type: agent
    kind: research
    prompt: third
  done:
    type: end
edges:
  - [a, b]
  - [b, c]
  - [c, done]
";

const HUMAN: &str = "id: ask
version: 1
steps:
  q:
    type: human
    decision: must
    question:
      text: Ship it?
      kind: yes_no
  go:
    type: agent
    kind: research
    prompt: go
  done:
    type: end
edges:
  - [q, go, \"result.answer == 'yes'\"]
  - [q, done, \"result.answer == 'no'\"]
  - [go, done]
";

const LOOP: &str = "id: loop
version: 1
steps:
  a:
    type: agent
    kind: research
    prompt: a
  b:
    type: agent
    kind: research
    prompt: b
  done:
    type: end
edges:
  - [a, b]
  - [b, a, \"result.again == true\", { max_loops: 2 }]
  - [b, done, \"result.again == false\"]
";

pub(crate) struct Fx {
    _tmp: tempfile::TempDir,
    pub(crate) ctx: Ctx,
    pub(crate) tasks: Fake,
}

impl Fx {
    pub(crate) fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let pacer_home = home.join("pacer-home");
        std::fs::create_dir_all(&pacer_home).unwrap();
        let ctx = Ctx::with(home, pacer_home, HashMap::new(), 1000.0);
        Self {
            _tmp: tmp,
            ctx,
            tasks: Fake::new(),
        }
    }
    pub(crate) fn at(&mut self, now: f64) {
        self.ctx.now = now;
    }
    pub(crate) fn add(&self, source: &str) {
        let checked = pacer_workflow::validate::check_source(source);
        assert!(checked.errors.is_empty(), "{:?}", checked.errors);
        pacer_workflow::defs::with_store(&self.ctx, |db| {
            pacer_workflow::defs::add_definition(db, checked.def.as_ref().unwrap(), source, 1.0)
        })
        .unwrap();
    }
    pub(crate) fn host(&self) -> std::sync::Arc<pacer_plugin_registry::Host> {
        pacer_plugin_registry::Host::disk_only(pacer_plugin_registry::HostConfig::from_ctx(
            &self.ctx, None, false,
        ))
    }
    pub(crate) fn start(&self, workflow: &str) -> Result<Value, CoreError> {
        let input = service::StartInput {
            workflow: workflow.into(),
            repo: "/nonexistent/repo".into(),
            brief: "do the thing".into(),
            origin: Some("human".into()),
            ..service::StartInput::default()
        };
        service::start_run(&self.ctx, &self.tasks, &self.host(), &input)
    }
    pub(crate) fn conn(&self) -> Connection {
        db::open(&self.ctx).unwrap()
    }
    pub(crate) fn run(&self, id: &str) -> RunRow {
        db::require_run(&self.conn(), id).unwrap()
    }
    pub(crate) fn steps(&self, id: &str) -> Vec<StepRow> {
        db::steps_of_run(&self.conn(), id).unwrap()
    }
    pub(crate) fn step(&self, id: &str, step: &str) -> StepRow {
        self.steps(id)
            .into_iter()
            .filter(|s| s.key.step_id == step)
            .max_by_key(|s| s.key.attempt)
            .unwrap()
    }
    pub(crate) fn task(&self, id: &str) -> Value {
        db::read_task(&self.conn(), id).unwrap().unwrap()
    }
    pub(crate) fn count(&self, sql: &str, arg: &str) -> i64 {
        self.conn().query_row(sql, [arg], |r| r.get(0)).unwrap()
    }
    /// The task runs and settles `state`.
    pub(crate) fn finish(&self, task_id: &str, state: &str) {
        let mut store = TaskStore::open(&self.ctx.pacer_home).unwrap();
        let task = store.read(task_id).unwrap().unwrap();
        let mut rev = task["rev"].as_i64().unwrap();
        if task["state"] == "queued" {
            let t = store
                .transition(task_id, rev, self.ctx.now, T::Reserve, |t| {
                    t["state"] = json!("running")
                })
                .unwrap();
            rev = t["rev"].as_i64().unwrap();
        }
        let state = state.to_owned();
        store
            .transition(task_id, rev, self.ctx.now, T::Settle, |t| {
                t["state"] = json!(state)
            })
            .unwrap();
    }
    pub(crate) fn result(&self, task_id: &str, value: Value) -> Result<Value, CoreError> {
        service::step_result(&self.ctx, task_id, &value)
    }
    pub(crate) fn tick(&self) -> tick::TickReport {
        tick::tick(&self.ctx, &self.tasks).unwrap()
    }
    /// The step's task reports `result` and settles done; the tick advances the run.
    pub(crate) fn complete(&self, run: &str, step: &str, result: Value) {
        let task = self.step(run, step).task_id.unwrap();
        self.result(&task, result).unwrap();
        self.finish(&task, "done");
        self.tick();
    }
    pub(crate) fn retry(
        &self,
        id: &str,
        step: &str,
        rev: i64,
        retry: bool,
    ) -> Result<Value, CoreError> {
        service::skip_or_retry(&self.ctx, &self.tasks, id, step, None, rev, retry)
    }
}

pub(crate) fn run_id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_owned()
}

#[test]
fn back_edges_follow_the_depth_first_walk_from_the_entry() {
    let def = WorkflowDef::from_json(
        &json!({
            "id": "x", "version": 1, "entry": "a",
            "steps": {"a": {"type": "end"}, "b": {"type": "end"}, "c": {"type": "end"}},
            "edges": [
                {"from": "a", "to": "b"}, {"from": "b", "to": "c"},
                {"from": "c", "to": "a"}, {"from": "b", "to": "b"}
            ]
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(back_edges(&def), HashSet::from([2, 3]));
}

#[test]
fn a_linear_run_starts_each_step_as_a_marked_task_and_ends_done() {
    let fx = Fx::new();
    fx.add(LINEAR);
    let started = fx.start("lin").unwrap();
    let id = run_id(&started);
    assert_eq!(started["status"], "running");
    assert_eq!(started["letter"], "A");
    assert_eq!(started["stepMode"], "work_node");
    let a = fx.step(&id, "a");
    assert_eq!(a.status, "running");
    let task = fx.task(a.task_id.as_ref().unwrap());
    assert_eq!(task["workflowStep"], true);
    assert_eq!(task["requestId"], format!("wf:{id}:a:1:"));
    let call = fx.tasks.call(0);
    assert_eq!(call["input"]["interactive"], false);
    assert_eq!(call["input"]["dispatch"]["priority"], 0);
    let root_id = fx.run(&id).root_task_id.unwrap();
    assert_eq!(call["parent"], root_id);
    let root_task = fx.task(&root_id);
    assert_eq!(root_task["kind"], "workflow-root");
    assert_eq!(root_task["state"], "running");
    fx.complete(&id, "a", json!({"note": "from-a"}));
    assert!(
        fx.tasks.call(1)["input"]["goal"]
            .as_str()
            .unwrap()
            .contains("from-a")
    );
    assert_eq!(
        fx.step(&id, "b").trigger.as_deref(),
        Some(format!("{id}/a#1/@0").as_str())
    );
    fx.complete(&id, "b", json!({}));
    fx.complete(&id, "c", json!({}));
    assert_eq!(fx.run(&id).status, "done");
    assert_eq!(fx.tasks.calls(), 3);
    assert!(
        fx.steps(&id)
            .iter()
            .all(|s| s.status == "done" && s.advanced_at.is_some())
    );
    assert_eq!(fx.task(&root_id)["state"], "done");
}

#[test]
fn a_crash_between_a_settlement_and_the_next_delegation_delegates_once() {
    let mut fx = Fx::new();
    fx.add(LINEAR);
    let id = run_id(&fx.start("lin").unwrap());
    let a = fx.step(&id, "a").task_id.unwrap();
    fx.result(&a, json!({})).unwrap();
    fx.finish(&a, "done");
    // The settlement commits (b's row written) and the process dies before delegating.
    let mut conn = fx.conn();
    let lost = db::immediate(&mut conn, |tx| {
        let mut e = Effects::default();
        settle_task_tx(tx, &a, 1000.0, &mut e)?;
        Ok(e)
    })
    .unwrap();
    assert_eq!(lost.delegate.len(), 1);
    let b = fx.step(&id, "b");
    assert_eq!((b.status.as_str(), b.task_id.is_none()), ("running", true));
    // Restart: the orphan is delegated once; later passes delegate nothing more.
    fx.at(1010.0);
    tick::startup(&fx.ctx, &fx.tasks).unwrap();
    assert_eq!(fx.tasks.calls(), 2);
    fx.tick();
    fx.tick();
    assert_eq!(fx.tasks.calls(), 2);
    assert!(fx.step(&id, "b").task_id.is_some());
    let made = fx.count(
        "SELECT COUNT(*) FROM tasks WHERE json_extract(record, '$.requestId') = ?",
        &format!("wf:{id}:b:1:"),
    );
    assert_eq!(made, 1);
}

#[test]
fn a_young_orphan_is_left_to_the_door_that_wrote_it() {
    let fx = Fx::new();
    fx.add(LINEAR);
    let id = run_id(&fx.start("lin").unwrap());
    let a = fx.step(&id, "a").task_id.unwrap();
    fx.result(&a, json!({})).unwrap();
    fx.finish(&a, "done");
    let mut conn = fx.conn();
    db::immediate(&mut conn, |tx| {
        let mut e = Effects::default();
        settle_task_tx(tx, &a, 1000.0, &mut e)?;
        Ok(e)
    })
    .unwrap();
    fx.tick();
    assert_eq!(
        fx.tasks.calls(),
        1,
        "within the grace the tick does not delegate"
    );
}

#[test]
fn a_task_made_before_a_crash_is_attached_not_delegated_again() {
    let mut fx = Fx::new();
    fx.add(LINEAR);
    let id = run_id(&fx.start("lin").unwrap());
    // The row was written and its task created; the attach never landed.
    let task = fx.step(&id, "a").task_id.unwrap();
    fx.conn()
        .execute(
            "UPDATE workflow_steps SET task_id = NULL WHERE task_id = ?",
            [&task],
        )
        .unwrap();
    fx.at(1010.0);
    fx.tick();
    assert_eq!(fx.tasks.calls(), 1, "found by its request id");
    assert_eq!(fx.step(&id, "a").task_id.as_deref(), Some(task.as_str()));
}

#[test]
fn an_attached_row_is_not_delegated_again() {
    let fx = Fx::new();
    fx.add(LINEAR);
    let id = run_id(&fx.start("lin").unwrap());
    let key = fx.step(&id, "a").key;
    let mut conn = fx.conn();
    let again = delegate_row(&fx.ctx, &mut conn, &fx.tasks, &key).unwrap();
    assert!(again.delegate.is_empty());
    assert_eq!(fx.tasks.calls(), 1);
}

#[test]
fn a_done_task_without_a_result_fails_the_step_and_waits() {
    let fx = Fx::new();
    fx.add(LINEAR);
    let id = run_id(&fx.start("lin").unwrap());
    let a = fx.step(&id, "a").task_id.unwrap();
    fx.finish(&a, "done");
    fx.tick();
    let row = fx.step(&id, "a");
    assert_eq!(row.status, "failed");
    assert_eq!(row.error.as_deref(), Some("no step result"));
    assert!(row.advanced_at.is_some());
    assert_eq!(fx.run(&id).status, "waiting");
    let cause: String = fx
        .conn()
        .query_row(
            "SELECT cause FROM workflow_wakeups WHERE run_id = ?",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cause, "step_invalid");
}

#[test]
fn a_failed_step_is_retried_as_attempt_two_and_a_stale_rev_conflicts() {
    let fx = Fx::new();
    fx.add(LINEAR);
    let id = run_id(&fx.start("lin").unwrap());
    let a = fx.step(&id, "a").task_id.unwrap();
    fx.finish(&a, "failed");
    fx.tick();
    assert_eq!(fx.step(&id, "a").error.as_deref(), Some("failed"));
    let rev = fx.run(&id).rev;
    let stale = fx.retry(&id, "a", rev - 1, true).unwrap_err();
    assert_eq!(stale.code, Code::Conflict);
    assert_eq!(
        stale.message,
        format!("conflict: run {id} changed since rev {}", rev - 1)
    );
    let retried = fx.retry(&id, "a", rev, true).unwrap();
    assert_eq!(
        retried["action"],
        json!({"mode": "retry", "step": "a", "attempt": 1})
    );
    assert_eq!(retried["status"], "running");
    let second = fx.step(&id, "a");
    assert_eq!(second.key.attempt, 2);
    assert_eq!(
        fx.task(second.task_id.as_ref().unwrap())["requestId"],
        format!("wf:{id}:a:2:")
    );
    let decision: (String, String) = fx
        .conn()
        .query_row(
            "SELECT kind, reason FROM workflow_decisions WHERE run_id = ?",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        decision,
        (
            "retry".into(),
            "the person chose to retry the failed step".into()
        )
    );
    let open = fx.count(
        "SELECT COUNT(*) FROM workflow_wakeups WHERE run_id = ? AND done_at IS NULL",
        &id,
    );
    assert_eq!(open, 0, "the failure's wake-up is cleared");
}

#[test]
fn retries_stop_at_the_limit_and_a_skip_advances() {
    let fx = Fx::new();
    fx.add(LINEAR);
    let id = run_id(&fx.start("lin").unwrap());
    loop {
        let row = fx.step(&id, "a");
        fx.finish(row.task_id.as_ref().unwrap(), "failed");
        fx.tick();
        let outcome = fx.retry(&id, "a", fx.run(&id).rev, true);
        if row.key.attempt > MAX_STEP_RETRIES as i64 {
            let e = outcome.unwrap_err();
            assert_eq!(e.code, Code::NotAllowed);
            assert_eq!(e.message, "step a has reached the retry limit (3)");
            break;
        }
        outcome.unwrap();
    }
    assert_eq!(fx.step(&id, "a").key.attempt, 4);
    let skipped = fx.retry(&id, "a", fx.run(&id).rev, false).unwrap();
    assert_eq!(skipped["action"]["mode"], "skip");
    let a = fx.step(&id, "a");
    assert_eq!(a.status, "done");
    assert_eq!(a.result, Some(json!({"skipped": true})));
    assert_eq!(fx.step(&id, "b").status, "running");
    let again = fx.retry(&id, "a", fx.run(&id).rev, false).unwrap_err();
    assert_eq!(
        again.message,
        format!("conflict: step a of {id} is not failed")
    );
}

#[test]
fn a_must_human_step_waits_for_the_person() {
    let fx = Fx::new();
    fx.add(HUMAN);
    let id = run_id(&fx.start("ask").unwrap());
    assert_eq!(fx.run(&id).status, "waiting");
    let answerer: String = fx
        .conn()
        .query_row(
            "SELECT answerer FROM workflow_questions WHERE run_id = ?",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(answerer, "person");
    let rev = fx.run(&id).rev;
    let stale = service::answer(&fx.ctx, &fx.tasks, &id, "q", "yes", None, rev + 1).unwrap_err();
    assert_eq!(stale.code, Code::Conflict);
    let run = service::answer(&fx.ctx, &fx.tasks, &id, "q", "Yes", Some("ok\u{7}"), rev).unwrap();
    assert_eq!(run["status"], "running");
    assert_eq!(
        fx.step(&id, "q").result,
        Some(json!({"answer": "yes", "note": "ok"}))
    );
    assert_eq!(fx.step(&id, "go").status, "running");
    let twice =
        service::answer(&fx.ctx, &fx.tasks, &id, "q", "yes", None, fx.run(&id).rev).unwrap_err();
    assert_eq!(
        twice.message,
        format!("conflict: step q of {id} is not waiting for an answer")
    );
}

#[test]
fn a_no_answer_ends_the_run_through_its_end_edge() {
    let fx = Fx::new();
    fx.add(HUMAN);
    let id = run_id(&fx.start("ask").unwrap());
    service::answer(&fx.ctx, &fx.tasks, &id, "q", "no", None, fx.run(&id).rev).unwrap();
    assert_eq!(fx.run(&id).status, "done");
    assert_eq!(fx.tasks.calls(), 0);
}

#[test]
fn a_loop_fails_the_run_on_the_traversal_past_max_loops() {
    let fx = Fx::new();
    fx.add(LOOP);
    let id = run_id(&fx.start("loop").unwrap());
    for _ in 0..3 {
        fx.complete(&id, "a", json!({}));
        fx.complete(&id, "b", json!({"again": true}));
    }
    let run = fx.run(&id);
    assert_eq!(run.status, "failed");
    assert_eq!(run.reason.as_deref(), Some("loop limit b->a"));
    assert_eq!(
        fx.steps(&id)
            .iter()
            .filter(|s| s.key.step_id == "a")
            .count(),
        3
    );
}

#[test]
fn no_matching_edge_fails_the_run() {
    let fx = Fx::new();
    fx.add(LOOP);
    let id = run_id(&fx.start("loop").unwrap());
    fx.complete(&id, "a", json!({}));
    fx.complete(&id, "b", json!({"again": "maybe"}));
    let run = fx.run(&id);
    assert_eq!(run.status, "failed");
    assert_eq!(run.reason.as_deref(), Some("no edge matched after b"));
}

#[test]
fn stop_ends_the_run_and_its_running_tasks() {
    let fx = Fx::new();
    fx.add(LINEAR);
    let id = run_id(&fx.start("lin").unwrap());
    let task = fx.step(&id, "a").task_id.unwrap();
    let rev = fx.run(&id).rev;
    let stale = service::stop(&fx.ctx, &fx.tasks, &id, rev + 5).unwrap_err();
    assert_eq!(stale.code, Code::Conflict);
    let stopped = service::stop(&fx.ctx, &fx.tasks, &id, rev).unwrap();
    assert_eq!(stopped["status"], "stopped");
    assert_eq!(fx.step(&id, "a").status, "stopped");
    assert_eq!(*fx.tasks.stopped.lock().unwrap(), vec![task.clone()]);
    assert_eq!(fx.task(&task)["state"], "stopped");
    let root = fx.run(&id).root_task_id.unwrap();
    assert_eq!(fx.task(&root)["state"], "stopped");
    let again = service::stop(&fx.ctx, &fx.tasks, &id, fx.run(&id).rev).unwrap_err();
    assert_eq!(again.message, format!("conflict: run {id} is stopped"));
    fx.tick();
    assert_eq!(fx.run(&id).status, "stopped");
}

#[test]
fn a_step_result_is_recorded_once_and_only_while_running() {
    let fx = Fx::new();
    fx.add(
        "id: keyed
version: 1
steps:
  a:
    type: agent
    kind: research
    prompt: a
    result:
      required: [verdict]
  done:
    type: end
edges:
  - [a, done]
",
    );
    let id = run_id(&fx.start("keyed").unwrap());
    let task = fx.step(&id, "a").task_id.unwrap();
    assert_eq!(
        fx.result(&task, json!({})).unwrap_err().message,
        "missing required key 'verdict'"
    );
    let big = "x".repeat(70_000);
    assert!(
        fx.result(&task, json!({"verdict": big}))
            .unwrap_err()
            .message
            .contains("the limit is 65536")
    );
    let row = fx.result(&task, json!({"verdict": "ok"})).unwrap();
    assert_eq!(row["result"], json!({"verdict": "ok"}));
    let twice = fx.result(&task, json!({"verdict": "again"})).unwrap_err();
    assert_eq!(twice.message, "conflict: step a already has a result");
    fx.finish(&task, "done");
    fx.tick();
    assert_eq!(fx.run(&id).status, "done");
    let after = fx.result(&task, json!({"verdict": "late"})).unwrap_err();
    assert_eq!(after.message, "conflict: step a is not running");
    let unknown = fx.result("t-20261211-120000-ffff", json!({})).unwrap_err();
    assert_eq!(unknown.code, Code::NotFound);
}

#[test]
fn an_end_entry_finishes_at_once_and_a_refused_delegation_fails_the_start() {
    let fx = Fx::new();
    fx.add("id: empty\nversion: 1\nsteps:\n  done:\n    type: end\nedges: []\n");
    assert_eq!(fx.start("empty").unwrap()["status"], "done");
    fx.add(LINEAR);
    *fx.tasks.refuse.lock().unwrap() = Some("no executor".into());
    let e = fx.start("lin").unwrap_err();
    assert_eq!(e.message, "no executor");
    let runs = service::list(&fx.ctx, Some("failed")).unwrap();
    assert_eq!(runs[0]["reason"], "start failed: no executor");
}

#[test]
fn orchestrator_steps_wait_for_a_turn_without_executor_delegation() {
    let fx = Fx::new();
    fx.add(
        "id: orch
version: 1
steps:
  o:
    type: agent
    role: orchestrator
    prompt: p
  done:
    type: end
edges:
  - [o, done]
",
    );
    let run = fx.start("orch").unwrap();
    assert_eq!(run["status"], "running");
    assert_eq!(fx.tasks.calls(), 0);
    let db = db::open(&fx.ctx).unwrap();
    let rows = db::steps_of_run(&db, run["id"].as_str().unwrap()).unwrap();
    assert_eq!(rows[0].status, "running");
    assert!(rows[0].task_id.is_none());
    assert_eq!(
        crate::wakeups::open(&db, run["id"].as_str().unwrap()).unwrap()[0].cause,
        "orchestrator_step"
    );
}

#[test]
fn startup_fails_legacy_runs_and_continues_current_ones() {
    let mut fx = Fx::new();
    fx.add(LINEAR);
    let current = run_id(&fx.start("lin").unwrap());
    let legacy = run_id(&fx.start("lin").unwrap());
    let conn = fx.conn();
    conn.execute(
        "INSERT INTO workflow_wakeups(run_id, cause, ref, created_at) VALUES (?, 'step_failed', 'a#1', 1)",
        [&legacy],
    )
    .unwrap();
    // A row the TypeScript service settled and never advanced.
    let a = fx.step(&current, "a");
    conn.execute(
        "UPDATE workflow_steps SET status = 'done', result = '{}', advanced_at = NULL WHERE task_id = ?",
        [a.task_id.as_ref().unwrap()],
    )
    .unwrap();
    fx.at(1100.0);
    tick::startup(&fx.ctx, &fx.tasks).unwrap();
    let failed = fx.run(&legacy);
    assert_eq!(failed.status, "failed");
    assert!(
        failed
            .reason
            .unwrap()
            .starts_with("created by an older release")
    );
    assert_eq!(fx.run(&current).status, "running");
    let b = fx.step(&current, "b");
    assert_eq!(b.status, "running");
    assert!(b.task_id.is_some());
}

#[test]
fn hooks_mark_step_work_and_hide_it_from_ordinary_lists() {
    use pacer_hooks::{DrainHook, ListFilterHook, TaskRef};
    let fx = Fx::new();
    fx.add(LINEAR);
    let id = run_id(&fx.start("lin").unwrap());
    let task = fx.step(&id, "a").task_id.unwrap();
    let hooks = crate::hooks::WorkflowHooks::new(&fx.ctx.pacer_home);
    let step = TaskRef::new(&task);
    assert!(hooks.is_workflow_executor_task(&step));
    assert!(!hooks.visible(&step, false));
    assert!(hooks.visible(&step, true));
    let mut root = TaskRef::new(fx.run(&id).root_task_id.unwrap());
    root.kind = Some("workflow-root".into());
    assert!(!hooks.is_workflow_executor_task(&root));
    assert!(hooks.visible(&TaskRef::new("t-20261211-120000-0bad"), false));
}

#[test]
fn a_live_root_is_reused_and_an_orphan_root_is_swept() {
    let mut fx = Fx::new();
    fx.add(LINEAR);
    let id = run_id(&fx.start("lin").unwrap());
    let run = fx.run(&id);
    let mut conn = fx.conn();
    let again = root::ensure_root(&fx.ctx, &mut conn, &fx.tasks, &run).unwrap();
    assert_eq!(Some(again), run.root_task_id);
    conn.execute(
        "UPDATE workflow_runs SET root_task_id = NULL WHERE id = ?",
        [&id],
    )
    .unwrap();
    fx.at(2000.0);
    let swept = root::sweep_orphan_roots(&fx.ctx, &conn).unwrap();
    assert_eq!(swept.len(), 1);
    assert_eq!(fx.task(&swept[0])["state"], "stopped");
}

/// `step.result` through the operation: the step worker's own attempt credential reports, another
/// step's does not, and a step that is issued a credential cannot report without it.
#[tokio::test]
async fn step_result_takes_the_worker_s_own_attempt_credential() {
    let fx = Fx::new();
    fx.add(LINEAR);
    let first = run_id(&fx.start("lin").unwrap());
    let second = run_id(&fx.start("lin").unwrap());
    let credential = |run: &str| {
        let task = fx.step(run, "a").task_id.unwrap();
        let mut store = TaskStore::open(&fx.ctx.pacer_home).unwrap();
        let rev = store.read(&task).unwrap().unwrap()["rev"].as_i64().unwrap();
        store
            .transition(&task, rev, fx.ctx.now, T::Reserve, |t| {
                t["state"] = json!("running")
            })
            .unwrap();
        let mut state = pacer_lifecycle::AdmissionState::open(&fx.ctx.pacer_home).unwrap();
        state
            .register(
                &task,
                &json!({"delegationEnforcement": "strict"}),
                None,
                fx.ctx.now,
            )
            .unwrap();
        let db = store.connection().unwrap();
        let token = pacer_lifecycle::work_grants::issue_enforcement_token(db, &task, 1, fx.ctx.now)
            .unwrap();
        (task, token)
    };
    let (mine, my_token) = credential(&first);
    let (_, their_token) = credential(&second);
    let op = crate::ops::OPS
        .iter()
        .find(|o| o.name == "step.result")
        .unwrap();
    let call = |vars: &[(&str, &str)]| {
        let mut ctx = fx.ctx.clone();
        ctx.env = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        ctx.env.insert("PACER_ROLE".into(), "executor".into());
        ctx.env.insert("PACER_TASK_ID".into(), mine.clone());
        async move { (op.call)(&ctx, json!({"result": {"note": "n"}})).await }
    };
    let bare = call(&[]).await.unwrap_err();
    assert_eq!(
        (bare.code, bare.message.as_str()),
        (
            Code::NotAllowed,
            "This workflow step reports with its attempt credential"
        )
    );
    let borrowed = call(&[("PACER_ENFORCEMENT_TOKEN", &their_token)])
        .await
        .unwrap_err();
    assert_eq!(
        borrowed.message,
        "This credential does not belong to the calling workflow step"
    );
    let row = call(&[("PACER_ENFORCEMENT_TOKEN", &my_token)])
        .await
        .unwrap();
    assert_eq!(row["result"], json!({"note": "n"}));
    assert_eq!(fx.step(&first, "a").result, Some(json!({"note": "n"})));
    assert_eq!(fx.step(&second, "a").result, None);
}

#[test]
fn one_bad_adopted_row_fails_its_run_and_startup_continues_with_the_others() {
    let mut fx = Fx::new();
    fx.add(LINEAR);
    fx.add(LOOP);
    let good = run_id(&fx.start("lin").unwrap());
    let bad = run_id(&fx.start("loop").unwrap());
    let conn = fx.conn();
    for run in [&good, &bad] {
        let a = fx.step(run, "a");
        conn.execute(
            "UPDATE workflow_steps SET status = 'done', result = '{}', advanced_at = NULL WHERE task_id = ?",
            [a.task_id.as_ref().unwrap()],
        )
        .unwrap();
    }
    // The bad run's definition is gone: its row cannot advance.
    conn.execute("DELETE FROM workflow_defs WHERE id = 'loop'", [])
        .unwrap();
    fx.at(1100.0);
    tick::startup(&fx.ctx, &fx.tasks).unwrap();
    let failed = fx.run(&bad);
    assert_eq!(failed.status, "failed");
    assert_eq!(
        failed.reason.as_deref(),
        Some(format!("engine error: missing definition for run {bad}").as_str())
    );
    assert_eq!(fx.run(&good).status, "running");
    assert!(fx.step(&good, "b").task_id.is_some());
}

#[test]
fn a_settlement_without_its_definition_fails_the_run_visibly() {
    let fx = Fx::new();
    fx.add(LINEAR);
    let id = run_id(&fx.start("lin").unwrap());
    let task = fx.step(&id, "a").task_id.unwrap();
    fx.result(&task, json!({})).unwrap();
    fx.conn()
        .execute("DELETE FROM workflow_defs WHERE id = 'lin'", [])
        .unwrap();
    fx.finish(&task, "done");
    fx.tick();
    let run = fx.run(&id);
    assert_eq!(run.status, "failed");
    assert_eq!(
        run.reason.as_deref(),
        Some(format!("engine error: missing definition for run {id}").as_str())
    );
}

#[test]
fn a_busy_orphan_is_retried_next_pass_and_does_not_hold_back_settlements() {
    let mut fx = Fx::new();
    fx.add(LINEAR);
    let slow = run_id(&fx.start("lin").unwrap());
    let other = run_id(&fx.start("lin").unwrap());
    // `slow`'s successor row is written, its delegation lost.
    let a = fx.step(&slow, "a").task_id.unwrap();
    fx.result(&a, json!({})).unwrap();
    fx.finish(&a, "done");
    let mut conn = fx.conn();
    db::immediate(&mut conn, |tx| {
        let mut e = Effects::default();
        settle_task_tx(tx, &a, 1000.0, &mut e)?;
        Ok(e)
    })
    .unwrap();
    // `other`'s step settles meanwhile.
    let b = fx.step(&other, "a").task_id.unwrap();
    fx.result(&b, json!({})).unwrap();
    fx.finish(&b, "done");
    fx.at(1010.0);
    *fx.tasks.refuse.lock().unwrap() = Some("timed out waiting for lock delegate-request-x".into());
    let report = fx.tick();
    assert_eq!(report.delegated, 0);
    assert_eq!(
        fx.run(&slow).status,
        "running",
        "a lock timeout fails nothing"
    );
    assert!(fx.step(&slow, "b").task_id.is_none());
    assert_eq!(fx.step(&other, "a").status, "done", "settlements still ran");
    *fx.tasks.refuse.lock().unwrap() = None;
    // Past the grace of the row the first pass wrote for `other`.
    fx.at(1020.0);
    let report = fx.tick();
    assert_eq!(report.delegated, 2);
    assert!(fx.step(&slow, "b").task_id.is_some());
    assert!(fx.step(&other, "b").task_id.is_some());
}

#[test]
fn a_busy_row_at_start_up_is_retried_until_it_advances() {
    let mut fx = Fx::new();
    fx.add(LINEAR);
    let busy = run_id(&fx.start("lin").unwrap());
    let free = run_id(&fx.start("lin").unwrap());
    let conn = fx.conn();
    for run in [&busy, &free] {
        let a = fx.step(run, "a");
        conn.execute(
            "UPDATE workflow_steps SET status = 'done', result = '{}', advanced_at = NULL WHERE task_id = ?",
            [a.task_id.as_ref().unwrap()],
        )
        .unwrap();
    }
    fx.at(1100.0);
    tick::BUSY_RUNS.lock().unwrap().push(busy.clone());
    let first = tick::startup(&fx.ctx, &fx.tasks).unwrap_err();
    assert!(first.message.contains("left 1 row(s)"), "{}", first.message);
    // The other run advanced in the same pass; the busy one is untouched, not failed.
    assert!(fx.step(&free, "b").task_id.is_some());
    assert_eq!(fx.run(&busy).status, "running");
    assert!(fx.steps(&busy).iter().all(|s| s.key.step_id == "a"));
    // The lock clears: the loop's next start-up run advances it and succeeds.
    tick::BUSY_RUNS.lock().unwrap().retain(|r| *r != busy);
    fx.at(1101.0);
    tick::startup(&fx.ctx, &fx.tasks).unwrap();
    assert!(fx.step(&busy, "b").task_id.is_some());
    assert_eq!(fx.steps(&free).len(), 2, "nothing ran twice");
}

#[test]
fn a_busy_entry_delegation_leaves_the_run_running_for_the_orphan_pass() {
    let mut fx = Fx::new();
    fx.add(LINEAR);
    *fx.tasks.refuse.lock().unwrap() = Some("database is locked".into());
    let run = fx.start("lin").unwrap();
    let id = run_id(&run);
    assert_eq!(run["status"], "running");
    assert!(fx.step(&id, "a").task_id.is_none());
    *fx.tasks.refuse.lock().unwrap() = None;
    fx.at(1010.0);
    fx.tick();
    assert!(fx.step(&id, "a").task_id.is_some());
}
