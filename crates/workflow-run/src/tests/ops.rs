use super::absolute_repo;

#[tokio::test]
async fn choose_refuses_other_tree_revoked_and_work_grants_at_op() {
    use crate::engine::tests::{Fx, run_id};
    use pacer_foundation::api::Code;
    use serde_json::json;
    let fx = Fx::new();
    fx.add("id: pick\nversion: 1\nsteps:\n  choose:\n    type: choose_workflow\n    from: [pick]\n  done:\n    type: end\nedges:\n  - [choose, done]\n");
    let target = run_id(&fx.start("pick").unwrap());
    let other = run_id(&fx.start("pick").unwrap());
    pacer_lifecycle::AdmissionState::open(&fx.ctx.pacer_home).unwrap();
    let token = format!("prg_{}", "aa".repeat(32));
    let hash = pacer_lifecycle::work_grants::token_hash(&token);
    let conn = fx.conn();
    conn.execute("INSERT INTO work_grants(hash, task_id, attempt, expires, revoked, kind, conversation_id) VALUES (?, 'turn', 0, 2000, 0, 'run', ?)", rusqlite::params![hash, other]).unwrap();
    let params = json!({"id": target, "step": "choose", "workflow": "pick", "reason": "r"});
    let mut ctx = fx.ctx.clone();
    ctx.env.insert("PACER_RUN_GRANT".into(), token.clone());
    assert_eq!(
        super::choose(&ctx, params.clone()).await.unwrap_err().code,
        Code::NotAllowed
    );
    conn.execute(
        "UPDATE work_grants SET conversation_id = ?, revoked = 1 WHERE hash = ?",
        rusqlite::params![target, hash],
    )
    .unwrap();
    assert_eq!(
        super::choose(&ctx, params.clone()).await.unwrap_err().code,
        Code::NotAllowed
    );
    let work = format!("pwg_{}", "bb".repeat(32));
    let work_hash = pacer_lifecycle::work_grants::token_hash(&work);
    conn.execute("INSERT INTO work_grants(hash, task_id, attempt, expires, revoked, kind, conversation_id) VALUES (?, 'turn', 0, 2000, 0, 'work', '')", [&work_hash]).unwrap();
    ctx.env.insert("PACER_RUN_GRANT".into(), work);
    assert_eq!(
        super::choose(&ctx, params).await.unwrap_err().code,
        Code::NotAllowed
    );
}

#[test]
fn a_relative_repo_is_resolved_against_the_caller_s_directory() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(cwd.join("checkout/sub")).unwrap();
    let own = cwd.join("checkout").to_string_lossy().into_owned();
    assert_eq!(absolute_repo(".", &cwd.join("checkout")), own);
    assert_eq!(absolute_repo("checkout", &cwd), own);
    assert_eq!(absolute_repo("checkout/sub/..", &cwd), own);
    assert_eq!(absolute_repo(&own, &cwd.join("elsewhere")), own);
    // Not a directory from here: a project key, kept as given.
    assert_eq!(absolute_repo("acme/widgets", &cwd), "acme/widgets");
}

#[test]
fn the_stdio_door_resolves_a_relative_repo_and_the_service_refuses_it() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(cwd.join("checkout")).unwrap();
    let own = cwd.join("checkout").to_string_lossy().into_owned();
    // The stdio door: the caller's directory.
    assert_eq!(
        super::start_repo(".", &cwd.join("checkout"), false).unwrap(),
        own
    );
    assert_eq!(super::start_repo("checkout", &cwd, false).unwrap(), own);
    // The service (HTTP door): no caller directory.
    for relative in [".", "./checkout", "../x", "checkout"] {
        let e = super::start_repo(relative, &cwd, true).unwrap_err();
        assert_eq!(e.code, pacer_foundation::api::Code::InvalidInput);
        assert!(e.message.contains("is a relative path"), "{}", e.message);
    }
    assert_eq!(super::start_repo(&own, &cwd, true).unwrap(), own);
    assert_eq!(
        super::start_repo("acme/widgets", &cwd, true).unwrap(),
        "acme/widgets"
    );
}

#[test]
fn question_ask_rejects_changed_attempt_and_branch_at_the_operation_itself() {
    use crate::{
        engine::tests::{Fx, run_id},
        orchestration_ports::Owner,
    };
    use pacer_foundation::api::Code;
    use pacer_store::{TaskStore, Transition};
    use pacer_workflow_orchestration::questions;
    use serde_json::json;
    let fx = Fx::new();
    fx.add("id: worker\nversion: 1\nsteps:\n  a:\n    type: agent\n    kind: research\n    prompt: work\n  done:\n    type: end\nedges:\n  - [a, done]\n");
    let run = run_id(&fx.start("worker").unwrap());
    let task = fx.step(&run, "a").task_id.unwrap();
    let mut store = TaskStore::open(&fx.ctx.pacer_home).unwrap();
    let rev = fx.task(&task)["rev"].as_i64().unwrap();
    store
        .transition(&task, rev, fx.ctx.now, Transition::Reserve, |t| {
            t["state"] = json!("running")
        })
        .unwrap();
    let before = fx.task(&task);
    let calls = fx.tasks.calls();
    let mut ctx = fx.ctx.clone();
    ctx.env.insert("PACER_ROLE".into(), "executor".into());
    ctx.env.insert("PACER_TASK_ID".into(), task.clone());
    for extra in [json!({"attempt":2}), json!({"branch":"other"})] {
        let mut p = json!({"runId":run,"text":"Wrong target?","answerType":"text","blocks":"step"});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let e = questions::handle::<Owner>(&ctx, &fx.tasks, "question.ask", &p).unwrap_err();
        assert_eq!(e.code, Code::NotAllowed);
        assert_eq!(
            e.message,
            "Structured questions may only target the calling step"
        );
        assert_eq!(fx.task(&task), before);
        assert_eq!(fx.step(&run, "a").status, "running");
        assert_eq!(fx.run(&run).status, "running");
        assert_eq!(fx.tasks.calls(), calls);
        assert!(
            questions::list(&fx.conn(), Some(&run), None)
                .unwrap()
                .is_empty()
        );
    }
}

mod callers {
    use crate::engine::tests::{Fx, run_id};
    use pacer_foundation::{
        Ctx,
        api::{Code, CoreError},
    };
    use serde_json::{Value, json};

    const WORKER: &str = "id: worker\nversion: 1\nsteps:\n  a:\n    type: agent\n    kind: research\n    prompt: work\n  done:\n    type: end\nedges:\n  - [a, done]\n";
    const ADDED: &str = "id: added\nversion: 1\nentry: a\nsteps:\n  a:\n    type: end\nedges: []\n";

    fn with(ctx: &Ctx, env: &[(&str, &str)]) -> Ctx {
        let mut ctx = ctx.clone();
        for (name, value) in env {
            ctx.env.insert((*name).into(), (*value).into());
        }
        ctx
    }

    async fn call(ctx: &Ctx, op: &str) -> Result<Value, CoreError> {
        let params = if op == "workflow.list" {
            json!({})
        } else {
            json!({"source": ADDED})
        };
        let op = super::super::DEFINITION_OPS
            .iter()
            .find(|o| o.name == op)
            .unwrap();
        (op.call)(ctx, params).await
    }

    fn stored(fx: &Fx) -> i64 {
        fx.conn()
            .query_row(
                "SELECT count(*) FROM workflow_defs WHERE id = 'added'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// A running step task of a live run, the task, and a live work grant for it.
    fn participant(fx: &Fx) -> (String, String) {
        fx.add(WORKER);
        let run = run_id(&fx.start("worker").unwrap());
        let task = fx.step(&run, "a").task_id.unwrap();
        pacer_lifecycle::AdmissionState::open(&fx.ctx.pacer_home).unwrap();
        let mut store = pacer_store::TaskStore::open(&fx.ctx.pacer_home).unwrap();
        let rev = fx.task(&task)["rev"].as_i64().unwrap();
        store
            .transition(
                &task,
                rev,
                fx.ctx.now,
                pacer_store::Transition::Reserve,
                |t| t["state"] = json!("running"),
            )
            .unwrap();
        fx.conn()
            .execute(
                "INSERT OR REPLACE INTO work_nodes(task_id,parent_id,root_id,depth,options,dependencies) VALUES(?1,NULL,?1,0,?2,'[]')",
                rusqlite::params![task, json!({"allowDelegation": true}).to_string()],
            )
            .unwrap();
        let attempt = fx.task(&task)["attempts"].as_array().map_or(0, Vec::len) as i64 + 1;
        let token = pacer_lifecycle::work_grants::issue_work_grant(
            store.connection().unwrap(),
            &task,
            attempt,
            fx.ctx.now,
        )
        .unwrap();
        (task, token)
    }

    #[tokio::test]
    async fn the_definition_reads_answer_a_person_and_a_run_participant() {
        let fx = Fx::new();
        let (task, grant) = participant(&fx);
        for env in [
            vec![],
            vec![("PACER_TASK_ID", "t-20261211-000000-ffff")],
            vec![("PACER_ROLE", "executor"), ("PACER_TASK_ID", task.as_str())],
            // The grant names its task: no ambient id is needed (`callerRunParticipant`).
            vec![
                ("PACER_ROLE", "executor"),
                ("PACER_WORK_GRANT", grant.as_str()),
            ],
        ] {
            let ctx = with(&fx.ctx, &env);
            for op in ["workflow.list", "workflow.validate"] {
                call(&ctx, op)
                    .await
                    .unwrap_or_else(|e| panic!("{op} {env:?}: {e:?}"));
            }
        }
    }

    #[tokio::test]
    async fn the_definition_reads_refuse_every_other_caller() {
        let fx = Fx::new();
        let (task, grant) = participant(&fx);
        let dead = format!("prg_{}", "aa".repeat(32));
        let unknown = format!("pwg_{}", "aa".repeat(32));
        for env in [
            vec![("PACER_ROLE", "executor")],
            vec![
                ("PACER_ROLE", "executor"),
                ("PACER_TASK_ID", "t-20261211-000000-ffff"),
            ],
            vec![("PACER_ROLE", "orchestrator")],
            vec![("PACER_RUN_GRANT", dead.as_str())],
            // A dead credential never falls back to the ambient task.
            vec![
                ("PACER_WORK_GRANT", unknown.as_str()),
                ("PACER_TASK_ID", task.as_str()),
            ],
            // Nor does a live one that names another task.
            vec![
                ("PACER_WORK_GRANT", grant.as_str()),
                ("PACER_TASK_ID", "t-20261211-000000-ffff"),
            ],
            vec![("PACER_ENFORCEMENT_TOKEN", "pet_x")],
            vec![("PACER_ASSISTANT_GRANT", "pag_x")],
        ] {
            let ctx = with(&fx.ctx, &env);
            for op in ["workflow.list", "workflow.validate"] {
                let refused = call(&ctx, op).await;
                assert_eq!(
                    refused.map_err(|e| e.code).err(),
                    Some(Code::NotAllowed),
                    "{op} {env:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn only_the_person_adds_a_definition() {
        let fx = Fx::new();
        let (task, grant) = participant(&fx);
        for env in [
            vec![("PACER_ROLE", "executor"), ("PACER_TASK_ID", task.as_str())],
            vec![("PACER_ROLE", "orchestrator")],
            vec![("PACER_RUN_GRANT", "prg_x")],
            vec![("PACER_WORK_GRANT", grant.as_str())],
            vec![("PACER_ENFORCEMENT_TOKEN", "pet_x")],
            vec![("PACER_ASSISTANT_GRANT", "pag_x")],
        ] {
            let refused = call(&with(&fx.ctx, &env), "workflow.add").await;
            assert_eq!(
                refused.map_err(|e| e.code).err(),
                Some(Code::NotAllowed),
                "{env:?}"
            );
            assert_eq!(stored(&fx), 0, "{env:?}");
        }
        call(&fx.ctx, "workflow.add").await.unwrap();
        assert_eq!(stored(&fx), 1);
    }

    #[test]
    fn a_run_belongs_to_the_caller_that_started_it() {
        let auth = pacer_messaging_ops::msg_ops::CALLER_AUTH_ENV;
        let fx = Fx::new();
        for (env, terminal, want) in [
            (vec![], false, "external:local"),
            (vec![], true, "human"),
            (vec![("AI_AGENT", "1")], true, "external:local"),
            (vec![("CURSOR_AGENT", "1")], true, "external:local"),
            (vec![("OPENCODE", "1")], true, "external:local"),
            (vec![(auth, "app")], false, "human"),
            (vec![(auth, "session")], false, "human"),
            (vec![("CLAUDECODE", "1")], true, "external:claude-code"),
            (
                vec![("PACER_PLANNER_SESSION", "codex:abc")],
                false,
                "external:codex:abc",
            ),
            (
                vec![("PACER_ROLE", "executor"), ("PACER_TASK_ID", "t-1")],
                true,
                "unknown:task:t-1",
            ),
        ] {
            let ctx = with(&fx.ctx, &env);
            assert_eq!(
                super::super::origin(&ctx, terminal).unwrap(),
                want,
                "{env:?}"
            );
        }
    }

    #[tokio::test]
    async fn no_agent_credential_or_role_starts_a_run() {
        let fx = Fx::new();
        let (task, grant) = participant(&fx);
        let before = crate::db::list_runs(&fx.conn(), None).unwrap().len();
        for env in [
            vec![("PACER_ROLE", "executor"), ("PACER_TASK_ID", task.as_str())],
            vec![("PACER_ROLE", "orchestrator")],
            vec![("PACER_RUN_GRANT", "prg_x")],
            vec![("PACER_WORK_GRANT", grant.as_str())],
            vec![("PACER_ENFORCEMENT_TOKEN", "pet_x")],
            vec![("PACER_ASSISTANT_GRANT", "pag_x")],
        ] {
            let refused = super::super::start(
                &with(&fx.ctx, &env),
                json!({"workflow": "worker", "repo": "/repo", "brief": "b"}),
            )
            .await;
            assert_eq!(
                refused.map_err(|e| e.code).err(),
                Some(Code::NotAllowed),
                "{env:?}"
            );
        }
        let after = crate::db::list_runs(&fx.conn(), None).unwrap().len();
        assert_eq!(after, before);
    }
}
