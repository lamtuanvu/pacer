#![allow(clippy::unwrap_used)]
use crate::engine::tests::{Fx, run_id};

const PARENT: &str = "id: gen\nversion: 1\nsteps:\n  plan:\n    type: generate\n    prompt: Plan\n    limits:\n      step_types: [agent, human, fanout]\n      max_steps: 8\n  done:\n    type: end\nedges:\n  - [plan, done]\n";

#[test]
fn generate_waits_without_a_task_and_wakes_the_planner() {
    let fx = Fx::new();
    fx.add(PARENT);
    let id = run_id(&fx.start("gen").unwrap());
    let row = fx.step(&id, "plan");
    assert_eq!(row.status, "waiting");
    assert!(row.task_id.is_none());
    assert_eq!(fx.run(&id).status, "waiting");
    assert_eq!(fx.tasks.calls(), 0);
    assert_eq!(fx.count("SELECT COUNT(*) FROM workflow_wakeups WHERE run_id = ? AND cause = 'orchestrator_step' AND done_at IS NULL", &id), 1);
}

#[test]
fn graph_versions_force_human_must_and_errors_exhaust_retries() {
    use crate::generate;
    use serde_json::json;
    let fx = Fx::new();
    fx.add(PARENT);
    let id = run_id(&fx.start("gen").unwrap());
    let source = json!({"id":"child","version":1,"steps":{"q":{"type":"human","decision":"auto","question":{"text":"ok?","kind":"yes_no"}},"done":{"type":"end"}},"edges":[["q","done"]]});
    let submitted = generate::submit(&fx.ctx, &id, "plan", &source).unwrap();
    assert_eq!(submitted["version"], 1);
    let row = fx.step(&id, "plan");
    let (graph, status) = generate::graph(&fx.conn(), &row.key, 1).unwrap().unwrap();
    assert_eq!(status, "proposed");
    assert!(
        matches!(&graph.steps["q"], pacer_workflow::schema::StepDef::Human(h) if h.decision == pacer_workflow::schema::Decision::Must)
    );
    // Direct storage with no approval keeps the latest version.
    assert_eq!(
        generate::submit(&fx.ctx, &id, "plan", &source).unwrap()["version"],
        2
    );
    for _ in 0..3 {
        assert_eq!(
            generate::submit(&fx.ctx, &id, "plan", &json!("bad: [")).unwrap()["ok"],
            false
        );
    }
    assert_eq!(fx.step(&id, "plan").status, "failed");
    assert!(fx.step(&id, "plan").error.unwrap().contains("2 retries"));
}

#[test]
fn must_approval_revise_and_child_settlement() {
    use crate::{generate, service};
    use serde_json::json;
    let fx = Fx::new();
    fx.add(&PARENT.replace("    prompt: Plan", "    approval: must\n    prompt: Plan"));
    let id = run_id(&fx.start("gen").unwrap());
    let source = json!({"id":"child","version":1,"steps":{"q":{"type":"human","decision":"auto","question":{"text":"ok?","kind":"yes_no"}},"done":{"type":"end"}},"edges":[["q","done"]]});
    generate::submit_and_start(&fx.ctx, &fx.tasks, &id, "plan", &source).unwrap();
    assert!(
        fx.step(&id, "plan")
            .result
            .unwrap()
            .get("childRunId")
            .is_none()
    );
    assert!(generate::submit(&fx.ctx, &id, "plan", &source).is_err());
    generate::answer(
        &fx.ctx,
        &fx.tasks,
        &id,
        "plan",
        "revise",
        Some("smaller"),
        fx.run(&id).rev,
        false,
    )
    .unwrap();
    assert_eq!(
        generate::submit_and_start(&fx.ctx, &fx.tasks, &id, "plan", &source).unwrap()["version"],
        2
    );
    generate::answer(
        &fx.ctx,
        &fx.tasks,
        &id,
        "plan",
        "approve",
        None,
        fx.run(&id).rev,
        false,
    )
    .unwrap();
    let child = fx.step(&id, "plan").result.unwrap()["childRunId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(fx.run(&child).parent_run_id.as_deref(), Some(id.as_str()));
    assert_eq!(fx.step(&child, "q").status, "waiting");
    service::answer(
        &fx.ctx,
        &fx.tasks,
        &child,
        "q",
        "yes",
        None,
        fx.run(&child).rev,
    )
    .unwrap();
    assert_eq!(fx.run(&id).status, "done");
}

#[test]
fn replan_auto_once_then_ask_keeps_completed_results() {
    use crate::generate;
    use serde_json::json;
    let fx = Fx::new();
    fx.add(&PARENT.replace(
        "version: 1",
        "version: 1\npolicy: {replan: {auto: 1, then: ask}}",
    ));
    let id = run_id(&fx.start("gen").unwrap());
    let source = json!({"id":"child","version":1,"steps":{"a":{"type":"agent","kind":"research","prompt":"a"},"b":{"type":"agent","kind":"research","prompt":"b"},"done":{"type":"end"}},"edges":[["a","b"],["b","done"]]});
    generate::submit_and_start(&fx.ctx, &fx.tasks, &id, "plan", &source).unwrap();
    let child = fx.step(&id, "plan").result.unwrap()["childRunId"]
        .as_str()
        .unwrap()
        .to_owned();
    fx.complete(&child, "a", json!({"note":"kept"}));
    let task = fx.step(&child, "b").task_id.unwrap();
    fx.finish(&task, "failed");
    fx.tick();
    let prior = fx.step(&id, "plan").result.unwrap();
    assert_eq!(prior["replanMode"], "auto");
    assert_eq!(prior["replanAutosUsed"], 1);
    assert_eq!(fx.run(&child).status, "stopped");
    let mut bad = source.clone();
    bad["steps"].as_object_mut().unwrap().remove("a");
    bad["entry"] = json!("b");
    bad["edges"] = json!([["b", "done"]]);
    let refused = generate::submit_and_start(&fx.ctx, &fx.tasks, &id, "plan", &bad).unwrap();
    assert_eq!(refused["ok"], false);
    assert!(refused["errors"].to_string().contains("finished step 'a'"));
    let mut next = source.clone();
    next["steps"]["b"]["prompt"] = json!("b revised");
    generate::submit_and_start(&fx.ctx, &fx.tasks, &id, "plan", &next).unwrap();
    let second = fx.step(&id, "plan").result.unwrap()["childRunId"]
        .as_str()
        .unwrap()
        .to_owned();
    let a = fx.step(&second, "a");
    assert_eq!(a.status, "done");
    assert!(a.task_id.is_none());
    assert_eq!(a.result.unwrap()["note"], "kept");
    let task = fx.step(&second, "b").task_id.unwrap();
    fx.finish(&task, "failed");
    fx.tick();
    assert_eq!(fx.step(&id, "plan").result.unwrap()["replanMode"], "ask");
    generate::submit_and_start(&fx.ctx, &fx.tasks, &id, "plan", &next).unwrap();
    let pending = fx.step(&id, "plan").result.unwrap();
    assert_eq!(pending["pendingApproval"], true);
    assert!(pending.get("childRunId").is_none());
    assert!(
        pending["replanSummary"]
            .as_str()
            .unwrap()
            .contains("Failed step: b")
    );
}

#[test]
fn a_committed_unapproved_free_graph_recovers_once_after_restart() {
    use crate::generate;
    use serde_json::json;
    let fx = Fx::new();
    fx.add(PARENT);
    let id = run_id(&fx.start("gen").unwrap());
    let source = json!({"id":"child","version":1,"steps":{"q":{"type":"human","decision":"auto","question":{"text":"ok?","kind":"yes_no"}},"done":{"type":"end"}},"edges":[["q","done"]]});
    generate::submit(&fx.ctx, &id, "plan", &source).unwrap();
    fx.tick();
    fx.tick();
    assert!(fx.step(&id, "plan").result.unwrap()["childRunId"].is_string());
    assert_eq!(
        fx.count(
            "SELECT COUNT(*) FROM workflow_runs WHERE parent_run_id = ?",
            &id
        ),
        1
    );
}

#[test]
fn auto_approval_cannot_bypass_a_new_blocking_ask() {
    use crate::generate;
    use serde_json::json;
    let fx = Fx::new();
    fx.add(&PARENT.replace("    prompt: Plan", "    approval: auto\n    prompt: Plan"));
    let id = run_id(&fx.start("gen").unwrap());
    fx.conn()
        .execute("UPDATE workflow_runs SET auto=1 WHERE id=?", [&id])
        .unwrap();
    let source = json!({"id":"child","version":1,"steps":{"q":{"type":"human","decision":"auto","question":{"text":"ok?","kind":"yes_no"}},"done":{"type":"end"}},"edges":[["q","done"]]});
    generate::submit(&fx.ctx, &id, "plan", &source).unwrap();
    fx.conn().execute("INSERT INTO workflow_questions(id,run_id,step_id,attempt,asker_kind,status,blocks,text,answer_type,answerer,chain,rev,created_at) VALUES ('block',?,'plan',1,'orchestrator','open','step','Wait','text','person','[]',1,1000)",[&id]).unwrap();
    let refused = generate::answer(
        &fx.ctx,
        &fx.tasks,
        &id,
        "plan",
        "approve",
        None,
        fx.run(&id).rev,
        true,
    )
    .unwrap_err();
    assert_eq!(refused.code, pacer_foundation::api::Code::Conflict);
    assert!(
        fx.step(&id, "plan")
            .result
            .unwrap()
            .get("childRunId")
            .is_none()
    );
}

#[test]
fn recovery_winning_submission_handoff_is_idempotent_for_that_version() {
    use crate::{db, generate};
    use serde_json::json;
    let fx = Fx::new();
    fx.add(PARENT);
    let id = run_id(&fx.start("gen").unwrap());
    let source = json!({"id":"child","version":1,"steps":{"q":{"type":"human","decision":"auto","question":{"text":"ok?","kind":"yes_no"}},"done":{"type":"end"}},"edges":[["q","done"]]});
    generate::submit(&fx.ctx, &id, "plan", &source).unwrap();
    // Force the exact interleaving: durable submit, recovery tick, originating door.
    fx.tick();
    db::immediate(&mut fx.conn(), |tx| {
        generate::finish_submission_tx(tx, &id, "plan", 1, fx.ctx.now)
    })
    .unwrap();
    assert_eq!(
        fx.count(
            "SELECT COUNT(*) FROM workflow_runs WHERE parent_run_id = ?",
            &id
        ),
        1
    );
    let error = db::immediate(&mut fx.conn(), |tx| {
        generate::finish_submission_tx(tx, &id, "plan", 2, fx.ctx.now)
    })
    .unwrap_err();
    assert_eq!(error.code, pacer_foundation::api::Code::Conflict);
}

#[test]
fn replan_seeds_every_frontier_before_settling_an_end() {
    use crate::generate;
    use serde_json::json;
    let fx = Fx::new();
    fx.add(&PARENT.replace(
        "version: 1",
        "version: 1\npolicy: {replan: {auto: 1, then: ask}}",
    ));
    let id = run_id(&fx.start("gen").unwrap());
    let graph = json!({"id":"child","version":1,"steps":{
        "a":{"type":"agent","kind":"research","prompt":"a"},
        "b":{"type":"agent","kind":"research","prompt":"b"},
        "c":{"type":"agent","kind":"research","prompt":"c"},
        "d":{"type":"agent","kind":"research","prompt":"d"},
        "end":{"type":"end"}},"edges":[["a","b"],["a","c"],["b","end"],["c","d"],["d","end"]]});
    generate::submit_and_start(&fx.ctx, &fx.tasks, &id, "plan", &graph).unwrap();
    let child = fx.step(&id, "plan").result.unwrap()["childRunId"]
        .as_str()
        .unwrap()
        .to_owned();
    for step in ["a", "b", "c"] {
        fx.complete(&child, step, json!({"kept":step}));
    }
    fx.finish(&fx.step(&child, "d").task_id.unwrap(), "failed");
    fx.tick();
    generate::submit_and_start(&fx.ctx, &fx.tasks, &id, "plan", &graph).unwrap();
    let next = fx.step(&id, "plan").result.unwrap()["childRunId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!fx.run(&next).is_terminal());
    assert!(!fx.run(&id).is_terminal());
    assert_eq!(fx.step(&next, "d").status, "running");
    assert!(fx.step(&next, "d").task_id.is_some());
    for step in ["a", "b", "c"] {
        assert_eq!(fx.step(&next, step).result.unwrap()["kept"], step);
    }
    fx.complete(&next, "d", json!({}));
    assert_eq!(fx.run(&next).status, "done");
    assert_eq!(fx.run(&id).status, "done");
}

#[test]
fn malformed_graph_while_approval_pending_consumes_retries() {
    use crate::generate;
    use serde_json::json;
    let fx = Fx::new();
    fx.add(&PARENT.replace("    prompt: Plan", "    approval: must\n    prompt: Plan"));
    let id = run_id(&fx.start("gen").unwrap());
    let graph = json!({"id":"child","version":1,"steps":{"q":{"type":"human","question":{"text":"ok?","kind":"yes_no"}},"done":{"type":"end"}},"edges":[["q","done"]]});
    generate::submit_and_start(&fx.ctx, &fx.tasks, &id, "plan", &graph).unwrap();
    for count in 1..=3 {
        assert_eq!(
            generate::submit(&fx.ctx, &id, "plan", &json!("bad: [")).unwrap()["ok"],
            false
        );
        assert_eq!(fx.step(&id, "plan").result.unwrap()["submitFails"], count);
    }
    assert_eq!(fx.step(&id, "plan").status, "failed");
    assert!(
        fx.step(&id, "plan")
            .result
            .unwrap()
            .get("pendingApproval")
            .is_none()
    );
}

// Start from a supported graph so only the replacement frontier exercises the seam.
fn replan_frontier(next: serde_json::Value) -> (Fx, String) {
    use crate::generate;
    use serde_json::json;
    let fx = Fx::new();
    fx.add(&PARENT.replace(
        "version: 1",
        "version: 1\npolicy: {replan: {auto: 1, then: ask}}",
    ));
    let id = run_id(&fx.start("gen").unwrap());
    let graph = json!({"id":"child","version":1,"steps":{
        "a":{"type":"agent","kind":"research","prompt":"a"},
        "b":{"type":"agent","kind":"research","prompt":"b"},
        "end":{"type":"end"}},"edges":[["a","b"],["b","end"]]});
    generate::submit_and_start(&fx.ctx, &fx.tasks, &id, "plan", &graph).unwrap();
    let child = fx.step(&id, "plan").result.unwrap()["childRunId"]
        .as_str()
        .unwrap()
        .to_owned();
    fx.complete(&child, "a", json!({"kept":true}));
    fx.finish(&fx.step(&child, "b").task_id.unwrap(), "failed");
    fx.tick();
    let submitted = generate::submit_and_start(&fx.ctx, &fx.tasks, &id, "plan", &next).unwrap();
    assert_eq!(submitted["ok"], true, "{submitted}");
    let child = fx.step(&id, "plan").result.unwrap()["childRunId"]
        .as_str()
        .unwrap()
        .to_owned();
    (fx, child)
}

#[test]
fn replan_duplicate_targets_use_only_the_first_matching_edge() {
    use serde_json::json;
    let (fx, child) = replan_frontier(json!({"id":"child","version":1,"steps":{
        "a":{"type":"agent","kind":"research","prompt":"a"},
        "b":{"type":"agent","kind":"research","prompt":"b"},
        "end":{"type":"end"}},"edges":[
            {"from":"a","to":"b","when":"false"},
            ["a","b"],["a","b"],["b","end"]]}));
    assert_eq!(
        fx.count(
            "SELECT COUNT(*) FROM workflow_steps WHERE run_id=? AND step_id='b'",
            &child
        ),
        1
    );
    assert_eq!(
        fx.step(&child, "b").trigger,
        Some(format!("{child}/a#1/@1"))
    );
    fx.tick();
    assert_eq!(
        fx.count(
            "SELECT COUNT(*) FROM workflow_steps WHERE run_id=? AND step_id='b'",
            &child
        ),
        1
    );
}

#[test]
fn replan_deferred_frontier_remains_retryable() {
    use crate::{db, engine, replan, service};
    use serde_json::json;
    let fx = Fx::new();
    let graph = json!({"id":"child","version":1,"entry":"a","steps":{
        "a":{"type":"agent","kind":"research","prompt":"a"},
        "o":{"type":"agent","role":"orchestrator","kind":"research","prompt":"plan"},
        "b":{"type":"agent","kind":"research","prompt":"b"},
        "end":{"type":"end"}},"edges":[["a","o"],["a","b"],["o","end"],["b","end"]]});
    // Generated-submission validation disallows orchestrators in both runtimes.
    // Exercise the defensive seeding boundary directly without widening that rule.
    fx.add(&graph.to_string());
    let mut normalized = graph;
    normalized["edges"] = json!([
        {"from":"a","to":"o"},{"from":"a","to":"b"},
        {"from":"o","to":"end"},{"from":"b","to":"end"}]);
    let def: pacer_workflow::schema::WorkflowDef = serde_json::from_value(normalized).unwrap();
    let child = db::immediate(&mut fx.conn(), |tx| {
        let id = service::insert_run(
            tx,
            &def,
            &service::StartInput::default(),
            None,
            "unresolved",
            fx.ctx.now,
        )?;
        let run = db::require_run(tx, &id)?;
        let mut effects = engine::Effects::default();
        replan::seed_tx(
            tx,
            &run,
            &def,
            json!({"replanFromChildId":"old","replanFinished":["a"]})
                .as_object()
                .unwrap(),
            fx.ctx.now,
            &mut effects,
        )?;
        Ok(id)
    })
    .unwrap();
    // W5 owns starting the orchestrator. Until then the completed row must be
    // discoverable by recovery rather than silently consuming both successors.
    for _ in 0..2 {
        assert!(!fx.run(&child).is_terminal());
        assert!(fx.step(&child, "a").advanced_at.is_none());
        assert_eq!(
            fx.count(
                "SELECT COUNT(*) FROM workflow_steps WHERE run_id=? AND step_id IN ('o','b')",
                &child
            ),
            0
        );
        fx.tick();
    }
}
