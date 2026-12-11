//! S6.A1 scenarios: the assistant's settings, status, candidates, cards and history, and its retention
//! loop, answered natively with `PACER_CORE=off`, over HTTP and over stdio.
//!
//! Every scenario runs in a temporary `HOME` and `PACER_HOME`, with recording `launchctl` and
//! `systemctl` stubs ahead of everything on `PATH` and no agent CLI on `PATH`.
use pacer_acceptance::{Opts, Rpc, Sandbox};
use pacer_store::{TaskStore, assistant};
use serde_json::{Value, json};
use std::fs;

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\n  ep: {kind: endpoint, usage: unmetered, connection: {api: openai-compatible, base_url: \"http://127.0.0.1:1/v1\", key: none, models: [{id: m1, name: Model One, context: 1000, output: 100, tools: true}, {id: m2, context: 1000, output: 100, tools: false}]}}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n";

fn sandbox() -> Sandbox {
    let mut sb = Sandbox::new(Opts {
        strategy_yaml: Some(STRATEGY.into()),
        ..Opts::core_off()
    });
    sb.set_env("PACER_LOGIN_ENV", "off");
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
        .unwrap_or_else(|| panic!("{reply}"))
}

fn hello(sb: &Sandbox) -> Rpc {
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    rpc
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Runs SQL against the assistant tables of the sandbox, with no service holding the file.
fn seed(sb: &Sandbox, sql: &str) {
    let mut store = TaskStore::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{e}"));
    let db = assistant::database(&mut store).unwrap_or_else(|e| panic!("{e}"));
    db.execute_batch(sql).unwrap_or_else(|e| panic!("{e}"));
}

fn count(sb: &Sandbox, sql: &str) -> i64 {
    let mut store = TaskStore::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{e}"));
    let db = assistant::database(&mut store).unwrap_or_else(|e| panic!("{e}"));
    db.query_row(sql, [], |r| r.get(0))
        .unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn a_fresh_home_is_not_set_up_over_stdio_and_http() {
    let sb = sandbox();
    let mut rpc = hello(&sb);
    let status = rpc.call("assistant.status", json!({}));
    let status = ok(&status);
    assert_eq!(status["available"], false);
    assert_eq!(status["configured"], false);
    assert_eq!(status["reason"], "The assistant is not set up.");
    assert_eq!(status["hint"], "Choose an account in Settings › Assistant.");
    assert_eq!(status["rev"], 1);
    drop(rpc);
    let service = sb.serve();
    let reply = sb.http(&service, "assistant.status", json!({}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(
        reply.json()["result"]["hint"],
        "Choose an account in Settings › Assistant."
    );
    drop(service);
    untouched(&sb);
}

#[test]
fn an_executor_session_cannot_use_the_assistant() {
    let mut sb = sandbox();
    sb.set_env("PACER_ROLE", "executor");
    let mut rpc = hello(&sb);
    for op in [
        "assistant.ask",
        "assistant.cancel",
        "assistant.candidates",
        "assistant.card.record",
        "assistant.card.refresh",
        "assistant.conversation",
        "assistant.conversations",
        "assistant.delete",
        "assistant.fork",
        "assistant.settings.get",
        "assistant.settings.set",
        "assistant.status",
        "assistant.summarise",
        "assistant.turn",
    ] {
        let reply = rpc.call(op, json!({}));
        assert_eq!(code(&reply), "not_allowed", "{op}: {reply}");
        assert_eq!(
            reply["error"]["message"],
            "PACER_ROLE=executor: executors cannot use the assistant or read its history.",
            "{op}: {reply}"
        );
    }
    drop(rpc);
    untouched(&sb);
}

#[test]
fn settings_save_with_a_revision_and_refuse_what_the_account_cannot_answer() {
    let sb = sandbox();
    let mut rpc = hello(&sb);
    let saved = rpc.call(
        "assistant.settings.set",
        json!({"runner": null, "account": "ep", "expect_rev": 1}),
    );
    assert_eq!(ok(&saved)["rev"], 2, "{saved}");
    let stale = rpc.call(
        "assistant.settings.set",
        json!({"runner": null, "account": null, "expect_rev": 1}),
    );
    assert_eq!(code(&stale), "conflict", "{stale}");
    let missing = rpc.call(
        "assistant.settings.set",
        json!({"account": "nope", "expect_rev": 2}),
    );
    assert_eq!(code(&missing), "invalid_input", "{missing}");
    assert!(
        missing
            .to_string()
            .contains("Add one in Settings › Accounts."),
        "{missing}"
    );
    // A model the account does not offer is refused with the models it does.
    let model = rpc.call(
        "assistant.settings.set",
        json!({"account": "ep", "model": "nope", "expect_rev": 2}),
    );
    assert_eq!(code(&model), "invalid_input", "{model}");
    assert!(
        model.to_string().contains("Choose one of: m1, m2."),
        "{model}"
    );
    let accepted = rpc.call(
        "assistant.settings.set",
        json!({"account": "ep", "model": "m1", "expect_rev": 2}),
    );
    assert_eq!(ok(&accepted)["model"], "m1", "{accepted}");
    // The same rules over HTTP, with the saved choice read back.
    drop(rpc);
    let service = sb.serve();
    let stale = sb.http(
        &service,
        "assistant.settings.set",
        json!({"account": null, "expect_rev": 1}),
    );
    assert_eq!(stale.status, 409, "{}", stale.body);
    let status = sb.http(&service, "assistant.status", json!({}));
    let status = status.json();
    assert_eq!(status["result"]["configured"], true, "{status}");
    assert_eq!(status["result"]["account"], "ep");
    assert_eq!(status["result"]["backend"], "pacer");
    assert_eq!(status["result"]["model"], "m1");
    assert_eq!(status["result"]["available"], true, "{status}");
    drop(service);
    untouched(&sb);
}

#[test]
fn candidates_list_the_pacer_and_executor_rows_without_running_a_cli() {
    let sb = sandbox();
    let mut rpc = hello(&sb);
    let reply = rpc.call("assistant.candidates", json!({}));
    let rows = ok(&reply)["accounts"]
        .as_array()
        .unwrap_or_else(|| panic!("{reply}"));
    let pacer = rows
        .iter()
        .find(|r| r["backend"] == "pacer" && r["account"] == "ep")
        .unwrap_or_else(|| panic!("{reply}"));
    assert_eq!(pacer["available"], true);
    assert_eq!(pacer["models"][0]["id"], "m1");
    // With the core off nothing answers ask mode until S6.A4: the executor row says so, without running a CLI.
    let executor = rows
        .iter()
        .find(|r| r["backend"] == "executor" && r["account"] == "claude")
        .unwrap_or_else(|| panic!("{reply}"));
    assert_eq!(executor["available"], false);
    assert_eq!(
        executor["reason"],
        "The executor backend is not available in this build yet."
    );
    drop(rpc);
    untouched(&sb);
}

#[test]
fn a_fork_has_new_ids_no_session_and_no_waiting_card() {
    let sb = sandbox();
    seed(
        &sb,
        "INSERT INTO assistant_conversations(id,title,created_at,updated_at,account,backend,backend_session)
           VALUES('c','Chat',1.0,2.0,'ep','pacer','{\"handle\":\"h\",\"account\":\"ep\",\"backend\":\"pacer\"}');
         INSERT INTO assistant_turns(id,conversation_id,seq,at,question,answer,state,scope,cards) VALUES
           ('t1','c',1,1.0,'one','a1','done','{}','[{\"id\":\"k1\",\"op\":\"task.stop\",\"state\":\"pending\"},{\"id\":\"k2\",\"op\":\"task.retry\",\"state\":\"done\"}]'),
           ('t2','c',2,2.0,'two','a2','done','{}','[]');
         INSERT INTO assistant_usage(turn_id,conversation_id,at,account) VALUES('t1','c',1.0,'ep');",
    );
    let mut rpc = hello(&sb);
    let reply = rpc.call("assistant.fork", json!({"id": "c"}));
    let copy = ok(&reply)["conversationId"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"))
        .to_owned();
    assert_ne!(copy, "c");
    let forked = rpc.call("assistant.conversation", json!({"id": copy}));
    let forked = ok(&forked);
    let list = rpc.call("assistant.conversations", json!({}));
    assert!(list.to_string().contains("Chat (copy)"), "{list}");
    assert_eq!(
        forked["turns"].as_array().map(Vec::len),
        Some(2),
        "{forked}"
    );
    let cards = forked["turns"][0]["cards"].to_string();
    assert!(cards.contains("k2") && !cards.contains("k1"), "{cards}");
    for (op, params) in [
        ("assistant.fork", json!({"id": "nope"})),
        ("assistant.fork", json!({"id": "c", "uptoTurnId": "nope"})),
    ] {
        assert_eq!(code(&rpc.call(op, params)), "not_found");
    }
    drop(rpc);
    // The original has its session, and usage is counted once.
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM assistant_conversations WHERE backend_session IS NOT NULL"
        ),
        1
    );
    assert_eq!(count(&sb, "SELECT COUNT(*) FROM assistant_usage"), 1);
    untouched(&sb);
}

#[test]
fn a_card_refresh_reads_the_task_and_a_work_grant_cannot_reach_it() {
    let sb = sandbox();
    let repo = sb.repo().display().to_string();
    let mut rpc = hello(&sb);
    let created = rpc.call(
        "task.delegate",
        json!({"goal": "write the changelog entry", "repo": repo}),
    );
    let id = ok(&created)["task_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    drop(rpc);
    let card = json!([{"id": "k1", "op": "task.stop", "params": {"id": id, "expect_rev": 0}, "title": "Stop", "summary": "s", "editable": [], "why": "w", "state": "stale", "result": "old", "decidedAt": 5}]);
    seed(
        &sb,
        &format!(
            "INSERT INTO assistant_conversations(id,title,created_at,updated_at) VALUES('c','C',1.0,1.0);
             INSERT INTO assistant_turns(id,conversation_id,seq,at,question,state,scope,cards) VALUES('t','c',1,1.0,'q','done','{{}}','{}');",
            card.to_string().replace('\'', "''")
        ),
    );
    let mut rpc = hello(&sb);
    let reply = rpc.call(
        "assistant.card.refresh",
        json!({"turnId": "t", "cardId": "k1"}),
    );
    let refreshed = ok(&reply);
    assert_eq!(refreshed["state"], "pending", "{reply}");
    assert!(refreshed.get("result").is_none(), "{reply}");
    assert_eq!(refreshed["params"]["id"], id, "{reply}");
    assert_eq!(refreshed["params"]["expect_rev"], 1, "{reply}");
    assert!(
        refreshed["question"]
            .as_str()
            .unwrap_or_default()
            .starts_with("Stop "),
        "{reply}"
    );
    assert_eq!(
        code(&rpc.call(
            "assistant.card.refresh",
            json!({"turnId": "t", "cardId": "nope"})
        )),
        "not_found"
    );
    assert_eq!(
        code(&rpc.call(
            "assistant.card.refresh",
            json!({"turnId": "nope", "cardId": "k1"})
        )),
        "not_found"
    );
    drop(rpc);
    // A live work grant is refused the assistant by the caller table over stdio, never forwarded.
    let token = format!("pwg_{}", "11".repeat(32));
    {
        use sha2::Digest;
        let mut store = TaskStore::open(sb.pacer_home()).unwrap_or_else(|e| panic!("{e}"));
        store
            .update_current(&id, 1.0, |task| {
                task["state"] = json!("running");
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{e}"));
        let db = store.connection().unwrap_or_else(|e| panic!("{e}"));
        db.execute(
            "INSERT INTO work_grants(hash,task_id,attempt,expires,revoked,kind,conversation_id) VALUES(?1,?2,1,?3,0,'work','')",
            rusqlite::params![hex::encode(sha2::Sha256::digest(token.as_bytes())), id, now() + 600.0],
        )
        .unwrap_or_else(|e| panic!("{e}"));
    }
    let mut granted = sb;
    granted.set_env("PACER_WORK_GRANT", &token);
    // A scoped session says hello to the core, which is off; the table judges every other op itself.
    granted.allow_core_reach("hello");
    let mut rpc = hello(&granted);
    for op in [
        "assistant.status",
        "assistant.card.refresh",
        "assistant.candidates",
        "assistant.settings.set",
    ] {
        let reply = rpc.call(op, json!({}));
        assert_eq!(code(&reply), "not_allowed", "{op}: {reply}");
        assert!(
            reply.to_string().contains("not allowed by this work grant"),
            "{op}: {reply}"
        );
    }
    drop(rpc);
    untouched(&granted);
}

#[cfg(feature = "test-seams")]
fn loop_sandbox() -> Sandbox {
    let mut sb = sandbox();
    sb.set_env("PACER_TEST_ASSISTANT_LOOP_MS", "200");
    sb
}

#[cfg(feature = "test-seams")]
#[test]
fn the_loop_settles_a_turn_whose_owner_is_gone_at_once_and_an_unowned_one_by_age() {
    let sb = loop_sandbox();
    // A pid that is provably dead: a child this test started and reaped.
    let mut child = std::process::Command::new("/usr/bin/true")
        .spawn()
        .unwrap_or_else(|e| panic!("{e}"));
    let dead = child.id();
    child.wait().unwrap_or_else(|e| panic!("{e}"));
    let (stale, fresh) = (now() - 1000.0, now() - 10.0);
    // An owner is a pid with its start identity; a recorded identity no process has is gone.
    seed(
        &sb,
        &format!(
            "INSERT INTO assistant_conversations(id,title,created_at,updated_at) VALUES('c','C',1.0,{fresh});
             INSERT INTO assistant_turns(id,conversation_id,seq,at,question,state,scope,pid,pid_start) VALUES
               ('t-dead','c',1,{stale},'q','running','{{}}',{dead},'0:1'),
               ('t-young','c',2,{fresh},'q','running','{{}}',{dead},'0:1'),
               ('t-nopid','c',3,{stale},'q','running','{{}}',NULL,NULL),
               ('t-nopid-young','c',4,{fresh},'q','running','{{}}',NULL,NULL),
               ('t-pidonly-young','c',5,{fresh},'q','running','{{}}',{dead},NULL);"
        ),
    );
    let service = sb.serve();
    let settled = sb.wait_until(std::time::Duration::from_secs(20), || {
        count(
            &sb,
            "SELECT COUNT(*) FROM assistant_turns WHERE id IN ('t-dead','t-young') AND state='error'",
        ) == 2
    });
    assert!(settled, "the turns whose owner is gone were not settled");
    let reply = sb.http(&service, "assistant.turn", json!({"turnId": "t-young"}));
    let turn = reply.json();
    assert_eq!(turn["result"]["state"], "error", "{turn}");
    assert!(
        turn["result"]["error"]
            .as_str()
            .unwrap_or_default()
            .contains("interrupted"),
        "{turn}"
    );
    // An old turn nobody can name an owner for is settled too; a young one is not.
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM assistant_turns WHERE id='t-nopid' AND state='error'"
        ),
        1
    );
    // A pid alone proves nothing either way: a young turn with no start identity waits for the age limit.
    assert_eq!(
        count(
            &sb,
            "SELECT COUNT(*) FROM assistant_turns WHERE id IN ('t-nopid-young','t-pidonly-young') AND state='running'"
        ),
        2
    );
    drop(service);
    untouched(&sb);
}

#[cfg(feature = "test-seams")]
#[test]
fn the_loop_applies_retention_and_prunes_directories_while_usage_stays() {
    let sb = loop_sandbox();
    let (old, fresh) = (now() - 10.0 * 86_400.0, now() - 60.0);
    seed(
        &sb,
        &format!(
            "INSERT INTO assistant_settings(id,limits,retention,rev) VALUES(1,'{{}}','{{\"days\":2,\"conversations\":200}}',1);
             INSERT INTO assistant_conversations(id,title,created_at,updated_at) VALUES('old','Old',{old},{old}),('new','New',{fresh},{fresh});
             INSERT INTO assistant_turns(id,conversation_id,seq,at,question,state,scope) VALUES('t-old','old',1,{old},'q','done','{{}}');
             INSERT INTO assistant_items VALUES('t-old:q','t-old',1,'{{}}');
             INSERT INTO assistant_usage(turn_id,conversation_id,at,account,input,output) VALUES('t-old','old',{old},'ep',5,7);"
        ),
    );
    let root = sb.pacer_home().join("runs/assistant/conversations");
    for name in ["old", "new", "ghost", "selftest-keep"] {
        fs::create_dir_all(root.join(name)).unwrap_or_else(|e| panic!("{e}"));
    }
    let service = sb.serve();
    assert!(
        sb.wait_until(std::time::Duration::from_secs(20), || !root
            .join("old")
            .exists()
            && !root.join("ghost").exists()),
        "the directories were not pruned"
    );
    drop(service);
    assert_eq!(
        count(&sb, "SELECT COUNT(*) FROM assistant_conversations"),
        1
    );
    assert_eq!(count(&sb, "SELECT COUNT(*) FROM assistant_items"), 0);
    // Usage figures outlive the conversation they came from.
    assert_eq!(count(&sb, "SELECT COUNT(*) FROM assistant_usage"), 1);
    assert!(root.join("new").exists() && root.join("selftest-keep").exists());
    untouched(&sb);
}
