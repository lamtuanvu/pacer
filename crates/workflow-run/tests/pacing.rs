#![allow(clippy::unwrap_used, clippy::result_large_err)]
use pacer_foundation::{Ctx, api::Code};
use pacer_workflow_run::{db, pacing, turns, wakeups};
#[test]
fn modes_pause_by_priority_relax_and_preserve_person_pause_through_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        tmp.path().into(),
        tmp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let mut conn = db::open(&ctx).unwrap();
    for (id, priority) in [
        ("background", "background"),
        ("normal", "normal"),
        ("urgent", "urgent"),
    ] {
        conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,planner,priority) VALUES (?,'test',1,'repo','','','running','{}',1,1,1,'stub',?)",[id,priority]).unwrap();
    }
    pacing::apply(&mut conn, "strict", ctx.now).unwrap();
    assert_eq!(
        db::require_run(&conn, "background").unwrap().paused(),
        Some("pacing: strict")
    );
    assert_eq!(db::require_run(&conn, "normal").unwrap().paused(), None);
    pacing::apply(&mut conn, "emergency", ctx.now).unwrap();
    for id in ["background", "normal"] {
        assert_eq!(
            db::require_run(&conn, id).unwrap().paused(),
            Some("pacing: emergency")
        );
    }
    assert_eq!(db::require_run(&conn, "urgent").unwrap().paused(), None);
    conn.execute(
        "UPDATE workflow_runs SET parent_run_id='background' WHERE id='normal'",
        [],
    )
    .unwrap();
    let run = db::require_run(&conn, "background").unwrap();
    assert_eq!(
        pacing::person(
            &mut conn,
            "background",
            run.rev - 1,
            true,
            "emergency",
            ctx.now
        )
        .unwrap_err()
        .code,
        Code::Conflict
    );
    pacing::person(&mut conn, "background", run.rev, true, "emergency", ctx.now).unwrap();
    pacing::apply(&mut conn, "relaxed", ctx.now).unwrap();
    for id in ["background", "normal"] {
        assert_eq!(db::require_run(&conn, id).unwrap().paused(), Some("person"));
    }
    // Idempotent root still converges descendants with the original revision.
    pacing::person(&mut conn, "background", run.rev, true, "relaxed", ctx.now).unwrap();
    let run = db::require_run(&conn, "background").unwrap();
    pacing::person(&mut conn, "background", run.rev, false, "strict", ctx.now).unwrap();
    assert_eq!(
        db::require_run(&conn, "background").unwrap().paused(),
        Some("pacing: strict")
    );
    assert_eq!(db::require_run(&conn, "normal").unwrap().paused(), None);
    pacing::apply(&mut conn, "normal", ctx.now).unwrap();
    assert_eq!(db::require_run(&conn, "background").unwrap().paused(), None);
}
#[test]
fn wake_windows_and_person_bypass_match_ts_in_every_mode() {
    let w = wakeups::Wakeup {
        run_id: "root".into(),
        cause: "message".into(),
        reference: "x".into(),
        created_at: 1.0,
        turn_id: None,
        done_at: None,
        by_person: false,
    };
    for mode in ["relaxed", "normal", "strict", "emergency"] {
        for priority in ["urgent", "normal", "background"] {
            assert!(!pacing::wake_allows(
                30.0,
                mode,
                priority,
                std::slice::from_ref(&w),
                None
            ));
            let expected = mode != "emergency" || priority == "urgent";
            let expected = expected && !(mode == "strict" && priority == "normal");
            assert_eq!(
                pacing::wake_allows(31.0, mode, priority, std::slice::from_ref(&w), None),
                expected
            );
            assert!(!pacing::wake_allows(
                1000.0,
                mode,
                priority,
                std::slice::from_ref(&w),
                Some("person")
            ));
            let person = wakeups::Wakeup {
                by_person: true,
                ..w.clone()
            };
            assert!(pacing::wake_allows(
                1.0,
                mode,
                priority,
                &[person],
                Some("person")
            ));
        }
    }
    assert!(pacing::wake_allows(
        601.0,
        "strict",
        "normal",
        std::slice::from_ref(&w),
        None
    ));
}
#[test]
fn mode_hold_controls_actual_turn_gate() {
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = Ctx::with(
        tmp.path().into(),
        tmp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let mut conn = db::open(&ctx).unwrap();
    conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,planner) VALUES ('root','test',1,'repo','','','running','{}',1,1,1,'stub')",[]).unwrap();
    std::fs::write(
        ctx.pacer_home.join("state/mode-hold.json"),
        r#"{"mode":"strict","until":2000}"#,
    )
    .unwrap();
    wakeups::enqueue(&conn, "root", "message", "x", false, 1.0).unwrap();
    assert!(turns::start(&ctx, &mut conn, "root").unwrap().is_none());
    ctx.now = 601.0;
    assert!(turns::start(&ctx, &mut conn, "root").unwrap().is_some());
}

struct NoAgents;
impl pacer_workflow_run::StepTasks for NoAgents {
    fn delegate(
        &self,
        _: &Ctx,
        _: pacer_workflow_run::StepDelegation,
    ) -> Result<serde_json::Value, pacer_foundation::api::CoreError> {
        panic!("human fixture must never delegate")
    }
    fn stop(&self, _: &Ctx, _: &str) -> Result<(), pacer_foundation::api::CoreError> {
        Ok(())
    }
    fn new_task_id(&self, _: &Ctx) -> String {
        "unused".into()
    }
}
#[test]
fn paused_entry_and_completed_boundary_continue_after_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        tmp.path().into(),
        tmp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let mut conn = db::open(&ctx).unwrap();
    let def = serde_json::json!({"id":"test","version":1,"entry":"ask","steps":{"ask":{"type":"human","decision":"must","question":{"text":"Continue?","kind":"yes_no"}},"done":{"type":"end"}},"edges":[{"from":"ask","to":"done"}]});
    conn.execute(
        "INSERT INTO workflow_defs(id,version,source,def,added_at) VALUES ('test',1,'',?,1)",
        [def.to_string()],
    )
    .unwrap();
    conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,paused_reason) VALUES ('root','test',1,'repo','','','running','{}',1,1,1,'person')",[]).unwrap();
    pacer_workflow_run::tick::tick(&ctx, &NoAgents).unwrap();
    assert!(db::steps_of_run(&conn, "root").unwrap().is_empty());
    pacing::person(&mut conn, "root", 1, false, "normal", ctx.now).unwrap();
    pacer_workflow_run::tick::tick(&ctx, &NoAgents).unwrap();
    assert_eq!(db::steps_of_run(&conn, "root").unwrap().len(), 1);
    let run = db::require_run(&conn, "root").unwrap();
    let run = pacing::person(&mut conn, "root", run.rev, true, "normal", ctx.now).unwrap();
    pacer_workflow_run::service::answer(&ctx, &NoAgents, "root", "ask", "yes", None, run.rev)
        .unwrap();
    assert!(!db::require_run(&conn, "root").unwrap().is_terminal());
    let run = db::require_run(&conn, "root").unwrap();
    pacing::person(&mut conn, "root", run.rev, false, "normal", ctx.now).unwrap();
    pacer_workflow_run::tick::tick(&ctx, &NoAgents).unwrap();
    assert_eq!(db::require_run(&conn, "root").unwrap().status, "done");
}

#[test]
fn restart_applies_new_mode_before_starting_a_missing_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        tmp.path().into(),
        tmp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let conn = db::open(&ctx).unwrap();
    let def = serde_json::json!({"id":"test","version":1,"entry":"ask","steps":{"ask":{"type":"human","decision":"must","question":{"text":"Continue?","kind":"yes_no"}}},"edges":[]});
    conn.execute(
        "INSERT INTO workflow_defs(id,version,source,def,added_at) VALUES ('test',1,'',?,1)",
        [def.to_string()],
    )
    .unwrap();
    conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,priority) VALUES ('root','test',1,'repo','','','running','{}',1,1,1,'background')",[]).unwrap();
    std::fs::write(
        ctx.pacer_home.join("state/mode-hold.json"),
        r#"{"mode":"strict","until":1000}"#,
    )
    .unwrap();
    pacer_workflow_run::tick::startup(&ctx, &NoAgents).unwrap();
    assert_eq!(
        db::require_run(&conn, "root").unwrap().paused(),
        Some("pacing: strict")
    );
    assert!(db::steps_of_run(&conn, "root").unwrap().is_empty());
}

fn descendant_failure_case(pause: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        tmp.path().into(),
        tmp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let mut conn = db::open(&ctx).unwrap();
    for (id, parent) in [
        ("root", None),
        ("bad", Some("root")),
        ("sibling", Some("root")),
    ] {
        conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,parent_run_id,priority,paused_reason) VALUES (?,'test',1,'repo','','','running','{}',1,1,1,?,'background',?)",
            rusqlite::params![id, parent, if pause { None } else { Some("person") }]).unwrap();
    }
    conn.execute_batch("CREATE TRIGGER reject_child BEFORE UPDATE OF paused_reason ON workflow_runs WHEN OLD.id='bad' BEGIN SELECT RAISE(ABORT, 'injected child failure'); END;").unwrap();
    let error = pacing::person(&mut conn, "root", 1, pause, "strict", ctx.now).unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    let action = if pause { "pause" } else { "resume" };
    assert_eq!(
        error.message,
        format!(
            "{action} incomplete (partial application) for 1 child run(s): conflict: could not update child run bad: injected child failure"
        )
    );
    // Reopen the database: these writes must be committed even though the call failed.
    let observer = db::open(&ctx).unwrap();
    let expected = if pause { "person" } else { "pacing: strict" };
    for id in ["root", "sibling"] {
        assert_eq!(
            db::require_run(&observer, id).unwrap().paused(),
            Some(expected)
        );
    }
    assert_eq!(
        db::require_run(&observer, "bad").unwrap().paused(),
        if pause { None } else { Some("person") }
    );
    let root_rev = db::require_run(&observer, "root").unwrap().rev;
    let sibling_rev = db::require_run(&observer, "sibling").unwrap().rev;
    conn.execute_batch("DROP TRIGGER reject_child;").unwrap();
    // Original root revision is intentionally stale: convergence skips its write.
    pacing::person(&mut conn, "root", 1, pause, "strict", ctx.now).unwrap();
    for id in ["root", "bad", "sibling"] {
        assert_eq!(
            db::require_run(&observer, id).unwrap().paused(),
            Some(expected)
        );
    }
    assert_eq!(db::require_run(&observer, "root").unwrap().rev, root_rev);
    assert_eq!(
        db::require_run(&observer, "sibling").unwrap().rev,
        sibling_rev
    );
    let bad_rev = db::require_run(&observer, "bad").unwrap().rev;
    pacing::person(&mut conn, "root", 1, pause, "strict", ctx.now).unwrap();
    assert_eq!(db::require_run(&observer, "bad").unwrap().rev, bad_rev);
}

#[test]
fn descendant_pause_failure_commits_partial_tree_and_retry_converges() {
    descendant_failure_case(true);
}

#[test]
fn descendant_resume_failure_commits_partial_tree_and_retry_converges() {
    descendant_failure_case(false);
}

#[test]
fn descendant_revision_conflicts_retry_three_times_for_pause_and_resume() {
    for pause in [true, false] {
        for conflicts in [2, 3] {
            let tmp = tempfile::tempdir().unwrap();
            let ctx = Ctx::with(
                tmp.path().into(),
                tmp.path().join("pacer"),
                Default::default(),
                100.0,
            );
            let mut conn = db::open(&ctx).unwrap();
            for (id, parent) in [
                ("root", None),
                ("bad", Some("root")),
                ("sibling", Some("root")),
            ] {
                conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,parent_run_id,paused_reason) VALUES (?,'test',1,'repo','','','running','{}',1,1,1,?,?)",
                    rusqlite::params![id, parent, if pause { None } else { Some("person") }]).unwrap();
            }
            // RAISE(IGNORE) makes the revision-checked update affect zero rows.
            // The counter survives each ignored statement and proves the retry bound.
            conn.execute_batch(&format!(
                "CREATE TABLE tries(n INTEGER); INSERT INTO tries VALUES (0);
                CREATE TRIGGER race_child BEFORE UPDATE OF paused_reason ON workflow_runs
                WHEN OLD.id='bad' BEGIN
                    UPDATE tries SET n=n+1;
                    SELECT CASE WHEN (SELECT n FROM tries)<={conflicts} THEN RAISE(IGNORE) END;
                END;"
            ))
            .unwrap();
            let result = pacing::person(&mut conn, "root", 1, pause, "normal", ctx.now);
            assert_eq!(
                conn.query_row("SELECT n FROM tries", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                3
            );
            if conflicts == 3 {
                let error = result.unwrap_err();
                assert_eq!(error.code, Code::Conflict);
                let action = if pause { "pause" } else { "resume" };
                assert_eq!(
                    error.message,
                    format!(
                        "{action} incomplete (partial application) for 1 child run(s): conflict: could not update child run bad: conflict: run bad changed since rev 1"
                    )
                );
                assert_eq!(
                    db::require_run(&conn, "bad").unwrap().paused(),
                    if pause { None } else { Some("person") }
                );
                pacing::person(&mut conn, "root", 1, pause, "normal", ctx.now).unwrap();
            } else {
                result.unwrap();
            }
            for id in ["root", "bad", "sibling"] {
                assert_eq!(
                    db::require_run(&conn, id).unwrap().paused(),
                    if pause { Some("person") } else { None }
                );
                assert_eq!(db::require_run(&conn, id).unwrap().rev, 2);
            }
        }
    }
}
