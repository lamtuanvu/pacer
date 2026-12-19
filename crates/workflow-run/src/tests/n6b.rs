#![allow(clippy::unwrap_used, clippy::expect_used)]
//! N6b: the `settled` fan-out join and a human step's `question.link.canvas`, against the
//! TypeScript behaviour of `test/workflow-fanout-settled*.test.ts` and
//! `test/workflow-question-link.test.ts`.
use crate::engine::tests::{Fx, run_id};
use crate::model::StepRow;
use crate::{db, fanout};
use serde_json::{Value, json};

fn fan(join: &str) -> String {
    format!(
        "id: fan
version: 1
steps:
  f:
    type: fanout
    branches: [x, y, z]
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

fn branch(fx: &Fx, run: &str, name: &str) -> StepRow {
    fx.steps(run)
        .into_iter()
        .filter(|s| s.key.step_id == "f" && s.key.branch == name)
        .max_by_key(|s| s.key.attempt)
        .unwrap()
}

fn join(fx: &Fx, run: &str) -> Option<StepRow> {
    fx.steps(run)
        .into_iter()
        .find(|s| s.key.step_id == "f" && s.key.branch.is_empty())
}

/// The branch's task settles done, with a result when one is given (none fails the branch).
fn settle(fx: &Fx, run: &str, name: &str, result: Option<Value>) {
    let task = branch(fx, run, name).task_id.unwrap();
    if let Some(result) = result {
        fx.result(&task, result).unwrap();
    }
    fx.finish(&task, "done");
    fx.tick();
}

#[test]
fn a_settled_join_waits_for_every_branch_and_lists_the_failed_ones() {
    let fx = Fx::new();
    fx.add(&fan("settled"));
    let id = run_id(&fx.start("fan").unwrap());
    settle(&fx, &id, "z", Some(json!({"n": 3})));
    settle(&fx, &id, "x", None);
    // One branch is still running: the join waits, whatever the others did.
    assert!(join(&fx, &id).is_none());
    assert_eq!(fx.run(&id).status, "running");
    settle(&fx, &id, "y", Some(json!({"n": 2})));
    let joined = join(&fx, &id).unwrap();
    assert_eq!(joined.status, "done");
    let result = joined.result.unwrap();
    assert_eq!(result["done"], 2);
    assert_eq!(result["failed"], 1);
    assert_eq!(result["failedBranches"], json!(["x"]));
    assert_eq!(result["branches"]["z"], json!({"n": 3}));
    // The run carries on with the branches that succeeded.
    assert_eq!(fx.step(&id, "after").status, "running");
}

#[test]
fn a_settled_join_fails_the_run_only_when_every_branch_failed() {
    let fx = Fx::new();
    fx.add(&fan("settled"));
    let id = run_id(&fx.start("fan").unwrap());
    for name in ["x", "y", "z"] {
        settle(&fx, &id, name, None);
    }
    let joined = join(&fx, &id).unwrap();
    assert_eq!(joined.status, "failed");
    assert_eq!(
        joined.result.unwrap()["failedBranches"],
        json!(["x", "y", "z"])
    );
    assert_eq!(fx.run(&id).status, "failed");
    // Other joins never list failed branches.
    let all = Fx::new();
    all.add(&fan("any"));
    let any = run_id(&all.start("fan").unwrap());
    settle(&all, &any, "x", Some(json!({})));
    assert!(
        join(&all, &any)
            .unwrap()
            .result
            .unwrap()
            .get("failedBranches")
            .is_none()
    );
}

#[test]
fn a_rejected_branch_is_settled_as_failed_under_settled_and_held_under_all() {
    for (kind, resolves) in [("settled", true), ("all", false)] {
        let fx = Fx::new();
        fx.add(&fan(kind));
        let id = run_id(&fx.start("fan").unwrap());
        settle(&fx, &id, "y", Some(json!({})));
        settle(&fx, &id, "z", Some(json!({})));
        // The review gate rejected x.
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
            assert_eq!(fanout::settles_on_reject(f, &x), resolves);
            fanout::join_tx(tx, &def, &x, f, 1000.0, &mut effects)
        })
        .unwrap();
        assert_eq!(join(&fx, &id).is_some(), resolves, "{kind}");
        if resolves {
            let result = join(&fx, &id).unwrap().result.unwrap();
            assert_eq!(result["failedBranches"], json!(["x"]));
            assert_eq!(result["done"], 2);
        }
    }
}

const LINKED: &str = "id: t/question-link
version: 1
steps:
  system: { type: agent, kind: research, prompt: \"make the project\", result: { required: [project] } }
  review:
    type: human
    decision: must
    question:
      text: Approve these designs, or ask for a revise?
      kind: approve_revise
      link: { canvas: \"LINK\" }
  done: { type: end }
edges:
  - [system, review]
  - [review, done, \"result.answer == 'approve'\"]
";

fn reach_review(link: &str, project: &str) -> (Fx, String) {
    let fx = Fx::new();
    fx.add(&LINKED.replace("LINK", link));
    let id = run_id(&fx.start("t/question-link").unwrap());
    fx.complete(&id, "system", json!({"project": project}));
    (fx, id)
}

#[test]
fn a_question_link_resolves_from_a_step_result_and_a_literal_id_works() {
    let (fx, id) = reach_review("{{steps.system.result.project}}", "cnv_ABC123");
    assert_eq!(fx.run(&id).status, "waiting");
    let open =
        pacer_workflow_orchestration::questions::list(&fx.conn(), Some(&id), Some("open")).unwrap();
    assert_eq!(open[0]["stepId"], "review");
    assert_eq!(open[0]["askerKind"], "human_step");
    assert_eq!(open[0]["link"], json!({"canvas": "cnv_ABC123"}));
    let (literal, run) = reach_review("cnv_LITERAL1", "ignored");
    let open =
        pacer_workflow_orchestration::questions::list(&literal.conn(), Some(&run), None).unwrap();
    assert_eq!(open[0]["link"], json!({"canvas": "cnv_LITERAL1"}));
}

#[test]
fn a_question_without_a_link_has_no_link_key() {
    let fx = Fx::new();
    fx.add(&LINKED.replace("      link: { canvas: \"LINK\" }\n", ""));
    let id = run_id(&fx.start("t/question-link").unwrap());
    fx.complete(&id, "system", json!({"project": "cnv_ABC123"}));
    let open = pacer_workflow_orchestration::questions::list(&fx.conn(), Some(&id), None).unwrap();
    assert!(open[0].get("link").is_none(), "{}", open[0]);
}

#[test]
fn a_link_that_is_not_a_canvas_id_fails_the_step_start_naming_the_step() {
    let (fx, id) = reach_review("{{steps.system.result.project}}", "../../etc/passwd");
    let run = fx.run(&id);
    assert_eq!(run.status, "failed");
    let reason = run.reason.unwrap();
    assert!(reason.contains("step 'review'"), "{reason}");
    assert!(reason.contains("not a canvas project id"), "{reason}");
    let open =
        pacer_workflow_orchestration::questions::list(&fx.conn(), Some(&id), Some("open")).unwrap();
    assert!(open.is_empty());
}
