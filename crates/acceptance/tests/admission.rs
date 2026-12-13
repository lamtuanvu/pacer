//! S1.8 scenarios: delegation admission, the policy hook and caller roles (C7, D2-D10, D12,
//! D13, W7 admission part), answered natively with `PACER_CORE=off`.
//!
//! Every scenario installs recording `launchctl` and `systemctl` stubs ahead of everything on
//! `PATH`, with a temporary `HOME` and `PACER_HOME`, and asserts afterwards that no service
//! manager was reached.
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};
use std::fs;

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn sandbox(strategy: &str) -> Sandbox {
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

fn no_service_manager_call(sb: &Sandbox) {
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

fn failed(reply: &Value) -> (&str, &str) {
    let data = &reply["error"]["data"];
    (
        data["code"].as_str().unwrap_or_else(|| panic!("{reply}")),
        reply["error"]["message"].as_str().unwrap_or(""),
    )
}

fn delegate(rpc: &mut pacer_acceptance::Rpc, repo: &str, extra: Value) -> Value {
    let mut params = json!({"goal": "write the changelog entry", "repo": repo});
    if let (Some(base), Some(add)) = (params.as_object_mut(), extra.as_object()) {
        base.extend(add.clone());
    }
    rpc.call("task.delegate", params)
}

fn hello(sb: &Sandbox) -> pacer_acceptance::Rpc {
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    rpc
}

#[test]
fn d7_delegate_queues_a_task_and_warns_about_difficulty() {
    let sb = sandbox(STRATEGY);
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let reply = delegate(&mut rpc, &repo, json!({}));
    let task = ok(&reply);
    assert_eq!(task["state"], "queued", "{reply}");
    assert_eq!(task["warnings"][0]["code"], "difficulty_missing", "{reply}");
    let id = task["task_id"].as_str().unwrap_or_default().to_owned();
    assert!(id.starts_with("t-"), "{reply}");
    let stored = rpc.call("task.get", json!({"id": id}));
    assert_eq!(ok(&stored)["state"], "queued", "{stored}");
    let given = delegate(
        &mut rpc,
        &repo,
        json!({"goal": "another", "difficulty": "simple"}),
    );
    assert!(ok(&given).get("warnings").is_none(), "{given}");
    drop(rpc);
    no_service_manager_call(&sb);
}

#[test]
fn d2_d3_request_id_returns_the_same_task_and_conflicts_on_another_brief() {
    let sb = sandbox(STRATEGY);
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let first = delegate(&mut rpc, &repo, json!({"request_id": "req-1"}));
    let again = delegate(&mut rpc, &repo, json!({"request_id": "req-1"}));
    assert_eq!(ok(&first)["task_id"], ok(&again)["task_id"], "{again}");
    let other = delegate(
        &mut rpc,
        &repo,
        json!({"request_id": "req-1", "goal": "something else"}),
    );
    let (code, message) = failed(&other);
    assert_eq!(code, "conflict", "{other}");
    assert_eq!(message, "request_id was already used for a different brief");
    assert_eq!(
        other["error"]["data"]["hint"], "use a new request_id for a new task",
        "{other}"
    );
    drop(rpc);
    no_service_manager_call(&sb);
}

#[test]
fn d4_unknown_executor_is_invalid_input_and_creates_no_task() {
    let sb = sandbox(STRATEGY);
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let reply = delegate(&mut rpc, &repo, json!({"executor": "nope"}));
    let (code, message) = failed(&reply);
    assert_eq!(code, "invalid_input", "{reply}");
    assert!(
        message.starts_with("unknown executor \"nope\" (configured: "),
        "{message}"
    );
    let list = rpc.call("task.list", json!({}));
    assert_eq!(
        ok(&list)["tasks"].as_array().map(Vec::len),
        Some(0),
        "{list}"
    );
    drop(rpc);
    no_service_manager_call(&sb);
}

#[test]
fn d5_the_same_brief_conflicts_while_active_unless_forced() {
    let sb = sandbox(STRATEGY);
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let first = delegate(&mut rpc, &repo, json!({}));
    let id = ok(&first)["task_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let dup = delegate(&mut rpc, &repo, json!({}));
    let (code, message) = failed(&dup);
    assert_eq!(code, "conflict", "{dup}");
    assert!(
        message.starts_with("same brief is already active in "),
        "{message}"
    );
    let list = rpc.call("task.list", json!({}));
    assert_eq!(
        ok(&list)["tasks"].as_array().map(Vec::len),
        Some(1),
        "no failed card: {list}"
    );
    // `force` bypasses the check.
    let forced = delegate(&mut rpc, &repo, json!({"force": true}));
    assert_ne!(ok(&forced)["task_id"], json!(id), "{forced}");
    // Stopping a queued task (D6) waits for the process piece; lifecycle tests cover it.
    drop(rpc);
    no_service_manager_call(&sb);
}

#[test]
fn d8_a_paused_service_queues_with_the_paused_reason() {
    let sb = sandbox(STRATEGY);
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    ok(&rpc.call("delegation.pause", json!({"for": "1h"})));
    let first = delegate(&mut rpc, &repo, json!({}));
    assert_eq!(ok(&first)["queue"]["reason"], "paused", "{first}");
    assert_eq!(ok(&first)["queue"]["position"], 1, "{first}");
    let second = delegate(&mut rpc, &repo, json!({"goal": "second brief"}));
    assert_eq!(ok(&second)["queue"]["position"], 2, "{second}");
    drop(rpc);
    no_service_manager_call(&sb);
}

#[test]
fn c7_invalid_project_strategies_refuse_the_delegation_without_a_task() {
    let sb = sandbox(STRATEGY);
    fs::write(sb.pacer_home().join("project-strategies.json"), "{not json").unwrap_or_default();
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let reply = delegate(&mut rpc, &repo, json!({}));
    assert_eq!(failed(&reply).0, "invalid_input", "{reply}");
    drop(rpc);
    fs::remove_file(sb.pacer_home().join("project-strategies.json")).unwrap_or_default();
    let mut rpc = hello(&sb);
    let list = rpc.call("task.list", json!({}));
    assert_eq!(
        ok(&list)["tasks"].as_array().map(Vec::len),
        Some(0),
        "{list}"
    );
    drop(rpc);
    no_service_manager_call(&sb);
}

#[test]
fn d10_project_policy_that_forbids_the_executor_is_not_allowed() {
    let sb = sandbox(STRATEGY);
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let first = delegate(&mut rpc, &repo, json!({"executor": "codex"}));
    let task = rpc.call("task.get", json!({"id": ok(&first)["task_id"]}));
    let key = ok(&task)["repo"]["key"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(!key.is_empty(), "{task}");
    drop(rpc);
    fs::write(
        sb.pacer_home().join("project-strategies.json"),
        json!({"version": 1, "projects": {key.clone(): {"rev": 1, "executors": ["claude-code#claude@local"]}}}).to_string(),
    )
    .unwrap_or_default();
    let mut rpc = hello(&sb);
    let reply = delegate(
        &mut rpc,
        &repo,
        json!({"goal": "other work", "executor": "codex"}),
    );
    let (code, message) = failed(&reply);
    assert_eq!(code, "not_allowed", "{reply}");
    assert_eq!(
        message,
        format!("codex is forbidden by project policy for {key}")
    );
    drop(rpc);
    no_service_manager_call(&sb);
}

#[test]
fn d12_an_executor_session_cannot_delegate_or_submit_onward() {
    let mut sb = sandbox(STRATEGY);
    sb.set_env("PACER_ROLE", "executor");
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let text = "PACER_ROLE=executor: pacer executors cannot delegate onward; complete the assigned task directly.";
    for op in [
        "task.delegate",
        "task.retry",
        "task.retry_all",
        "task.answer",
        "task.send",
    ] {
        let reply = rpc.call(op, json!({"goal": "g", "repo": repo, "id": "t-20261210-120000-aaaa", "ids": ["t-20261210-120000-aaaa"], "text": "x"}));
        let (code, message) = failed(&reply);
        assert_eq!((code, message), ("not_allowed", text), "{op}: {reply}");
    }
    // FIX21: dispatch.submit and dispatch.retry need a grant over the API too.
    for op in ["dispatch.submit", "dispatch.retry"] {
        let reply = rpc.call(op, json!({}));
        let (code, message) = failed(&reply);
        assert_eq!(
            (code, message),
            ("not_allowed", "A scoped work grant is required"),
            "{op}: {reply}"
        );
    }
    // Reviewing its own task is refused as well.
    let review = rpc.call(
        "task.review",
        json!({"id": "t-20261210-120000-aaaa", "verdict": "accept"}),
    );
    assert_eq!(
        failed(&review),
        (
            "not_allowed",
            "PACER_ROLE=executor: executors cannot review their own task; only a child they dispatched this run (use pacer dispatch review)."
        ),
        "{review}"
    );
    drop(rpc);
    no_service_manager_call(&sb);
}

fn closed_policy_strategy(mode: &str) -> String {
    format!(
        "{STRATEGY}plugins:\n  policy:\n    mode: {mode}\n  installed:\n    guard:\n      version: 1.0.0\n      capabilities: []\n      policy: true\n"
    )
}

#[test]
fn d13_a_closed_policy_mode_makes_delegation_unavailable_and_open_mode_proceeds() {
    let sb = sandbox(&closed_policy_strategy("closed"));
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let reply = delegate(&mut rpc, &repo, json!({}));
    let (code, message) = failed(&reply);
    assert_eq!(
        (code, message),
        ("unavailable", "policy plugin unavailable in this build"),
        "{reply}"
    );
    let list = rpc.call("task.list", json!({}));
    assert_eq!(
        ok(&list)["tasks"].as_array().map(Vec::len),
        Some(0),
        "{list}"
    );
    drop(rpc);
    no_service_manager_call(&sb);
    let sb = sandbox(&closed_policy_strategy("open"));
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    assert_eq!(ok(&delegate(&mut rpc, &repo, json!({})))["state"], "queued");
    drop(rpc);
    no_service_manager_call(&sb);
}

#[test]
fn w7_retry_queues_one_and_a_second_retry_conflicts() {
    let sb = sandbox(STRATEGY);
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let first = delegate(&mut rpc, &repo, json!({}));
    let id = ok(&first)["task_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    // Settle the task as a finished run would leave it (the stop path is the process piece).
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{e}"));
    store
        .update_current(&id, 1.0, |task| {
            task["state"] = json!("failed");
            Ok(())
        })
        .unwrap_or_else(|e| panic!("{e}"));
    drop(store);
    let retried = rpc.call("task.retry", json!({"id": id}));
    let result = ok(&retried);
    assert_eq!(result["retry"]["state"], "queued", "{retried}");
    assert_eq!(result["of"]["task_id"], json!(id), "{retried}");
    let again = rpc.call("task.retry", json!({"id": id}));
    let (code, message) = failed(&again);
    assert_eq!(code, "conflict", "{again}");
    assert!(message.contains("already has an active retry"), "{message}");
    let batch = rpc.call("task.retry_all", json!({"ids": [id]}));
    assert_eq!(
        ok(&batch)["skipped"][0]["reason"],
        "retry already running",
        "{batch}"
    );
    drop(rpc);
    no_service_manager_call(&sb);
}

#[test]
fn a_scoped_bearer_is_judged_before_it_is_refused() {
    let sb = sandbox("");
    let service = sb.serve();
    // S5.3 finding 5: an unknown `pwg_` bearer is a 401, not a 403 from the client.* refusal.
    let token = format!("pwg_{}", "ab".repeat(32));
    let reply = sb.http_with_token(&service, &token, "client.list", json!({}));
    assert_eq!(reply.status, 401, "{}", reply.body);
    drop(service);
    no_service_manager_call(&sb);
}

#[test]
fn f1_closed_mode_counts_a_legacy_grant_without_a_policy_key() {
    let legacy = format!(
        "{STRATEGY}plugins:\n  policy:\n    mode: closed\n  installed:\n    guard:\n      version: 1.0.0\n      capabilities: []\n"
    );
    let sb = sandbox(&legacy);
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let reply = delegate(&mut rpc, &repo, json!({}));
    assert_eq!(
        failed(&reply),
        ("unavailable", "policy plugin unavailable in this build"),
        "{reply}"
    );
    let list = rpc.call("task.list", json!({}));
    assert_eq!(
        ok(&list)["tasks"].as_array().map(Vec::len),
        Some(0),
        "{list}"
    );
    drop(rpc);
    no_service_manager_call(&sb);
    // Only an explicit `policy: false` opts a grant out.
    let optout = format!("{legacy}      policy: false\n");
    let sb = sandbox(&optout);
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    assert_eq!(ok(&delegate(&mut rpc, &repo, json!({})))["state"], "queued");
    drop(rpc);
    no_service_manager_call(&sb);
}

#[test]
fn d12_an_executor_is_known_by_its_worktree_cwd_too() {
    let mut sb = sandbox(STRATEGY);
    let cwd = sb
        .pacer_home()
        .join("worktrees/repo/t-20261210-120000-aaaa/src");
    fs::create_dir_all(&cwd).unwrap_or_default();
    sb.set_cwd(cwd);
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let reply = delegate(&mut rpc, &repo, json!({}));
    assert_eq!(
        failed(&reply),
        (
            "not_allowed",
            "PACER_ROLE=executor: pacer executors cannot delegate onward; complete the assigned task directly."
        ),
        "{reply}"
    );
    drop(rpc);
    no_service_manager_call(&sb);
}

#[test]
fn f5_a_plugin_line_serde_cannot_read_is_still_judged() {
    let mut sb = sandbox(STRATEGY);
    sb.set_env("PACER_ROLE", "executor");
    let mut rpc = hello(&sb);
    rpc.send_line(r#"{"jsonrpc":"2.0","id":77,"method":"plugin.enable","params":{"id":"\ud800"}}"#);
    let reply = loop {
        let reply = rpc
            .read(std::time::Duration::from_secs(30))
            .unwrap_or_else(|| panic!("no reply to the lone-surrogate line"));
        if reply["id"] == json!(77) {
            break reply;
        }
    };
    let (code, message) = failed(&reply);
    assert_eq!(code, "not_allowed", "{reply}");
    assert!(
        message.starts_with("PACER_ROLE=executor: enabling a plugin"),
        "{message}"
    );
    drop(rpc);
    no_service_manager_call(&sb);
}

fn bearer_status(
    sb: &Sandbox,
    service: &pacer_acceptance::Service,
    token: &str,
    op: &str,
) -> (u16, String) {
    let reply = sb.http_with_token(service, token, op, json!({}));
    (reply.status, reply.body)
}

#[test]
fn http_judges_the_bearer_before_it_refuses_the_operation() {
    let mut sb = sandbox(STRATEGY);
    // The service with a strategy starts its plugin link, which the core-off tripwire names.
    sb.allow_core_reach("plugin core link");
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let created = delegate(&mut rpc, &repo, json!({}));
    let id = ok(&created)["task_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    drop(rpc);
    // A running task on its first attempt, with a live and an expired work grant.
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{e}"));
    store
        .update_current(&id, 1.0, |task| {
            task["state"] = json!("running");
            Ok(())
        })
        .unwrap_or_else(|e| panic!("{e}"));
    let hash = |token: &str| {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(token.as_bytes()))
    };
    let (live, expired, revoked) = (
        format!("pwg_{}", "11".repeat(32)),
        format!("pwg_{}", "22".repeat(32)),
        format!("pwg_{}", "33".repeat(32)),
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let db = store.connection().unwrap_or_else(|e| panic!("{e}"));
    for (token, expires, revoked) in [
        (&live, now + 600.0, 0),
        (&expired, now - 600.0, 0),
        (&revoked, now + 600.0, 1),
    ] {
        db.execute(
            "INSERT INTO work_grants(hash,task_id,attempt,expires,revoked,kind,conversation_id) VALUES(?1,?2,1,?3,?4,'work','')",
            rusqlite::params![hash(token), id, expires, revoked],
        )
        .unwrap_or_else(|e| panic!("{e}"));
    }
    drop(store);
    let service = sb.serve();
    for (token, why, op) in [
        (&expired, "expired pwg_", "client.list"),
        (&revoked, "revoked pwg_", "client.list"),
        (
            &format!("prg_{}", "44".repeat(32)),
            "unknown prg_",
            "client.list",
        ),
        (
            &format!("pag_{}", "55".repeat(32)),
            "unknown pag_",
            "assistant.tool",
        ),
        (
            &format!("pet_{}", "66".repeat(32)),
            "unknown pet_",
            "dispatch.enforcement.denied",
        ),
    ] {
        let (status, body) = bearer_status(&sb, &service, token, op);
        assert_eq!(status, 401, "{why}: {body}");
    }
    // A live grant is judged live, then client.* is refused to it: 403, not 401.
    let (status, body) = bearer_status(&sb, &service, &live, "client.list");
    assert_eq!(status, 403, "{body}");
    assert!(
        body.contains("client operations are not available to a scoped grant"),
        "{body}"
    );
    drop(service);
    no_service_manager_call(&sb);
}
