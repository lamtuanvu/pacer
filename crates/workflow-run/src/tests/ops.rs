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
