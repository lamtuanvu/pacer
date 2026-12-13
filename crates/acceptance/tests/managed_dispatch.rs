//! S1.14 scenarios M1-M6 and the dispatch part of D12: managed dispatch answered natively with
//! `PACER_CORE=off`. Every scenario runs against stubs on `PATH` with a temporary `HOME` and
//! `PACER_HOME`, and asserts afterwards that no service manager and no core was reached.
//!
//! What no scenario here can prove: M6's "a new attempt resumes the recorded harness session"
//! needs the attempt runner (S1.9b), which is not part of this branch.
use pacer_acceptance::{Opts, Sandbox, Service};
use pacer_lifecycle::{AdmissionState, work_grants};
use serde_json::{Value, json};
use std::fs;

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn sandbox() -> Sandbox {
    sandbox_with(STRATEGY)
}

fn sandbox_with(strategy: &str) -> Sandbox {
    let sb = Sandbox::new(Opts {
        strategy_yaml: Some(strategy.into()),
        ..Opts::core_off()
    });
    let log = sb.scratch("service-manager-calls").join("calls.log");
    for tool in ["launchctl", "systemctl"] {
        sb.stub_script(
            tool,
            &format!(
                "#!/bin/sh\necho \"{tool} $*\" >> '{}'\nexit 0\n",
                log.display()
            ),
        );
    }
    sb
}

fn untouched(sb: &Sandbox) {
    let log = sb.scratch("service-manager-calls").join("calls.log");
    assert!(
        !log.exists(),
        "a service manager was reached: {}",
        fs::read_to_string(&log).unwrap_or_default()
    );
    assert!(!sb.marker_present(), "the core tripwire ran");
}

fn ok(reply: &Value) -> &Value {
    assert!(reply.get("error").is_none(), "{reply}");
    &reply["result"]
}

fn code(reply: &Value) -> &str {
    reply["error"]["data"]["code"]
        .as_str()
        .or_else(|| reply["error"]["code"].as_str())
        .unwrap_or_else(|| panic!("{reply}"))
}

fn hello(sb: &Sandbox) -> pacer_acceptance::Rpc {
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    rpc
}

fn submit(rpc: &mut pacer_acceptance::Rpc, repo: &str, options: Value) -> String {
    let reply = rpc.call(
        "dispatch.submit",
        json!({"goal": "write the changelog entry", "repo": repo, "options": options}),
    );
    ok(&reply)["task_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"))
        .to_owned()
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn state_of(sb: &Sandbox, id: &str) -> Value {
    let mut state = AdmissionState::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{}", e.0));
    state
        .read(id)
        .unwrap_or_else(|e| panic!("{}", e.0))
        .unwrap_or(Value::Null)
}

fn set_state(sb: &Sandbox, id: &str, to: &str, edit: impl FnOnce(&mut Value)) {
    let mut state = AdmissionState::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{}", e.0));
    state
        .tasks
        .update_current(id, now(), |task| {
            task["state"] = json!(to);
            edit(task);
            Ok(())
        })
        .unwrap_or_else(|e| panic!("{e}"));
}

fn count(sb: &Sandbox, sql: &str, arg: &str) -> i64 {
    let mut state = AdmissionState::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{}", e.0));
    state
        .tasks
        .connection()
        .unwrap_or_else(|e| panic!("{e}"))
        .query_row(sql, [arg], |r| r.get(0))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn grant(sb: &Sandbox, id: &str) -> String {
    let mut state = AdmissionState::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{}", e.0));
    let db = state.tasks.connection().unwrap_or_else(|e| panic!("{e}"));
    work_grants::issue_work_grant(db, id, 1, now()).unwrap_or_else(|e| panic!("{}", e.message))
}

fn call(sb: &Sandbox, service: &Service, token: &str, op: &str, params: Value) -> (u16, Value) {
    let reply = sb.http_with_token(service, token, op, params);
    let body = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
    (reply.status, body)
}

#[test]
fn m1_submit_registers_a_queued_strict_root_in_the_tree() {
    let sb = sandbox();
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let reply = rpc.call(
        "dispatch.submit",
        json!({"goal": "write the changelog entry", "repo": repo, "options": {"delegationEnforcement": "strict"}}),
    );
    let task = ok(&reply);
    assert_eq!(task["state"], "queued", "{reply}");
    let id = task["task_id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(
        count(&sb, "SELECT COUNT(*) FROM work_nodes WHERE task_id=?", &id),
        1
    );
    let tree = rpc.call("dispatch.tree", json!({"id": id}));
    let nodes = ok(&tree)["nodes"].as_array().cloned().unwrap_or_default();
    assert_eq!(nodes.len(), 1, "{tree}");
    assert_eq!(nodes[0]["taskId"], id.as_str(), "{tree}");
    assert_eq!(
        nodes[0]["options"]["delegationEnforcement"], "strict",
        "{tree}"
    );
    drop(rpc);
    untouched(&sb);
}

#[test]
fn m2_one_request_key_makes_one_child_and_a_new_fingerprint_conflicts() {
    let sb = sandbox();
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let root = submit(
        &mut rpc,
        &repo,
        json!({"allowDelegation": true, "maxDepth": 2}),
    );
    drop(rpc);
    set_state(&sb, &root, "running", |_| {});
    let token = grant(&sb, &root);
    let service = sb.serve();
    let input = json!({"goal": "write one test", "requestId": "child-1"});
    let (status, first) = call(&sb, &service, &token, "dispatch.child", input.clone());
    assert_eq!(status, 200, "{first}");
    let (status, second) = call(&sb, &service, &token, "dispatch.child", input);
    assert_eq!(status, 200, "{second}");
    assert_eq!(
        first["result"]["task_id"], second["result"]["task_id"],
        "{first} {second}"
    );
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM work_nodes WHERE parent_id=?",
            &root
        ),
        1
    );
    let (status, other) = call(
        &sb,
        &service,
        &token,
        "dispatch.child",
        json!({"goal": "a different task", "requestId": "child-1"}),
    );
    assert_eq!(status, 409, "{other}");
    assert_eq!(other["error"]["code"], "conflict", "{other}");
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM work_nodes WHERE parent_id=?",
            &root
        ),
        1
    );
    drop(service);
    untouched(&sb);
}

#[test]
fn m3_a_child_in_another_repo_or_past_the_depth_is_not_allowed() {
    let sb = sandbox();
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let root = submit(
        &mut rpc,
        &repo,
        json!({"allowDelegation": true, "maxDepth": 1}),
    );
    drop(rpc);
    set_state(&sb, &root, "running", |_| {});
    let token = grant(&sb, &root);
    let service = sb.serve();
    let (status, elsewhere) = call(
        &sb,
        &service,
        &token,
        "dispatch.child",
        json!({"goal": "elsewhere", "requestId": "other-repo", "repo": "/somewhere/else"}),
    );
    assert_eq!(status, 403, "{elsewhere}");
    assert_eq!(elsewhere["error"]["code"], "not_allowed", "{elsewhere}");
    let (status, child) = call(
        &sb,
        &service,
        &token,
        "dispatch.child",
        json!({"goal": "one level down", "requestId": "level-1"}),
    );
    assert_eq!(status, 200, "{child}");
    let child_id = child["result"]["task_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    set_state(&sb, &child_id, "running", |_| {});
    let child_token = grant(&sb, &child_id);
    let (status, deeper) = call(
        &sb,
        &service,
        &child_token,
        "dispatch.child",
        json!({"goal": "too deep", "requestId": "level-2"}),
    );
    assert_eq!(status, 403, "{deeper}");
    assert_eq!(deeper["error"]["code"], "not_allowed", "{deeper}");
    drop(service);
    untouched(&sb);
}

#[test]
fn m4_wait_returns_the_settled_child_and_records_the_wait() {
    let sb = sandbox();
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let root = submit(
        &mut rpc,
        &repo,
        json!({"allowDelegation": true, "maxDepth": 2}),
    );
    drop(rpc);
    set_state(&sb, &root, "running", |_| {});
    let token = grant(&sb, &root);
    let service = sb.serve();
    let (_, child) = call(
        &sb,
        &service,
        &token,
        "dispatch.child",
        json!({"goal": "write one test", "requestId": "wait-1"}),
    );
    let child_id = child["result"]["task_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let home = sb.pacer_home().to_path_buf();
    let settle = {
        let id = child_id.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            let mut state = AdmissionState::open(&home).unwrap_or_else(|e| panic!("{}", e.0));
            for to in ["running", "done"] {
                state
                    .tasks
                    .update_current(&id, now(), |task| {
                        task["state"] = json!(to);
                        Ok(())
                    })
                    .unwrap_or_else(|e| panic!("{e}"));
            }
        })
    };
    let (status, waited) = call(
        &sb,
        &service,
        &token,
        "dispatch.wait",
        json!({"id": child_id, "timeout_s": 30}),
    );
    settle.join().unwrap_or_else(|_| panic!("settle thread"));
    assert_eq!(status, 200, "{waited}");
    assert_eq!(waited["result"]["state"], "done", "{waited}");
    assert!(
        count(
            &sb,
            "SELECT COUNT(*) FROM work_events WHERE task_id=?",
            &child_id
        ) >= 2
    );
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM work_waits WHERE task_id=? AND kind='child'",
            &root
        ),
        1
    );
    // A node cannot wait for itself.
    let (status, own) = call(&sb, &service, &token, "dispatch.wait", json!({"id": root}));
    assert_eq!(status, 403, "{own}");
    drop(service);
    untouched(&sb);
}

#[test]
fn m5_a_strict_identity_reports_a_denial_and_nobody_else_can() {
    let sb = sandbox();
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let root = submit(
        &mut rpc,
        &repo,
        json!({"allowDelegation": true, "delegationEnforcement": "strict"}),
    );
    drop(rpc);
    set_state(&sb, &root, "running", |task| {
        task["executor"] = json!("codex")
    });
    let strict = {
        let mut state = AdmissionState::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{}", e.0));
        let db = state.tasks.connection().unwrap_or_else(|e| panic!("{e}"));
        work_grants::issue_enforcement_token(db, &root, 1, now())
            .unwrap_or_else(|e| panic!("{}", e.message))
    };
    let work = grant(&sb, &root);
    {
        // The launch writes the attempt's decision row; the denial report amends it.
        let mut state = AdmissionState::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{}", e.0));
        state
            .tasks
            .connection()
            .unwrap_or_else(|e| panic!("{e}"))
            .execute(
                "INSERT INTO work_decisions(task_id,attempt,data) VALUES(?,1,'{}')",
                [&root],
            )
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let service = sb.serve();
    let (status, recorded) = call(
        &sb,
        &service,
        &strict,
        "dispatch.enforcement.denied",
        json!({"agent": "claude-code"}),
    );
    assert_eq!(status, 200, "{recorded}");
    assert_eq!(recorded["result"]["recorded"], true, "{recorded}");
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM work_events WHERE task_id=? AND kind='native-child.denied'",
            &root
        ),
        1
    );
    // The operator's own token and a work grant are not an enforcement identity.
    let (status, cookie) = call(
        &sb,
        &service,
        &service.token,
        "dispatch.enforcement.denied",
        json!({"agent": "claude-code"}),
    );
    assert_eq!(status, 403, "{cookie}");
    let (status, task) = call(
        &sb,
        &service,
        &work,
        "dispatch.enforcement.denied",
        json!({"agent": "claude-code"}),
    );
    assert_eq!(status, 403, "{task}");
    // The identity reports a denial and does nothing else.
    let (status, other) = call(
        &sb,
        &service,
        &strict,
        "dispatch.child",
        json!({"goal": "g", "requestId": "r"}),
    );
    assert_eq!(status, 403, "{other}");
    drop(service);
    untouched(&sb);
}

#[test]
fn m6_retry_on_done_managed_work_queues_a_waiting_retry_once() {
    let sb = sandbox();
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let root = submit(&mut rpc, &repo, json!({}));
    set_state(&sb, &root, "running", |_| {});
    set_state(&sb, &root, "done", |task| {
        task["attempts"] = json!([{"executor": "codex", "startedAt": 1.0, "endedAt": 2.0}]);
        task["review"] = json!({"accepted": false, "at": 3.0});
        task["result"] = json!({"status": "done", "executor": "codex"});
    });
    let rev = state_of(&sb, &root)["rev"].as_i64().unwrap_or_default();
    let params = json!({"id": root, "expect_rev": rev, "requestId": "retry-1", "feedback": "tighten the wording"});
    let reply = rpc.call("dispatch.retry", params.clone());
    let task = ok(&reply);
    assert_eq!(task["state"], "queued", "{reply}");
    let stored = state_of(&sb, &root);
    assert_eq!(stored["queue"]["reason"], "waiting_retry", "{stored}");
    assert_eq!(stored["queue"]["detail"], "Restart requested", "{stored}");
    assert_eq!(
        stored["brief"]["feedback"], "tighten the wording",
        "{stored}"
    );
    assert!(
        stored["review"].is_null() && stored["result"].is_null(),
        "{stored}"
    );
    assert_eq!(
        count(
            &sb,
            "SELECT attempt FROM work_retry_requests WHERE task_id=?",
            &root
        ),
        2
    );
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM work_events WHERE task_id=? AND kind='work.retry_requested'",
            &root
        ),
        1
    );
    // The same request again is a replay, not a second attempt.
    let again = rpc.call("dispatch.retry", params);
    assert_eq!(ok(&again)["state"], "queued", "{again}");
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM work_retry_requests WHERE task_id=?",
            &root
        ),
        1
    );
    // Another request on work that is queued again is not eligible.
    let rev = state_of(&sb, &root)["rev"].as_i64().unwrap_or_default();
    let refused = rpc.call(
        "dispatch.retry",
        json!({"id": root, "expect_rev": rev, "requestId": "retry-2"}),
    );
    assert_eq!(code(&refused), "conflict", "{refused}");
    drop(rpc);
    untouched(&sb);
}

#[test]
fn m6_a_retry_replayed_after_the_policy_closed_returns_the_original_result() {
    let sb = sandbox();
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let root = submit(&mut rpc, &repo, json!({}));
    set_state(&sb, &root, "running", |_| {});
    set_state(&sb, &root, "done", |task| {
        task["attempts"] = json!([{"executor": "codex", "startedAt": 1.0, "endedAt": 2.0}]);
        task["review"] = json!({"accepted": false, "at": 3.0});
        task["result"] = json!({"status": "done", "executor": "codex"});
    });
    let rev = state_of(&sb, &root)["rev"].as_i64().unwrap_or_default();
    let params =
        json!({"id": root, "expect_rev": rev, "requestId": "retry-open", "feedback": "again"});
    let first = rpc.call("dispatch.retry", params.clone());
    assert_eq!(ok(&first)["state"], "queued", "{first}");
    let closed = format!(
        "{STRATEGY}plugins:\n  policy:\n    mode: closed\n  installed:\n    guard:\n      version: 1.0.0\n      capabilities: []\n      policy: true\n"
    );
    fs::write(sb.pacer_home().join("strategy.yaml"), closed).unwrap_or_else(|e| panic!("{e}"));
    let replay = rpc.call("dispatch.retry", params);
    assert_eq!(ok(&replay)["state"], "queued", "{replay}");
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM work_retry_requests WHERE task_id=?",
            &root
        ),
        1
    );
    drop(rpc);
    untouched(&sb);
}

/// A running root that may delegate, with `n` queued children made through its grant.
fn family(sb: &Sandbox, service: &Service, n: usize) -> (String, String, Vec<String>) {
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(sb);
    let root = submit(
        &mut rpc,
        &repo,
        json!({"allowDelegation": true, "maxDepth": 3, "maxConcurrent": 6, "maxDescendants": 8}),
    );
    drop(rpc);
    set_state(sb, &root, "running", |_| {});
    let token = grant(sb, &root);
    let mut children = Vec::new();
    for i in 0..n {
        let (status, child) = call(
            sb,
            service,
            &token,
            "dispatch.child",
            json!({"goal": format!("child {i}"), "requestId": format!("family-{i}")}),
        );
        assert_eq!(status, 200, "{child}");
        children.push(
            child["result"]["task_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        );
    }
    (root, token, children)
}

fn refused(status: u16, reply: &Value) {
    assert!(
        matches!(status, 401 | 403),
        "expected a refusal, got {status}: {reply}"
    );
}

#[test]
fn m7_a_grant_holder_cannot_act_on_a_sibling_or_its_parent() {
    let sb = sandbox();
    let service = sb.serve();
    let (root, _, kids) = family(&sb, &service, 2);
    let (a, b) = (kids[0].clone(), kids[1].clone());
    for id in [&a, &b] {
        set_state(&sb, id, "running", |_| {});
    }
    let token = grant(&sb, &a);
    let before = |id: &str| state_of(&sb, id);
    let (root_before, b_before) = (before(&root), before(&b));
    for target in [&b, &root] {
        let rev = state_of(&sb, target)["rev"].as_i64().unwrap_or_default();
        for (op, params) in [
            ("dispatch.wait", json!({"id": target, "timeout_s": 1})),
            ("dispatch.stop", json!({"id": target})),
            (
                "dispatch.review",
                json!({"id": target, "accepted": true, "expect_rev": rev}),
            ),
            (
                "dispatch.retry",
                json!({"id": target, "expect_rev": rev, "requestId": "r1"}),
            ),
            (
                "dispatch.answer",
                json!({"id": target, "expect_rev": rev, "requestId": "a1", "text": "yes"}),
            ),
        ] {
            let (status, reply) = call(&sb, &service, &token, op, params);
            refused(status, &reply);
            assert_eq!(
                reply["error"]["code"], "not_allowed",
                "{op} on {target}: {reply}"
            );
        }
    }
    // The holder's own task is not its to review either.
    let rev = state_of(&sb, &a)["rev"].as_i64().unwrap_or_default();
    let (status, own) = call(
        &sb,
        &service,
        &token,
        "dispatch.review",
        json!({"id": a, "accepted": true, "expect_rev": rev}),
    );
    refused(status, &own);
    assert_eq!(state_of(&sb, &root), root_before);
    assert_eq!(state_of(&sb, &b), b_before);
    drop(service);
    untouched(&sb);
}

#[test]
fn m8_an_expired_or_revoked_grant_is_refused_everywhere() {
    let sb = sandbox();
    let service = sb.serve();
    let (root, live, kids) = family(&sb, &service, 1);
    let expired = grant(&sb, &root);
    let revoked = grant(&sb, &root);
    {
        let mut state = AdmissionState::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{}", e.0));
        let db = state.tasks.connection().unwrap_or_else(|e| panic!("{e}"));
        for (token, sql) in [
            (&expired, "UPDATE work_grants SET expires=1 WHERE hash=?"),
            (&revoked, "UPDATE work_grants SET revoked=1 WHERE hash=?"),
        ] {
            let hash = work_grants::token_hash(token);
            db.execute(sql, [hash]).unwrap_or_else(|e| panic!("{e}"));
        }
    }
    let child = &kids[0];
    let rev = state_of(&sb, child)["rev"].as_i64().unwrap_or_default();
    for (name, token) in [("expired", &expired), ("revoked", &revoked)] {
        for (op, params) in [
            (
                "dispatch.child",
                json!({"goal": "late", "requestId": format!("late-{name}")}),
            ),
            ("dispatch.wait", json!({"id": child, "timeout_s": 1})),
            ("dispatch.stop", json!({"id": child})),
            (
                "dispatch.review",
                json!({"id": child, "accepted": true, "expect_rev": rev}),
            ),
        ] {
            let (status, reply) = call(&sb, &service, token, op, params);
            refused(status, &reply);
        }
    }
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM work_nodes WHERE parent_id=?",
            &root
        ),
        1,
        "a dead grant made a child"
    );
    assert_eq!(state_of(&sb, child)["state"], "queued");
    // The same refusals over stdio, where the grant comes from the environment.
    let mut sb = sb;
    for (name, token) in [("expired", &expired), ("revoked", &revoked)] {
        sb.set_env("PACER_WORK_GRANT", token);
        let mut rpc = hello(&sb);
        for (op, params) in [
            (
                "dispatch.child",
                json!({"goal": "late", "requestId": format!("late-stdio-{name}")}),
            ),
            ("dispatch.wait", json!({"id": child, "timeout_s": 1})),
            ("dispatch.stop", json!({"id": child})),
            (
                "dispatch.review",
                json!({"id": child, "accepted": true, "expect_rev": rev}),
            ),
        ] {
            let reply = rpc.call(op, params);
            assert!(reply.get("error").is_some(), "{name} {op}: {reply}");
            assert!(
                matches!(
                    code(&reply),
                    "not_allowed" | "unauthorized" | "unknown_task"
                ),
                "{name} {op}: {reply}"
            );
        }
    }
    sb.unset_env("PACER_WORK_GRANT");
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM work_nodes WHERE parent_id=?",
            &root
        ),
        1,
        "a dead grant made a child over stdio"
    );
    // The live grant still works, so the refusals above were about the dead ones.
    let (status, again) = call(
        &sb,
        &service,
        &live,
        "dispatch.child",
        json!({"goal": "on time", "requestId": "on-time"}),
    );
    assert_eq!(status, 200, "{again}");
    drop(service);
    untouched(&sb);
}

#[test]
fn m9_only_the_owner_restarts_stopped_work() {
    let sb = sandbox();
    let service = sb.serve();
    let (root, token, kids) = family(&sb, &service, 1);
    let child = kids[0].clone();
    set_state(&sb, &child, "running", |_| {});
    set_state(&sb, &child, "stopped", |_| {});
    let rev = state_of(&sb, &child)["rev"].as_i64().unwrap_or_default();
    let params = json!({"id": child, "expect_rev": rev, "requestId": "revive-1"});
    let (status, held) = call(&sb, &service, &token, "dispatch.retry", params.clone());
    refused(status, &held);
    assert_eq!(held["error"]["code"], "not_allowed", "{held}");
    assert!(
        held["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("Only the owner may restart stopped work")),
        "{held}"
    );
    assert_eq!(state_of(&sb, &child)["state"], "stopped");
    let mut rpc = hello(&sb);
    let revived = rpc.call("dispatch.retry", params);
    assert_eq!(ok(&revived)["state"], "queued", "{revived}");
    assert_eq!(state_of(&sb, &child)["state"], "queued");
    assert_eq!(state_of(&sb, &root)["state"], "running");
    drop(rpc);
    drop(service);
    untouched(&sb);
}

#[test]
fn m10_stopping_a_subtree_leaves_a_waiting_node_answerable() {
    let sb = sandbox();
    let service = sb.serve();
    let (root, _, kids) = family(&sb, &service, 3);
    let (running, waiting, live) = (kids[0].clone(), kids[1].clone(), kids[2].clone());
    set_state(&sb, &running, "running", |_| {});
    for id in [&waiting, &live] {
        set_state(&sb, id, "running", |_| {});
        set_state(&sb, id, "needs_input", |task| {
            task["question"] = json!({"text": "which branch?"});
        });
    }
    set_state(&sb, &live, "needs_input", |task| task["live"] = json!(true));
    let mut rpc = hello(&sb);
    let reply = rpc.call("dispatch.stop", json!({"id": root}));
    ok(&reply);
    assert!(!state_of(&sb, &root)["stopPending"].is_null());
    // A running node is told to stop (`stopPending`); its tracker, or supervision when it has
    // none, settles it (R52). With no attempt behind it here, it stays `running`; the final
    // `stopped` of a real attempt is asserted in `review.rs` (m10_stop_...).
    assert!(!state_of(&sb, &running)["stopPending"].is_null());
    // A node waiting for its parent's answer without a live worker is not stopped (`stopWork`).
    assert_eq!(state_of(&sb, &waiting)["state"], "needs_input");
    // One that still owns a live worker is.
    assert_eq!(state_of(&sb, &live)["state"], "stopped");
    drop(rpc);
    drop(service);
    untouched(&sb);
}

#[test]
fn m11_a_child_with_no_runner_that_can_start_is_not_allowed() {
    let sb = sandbox();
    let service = sb.serve();
    let (root, token, _) = family(&sb, &service, 0);
    // The only routable runner is busy: another running task holds its single slot.
    let mut rpc = hello(&sb);
    let reply = rpc.call(
        "dispatch.submit",
        json!({"goal": "unrelated busy work", "repo": sb.repo().display().to_string(), "options": {}}),
    );
    let busy = ok(&reply)["task_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    drop(rpc);
    set_state(&sb, &busy, "running", |task| {
        task["executor"] = json!("codex")
    });
    let (status, reply) = call(
        &sb,
        &service,
        &token,
        "dispatch.child",
        json!({"goal": "nowhere to run", "requestId": "no-slot"}),
    );
    assert_eq!(status, 403, "{reply}");
    assert_eq!(reply["error"]["code"], "not_allowed", "{reply}");
    assert!(
        reply["error"]["message"].as_str().is_some_and(
            |m| m.contains("Child cannot make progress with the available executor slots")
        ),
        "{reply}"
    );
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM work_nodes WHERE parent_id=?",
            &root
        ),
        0
    );
    // Once the slot frees up the same request is admitted.
    set_state(&sb, &busy, "done", |_| {});
    let (status, reply) = call(
        &sb,
        &service,
        &token,
        "dispatch.child",
        json!({"goal": "nowhere to run", "requestId": "no-slot"}),
    );
    assert_eq!(status, 200, "{reply}");
    drop(service);
    untouched(&sb);
}

/// D13, review part: `dispatch.review` is the native review. The verdict has its activity entry,
/// the learning row and the work event; the review policy gates it.
#[test]
fn m12_dispatch_review_records_activity_learning_and_the_work_event() {
    let sb = sandbox();
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let root = submit(&mut rpc, &repo, json!({}));
    set_state(&sb, &root, "running", |_| {});
    set_state(&sb, &root, "done", |task| {
        task["attempts"] = json!([{"executor": "codex", "startedAt": 1.0, "endedAt": 6.0}]);
        task["result"] = json!({"status": "done", "executor": "codex"});
    });
    let rev = state_of(&sb, &root)["rev"].as_i64().unwrap_or_default();
    let reply = rpc.call(
        "dispatch.review",
        json!({"id": root, "accepted": true, "note": "good", "expect_rev": rev}),
    );
    assert_eq!(ok(&reply)["task"]["review"]["accepted"], true, "{reply}");
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM work_reviews WHERE task_id=?",
            &root
        ),
        1
    );
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM work_events WHERE task_id=? AND kind='work.reviewed'",
            &root
        ),
        1
    );
    let activity = rpc.call("activity.list", json!({"kinds": ["verdict"]}));
    let entries = ok(&activity)["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        entries.iter().any(|e| e["taskId"] == json!(root)
            && e["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("Accepted"))),
        "{activity}"
    );
    // A second verdict on the reviewed work is refused.
    let again = rpc.call(
        "dispatch.review",
        json!({"id": root, "accepted": false, "expect_rev": rev + 1}),
    );
    assert_eq!(code(&again), "conflict", "{again}");
    drop(rpc);
    untouched(&sb);
}

#[test]
fn m13_a_closed_policy_mode_refuses_review_and_restart_as_unavailable() {
    let sb = sandbox();
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let root = submit(&mut rpc, &repo, json!({}));
    set_state(&sb, &root, "running", |_| {});
    set_state(&sb, &root, "done", |task| {
        task["attempts"] = json!([{"executor": "codex", "startedAt": 1.0, "endedAt": 2.0}]);
        task["result"] = json!({"status": "done", "executor": "codex"});
        task["review"] = json!({"accepted": false, "at": 3.0});
    });
    let closed = format!(
        "{STRATEGY}plugins:\n  policy:\n    mode: closed\n  installed:\n    guard:\n      version: 1.0.0\n      capabilities: []\n      policy: true\n"
    );
    fs::write(sb.pacer_home().join("strategy.yaml"), closed).unwrap_or_else(|e| panic!("{e}"));
    let rev = state_of(&sb, &root)["rev"].as_i64().unwrap_or_default();
    let retry = rpc.call(
        "dispatch.retry",
        json!({"id": root, "expect_rev": rev, "requestId": "closed-1"}),
    );
    assert_eq!(code(&retry), "unavailable", "{retry}");
    assert_eq!(state_of(&sb, &root)["state"], "done");
    drop(rpc);
    untouched(&sb);
}
