#![allow(clippy::unwrap_used)]
use super::*;
use std::collections::HashMap;
use tempfile::{TempDir, tempdir};

const MISSING: &str = "t-20261119-000000-abcd";

fn ctx_with(env: &[(&str, &str)]) -> (TempDir, Ctx) {
    let dir = tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let pacer_home = home.join(".pacer");
    std::fs::create_dir_all(pacer_home.join("state")).unwrap();
    let env: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let ctx = Ctx::with(home, pacer_home, env, 10.0);
    (dir, ctx)
}

fn message(ctx: &Ctx, op: &str, params: Value) -> String {
    admit(ctx, op, &params).unwrap_err().message
}

fn insert(ctx: &Ctx, id: &str, patch: Value) {
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    let mut task = json!({
        "id": id, "rev": 1, "brief": {"goal": "g", "repo": "/r"}, "state": "running",
        "createdAt": 1.0, "attempts": [], "timeoutS": 60, "requestedExecutor": null,
    });
    for (key, value) in patch.as_object().unwrap() {
        task[key] = value.clone();
    }
    store.insert(&task, 1.0).unwrap();
}

#[test]
fn the_enforcement_identity_is_refused_before_the_params() {
    let (_dir, ctx) = ctx_with(&[("PACER_ENFORCEMENT_TOKEN", "pet_x")]);
    for op in DELEGATION_OPS {
        assert_eq!(
            message(&ctx, op, json!("not an object")),
            "Enforcement identity only reports a native child denial"
        );
    }
}

#[test]
fn grant_holders_stay_with_core() {
    for name in ["PACER_ASSISTANT_GRANT", "PACER_WORK_GRANT"] {
        let (_dir, ctx) = ctx_with(&[(name, "g")]);
        for op in DELEGATION_OPS {
            assert_eq!(admit(&ctx, op, &json!({})).unwrap(), Admission::Core);
        }
    }
}

#[test]
fn issues_follow_schema_key_order() {
    let (_dir, ctx) = ctx_with(&[]);
    assert_eq!(
        message(&ctx, "task.delegate", json!({})),
        "goal: Invalid input: expected string, received undefined; \
         repo: Invalid input: expected string, received undefined"
    );
    assert_eq!(
        message(
            &ctx,
            "task.delegate",
            json!({"grant": 1, "goal": "", "repo": "r", "title": "   ", "difficulty": "hard"})
        ),
        "difficulty: Invalid option: expected one of \"simple\"|\"standard\"|\"complex\"; \
         title: Too small: expected string to have >=1 characters; \
         goal: Too small: expected string to have >=1 characters; \
         grant: Invalid input: expected boolean, received number"
    );
    assert_eq!(
        message(&ctx, "task.retry_all", json!({"ids": [1, ""]})),
        "ids.0: Invalid input: expected string, received number; \
         ids.1: Too small: expected string to have >=1 characters"
    );
    assert_eq!(
        message(&ctx, "doctor.fix.delegate", json!({"check": ""})),
        "check: Too small: expected string to have >=1 characters; \
         scope: Invalid option: expected one of \"fix\"|\"investigate\""
    );
    assert_eq!(
        message(&ctx, "task.retry", json!([1])),
        "params: Invalid input: expected object, received array"
    );
}

/// `z.number().int().positive()`: a fraction stops the checks after it, so a negative fraction
/// reports only "expected int", and a huge negative number reports the range and the sign.
#[test]
fn expect_rev_reports_the_zod_issues_of_an_int_positive() {
    let (_dir, ctx) = ctx_with(&[]);
    let id = "t-20261119-000000-abcd";
    for (value, want) in [
        (
            json!(-1.5),
            "expect_rev: Invalid input: expected int, received number",
        ),
        (
            json!(1.5),
            "expect_rev: Invalid input: expected int, received number",
        ),
        (json!(0), "expect_rev: Too small: expected number to be >0"),
        (json!(-2), "expect_rev: Too small: expected number to be >0"),
        (
            json!(-1e300),
            "expect_rev: Too small: expected int to be >=-9007199254740991; expect_rev: Too small: expected number to be >0",
        ),
        (
            json!(1e300),
            "expect_rev: Too big: expected int to be <=9007199254740991",
        ),
    ] {
        assert_eq!(
            message(&ctx, "task.retry", json!({"id": id, "expect_rev": value})),
            want,
            "{value}"
        );
    }
}

#[test]
fn inputs_core_used_to_validate_are_answered_natively() {
    let (_dir, ctx) = ctx_with(&[]);
    for (op, params) in [
        ("task.delegate", json!({"base": "main"})),
        ("task.delegate", json!({"messaging": 1})),
        ("task.delegate", json!({"goal": "", "timeout_min": 1.5})),
        ("task.answer", json!({"id": "", "expect_rev": 1e300})),
        (
            "task.retry",
            json!({"id": "", "expect_rev": 9_007_199_254_740_993_u64}),
        ),
    ] {
        assert!(
            !matches!(admit(&ctx, op, &params), Ok(Admission::Core)),
            "{op} {params}"
        );
    }
}

#[test]
fn executors_cannot_delegate_onward() {
    let (_dir, ctx) = ctx_with(&[("PACER_ROLE", "executor")]);
    for (op, params) in [
        ("task.delegate", json!({"goal": "g", "repo": "/r"})),
        ("task.retry", json!({"id": MISSING})),
        ("task.retry_all", json!({"ids": [MISSING]})),
        ("doctor.fix.delegate", json!({"check": "c", "scope": "fix"})),
    ] {
        assert_eq!(message(&ctx, op, params), EXECUTOR_DELEGATE_ERROR);
    }
    assert_eq!(
        message(&ctx, "task.answer", json!({"id": MISSING, "text": "a"})),
        "executors cannot delegate onward"
    );
}

#[test]
fn missing_and_malformed_ids_are_answered_natively() {
    let (_dir, ctx) = ctx_with(&[]);
    assert_eq!(
        message(&ctx, "task.retry", json!({"id": "nope"})),
        "unknown task nope"
    );
    assert_eq!(
        message(&ctx, "task.answer", json!({"id": "nope", "text": "a"})),
        "unknown task nope"
    );
    // A well-formed but missing id is answered natively too, never handed to Core.
    for (op, params) in [
        ("task.retry", json!({"id": MISSING})),
        ("task.answer", json!({"id": MISSING, "text": "a"})),
    ] {
        assert_eq!(message(&ctx, op, params), format!("unknown task {MISSING}"));
    }
    assert!(!matches!(
        admit(&ctx, "task.retry_all", &json!({"ids": ["nope", MISSING]})),
        Ok(Admission::Core)
    ));
    assert_eq!(
        admit(&ctx, "task.retry_all", &json!({"ids": ["b", "a", "b"]})).unwrap(),
        Admission::Native(json!({"retried": [], "skipped": [
            {"id": "b", "reason": "unknown task b"},
            {"id": "a", "reason": "unknown task a"},
        ]}))
    );
}

#[test]
fn managed_work_is_answered_natively() {
    let (_dir, ctx) = ctx_with(&[("PACER_ROLE", "executor")]);
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    store
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TABLE work_nodes(task_id TEXT PRIMARY KEY, parent_id TEXT, root_id TEXT NOT NULL,
               depth INTEGER NOT NULL, options TEXT NOT NULL, dependencies TEXT NOT NULL DEFAULT '[]');
             INSERT INTO work_nodes VALUES('t-20261119-000000-abcd',NULL,'t-20261119-000000-abcd',0,'{}','[]');",
        )
        .unwrap();
    assert!(!matches!(
        admit(&ctx, "task.answer", &json!({"id": MISSING, "text": "a"})),
        Ok(Admission::Core)
    ));
}

#[test]
fn an_answer_longer_than_its_utf16_limit_is_refused() {
    let (_dir, ctx) = ctx_with(&[]);
    assert_eq!(
        message(
            &ctx,
            "task.answer",
            json!({"id": MISSING, "text": "😀".repeat(1001)})
        ),
        "answer must contain 1–2000 characters"
    );
}

#[test]
fn ask_is_for_the_asking_executor_of_a_running_task() {
    let (_dir, planner) = ctx_with(&[]);
    assert_eq!(
        message(&planner, "task.ask", json!({"id": MISSING, "text": "q"})),
        "pacer ask works only inside a delegated task"
    );
    let (_dir, ctx) = ctx_with(&[("PACER_ROLE", "executor"), ("PACER_TASK_ID", MISSING)]);
    assert_eq!(
        message(&ctx, "task.ask", json!({"id": MISSING, "text": "q"})),
        format!("unknown task {MISSING}")
    );
    insert(&ctx, MISSING, json!({"question": {"text": "q", "at": 1.0}}));
    assert_eq!(
        message(&ctx, "task.ask", json!({"id": MISSING, "text": "q"})),
        "already asked; stop and wait for the answer"
    );
}

#[test]
fn ask_admits_a_running_task_and_refuses_a_settled_one() {
    let running = "t-20261119-000000-aaaa";
    let (_dir, ctx) = ctx_with(&[("PACER_ROLE", "executor"), ("PACER_TASK_ID", running)]);
    insert(&ctx, running, json!({}));
    assert!(matches!(
        admit(&ctx, "task.ask", &json!({"id": running, "text": "q"})),
        Ok(Admission::Native(_))
    ));
    let settled = "t-20261119-000000-bbbb";
    let (_dir, ctx) = ctx_with(&[("PACER_ROLE", "executor"), ("PACER_TASK_ID", settled)]);
    insert(&ctx, settled, json!({"state": "done"}));
    assert_eq!(
        message(&ctx, "task.ask", json!({"id": settled, "text": "q"})),
        "task is not running"
    );
}

const CHILD: &str = "t-20261119-000000-cccc";

/// Settled strict work `id` of `origin`, under `parent` when given.
fn managed(ctx: &Ctx, id: &str, parent: Option<&str>, patch: Value) {
    let mut state = pacer_lifecycle::AdmissionState::open(&ctx.pacer_home).unwrap();
    let task = json!({
        "id": id, "rev": 1, "brief": {"goal": "g", "repo": "/r"}, "state": "queued",
        "createdAt": 1.0, "attempts": [], "timeoutS": 60, "requestedExecutor": null,
    });
    let options = json!({"delegationEnforcement": "strict", "allowDelegation": true});
    state.create(&task, Some(&options), parent, 1.0).unwrap();
    for patch in [json!({"state": "running"}), patch] {
        let write = |t: &mut Value| {
            for (key, value) in patch.as_object().unwrap() {
                t[key] = value.clone();
            }
            Ok(())
        };
        state.tasks.update_current(id, 2.0, write).unwrap();
    }
}

fn store_task(ctx: &Ctx, id: &str) -> Value {
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    store.read(id).unwrap().unwrap()
}

fn tasks(ctx: &Ctx) -> i64 {
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    let db = store.connection().unwrap();
    db.query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))
        .unwrap()
}

fn strict_node(ctx: &Ctx, id: &str) -> bool {
    let mut state = pacer_lifecycle::AdmissionState::open(&ctx.pacer_home).unwrap();
    state
        .work(id)
        .unwrap()
        .is_some_and(|work| work["options"]["delegationEnforcement"] == "strict")
}

fn native(ctx: &Ctx, op: &str, params: Value) -> Value {
    match admit(ctx, op, &params).unwrap() {
        Admission::Native(reply) => reply,
        Admission::Core => panic!("{op} went to the core"),
    }
}

#[test]
fn a_retry_names_the_new_task_as_typescript_does_with_or_without_a_title() {
    let long = "Rewrite the parser so that every nested bracket is closed before the end";
    for (title, want) in [
        (Value::Null, "Fix the login page"),
        (json!("  "), "Fix the login page"),
        (json!("Mine"), "Mine"),
        (
            json!(long),
            "Rewrite the parser so that every nested bracket is closed…",
        ),
    ] {
        let (dir, ctx) = ctx_with(&[]);
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status();
        assert!(init.unwrap().success());
        let strategy = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\n";
        std::fs::write(ctx.pacer_home.join("strategy.yaml"), strategy).unwrap();
        let brief = json!({"goal": "Fix the login page. It is broken.", "repo": repo});
        let mut task = json!({"state": "failed", "brief": brief});
        if !title.is_null() {
            task["title"] = title;
        }
        insert(&ctx, MISSING, task);
        let reply = native(&ctx, "task.retry", json!({"id": MISSING}));
        let next = reply["retry"]["task_id"].as_str().unwrap();
        assert_eq!(store_task(&ctx, next)["title"], want);
    }
}

#[test]
fn a_persons_managed_root_retries_in_place_and_stays_strict() {
    for op in ["task.retry", "task.retry_all"] {
        let (_dir, ctx) = ctx_with(&[]);
        managed(
            &ctx,
            MISSING,
            None,
            json!({"origin": "human", "state": "failed"}),
        );
        let rev = store_task(&ctx, MISSING)["rev"].clone();
        let reply = if op == "task.retry" {
            native(&ctx, op, json!({"id": MISSING, "expect_rev": rev}))
        } else {
            native(&ctx, op, json!({"ids": [MISSING]}))["retried"][0].clone()
        };
        assert_eq!(reply["retry"]["task_id"], MISSING, "{reply}");
        assert_eq!(reply["of"], reply["retry"]);
        assert_eq!(store_task(&ctx, MISSING)["state"], "queued");
        assert!(strict_node(&ctx, MISSING), "the policy is kept");
        assert_eq!(tasks(&ctx), 1, "no plain copy was made");
        if op == "task.retry" {
            // The same click again is the same request.
            let again = native(&ctx, op, json!({"id": MISSING, "expect_rev": rev}));
            assert_eq!(again["retry"]["task_id"], MISSING);
        }
        let again = native(&ctx, "task.retry_all", json!({"ids": [MISSING]}));
        assert_eq!(again["skipped"][0]["reason"], "retry already running");
    }
}

#[test]
fn other_managed_work_is_not_retried_as_a_task() {
    let (_dir, ctx) = ctx_with(&[]);
    managed(&ctx, MISSING, None, json!({"origin": "external:local"}));
    // A child, even one that carries a human origin.
    managed(
        &ctx,
        CHILD,
        Some(MISSING),
        json!({"origin": "human", "state": "failed"}),
    );
    // Only a running parent takes a child, so the root settles after it.
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    let settle = |t: &mut Value| {
        t["state"] = json!("failed");
        Ok(())
    };
    store.update_current(MISSING, 3.0, settle).unwrap();
    for id in [MISSING, CHILD] {
        assert_eq!(
            message(&ctx, "task.retry", json!({"id": id})),
            "Use dispatch.retry with a requestId and revision for managed work"
        );
        let all = native(&ctx, "task.retry_all", json!({"ids": [id]}));
        assert_eq!(
            all["skipped"][0]["reason"],
            "Use dispatch.submit for a new work root; task.retry does not preserve delegation policy"
        );
        assert_eq!(store_task(&ctx, id)["state"], "failed");
    }
    assert_eq!(tasks(&ctx), 2);
}

#[test]
fn an_executor_neither_retries_nor_answers_a_persons_managed_root() {
    let (_dir, ctx) = ctx_with(&[("PACER_ROLE", "executor")]);
    let patch = json!({"origin": "human", "state": "needs_input", "harnessSession": "s-1",
        "requestedExecutor": "codex", "question": {"text": "which?"}});
    managed(&ctx, MISSING, None, patch);
    let before = store_task(&ctx, MISSING);
    for (op, params, want) in [
        (
            "task.retry",
            json!({"id": MISSING}),
            EXECUTOR_DELEGATE_ERROR,
        ),
        (
            "task.retry_all",
            json!({"ids": [MISSING]}),
            EXECUTOR_DELEGATE_ERROR,
        ),
        (
            "task.answer",
            json!({"id": MISSING, "text": "a"}),
            "executors cannot delegate onward",
        ),
    ] {
        assert_eq!(message(&ctx, op, params), want);
    }
    assert_eq!(store_task(&ctx, MISSING), before, "nothing was written");
}

#[test]
fn an_answer_to_managed_work_never_becomes_a_plain_retry() {
    let (_dir, ctx) = ctx_with(&[]);
    let patch = json!({"origin": "human", "state": "needs_input", "question": {"text": "which?"}});
    managed(&ctx, MISSING, None, patch);
    let params = json!({"id": MISSING, "text": "that one"});
    // No session: the client answers through `dispatch.answer`.
    assert_eq!(
        message(&ctx, "task.answer", params.clone()),
        "Use dispatch.answer with a requestId and revision for managed work"
    );
    // A session whose executor cannot take work now (none is configured here).
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    store
        .update_current(MISSING, 2.0, |t| {
            t["harnessSession"] = json!("s-1");
            t["requestedExecutor"] = json!("codex");
            Ok(())
        })
        .unwrap();
    assert_eq!(
        message(&ctx, "task.answer", params),
        "The work could not continue its session; use dispatch.answer with a requestId and revision"
    );
    assert_eq!(store_task(&ctx, MISSING)["state"], "needs_input");
    assert_eq!(tasks(&ctx), 1);
}
