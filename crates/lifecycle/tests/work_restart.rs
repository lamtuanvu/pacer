//! `restart_work`: the eligibility rules of `dispatch.retry` and `dispatch.answer`.
#![allow(clippy::unwrap_used, clippy::result_large_err)]
use pacer_foundation::api::Code;
use pacer_lifecycle::AdmissionState;
use pacer_lifecycle::work_restart::{
    Restart, RestartRequest, restart_work, task_answer_continues, task_answer_params,
    task_retry_params,
};
use serde_json::{Value, json};

const ID: &str = "t-20261211-000000-aaaa";

fn seed(options: Value, edit: impl FnOnce(&mut Value)) -> (tempfile::TempDir, AdmissionState) {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AdmissionState::open(dir.path()).unwrap();
    let mut task = json!({
        "id": ID, "rev": 1, "brief": {"goal": "g", "repo": "/repo"}, "state": "queued",
        "createdAt": 1.0, "attempts": [], "timeoutS": 60, "requestedExecutor": null,
    });
    task["attempts"] = json!([{"executor": "codex", "startedAt": 1.0, "endedAt": 2.0}]);
    state.create(&task, Some(&options), None, 1.0).unwrap();
    state
        .tasks
        .update_current(ID, 2.0, |t| {
            t["state"] = json!("running");
            Ok(())
        })
        .unwrap();
    state
        .tasks
        .update_current(ID, 3.0, |t| {
            t["state"] = json!("failed");
            edit(t);
            Ok(())
        })
        .unwrap();
    (dir, state)
}

fn retry(
    state: &mut AdmissionState,
    id: &str,
    rev: i64,
    input: &Value,
) -> Result<Value, pacer_foundation::api::CoreError> {
    restart_work(
        &mut state.tasks,
        ID,
        &Restart::Retry { feedback: None },
        &RestartRequest {
            request_id: id,
            expect_rev: rev,
            grant: None,
            input,
            now: 10.0,
            executor_usable: &|_| true,
        },
        &|_| false,
    )
}

fn rev(state: &mut AdmissionState) -> i64 {
    state.read(ID).unwrap().unwrap()["rev"].as_i64().unwrap()
}

#[test]
fn failed_work_requeues_as_a_waiting_retry() {
    // It failed on a fallback; the retry is a run of its own, so nothing counts as tried.
    let (_d, mut state) = seed(json!({"delegationEnforcement": "strict"}), |t| {
        t["fallbackPending"] = json!(true);
    });
    let r = rev(&mut state);
    let task = retry(&mut state, "r1", r, &json!({"id": ID})).unwrap();
    assert_eq!(task["state"], "queued");
    assert!(task.get("fallbackPending").is_none());
    assert_eq!(task["queue"]["reason"], "waiting_retry");
}

#[test]
fn a_request_id_is_validated_and_a_stale_revision_conflicts() {
    let (_d, mut state) = seed(json!({"delegationEnforcement": "strict"}), |_| {});
    let r = rev(&mut state);
    assert_eq!(
        retry(&mut state, "bad id!", r, &json!({}))
            .unwrap_err()
            .code,
        Code::InvalidInput
    );
    assert_eq!(
        retry(&mut state, "r1", r - 1, &json!({})).unwrap_err().code,
        Code::Conflict
    );
}

#[test]
fn the_attempt_limit_and_accepted_work_are_refused() {
    let (_d, mut state) = seed(
        json!({"delegationEnforcement": "strict", "maxAttempts": 1}),
        |_| {},
    );
    let r = rev(&mut state);
    let error = retry(&mut state, "r1", r, &json!({})).unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (Code::NotAllowed, "Managed work attempt limit reached")
    );
    let (_d, mut state) = seed(json!({"delegationEnforcement": "strict"}), |t| {
        t["state"] = json!("done");
        t["review"] = json!({"accepted": true});
    });
    let r = rev(&mut state);
    assert_eq!(
        retry(&mut state, "r1", r, &json!({})).unwrap_err().code,
        Code::Conflict
    );
}

#[test]
fn an_answer_needs_an_unanswered_question() {
    let (_d, mut state) = seed(json!({"delegationEnforcement": "strict"}), |t| {
        t["state"] = json!("needs_input");
        t["question"] = json!({"text": "which file?"});
    });
    let r = rev(&mut state);
    let answered = restart_work(
        &mut state.tasks,
        ID,
        &Restart::Answer {
            text: "the readme".into(),
        },
        &RestartRequest {
            request_id: "a1",
            expect_rev: r,
            grant: None,
            input: &json!({}),
            now: 10.0,
            executor_usable: &|_| true,
        },
        &|_| false,
    )
    .unwrap();
    assert_eq!(answered["brief"]["qa"][0]["a"], "the readme");
    let r = rev(&mut state);
    let (_d, mut plain) = seed(json!({"delegationEnforcement": "strict"}), |_| {});
    let pr = rev(&mut plain);
    let error = restart_work(
        &mut plain.tasks,
        ID,
        &Restart::Answer { text: "x".into() },
        &RestartRequest {
            request_id: "a1",
            expect_rev: pr,
            grant: None,
            input: &json!({}),
            now: 10.0,
            executor_usable: &|_| true,
        },
        &|_| false,
    )
    .unwrap_err();
    assert_eq!(error.message, "Work is not waiting for an answer");
    let _ = r;
}

fn restart(
    state: &mut AdmissionState,
    restart: &Restart,
    rev: i64,
) -> Result<Value, pacer_foundation::api::CoreError> {
    restart_with(state, restart, rev, &|_| true)
}

fn restart_with(
    state: &mut AdmissionState,
    restart: &Restart,
    rev: i64,
    usable: &dyn Fn(&str) -> bool,
) -> Result<Value, pacer_foundation::api::CoreError> {
    restart_work(
        &mut state.tasks,
        ID,
        restart,
        &RestartRequest {
            request_id: "r1",
            expect_rev: rev,
            grant: None,
            input: &json!({"id": ID}),
            now: 10.0,
            executor_usable: usable,
        },
        &|_| false,
    )
}

#[test]
fn a_retry_with_feedback_resumes_the_recorded_harness_session_on_its_executor() {
    let (_d, mut state) = seed(json!({}), |t| {
        t["harnessSession"] = json!("sess-1");
        t["result"] = json!({"status": "failed", "executor": "codex"});
    });
    let r = rev(&mut state);
    let task = restart(
        &mut state,
        &Restart::Retry {
            feedback: Some(" tighten it ".into()),
        },
        r,
    )
    .unwrap();
    assert_eq!(task["state"], "queued");
    assert_eq!(task["queue"]["detail"], "Restart requested");
    assert_eq!(task["harnessResume"], "sess-1");
    assert_eq!(task["resumeTurn"]["text"], "Review feedback: tighten it");
    assert_eq!(task["resumeTurn"]["kind"], "feedback");
    assert_eq!(task["requestedExecutor"], "codex");
}

#[test]
fn a_retry_with_nothing_to_say_or_no_session_starts_afresh() {
    let (_d, mut state) = seed(json!({}), |t| {
        t["harnessSession"] = json!("sess-1");
    });
    let r = rev(&mut state);
    let task = restart(&mut state, &Restart::Retry { feedback: None }, r).unwrap();
    assert!(task["harnessResume"].is_null() && task["resumeTurn"].is_null());
    let (_d, mut state) = seed(json!({}), |_| {});
    let r = rev(&mut state);
    let task = restart(
        &mut state,
        &Restart::Retry {
            feedback: Some("again".into()),
        },
        r,
    )
    .unwrap();
    assert!(task["harnessResume"].is_null() && task["resumeTurn"].is_null());
}

#[test]
fn a_resume_is_dropped_and_the_work_routes_anew_while_its_executor_cannot_take_work() {
    let (_d, mut state) = seed(json!({}), |t| {
        t["harnessSession"] = json!("sess-1");
        t["result"] = json!({"status": "failed", "executor": "codex"});
    });
    let r = rev(&mut state);
    let task = restart_with(
        &mut state,
        &Restart::Retry {
            feedback: Some("again".into()),
        },
        r,
        &|executor| executor != "codex",
    )
    .unwrap();
    assert_eq!(task["state"], "queued");
    assert!(task["harnessResume"].is_null() && task["resumeTurn"].is_null());
    assert!(task["restartResume"].is_null());
    assert!(task["requestedExecutor"].is_null());
    assert_eq!(task["brief"]["feedback"], "again");
}

#[test]
fn a_resume_marks_the_restart_so_a_refusal_can_fall_back_once() {
    let (_d, mut state) = seed(json!({}), |t| {
        t["harnessSession"] = json!("sess-1");
        t["result"] = json!({"status": "failed", "executor": "codex"});
    });
    let r = rev(&mut state);
    let task = restart(
        &mut state,
        &Restart::Retry {
            feedback: Some("again".into()),
        },
        r,
    )
    .unwrap();
    assert_eq!(task["restartResume"], true);
}

#[test]
fn task_retry_restarts_only_a_root_a_person_started() {
    let task = |origin: &str| json!({"id": ID, "rev": 7, "origin": origin});
    let root = json!({"parentId": null});
    let params = |task: &Value, work: &Value, rev, executor| {
        task_retry_params(task, work, rev, executor, "refused")
    };
    assert_eq!(
        params(&task("human"), &root, None, None).unwrap(),
        json!({"id": ID, "expect_rev": 7, "requestId": format!("retry-{ID}-7")})
    );
    // The caller's revision names the request, so a repeated click is one retry.
    assert_eq!(
        params(&task("human"), &root, Some(5), None).unwrap()["requestId"],
        format!("retry-{ID}-5")
    );
    for (task, work) in [
        (task("external:local"), root.clone()),
        (task("agent"), root.clone()),
        (json!({"id": ID, "rev": 7}), root.clone()),
        (task("human"), json!({"parentId": "t-20261211-000000-bbbb"})),
    ] {
        let error = params(&task, &work, None, None).unwrap_err();
        assert_eq!(
            (error.code, error.message.as_str()),
            (Code::NotAllowed, "refused"),
            "{task} {work}"
        );
    }
    let error = params(&task("human"), &root, None, Some("codex")).unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            Code::InvalidInput,
            "Executor overrides are not yet supported for managed retry"
        )
    );
}

#[test]
fn task_answer_continues_a_session_or_names_dispatch_answer() {
    let task = json!({"id": ID, "rev": 7, "state": "needs_input", "harnessSession": "s-1",
        "requestedExecutor": "codex", "question": {"text": "which?"}});
    let with = |key: &str, value: Value| {
        let mut task = task.clone();
        task[key] = value;
        task
    };
    assert!(task_answer_continues(&task, false).is_ok());
    let none = with("harnessSession", Value::Null);
    assert!(
        task_answer_continues(&none, true).is_ok(),
        "a live question"
    );
    let error = task_answer_continues(&none, false).unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            Code::NotAllowed,
            "Use dispatch.answer with a requestId and revision for managed work"
        )
    );
    assert!(task_answer_continues(&with("interactionMode", json!("conversation")), true).is_err());
    assert_eq!(
        task_answer_params(&task, "a", &|e| e == "codex").unwrap(),
        json!({"id": ID, "expect_rev": 7, "requestId": format!("answer-{ID}-7"), "text": "a"})
    );
    let error = task_answer_params(&task, "a", &|_| false).unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert!(
        error.message.contains("use dispatch.answer"),
        "{}",
        error.message
    );
    for waiting_no_more in [
        with("state", json!("failed")),
        with("question", json!({"text": "which?", "answer": "that"})),
        with("question", Value::Null),
        with("retriedBy", json!("t-20261211-000000-bbbb")),
    ] {
        let error = task_answer_params(&waiting_no_more, "a", &|_| true).unwrap_err();
        assert_eq!(error.message, "task is not waiting for an answer");
    }
}
