#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
//! Structured questions through core-off HTTP/stdio, using only owned fixtures.
use pacer_acceptance::{Opts, Sandbox, Service};
use pacer_store::TaskStore;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;

fn setup() -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    for tool in [
        "claude",
        "codex",
        "cursor",
        "cursor-agent",
        "opencode",
        "grok",
        "gh",
        "ssh",
        "security",
        "launchctl",
        "systemctl",
    ] {
        sb.stub_script(tool, "#!/bin/sh\nexit 97\n");
    }
    sb
}
fn ok(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = sb.http(s, op, p);
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}
fn db(sb: &Sandbox) -> Connection {
    let db = Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db
}
fn run(sb: &Sandbox, s: &Service, decision: &str) -> String {
    let def = json!({"id":format!("questions-{decision}"),"version":1,"entry":"q","steps":{"q":{"type":"human","decision":decision,"question":{"text":"Continue?","kind":"yes_no"}},"done":{"type":"end"}},"edges":[["q","done"]]});
    ok(sb, s, "workflow.add", json!({"source":def.to_string()}));
    ok(
        sb,
        s,
        "run.start",
        json!({"workflow":def["id"],"repo":sb.repo(),"brief":"question fixture"}),
    )["id"]
        .as_str()
        .unwrap()
        .into()
}
fn token(db: &Connection, run: &str) -> String {
    let token = format!("prg_{}", "ab".repeat(32));
    db.execute("INSERT INTO workflow_turns(id,run_id,planner,status,started_at,deadline) VALUES ('question-turn',?,'claude-code','running',1,9e15)",[run]).unwrap();
    db.execute("INSERT INTO work_grants(hash,task_id,attempt,expires,kind,conversation_id) VALUES (?,'question-turn',0,9e15,'run',?)",params![hex::encode(Sha256::digest(token.as_bytes())),run]).unwrap();
    token
}
fn grant_ok(sb: &Sandbox, s: &Service, token: &str, op: &str, p: Value) -> Value {
    let r = sb.http_with_token(s, token, op, p);
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}
fn questions(sb: &Sandbox, s: &Service, run: &str) -> Vec<Value> {
    ok(sb, s, "question.list", json!({"run":run}))
        .as_array()
        .unwrap()
        .clone()
}
fn asker(sb: &Sandbox, run: &str, id: &str) {
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    store.insert(&json!({"id":id,"rev":1,"state":"running","kind":"debug","brief":{"repo":sb.repo(),"goal":"fixture"},"createdAt":1,"attempts":[]}),1.0).unwrap();
    db(sb).execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at) VALUES (?,'worker',1,'',?,'running',1)",params![run,id]).unwrap();
}
fn executor_call(sb: &mut Sandbox, id: &str, op: &str, p: Value) -> Value {
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", id);
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol":3}));
    let result = rpc.call(op, p);
    sb.unset_env("PACER_ROLE");
    sb.unset_env("PACER_TASK_ID");
    result
}
fn ask(sb: &mut Sandbox, s: &Service, id: &str, blocks: &str) -> Value {
    let result = executor_call(
        sb,
        id,
        "question.ask",
        json!({"text":"Which?","answerType":"single","options":[{"value":"a"},{"value":"b"}],"blocks":blocks}),
    );
    assert!(result.get("error").is_none(), "{result}");
    let q = result["result"].clone();
    assert_eq!(ok(sb, s, "question.get", json!({"id":q["id"]})), q);
    q
}
#[test]
fn executor_caps_escalation_person_override_and_message_delivery() {
    let mut sb = setup();
    let s = sb.serve();
    let run = run(&sb, &s, "must");
    let db = db(&sb);
    let grant = token(&db, &run);
    let task = "t-20261214-000000-aabb";
    asker(&sb, &run, task);
    let q = ask(&mut sb, &s, task, "nothing");
    assert_eq!(q["answerer"], "orchestrator");
    assert_eq!(
        sb.http(
            &s,
            "question.answer",
            json!({"id":q["id"],"answer":"bad","expect_rev":1})
        )
        .status,
        400
    );
    let answered = ok(
        &sb,
        &s,
        "question.answer",
        json!({"id":q["id"],"answer":"a","note":"hello\u{0000}\tthere","expect_rev":1}),
    );
    assert_eq!(answered["answeredBy"], "person");
    assert_eq!(
        serde_json::from_str::<Value>(answered["answer"].as_str().unwrap()).unwrap()["note"],
        "hello\tthere"
    );
    let message: String = db
        .query_row(
            "SELECT body FROM messages WHERE request_id=?",
            [format!("question.answer:{}:2", q["id"].as_str().unwrap())],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(message, "a\n\nhello\tthere");
    let q = ask(&mut sb, &s, task, "nothing");
    assert_eq!(
        sb.http_with_token(
            &s,
            &grant,
            "question.escalate",
            json!({"id":q["id"],"suggested":"a","reason":"uncertain","expect_rev":2})
        )
        .status,
        409
    );
    let raised = grant_ok(
        &sb,
        &s,
        &grant,
        "question.escalate",
        json!({"id":q["id"],"suggested":"a","reason":"uncertain","expect_rev":1}),
    );
    assert_eq!(raised["chain"], json!(["orchestrator"]));
    assert_eq!(
        sb.http_with_token(
            &s,
            &grant,
            "question.answer",
            json!({"id":q["id"],"answer":"a","expect_rev":2})
        )
        .status,
        403
    );
    assert!(
        executor_call(
            &mut sb,
            task,
            "question.answer",
            json!({"id":q["id"],"answer":"a","expect_rev":2})
        )
        .get("error")
        .is_some()
    );
    ok(
        &sb,
        &s,
        "question.answer",
        json!({"id":q["id"],"answer":"b","expect_rev":2}),
    );
    for _ in 0..5 {
        ask(&mut sb, &s, task, "nothing");
    }
    let e = executor_call(
        &mut sb,
        task,
        "question.ask",
        json!({"text":"Too many?","answerType":"text","blocks":"nothing"}),
    );
    assert!(e.to_string().contains("5 open questions"), "{e}");
    assert_eq!(
        grant_ok(&sb, &s, &grant, "question.list", json!({}))
            .as_array()
            .unwrap()
            .len(),
        8
    );
    assert_eq!(db.query_row("SELECT COUNT(*) FROM workflow_wakeups WHERE cause='question' AND ref=? AND done_at IS NOT NULL",[q["id"].as_str().unwrap()],|r|r.get::<_,i64>(0)).unwrap(),1);
}
#[test]
fn human_refusals_auto_strict_must_escalated_foreign_and_dead_grants() {
    let sb = setup();
    let s = sb.serve();
    let own = run(&sb, &s, "auto");
    let foreign = run(&sb, &s, "must");
    let db = db(&sb);
    let grant = token(&db, &own);
    let q = questions(&sb, &s, &own)[0].clone();
    let foreign_q = questions(&sb, &s, &foreign)[0].clone();
    for op in ["question.get", "question.answer", "question.escalate"] {
        let r=sb.http_with_token(&s,&grant,op,json!({"id":foreign_q["id"],"answer":"yes","suggested":"yes","reason":"why","expect_rev":1}));
        assert!([403, 404].contains(&r.status), "{}", r.body);
    }
    assert_eq!(
        sb.http_with_token(&s, &grant, "question.list", json!({"run":foreign}))
            .status,
        404
    );
    assert_eq!(
        sb.http_with_token(
            &s,
            &grant,
            "question.answer",
            json!({"id":q["id"],"answer":"yes","expect_rev":1})
        )
        .status,
        403
    );
    let get = ok(&sb, &s, "run.get", json!({"id":own}));
    let updated = ok(
        &sb,
        &s,
        "run.set_auto",
        json!({"id":own,"expect_rev":get["run"]["rev"],"auto":true}),
    );
    let q = ok(&sb, &s, "question.get", json!({"id":q["id"]}));
    assert_eq!(q["answerer"], "orchestrator");
    assert_eq!(q["rev"], 2);
    let q = grant_ok(
        &sb,
        &s,
        &grant,
        "question.escalate",
        json!({"id":q["id"],"suggested":"yes","reason":"person decides","expect_rev":q["rev"]}),
    );
    let updated = ok(
        &sb,
        &s,
        "run.set_auto",
        json!({"id":own,"expect_rev":updated["rev"],"auto":false}),
    );
    ok(
        &sb,
        &s,
        "run.set_auto",
        json!({"id":own,"expect_rev":updated["rev"],"auto":true}),
    );
    assert_eq!(
        ok(&sb, &s, "question.get", json!({"id":q["id"]}))["answerer"],
        "person"
    );
    assert_eq!(
        sb.http_with_token(
            &s,
            &grant,
            "question.answer",
            json!({"id":q["id"],"answer":"yes","expect_rev":q["rev"]})
        )
        .status,
        403
    );
    assert_eq!(
        sb.http(
            &s,
            "question.answer",
            json!({"id":q["id"],"answer":"yes","expect_rev":1})
        )
        .status,
        409
    );
    assert_eq!(
        sb.http(
            &s,
            "question.answer",
            json!({"id":q["id"],"answer":"perhaps","expect_rev":q["rev"]})
        )
        .status,
        400
    );
    for column in ["expires", "revoked"] {
        db.execute(
            &format!("UPDATE work_grants SET {column}=? WHERE kind='run'"),
            [1],
        )
        .unwrap();
        assert_eq!(
            sb.http_with_token(&s, &grant, "question.get", json!({"id":q["id"]}))
                .status,
            401
        );
        if column == "expires" {
            db.execute("UPDATE work_grants SET expires=9e15", [])
                .unwrap();
        }
    }
    ok(
        &sb,
        &s,
        "question.answer",
        json!({"id":q["id"],"answer":" YES ","expect_rev":q["rev"]}),
    );
    assert_eq!(
        ok(&sb, &s, "question.get", json!({"id":q["id"]}))["answeredBy"],
        "person"
    );
}
#[test]
fn auto_human_answer_advances_engine_and_records_actor() {
    let sb = setup();
    let s = sb.serve();
    let own = run(&sb, &s, "auto");
    let db = db(&sb);
    let grant = token(&db, &own);
    let current = ok(&sb, &s, "run.get", json!({"id":own}));
    ok(
        &sb,
        &s,
        "run.set_auto",
        json!({"id":own,"expect_rev":current["run"]["rev"],"auto":true}),
    );
    let q = questions(&sb, &s, &own)[0].clone();
    let q = grant_ok(
        &sb,
        &s,
        &grant,
        "question.answer",
        json!({"id":q["id"],"answer":"\u{feff}YES\u{feff}","expect_rev":q["rev"].as_f64().unwrap()}),
    );
    assert_eq!(q["status"], "answered");
    assert_eq!(q["answer"], "yes");
    assert_eq!(q["answeredBy"], "orchestrator");
    assert_eq!(
        ok(&sb, &s, "run.get", json!({"id":own}))["run"]["status"],
        "done"
    );
    let ctx = pacer_foundation::Ctx::with(sb.home(), sb.pacer_home(), Default::default(), 100.0);
    // Both durable replay readers retain the same redacted public question entities.
    let events = pacer_store::read_outbox_since(&ctx, 0.0).unwrap();
    let indexed = pacer_store::read_outbox_replay(&ctx, 0.0).unwrap().entries;
    let question_envelopes = |events: &[Value]| -> Vec<Value> {
        events
            .iter()
            .map(|e| e["envelope"].clone())
            .filter(|e| e["type"] == "entity" && e["data"]["kind"] == "question")
            .collect()
    };
    assert_eq!(question_envelopes(&events), question_envelopes(&indexed));
    let question_events: Vec<_> = events
        .iter()
        .map(|e| &e["envelope"])
        .filter(|e| e["type"] == "entity" && e["data"]["kind"] == "question")
        .collect();
    assert!(
        question_events
            .iter()
            .any(|e| e["data"]["value"]["status"] == "open")
    );
    assert!(
        question_events
            .iter()
            .any(|e| e["data"]["value"]["status"] == "answered")
    );
    for event in question_events {
        assert_eq!(event["data"]["value"].as_object().unwrap().len(), 4);
        assert!(event["data"]["value"].get("text").is_none());
    }
}
#[test]
fn run_cap_and_person_answer_wake_then_stop_withdraws_questions() {
    let sb = setup();
    let s = sb.serve();
    let own = run(&sb, &s, "must");
    let db = db(&sb);
    let grant = token(&db, &own);
    for _ in 0..19 {
        grant_ok(
            &sb,
            &s,
            &grant,
            "question.ask",
            json!({"runId":own,"stepId":"q","text":"Question?","answerType":"text","blocks":"nothing"}),
        );
    }
    let r = sb.http_with_token(
        &s,
        &grant,
        "question.ask",
        json!({"runId":own,"stepId":"q","text":"Question?","answerType":"text","blocks":"nothing"}),
    );
    assert_eq!(r.status, 409);
    assert!(r.body.contains("20 open questions"));
    let q = questions(&sb, &s, &own)
        .into_iter()
        .find(|q| q["askerKind"] == "orchestrator")
        .unwrap();
    ok(
        &sb,
        &s,
        "question.answer",
        json!({"id":q["id"],"answer":"yes","expect_rev":q["rev"]}),
    );
    assert_eq!(
        db.query_row(
            "SELECT by_person FROM workflow_wakeups WHERE ref=?",
            [q["id"].as_str().unwrap()],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    let current = ok(&sb, &s, "run.get", json!({"id":own}));
    ok(
        &sb,
        &s,
        "run.stop",
        json!({"id":own,"expect_rev":current["run"]["rev"]}),
    );
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM workflow_questions WHERE run_id=? AND status='open'",
            [own],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn blocking_executor_delivery_refuses_early_then_resumes_its_session() {
    let mut sb = setup();
    let s = sb.serve();
    let own = run(&sb, &s, "must");
    let task = "t-20261214-000001-aabb";
    asker(&sb, &own, task);
    let q = ask(&mut sb, &s, task, "step");
    let r = sb.http(
        &s,
        "question.answer",
        json!({"id":q["id"],"answer":"a","expect_rev":1}),
    );
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(
        ok(&sb, &s, "question.get", json!({"id":q["id"]}))["status"],
        "open"
    );
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    let t = store.read(task).unwrap().unwrap();
    store
        .transition(
            task,
            t["rev"].as_i64().unwrap(),
            db(&sb)
                .query_row("SELECT MAX(created_at) FROM workflow_runs", [], |r| {
                    r.get::<_, f64>(0)
                })
                .unwrap(),
            pacer_store::Transition::Settle,
            |t| {
                t["state"] = json!("needs_input");
                t["harnessSession"] = json!("fixture-session");
            },
        )
        .unwrap();
    std::fs::write(sb.pacer_home().join(".test-question-resume-crash"), "").unwrap();
    // Another write lands between the read of the asker and its resume: it refuses nothing.
    let other = sb.pacer_home().join(".test-question-other-write");
    std::fs::write(&other, "").unwrap();
    let failed = sb.http(
        &s,
        "question.answer",
        json!({"id":q["id"],"answer":"b","expect_rev":1}),
    );
    assert_eq!(failed.status, 500, "{}", failed.body);
    assert!(failed.body.contains("crash after queued answer delivery"));
    assert!(!other.exists());
    assert_eq!(ok(&sb, &s, "question.get", json!({"id":q["id"]})), q);
    let queued = store.read(task).unwrap().unwrap();
    assert_eq!(queued["state"], "queued");
    let answered = ok(
        &sb,
        &s,
        "question.answer",
        json!({"id":q["id"],"answer":"a","expect_rev":1}),
    );
    assert_eq!(answered["status"], "answered");
    assert_eq!(answered["answer"], "b");
    assert_eq!(store.read(task).unwrap().unwrap(), queued);
    let t = store.read(task).unwrap().unwrap();
    assert_eq!(t["question"]["answer"], "b");
    assert_eq!(t["harnessResume"], "fixture-session");
    assert_eq!(t["brief"]["qa"][0]["a"], "b");
}

#[test]
fn must_and_strict_refusals_are_enforced_even_with_a_stale_orchestrator_answerer() {
    for (decision, auto, strict) in [("must", 1, "[]"), ("auto", 1, "[\"q\"]"), ("auto", 0, "[]")] {
        let sb = setup();
        let s = sb.serve();
        let own = run(&sb, &s, decision);
        let db = db(&sb);
        let grant = token(&db, &own);
        let q = questions(&sb, &s, &own)[0].clone();
        // Exercise the authorization predicate itself rather than only its answerer hint.
        db.execute(
            "UPDATE workflow_questions SET answerer='orchestrator' WHERE id=?",
            [q["id"].as_str().unwrap()],
        )
        .unwrap();
        db.execute(
            "UPDATE workflow_runs SET auto=?,strict_steps=? WHERE id=?",
            params![auto, strict, own],
        )
        .unwrap();
        let before = ok(&sb, &s, "question.get", json!({"id":q["id"]}));
        let steps: Vec<(String, String)> = db
            .prepare("SELECT step_id,status FROM workflow_steps WHERE run_id=? ORDER BY step_id")
            .unwrap()
            .query_map([&own], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for op in ["question.answer", "question.escalate"] {
            let r=sb.http_with_token(&s,&grant,op,json!({"id":q["id"],"answer":"yes","suggested":"yes","reason":"fixture","expect_rev":1}));
            assert_eq!(r.status, 403, "{decision} {op}: {}", r.body);
            assert!(
                r.body.contains(if op == "question.answer" {
                    "Orchestrator cannot answer this step (must, strict, or auto off)"
                } else {
                    "Cannot escalate a must human step question"
                }),
                "{}",
                r.body
            );
        }
        assert_eq!(ok(&sb, &s, "question.get", json!({"id":q["id"]})), before);
        let after: Vec<(String, String)> = db
            .prepare("SELECT step_id,status FROM workflow_steps WHERE run_id=? ORDER BY step_id")
            .unwrap()
            .query_map([&own], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(steps, after);
    }
}

#[test]
fn orchestrator_step_is_held_without_spend_and_resumes_after_answer_or_withdrawal() {
    for (withdrawn, early) in [(false, false), (true, false), (false, true)] {
        let sb = setup();
        let s = sb.serve();
        let def = json!({"id":"held","version":1,"entry":"gate","steps":{"gate":{"type":"human","decision":"must","question":{"text":"Wait?","kind":"yes_no"}},"work":{"type":"agent","role":"orchestrator","prompt":"Do work"},"done":{"type":"end"}},"edges":[["gate","work"],["work","done"]]});
        ok(&sb, &s, "workflow.add", json!({"source":def.to_string()}));
        let own = ok(
            &sb,
            &s,
            "run.start",
            json!({"workflow":"held","repo":sb.repo(),"brief":"hold fixture"}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let task = "t-20261214-000002-aabb";
        let mut store = TaskStore::open(sb.pacer_home()).unwrap();
        store.insert(&json!({"id":task,"rev":1,"state":"running","kind":"orchestrate","brief":{"repo":sb.repo(),"goal":"fixture"},"createdAt":1,"attempts":[]}),1.0).unwrap();
        let db = db(&sb);
        db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at) VALUES (?,'work',1,'',?,'running',1)",params![own,task]).unwrap();
        db.execute(
            "UPDATE workflow_runs SET orchestrator_task_id=? WHERE id=?",
            params![task, own],
        )
        .unwrap();
        let grant = token(&db, &own);
        db.execute(
            "UPDATE workflow_turns SET task_id=? WHERE id='question-turn'",
            [task],
        )
        .unwrap();
        let q = grant_ok(
            &sb,
            &s,
            &grant,
            "question.ask",
            json!({"stepId":"work","text":"Need a choice","answerType":"text","blocks":"step"}),
        );
        assert_eq!(
            sb.http_with_token(&s, &grant, "step.result", json!({"result":{"ok":true}}))
                .status,
            409
        );
        if early {
            ok(
                &sb,
                &s,
                "question.answer",
                json!({"id":q["id"],"answer":"Continue","expect_rev":1}),
            );
        }
        let t = store.read(task).unwrap().unwrap();
        store
            .transition(
                task,
                t["rev"].as_i64().unwrap(),
                db.query_row("SELECT MAX(created_at) FROM workflow_runs", [], |r| {
                    r.get::<_, f64>(0)
                })
                .unwrap(),
                pacer_store::Transition::Settle,
                |t| t["state"] = json!("done"),
            )
            .unwrap();
        let state = || {
            db.query_row(
                "SELECT status FROM workflow_steps WHERE run_id=? AND step_id='work'",
                [&own],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
        };
        if early {
            assert!(sb.wait_until(Duration::from_secs(20), || {
                state() == "running"
                    && db
                        .query_row(
                            "SELECT status='done' FROM workflow_turns WHERE id='question-turn'",
                            [],
                            |r| r.get::<_, bool>(0),
                        )
                        .unwrap()
            }));
            assert_eq!(db.query_row("SELECT COUNT(*) FROM workflow_steps WHERE run_id=? AND step_id='work' AND error IS NOT NULL",[&own],|r|r.get::<_,i64>(0)).unwrap(),0);
            continue;
        }
        assert!(
            sb.wait_until(Duration::from_secs(20), || state() == "waiting"),
            "held step: {}",
            state()
        );

        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM workflow_turns WHERE run_id=?",
                [&own],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        if withdrawn {
            db.execute(
                "UPDATE workflow_questions SET status='withdrawn',rev=rev+1 WHERE id=?",
                [q["id"].as_str().unwrap()],
            )
            .unwrap();
        } else {
            ok(
                &sb,
                &s,
                "question.answer",
                json!({"id":q["id"],"answer":"Continue","expect_rev":1}),
            );
        }
        assert!(sb.wait_until(Duration::from_secs(20), || state() == "running"));
        assert_eq!(db.query_row("SELECT by_person FROM workflow_wakeups WHERE run_id=? AND cause='orchestrator_step'",[&own],|r|r.get::<_,i64>(0)).unwrap(),1);
    }
}

#[test]
fn generate_approval_questions_sync_with_auto_and_answer_atomically() {
    let sb = setup();
    let s = sb.serve();
    let def = json!({"id":"approval","version":1,"entry":"plan","steps":{"plan":{"type":"generate","prompt":"Plan","approval":"auto","limits":{"step_types":["human"],"max_steps":4}},"done":{"type":"end"}},"edges":[["plan","done"]]});
    ok(&sb, &s, "workflow.add", json!({"source":def.to_string()}));
    let own = ok(
        &sb,
        &s,
        "run.start",
        json!({"workflow":"approval","repo":sb.repo(),"brief":"approval fixture"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let db = db(&sb);
    let grant = token(&db, &own);
    let graph = json!({"id":"generated","version":1,"entry":"gate","steps":{"gate":{"type":"human","decision":"must","question":{"text":"Child?","kind":"yes_no"}},"end":{"type":"end"}},"edges":[["gate","end"]]});
    grant_ok(
        &sb,
        &s,
        &grant,
        "run.submit_graph",
        json!({"id":own,"step":"plan","source":graph}),
    );
    let original = questions(&sb, &s, &own)[0].clone();
    db.execute(
        "DELETE FROM workflow_questions WHERE id=?",
        [original["id"].as_str().unwrap()],
    )
    .unwrap();
    assert!(sb.wait_until(Duration::from_secs(20),||db.query_row("SELECT COUNT(*) FROM workflow_questions WHERE run_id=? AND asker_kind='human_step' AND status='open'",[&own],|r|r.get::<_,i64>(0)).unwrap()==1));
    let q = questions(&sb, &s, &own)[0].clone();
    assert_eq!(q["answerType"], "approve_revise");
    assert_eq!(q["answerer"], "person");
    assert_eq!(
        sb.http_with_token(
            &s,
            &grant,
            "question.answer",
            json!({"id":q["id"],"answer":"approve","expect_rev":1})
        )
        .status,
        403
    );
    let r = ok(&sb, &s, "run.get", json!({"id":own}));
    ok(
        &sb,
        &s,
        "run.set_auto",
        json!({"id":own,"expect_rev":r["run"]["rev"],"auto":true}),
    );
    let q = ok(&sb, &s, "question.get", json!({"id":q["id"]}));
    assert_eq!(q["answerer"], "orchestrator");
    assert_blocking_answer_refused(&sb, &s, &grant, &own, &q, "approve");
    let q = grant_ok(
        &sb,
        &s,
        &grant,
        "question.answer",
        json!({"id":q["id"],"answer":"approve","expect_rev":q["rev"]}),
    );
    assert_eq!(q["status"], "answered");
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM workflow_runs WHERE parent_run_id=?",
            [&own],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
}

#[test]
fn simultaneous_answers_have_one_winner_and_task_answer_settles_a_linked_record() {
    let mut sb = setup();
    let s = sb.serve();
    let own = run(&sb, &s, "must");
    let task = "t-20261214-000003-aabb";
    asker(&sb, &own, task);
    let q = ask(&mut sb, &s, task, "nothing");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let sessions: Vec<_> = (0..2)
        .map(|_| {
            let mut rpc = sb.stdio();
            rpc.call("hello", json!({"protocol":3}));
            let q = q.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                rpc.call(
                    "question.answer",
                    json!({"id":q["id"],"answer":"a","expect_rev":1}),
                )
            })
        })
        .collect();
    let replies: Vec<_> = sessions.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(
        replies.iter().filter(|r| r.get("result").is_some()).count(),
        1,
        "{replies:?}"
    );
    assert_eq!(
        db(&sb)
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE request_id=?",
                [format!("question.answer:{}:2", q["id"].as_str().unwrap())],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    let grant = token(&db(&sb), &own);
    let q = ask(&mut sb, &s, task, "branch");
    let q = grant_ok(
        &sb,
        &s,
        &grant,
        "question.escalate",
        json!({"id":q["id"],"suggested":"a","reason":"person","expect_rev":1}),
    );
    let mut store = TaskStore::open(sb.pacer_home()).unwrap();
    let t = store.read(task).unwrap().unwrap();
    store
        .transition(
            task,
            t["rev"].as_i64().unwrap(),
            db(&sb)
                .query_row("SELECT MAX(created_at) FROM workflow_runs", [], |r| {
                    r.get::<_, f64>(0)
                })
                .unwrap(),
            pacer_store::Transition::Settle,
            |t| {
                t["state"] = json!("needs_input");
                t["harnessSession"] = json!("fixture-session");
            },
        )
        .unwrap();
    ok(
        &sb,
        &s,
        "task.answer",
        json!({"id":task,"text":"a","expect_rev":store.read(task).unwrap().unwrap()["rev"].as_f64().unwrap()}),
    );
    let q = ok(&sb, &s, "question.get", json!({"id":q["id"]}));
    assert_eq!(q["status"], "answered");
    assert_eq!(q["answeredBy"], "person");
}

#[test]
fn strict_worker_credentials_and_executor_read_scope_fail_closed() {
    let mut sb = setup();
    let s = sb.serve();
    let own = run(&sb, &s, "must");
    let foreign = run(&sb, &s, "must");
    let task = "t-20261214-000004-aabb";
    asker(&sb, &own, task);
    let foreign_q = questions(&sb, &s, &foreign)[0].clone();
    let r = executor_call(&mut sb, task, "question.list", json!({"run":foreign}));
    assert!(r.to_string().contains("unknown run"), "{r}");
    let r = executor_call(&mut sb, task, "question.get", json!({"id":foreign_q["id"]}));
    assert!(r.to_string().contains("unknown question"), "{r}");
    let r = executor_call(
        &mut sb,
        task,
        "question.ask",
        json!({"runId":foreign,"text":"Other?","answerType":"text","blocks":"step"}),
    );
    assert!(r.get("error").is_some(), "{r}");
    let before = questions(&sb, &s, &own);
    let prior = TaskStore::open(sb.pacer_home())
        .unwrap()
        .read(task)
        .unwrap()
        .unwrap();
    for extra in [json!({"attempt":2}), json!({"branch":"other"})] {
        let mut p = json!({"runId":own,"text":"Wrong target?","answerType":"text","blocks":"step"});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let r = executor_call(&mut sb, task, "question.ask", p);
        assert_eq!(r["error"]["data"]["code"], "not_allowed", "{r}");
        assert_eq!(questions(&sb, &s, &own), before);
        assert_eq!(
            TaskStore::open(sb.pacer_home())
                .unwrap()
                .read(task)
                .unwrap()
                .unwrap(),
            prior
        );
    }
    let db = db(&sb);
    let now = db
        .query_row("SELECT MAX(created_at) FROM workflow_runs", [], |r| {
            r.get::<_, f64>(0)
        })
        .unwrap();
    db.execute(
        "INSERT INTO work_nodes(task_id,parent_id,root_id,depth,options) VALUES (?,NULL,?,0,?)",
        params![
            task,
            task,
            json!({"delegationEnforcement":"strict","allowDelegation":false}).to_string()
        ],
    )
    .unwrap();
    let r = executor_call(
        &mut sb,
        task,
        "question.ask",
        json!({"text":"Strict?","answerType":"text","blocks":"nothing"}),
    );
    assert!(r.get("error").is_some(), "{r}");
    let credential =
        pacer_lifecycle::work_grants::issue_enforcement_token(&db, task, 1, now).unwrap();
    sb.set_env("PACER_ENFORCEMENT_TOKEN", &credential);
    let r = executor_call(
        &mut sb,
        task,
        "question.ask",
        json!({"text":"Strict?","answerType":"text","blocks":"nothing"}),
    );
    assert!(r.get("error").is_none(), "{r}");
    let r = executor_call(
        &mut sb,
        "t-20261214-000005-aabb",
        "question.ask",
        json!({"text":"Wrong task?","answerType":"text","blocks":"nothing"}),
    );
    assert!(r.get("error").is_some(), "{r}");
    db.execute("UPDATE enforcement_tokens SET revoked=1", [])
        .unwrap();
    let r = executor_call(
        &mut sb,
        task,
        "question.ask",
        json!({"text":"Revoked?","answerType":"text","blocks":"nothing"}),
    );
    assert!(r.get("error").is_some(), "{r}");
}

#[test]
fn attention_has_exact_question_and_failure_actions_and_suppresses_the_asker_twin() {
    let mut sb = setup();
    let s = sb.serve();
    let own = run(&sb, &s, "must");
    let db = db(&sb);
    let grant = token(&db, &own);
    let task = "t-20261214-000006-aabb";
    asker(&sb, &own, task);
    let q = ask(&mut sb, &s, task, "step");
    let q = grant_ok(
        &sb,
        &s,
        &grant,
        "question.escalate",
        json!({"id":q["id"],"suggested":"a","reason":"person","expect_rev":1}),
    );
    let snapshot = ok(&sb, &s, "snapshot.get", json!({}));
    let items = snapshot["snapshot"]["attention"].as_array().unwrap();
    let matches: Vec<_> = items
        .iter()
        .filter(|i| i["id"] == format!("question:{}", q["id"].as_str().unwrap()))
        .collect();
    assert_eq!(matches.len(), 1);
    let item = matches[0];
    assert_eq!(item["severity"], "blocked");
    assert_eq!(item["title"], "Which?");
    assert_eq!(
        item["detail"],
        "questions-must. Asked by a step. Options: a / b."
    );
    assert_eq!(item["unblocks"], "run");
    assert_eq!(item["question"]["suggested"], "a");
    assert_eq!(
        item["actions"],
        json!([{"label":"a","op":"question.answer","params":{"id":q["id"],"expect_rev":q["rev"],"answer":"a"},"style":"primary"},{"label":"b","op":"question.answer","params":{"id":q["id"],"expect_rev":q["rev"],"answer":"b"}}])
    );
    assert!(
        !items
            .iter()
            .any(|i| i["kind"] == "question" && i["taskId"] == task)
    );
    let human = questions(&sb, &s, &own)
        .into_iter()
        .find(|q| q["askerKind"] == "human_step")
        .unwrap();
    let human_item = items
        .iter()
        .find(|i| i["id"] == format!("question:{}", human["id"].as_str().unwrap()))
        .unwrap();
    assert_eq!(
        human_item["actions"][0]["confirm"],
        "Answer \"Yes\" to: Continue?"
    );
    db.execute("UPDATE workflow_runs SET title='   ',orchestrator_state='blocked',reason='planner failed 3×',spent=json_set(spent,'$.attention_at_by_kind.orchestrator_failed',10),rev=rev+1 WHERE id=?",[&own]).unwrap();
    let snapshot = ok(&sb, &s, "snapshot.get", json!({}));
    let items = snapshot["snapshot"]["attention"].as_array().unwrap();
    let fail = items
        .iter()
        .find(|i| i["id"] == format!("orchestrator_failed:{own}"))
        .unwrap();
    let rev = ok(&sb, &s, "run.get", json!({"id":own}))["run"]["rev"].clone();
    assert_eq!(
        fail["actions"][0],
        json!({"label":"Retry now","op":"run.retry_orchestrator","params":{"id":own,"expect_rev":rev}})
    );
    assert_eq!(fail["actions"][1]["op"], "run.set_planner");
    assert_eq!(fail["actions"][2]["op"], "run.stop");
    assert_eq!(
        fail["actions"][2]["confirm"],
        "Stop run \"questions-must\"?"
    );
    assert_eq!(fail["raisedAt"], 10.0);
    assert_eq!(
        sb.http(
            &s,
            "run.retry_orchestrator",
            json!({"id":own,"expect_rev":rev.as_i64().unwrap()-1})
        )
        .status,
        409
    );
    db.execute("UPDATE workflow_runs SET reason='unresolved wake',spent=json_set(spent,'$.blocked_by','unresolved') WHERE id=?",[&own]).unwrap();
    let snapshot = ok(&sb, &s, "snapshot.get", json!({}));
    assert!(
        snapshot["snapshot"]["attention"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == format!("unresolved_wake:{own}"))
    );
}

// Insert a same-step orchestrator ask so this reaches the question operation's guard.
fn assert_blocking_answer_refused(
    sb: &Sandbox,
    s: &Service,
    grant: &str,
    run: &str,
    q: &Value,
    answer: &str,
) {
    let db = db(sb);
    db.execute("INSERT INTO workflow_questions(id,run_id,step_id,attempt,branch,asker_kind,text,answer_type,blocks,answerer,chain,status,rev,created_at) VALUES ('q_block',?,?,?,?,'orchestrator','Wait','text','step','person','[]','open',1,1)",params![run,q["stepId"].as_str().unwrap(),q["attempt"].as_i64().unwrap(),q["branch"].as_str()]).unwrap();
    let before = ok(sb, s, "question.get", json!({"id":q["id"]}));
    let state = || -> Vec<(String, String, Option<String>)> {
        db.prepare(
            "SELECT step_id,status,result FROM workflow_steps WHERE run_id=? ORDER BY step_id",
        )
        .unwrap()
        .query_map([run], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    };
    let steps = state();
    let tasks: i64 = db
        .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))
        .unwrap();
    let messages: i64 = db
        .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
        .unwrap_or(0);
    let r = sb.http_with_token(
        s,
        grant,
        "question.answer",
        json!({"id":q["id"],"expect_rev":q["rev"],"answer":answer}),
    );
    assert_eq!(r.status, 409, "{}", r.body);
    assert!(
        r.body.contains("step has an open blocking question"),
        "{}",
        r.body
    );
    assert_eq!(ok(sb, s, "question.get", json!({"id":q["id"]})), before);
    assert_eq!(state(), steps);
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        tasks
    );
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0),
        messages
    );
    db.execute("DELETE FROM workflow_questions WHERE id='q_block'", [])
        .unwrap();
}

#[test]
fn auto_human_question_cannot_advance_while_orchestrator_ask_blocks() {
    let sb = setup();
    let s = sb.serve();
    let own = run(&sb, &s, "auto");
    let db = db(&sb);
    let grant = token(&db, &own);
    let r = ok(&sb, &s, "run.get", json!({"id":own}));
    ok(
        &sb,
        &s,
        "run.set_auto",
        json!({"id":own,"expect_rev":r["run"]["rev"],"auto":true}),
    );
    let q = questions(&sb, &s, &own)[0].clone();
    assert_eq!(q["answerer"], "orchestrator");
    assert_blocking_answer_refused(&sb, &s, &grant, &own, &q, "yes");
}

#[test]
fn live_delivery_crash_retry_adopts_receipt_and_never_answers_the_next_request() {
    use pacer_acceptance::stubs::claude::{Act, Scenario};
    use std::fs;
    let mut sb = setup();
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join(".test-launch-real"), "").unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n").unwrap();
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    let scenario = sb.scratch("question-scenario").join("scenario.json");
    fs::write(
        &scenario,
        Scenario {
            turns: vec![vec![
                Act::tool(
                    "AskUserQuestion",
                    json!({"questions":[{"question":"First?"}]}),
                ),
                Act::tool(
                    "AskUserQuestion",
                    json!({"questions":[{"question":"Second?"}]}),
                ),
                Act::ok("done"),
            ]],
            ..Scenario::default()
        }
        .to_json()
        .to_string(),
    )
    .unwrap();
    sb.stub("claude-probe", pacer_acceptance::Recipe::Ok);
    sb.stub_script("claude", &format!("#!/bin/sh\ncase \"$*\" in\n *stream-json*) PACER_STUB_CLAUDE_SCENARIO='{}' exec '{}' \"$@\" ;;\n *) exec \"$(dirname \"$0\")/claude-probe\" \"$@\" ;;\nesac\n",scenario.display(),env!("CARGO_BIN_EXE_pacer-stub-claude")));
    let mut s = sb.serve();
    let own = run(&sb, &s, "must");
    let task = ok(
        &sb,
        &s,
        "task.delegate",
        json!({"goal":"answer fixture","repo":sb.repo(),"difficulty":"simple","force":true}),
    )["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let read = || {
        TaskStore::open(sb.pacer_home())
            .unwrap()
            .read(&task)
            .unwrap()
            .unwrap()
    };
    assert!(sb.wait_until(Duration::from_secs(60), || read()["question"].is_object()));
    let initial = read();
    let dir = std::path::PathBuf::from(initial["run"]["dir"].as_str().unwrap());
    db(&sb).execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at) VALUES (?,'worker',1,'',?,'running',1)",params![own,task]).unwrap();
    // Fixture conversion of the native twin into a structured ask. The native
    // request stays open in the journal; normal ask correctly refuses a second marker.
    TaskStore::open(sb.pacer_home())
        .unwrap()
        .update_current(&task, pacer_foundation::Ctx::from_env().now, |t| {
            t.as_object_mut().unwrap().remove("question");
            Ok(())
        })
        .unwrap();
    let q = ask(&mut sb, &s, &task, "step");
    fs::write(sb.pacer_home().join(".test-question-answer-crash"), "").unwrap();
    let r = sb.http(
        &s,
        "question.answer",
        json!({"id":q["id"],"answer":"a","expect_rev":q["rev"]}),
    );
    assert_eq!(r.status, 500, "{}", r.body);
    assert!(
        r.body.contains("crash after live answer delivery"),
        "{}",
        r.body
    );
    assert_eq!(ok(&sb, &s, "question.get", json!({"id":q["id"]})), q);
    let read = || {
        TaskStore::open(sb.pacer_home())
            .unwrap()
            .read(&task)
            .unwrap()
            .unwrap()
    };
    assert!(sb.wait_until(Duration::from_secs(20), || {
        read()["question"]["text"]
            .as_str()
            .is_some_and(|s| s.contains("Second?"))
    }));
    let next = read()["question"].clone();
    let mailboxes = || {
        fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("answer."))
            .map(|e| e.file_name())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let files = mailboxes();
    let reservation = read()["workflowQuestionDeliveries"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    let receipt = files
        .iter()
        .find(|name| name.to_string_lossy().ends_with(".result"))
        .unwrap();
    let receipt: Value = serde_json::from_slice(&fs::read(dir.join(receipt)).unwrap()).unwrap();
    assert_eq!(receipt["ok"], true);
    assert_eq!(receipt["request"], reservation["driverRequest"]);
    assert_eq!(receipt["text"], reservation["body"]);
    assert_eq!(receipt["deliveryId"], reservation["deliveryId"]);
    assert!(s.kill_hard(Duration::from_secs(10)).is_some());
    drop(s);
    let s = sb.serve();
    let answered = ok(
        &sb,
        &s,
        "question.answer",
        json!({"id":q["id"],"answer":"a","expect_rev":q["rev"]}),
    );
    assert_eq!(answered["status"], "answered");
    assert_eq!(read()["question"], next);
    assert_eq!(mailboxes(), files);
    ok(&sb, &s, "task.stop", json!({"id":task}));
}

/// N6b: a question's `link.canvas` is resolved when the question is raised and shown by the
/// question reads (TS `resolveQuestionLink`); a link that is no canvas project id fails the step
/// start naming the step, and the definition is validated like the TypeScript schema.
#[test]
fn a_question_link_names_its_canvas_and_a_bad_link_fails_the_step_start() {
    let sb = setup();
    let s = sb.serve();
    let def = |id: &str, link: Value| json!({"id":id,"version":1,"entry":"q","steps":{"q":{"type":"human","decision":"must","question":{"text":"Continue?","kind":"yes_no","link":link}},"done":{"type":"end"}},"edges":[["q","done"]]});
    let start = |d: &Value| -> Value {
        ok(&sb, &s, "workflow.add", json!({"source":d.to_string()}));
        ok(
            &sb,
            &s,
            "run.start",
            json!({"workflow":d["id"],"repo":sb.repo(),"brief":"link fixture"}),
        )
    };
    let linked = start(&def("question-link", json!({"canvas":"cnv_abcdefghij"})));
    let run = linked["id"].as_str().unwrap();
    let rows = questions(&sb, &s, run);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["link"], json!({"canvas":"cnv_abcdefghij"}));
    assert_eq!(
        db(&sb)
            .query_row(
                "SELECT link_canvas FROM workflow_questions WHERE run_id=?",
                [run],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "cnv_abcdefghij"
    );
    // No link key without a link.
    let plain = start(
        &json!({"id":"question-plain","version":1,"entry":"q","steps":{"q":{"type":"human","decision":"must","question":{"text":"Continue?","kind":"yes_no"}},"done":{"type":"end"}},"edges":[["q","done"]]}),
    );
    assert!(
        questions(&sb, &s, plain["id"].as_str().unwrap())[0]
            .get("link")
            .is_none()
    );
    // The definition is validated like TypeScript: strict keys, a bounded canvas template.
    for (name, link) in [
        ("extra", json!({"canvas":"cnv_abcdefghij","x":1})),
        ("empty", json!({"canvas":""})),
        ("long", json!({"canvas":"c".repeat(257)})),
    ] {
        let d = def(&format!("question-link-{name}"), link);
        let r = sb.http(&s, "workflow.add", json!({"source":d.to_string()}));
        assert_ne!(r.status, 200, "{name}: {}", r.body);
    }
    // A link that resolves to something that is no canvas project id fails the step start.
    let bad = start(&def("question-link-bad", json!({"canvas":"not-a-canvas"})));
    let run = ok(&sb, &s, "run.get", json!({"id":bad["id"]}));
    assert_eq!(run["run"]["status"], "failed", "{run}");
    assert_eq!(
        run["run"]["reason"],
        "entry start failed: step 'q': question.link.canvas resolves to \"not-a-canvas\", which is not a canvas project id (cnv_...)"
    );
}
