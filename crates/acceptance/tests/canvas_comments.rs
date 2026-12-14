#![allow(clippy::unwrap_used)]
//! S6.C3, core off; every service and child is owned by Sandbox's drop guard.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
fn request(sb: &Sandbox, s: &Service, op: &str, p: Value) -> pacer_acceptance::HttpReply {
    let token = "ab".repeat(32);
    let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    fs::create_dir_all(sb.pacer_home().join("app")).unwrap();
    fs::write(
        sb.pacer_home().join("app/sessions.json"),
        json!([{ "hash":hash,"expiresAt":4102444800.0 }]).to_string(),
    )
    .unwrap();
    sb.http_request(
        s,
        "POST",
        &format!("/v3/ops/{op}"),
        &[
            ("content-type", "application/json"),
            ("x-pacer-session", &token),
        ],
        Some(p.to_string().as_bytes()),
    )
}
fn ok(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = request(sb, s, op, p);
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}
fn fixture() -> (Sandbox, Service, String, Value) {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env("PACER_TEST_CANVAS_DELIVERY_INTERVAL_MS", "100");
    let s = sb.serve();
    let root = sb.repo().join("design");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("canvas.json"),json!({"v":1,"name":"Design","boards":[{"id":"one","file":"one.html","title":"One","x":0,"y":0,"w":320,"h":600,"status":"draft"}]}).to_string()).unwrap();
    fs::write(root.join("one.html"), "first").unwrap();
    let p = ok(&sb, &s, "canvas.project.open", json!({"path":root}));
    let id = p["project"]["id"].as_str().unwrap().to_owned();
    let anchor = json!({"board":"one","file":"one.html","view":"base","boardX":1,"boardY":2});
    (sb, s, id, anchor)
}
#[test]
fn comment_idempotency_cas_and_draft_events() {
    let (sb, s, id, anchor) = fixture();
    let p = json!({"id":id,"anchor":anchor,"text":"private draft","request_id":"add-once"});
    let first = ok(&sb, &s, "canvas.comment.add", p.clone());
    assert_eq!(ok(&sb, &s, "canvas.comment.add", p), first);
    assert_eq!(
        ok(&sb, &s, "canvas.comment.list", json!({"id":id}))["threads"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let reply = json!({"thread":first["thread"]["id"],"text":"reply","expect_rev":0,"request_id":"reply-once"});
    let replied = ok(&sb, &s, "canvas.comment.reply", reply.clone());
    assert_eq!(ok(&sb, &s, "canvas.comment.reply", reply), replied);
    let r = request(
        &sb,
        &s,
        "canvas.comment.reply",
        json!({"thread":first["thread"]["id"],"text":"conflicting reply","expect_rev":0}),
    );
    assert_eq!(r.json()["error"]["code"], "conflict");
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    let n: i64 = db
        .query_row("SELECT COUNT(*) FROM canvas_comments", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 2);
    let out = fs::read_to_string(sb.pacer_home().join("link/outbox.jsonl")).unwrap();
    for line in out.lines() {
        let v: Value = serde_json::from_str(line).unwrap();
        if v.to_string().contains("canvas_comment") {
            assert!(!line.contains("private draft"));
            assert!(!line.contains("\"lease\""));
        }
    }
}
fn rpc_ok(rpc: &mut pacer_acceptance::Rpc, op: &str, p: Value) -> Value {
    let r = rpc.call(op, p);
    assert!(r.get("error").is_none(), "{op}: {r}");
    r["result"].clone()
}
#[cfg(feature = "test-seams")]
#[test]
fn lease_conflict_staleness_handover_confirmation_and_agent_authority() {
    let (mut sb, s, id, anchor) = fixture();
    let t = ok(
        &sb,
        &s,
        "canvas.comment.add",
        json!({"id":id,"anchor":anchor,"text":"please change the board"}),
    )["thread"]
        .clone();
    let mut rpc = sb.stdio();
    rpc_ok(&mut rpc, "hello", json!({"protocol":3}));
    assert_eq!(
        rpc_ok(&mut rpc, "canvas.comment.list", json!({"id":id}))["threads"],
        json!([])
    );
    let a = rpc_ok(&mut rpc, "canvas.attach", json!({"id":id}))["attachment"].clone();
    assert!(
        rpc.call("canvas.attach", json!({"id":id}))
            .get("error")
            .is_some()
    );
    assert_eq!(
        rpc_ok(
            &mut rpc,
            "canvas.attach",
            json!({"id":id,"lease":a["lease"]})
        )["attachment"]["lease"],
        a["lease"]
    );
    let sent = ok(&sb, &s, "canvas.comment.send", json!({"id":id}));
    assert_eq!(sent["batches"][0]["path"], "queued");
    let p = json!({"id":id,"lease":a["lease"],"timeout_s":1});
    let first = rpc_ok(&mut rpc, "canvas.comment.wait", p.clone());
    assert_eq!(first["timedOut"], false);
    assert!(first["hand_over"].is_string());
    let repeated = rpc_ok(&mut rpc, "canvas.comment.wait", p);
    assert_eq!(repeated["hand_over"], first["hand_over"]);
    assert_eq!(repeated["threads"], first["threads"]);
    sb.set_env("PACER_PLANNER_SESSION", "codex:another-session");
    let mut wrong = sb.stdio();
    rpc_ok(&mut wrong, "hello", json!({"protocol":3}));
    assert!(
        wrong
            .call(
                "canvas.comment.wait",
                json!({"id":id,"lease":a["lease"],"timeout_s":1})
            )
            .get("error")
            .is_some()
    );
    let timeout = rpc_ok(
        &mut rpc,
        "canvas.comment.wait",
        json!({"id":id,"lease":a["lease"],"confirm":first["hand_over"],"timeout_s":1}),
    );
    assert_eq!(timeout["timedOut"], true);
    let list = rpc_ok(
        &mut rpc,
        "canvas.comment.list",
        json!({"id":id,"lease":a["lease"]}),
    );
    assert_eq!(list["threads"][0]["delivery"], "read");
    assert!(
        rpc.call(
            "canvas.comment.setState",
            json!({"thread":t["id"],"state":"addressed","revision":"f".repeat(64)})
        )
        .get("error")
        .is_some()
    );
    let revs = ok(
        &sb,
        &s,
        "canvas.board.revisions",
        json!({"id":id,"board":"one"}),
    );
    let addressed = rpc_ok(
        &mut rpc,
        "canvas.comment.setState",
        json!({"thread":t["id"],"state":"addressed","revision":revs["revisions"][0]["hash"]}),
    );
    assert_eq!(addressed["thread"]["state"], "addressed");
    assert!(
        rpc.call(
            "canvas.comment.setState",
            json!({"thread":t["id"],"state":"resolved"})
        )
        .get("error")
        .is_some()
    );
    ok(
        &sb,
        &s,
        "canvas.comment.setState",
        json!({"thread":t["id"],"state":"resolved"}),
    );
    ok(
        &sb,
        &s,
        "canvas.comment.setState",
        json!({"thread":t["id"],"state":"open"}),
    );
    sb.advance_clock(60.0);
    let replaced = rpc_ok(&mut wrong, "canvas.attach", json!({"id":id}));
    assert_ne!(replaced["attachment"]["lease"], a["lease"]);
    let project = ok(&sb, &s, "canvas.project.get", json!({"id":id}));
    assert!(project["attachments"][0].get("lease").is_none());
    let out = fs::read_to_string(sb.pacer_home().join("link/outbox.jsonl")).unwrap();
    assert!(!out.contains(a["lease"].as_str().unwrap()));
}
#[cfg(feature = "test-seams")]
#[test]
fn queued_comments_survive_restart_until_a_holder_takes_them() {
    let (sb, s, id, anchor) = fixture();
    ok(
        &sb,
        &s,
        "canvas.comment.add",
        json!({"id":id,"anchor":anchor,"text":"queued comment"}),
    );
    let sent = ok(&sb, &s, "canvas.comment.send", json!({"id":id}));
    assert_eq!(sent["batches"][0]["path"], "queued");
    assert_eq!(sent["batches"][0]["error"], "No agent is attached.");
    drop(s);
    // Advance downtime only after the old broker stops, so it cannot claim a
    // batch at the advanced time just before shutdown and leave a fresh lease.
    sb.advance_clock(301.0);
    let s = sb.serve();
    let mut rpc = sb.stdio();
    rpc_ok(&mut rpc, "hello", json!({"protocol":3}));
    let a = rpc_ok(&mut rpc, "canvas.attach", json!({"id":id}));
    let wait = rpc_ok(
        &mut rpc,
        "canvas.comment.wait",
        json!({"id":id,"lease":a["attachment"]["lease"],"timeout_s":5}),
    );
    // Restart can race the broker's short delivery claim; assert durable pickup
    // with a bounded wait rather than requiring completion inside one second.
    assert_eq!(wait["threads"].as_array().unwrap().len(), 1, "{wait}");
    let list = rpc_ok(
        &mut rpc,
        "canvas.comment.list",
        json!({"id":id,"lease":a["attachment"]["lease"]}),
    );
    assert_eq!(list["threads"][0]["delivery"], "read");
    let timeout = rpc_ok(
        &mut rpc,
        "canvas.comment.wait",
        json!({"id":id,"lease":a["attachment"]["lease"],"timeout_s":1}),
    );
    assert_eq!(timeout["timedOut"], true);
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    let state: String = db
        .query_row("SELECT state FROM canvas_batches", [], |r| r.get(0))
        .unwrap();
    assert_eq!(state, "delivered");
    assert!(
        ok(&sb, &s, "canvas.project.get", json!({"id":id}))["attachments"][0]
            .get("lease")
            .is_none()
    );
}
#[test]
fn new_agent_queues_one_native_task_with_the_comments_and_delivers_once() {
    let (sb, s, id, anchor) = fixture();
    fs::write(sb.pacer_home().join("strategy.yaml"), "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n").unwrap();
    let t = ok(
        &sb,
        &s,
        "canvas.comment.add",
        json!({"id":id,"anchor":anchor,"text":"make the heading blue"}),
    );
    let sent = ok(
        &sb,
        &s,
        "canvas.comment.send",
        json!({"id":id,"new_agent":true}),
    );
    assert_eq!(sent["batches"][0]["path"], "new_task", "{sent}");
    let target = sent["batches"][0]["target"].as_str().unwrap();
    let task_id = target.strip_prefix("task:").unwrap();
    let task = ok(&sb, &s, "task.get", json!({"id":task_id}));
    assert!(task.to_string().contains("make the heading blue"), "{task}");
    assert_eq!(sent["threads"][0]["delivery"], "delivered");
    assert!(
        request(
            &sb,
            &s,
            "canvas.comment.send",
            json!({"id":id,"new_agent":true,"threads":[t["thread"]["id"]]})
        )
        .status
            >= 400
    );
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    let n: i64 = db
        .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}
#[test]
fn core_on_forwards_every_comment_and_attachment_operation() {
    let sb = Sandbox::new(Opts::core_on());
    let s = sb.serve();
    let mut rpc = sb.stdio();
    rpc_ok(&mut rpc, "hello", json!({"protocol":3}));
    for op in [
        "canvas.attach",
        "canvas.detach",
        "canvas.comment.add",
        "canvas.comment.reply",
        "canvas.comment.list",
        "canvas.comment.setState",
        "canvas.comment.send",
        "canvas.comment.wait",
    ] {
        let r = sb.http(&s, op, json!({}));
        assert_eq!(r.json()["result"]["forwarded"], true, "{op}: {}", r.body);
        assert_eq!(rpc_ok(&mut rpc, op, json!({}))["forwarded"], true);
    }
}
#[cfg(feature = "test-seams")]
#[test]
fn four_waits_are_enforced_across_separate_native_stdio_processes() {
    let (sb, _s, id, _anchor) = fixture();
    let mut holder = sb.stdio();
    rpc_ok(&mut holder, "hello", json!({"protocol":3}));
    let a = rpc_ok(&mut holder, "canvas.attach", json!({"id":id}));
    let mut waits = Vec::new();
    for _ in 0..4 {
        let mut rpc = sb.stdio();
        rpc_ok(&mut rpc, "hello", json!({"protocol":3}));
        rpc.send_line(&json!({"jsonrpc":"2.0","id":100,"method":"canvas.comment.wait","params":{"id":id,"lease":a["attachment"]["lease"],"timeout_s":5}}).to_string());
        waits.push(rpc);
    }
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    let start = std::time::Instant::now();
    loop {
        let n: i64 = db
            .query_row("SELECT COUNT(*) FROM canvas_native_waits", [], |r| r.get(0))
            .unwrap();
        if n == 4 {
            break;
        }
        assert!(start.elapsed().as_secs() < 3, "only {n} waits opened");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        holder
            .call(
                "canvas.comment.wait",
                json!({"id":id,"lease":a["attachment"]["lease"],"timeout_s":1})
            )
            .get("error")
            .is_some()
    );
    for mut rpc in waits {
        let result = rpc.read(std::time::Duration::from_secs(10)).unwrap();
        assert_eq!(result["result"]["timedOut"], true, "{result}");
    }
    let n: i64 = db
        .query_row("SELECT COUNT(*) FROM canvas_native_waits", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}
#[test]
fn executor_lists_only_base_own_and_explicitly_delivered_views() {
    let (mut sb, s, id, anchor) = fixture();
    let tid = "t-20261214-100000-aaaa";
    pacer_store::TaskStore::open(sb.pacer_home()).unwrap().insert(&json!({"id":tid,"rev":1,"state":"running","createdAt":1.0,"brief":{"repo":sb.repo(),"goal":"design"},"attempts":[],"worktree":sb.repo(),"executor":"fixture"}),1.0).unwrap();
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.execute_batch(include_str!("../../canvas/src/comments.sql"))
        .unwrap();
    for (thread, view) in [
        ("cth_aaaaaaaaaa", "base".into()),
        ("cth_bbbbbbbbbb", format!("task:{tid}")),
        ("cth_cccccccccc", "task:t-20261214-100000-bbbb".into()),
    ] {
        let mut a = anchor.clone();
        a["view"] = view.into();
        db.execute("INSERT INTO canvas_threads(id,project_id,view,file,board,anchor,state,delivery,created_at,updated_at) VALUES(?,?,?,'one.html','one',?,'open','delivered',1,1)",rusqlite::params![thread,id,a["view"].as_str(),a.to_string()]).unwrap();
        db.execute("INSERT INTO canvas_comments(id,thread_id,author,text,at,seq,sent,delivered) VALUES(?,?,'human','sent comment',1,1,1,1)",rusqlite::params![format!("{thread}-comment"),thread]).unwrap();
    }
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", tid);
    let mut rpc = sb.stdio();
    rpc_ok(&mut rpc, "hello", json!({"protocol":3}));
    let list = rpc_ok(&mut rpc, "canvas.comment.list", json!({"id":id}));
    assert_eq!(list["threads"].as_array().unwrap().len(), 2);
    assert_eq!(list["threads"][0]["id"], "cth_aaaaaaaaaa");
    assert_eq!(list["threads"][1]["id"], "cth_bbbbbbbbbb");
    assert!(
        rpc.call(
            "canvas.comment.reply",
            json!({"thread":"cth_cccccccccc","text":"no"})
        )
        .get("error")
        .is_some()
    );
    db.execute(
        "UPDATE canvas_threads SET sent_to=? WHERE id='cth_cccccccccc'",
        [format!("task:{tid}")],
    )
    .unwrap();
    assert_eq!(
        rpc_ok(&mut rpc, "canvas.comment.list", json!({"id":id}))["threads"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    rpc_ok(
        &mut rpc,
        "canvas.comment.reply",
        json!({"thread":"cth_cccccccccc","text":"received"}),
    );
    assert!(ok(&sb, &s, "canvas.project.get", json!({"id":id}))["project"].is_object());
}
#[test]
fn a_session_inbox_receipt_settles_the_queued_batch_on_the_next_tick() {
    let (mut sb, s, id, anchor) = fixture();
    sb.set_env("PACER_PLANNER_SESSION", "codex:canvas-session");
    let mut rpc = sb.stdio();
    rpc_ok(&mut rpc, "hello", json!({"protocol":3}));
    let a = rpc_ok(&mut rpc, "canvas.attach", json!({"id":id}));
    ok(
        &sb,
        &s,
        "canvas.comment.add",
        json!({"id":id,"anchor":anchor,"text":"inbox comment"}),
    );
    let sent = ok(&sb, &s, "canvas.comment.send", json!({"id":id}));
    assert_eq!(sent["batches"][0]["path"], "queued");
    let inbox = rpc_ok(&mut rpc, "msg.inbox", json!({}));
    let messages = inbox["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1, "{inbox}");
    assert!(
        messages[0]["body"]
            .as_str()
            .unwrap()
            .contains(sent["threads"][0]["id"].as_str().unwrap())
    );
    rpc_ok(&mut rpc, "msg.read", json!({"ids":[messages[0]["id"]]}));
    let start = std::time::Instant::now();
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    loop {
        let state: String = db
            .query_row("SELECT state FROM canvas_batches", [], |r| r.get(0))
            .unwrap();
        if state == "delivered" {
            break;
        }
        assert!(start.elapsed().as_secs() < 6, "batch never settled");
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    let listed = rpc_ok(
        &mut rpc,
        "canvas.comment.list",
        json!({"id":id,"lease":a["attachment"]["lease"]}),
    );
    assert_eq!(listed["threads"][0]["delivery"], "read");
    assert_eq!(
        rpc_ok(&mut rpc, "msg.inbox", json!({}))["messages"],
        json!([])
    );
}

#[test]
fn background_closed_recipient_keeps_queued_reason_without_delegating() {
    let (sb, s, id, anchor) = fixture();
    ok(
        &sb,
        &s,
        "canvas.comment.add",
        json!({"id":id,"anchor":anchor,"text":"remain queued"}),
    );
    ok(&sb, &s, "canvas.comment.send", json!({"id":id}));
    let tid = "t-20261214-110000-abcd";
    pacer_store::TaskStore::open(sb.pacer_home()).unwrap().insert(&json!({"id":tid,"rev":1,"state":"stopped","createdAt":1.0,"brief":{"repo":sb.repo(),"goal":"closed"},"attempts":[]}),1.0).unwrap();
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.execute("INSERT INTO canvas_attachments(project_id,view,lease,participant,task_id,attached_at,last_seen_at) VALUES(?,'base','closed-lease',?,?,1,1)",rusqlite::params![id,format!("task:{tid}"),tid]).unwrap();
    assert!(sb.wait_until(std::time::Duration::from_secs(6), || {
        db.query_row("SELECT error FROM canvas_batches", [], |r| {
            r.get::<_, Option<String>>(0)
        })
        .unwrap()
        .as_deref()
            == Some("The attached task is closed. Send these comments to a new agent.")
    }));
    std::thread::sleep(std::time::Duration::from_millis(350));
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        db.query_row("SELECT state FROM canvas_batches", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "queued"
    );
}
#[cfg(feature = "test-seams")]
fn wait_count(db: &rusqlite::Connection) -> i64 {
    db.query_row("SELECT COUNT(*) FROM canvas_native_waits", [], |r| r.get(0))
        .unwrap()
}
#[cfg(feature = "test-seams")]
fn open_wait(sb: &Sandbox, id: &str, lease: &Value) -> pacer_acceptance::Rpc {
    let mut rpc = sb.stdio();
    rpc_ok(&mut rpc, "hello", json!({"protocol":3}));
    rpc.send_line(&json!({"jsonrpc":"2.0","id":100,"method":"canvas.comment.wait","params":{"id":id,"lease":lease,"timeout_s":600}}).to_string());
    rpc
}
#[cfg(feature = "test-seams")]
#[test]
fn wait_heartbeat_dead_door_reclamation_and_foreign_refusal() {
    let (mut sb, _s, id, _) = fixture();
    let mut holder = sb.stdio();
    rpc_ok(&mut holder, "hello", json!({"protocol":3}));
    let a = rpc_ok(&mut holder, "canvas.attach", json!({"id":id}));
    let lease = &a["attachment"]["lease"];
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    let mut waits = Vec::new();
    for n in 1..=4 {
        waits.push(open_wait(&sb, &id, lease));
        assert!(sb.wait_until(std::time::Duration::from_secs(3), || wait_count(&db) == n));
    }
    let before: f64 = db
        .query_row(
            "SELECT MIN(last_seen_at) FROM canvas_native_waits",
            [],
            |r| r.get(0),
        )
        .unwrap();
    sb.advance_clock(31.0);
    assert!(sb.wait_until(std::time::Duration::from_secs(3), || {
        db.query_row(
            "SELECT MIN(last_seen_at) FROM canvas_native_waits",
            [],
            |r| r.get::<_, f64>(0),
        )
        .unwrap()
            >= before + 30.0
    }));
    sb.set_env("PACER_PLANNER_SESSION", "codex:foreign");
    let mut foreign = sb.stdio();
    rpc_ok(&mut foreign, "hello", json!({"protocol":3}));
    assert_eq!(
        foreign.call(
            "canvas.comment.wait",
            json!({"id":id,"lease":lease,"timeout_s":1})
        )["error"]["data"]["code"],
        "not_allowed"
    );
    assert_eq!(wait_count(&db), 4);
    // Killing a door cannot run the future's drop guard; its shared row persists until stale.
    drop(waits.pop());
    assert_eq!(wait_count(&db), 4);
    assert_eq!(
        holder.call(
            "canvas.comment.wait",
            json!({"id":id,"lease":lease,"timeout_s":1})
        )["error"]["data"]["code"],
        "conflict"
    );
    sb.advance_clock(61.0);
    // Let every surviving door heartbeat before admitting a replacement.
    assert!(sb.wait_until(std::time::Duration::from_secs(3), || {
        db.query_row(
            "SELECT COUNT(*) FROM canvas_native_waits WHERE last_seen_at>=?",
            [before + 90.0],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
            == 3
    }));
    sb.unset_env("PACER_PLANNER_SESSION");
    let mut replacement = open_wait(&sb, &id, lease);
    assert!(sb.wait_until(std::time::Duration::from_secs(3), || {
        wait_count(&db) == 4
            && db
                .query_row(
                    "SELECT MIN(last_seen_at) FROM canvas_native_waits",
                    [],
                    |r| r.get::<_, f64>(0),
                )
                .unwrap()
                >= before + 90.0
    }));
    assert_eq!(
        holder.call(
            "canvas.comment.wait",
            json!({"id":id,"lease":lease,"timeout_s":1})
        )["error"]["data"]["code"],
        "conflict"
    );
    // Lease revocation wakes all doors and clears their own rows.
    db.execute("DELETE FROM canvas_attachments WHERE project_id=?", [&id])
        .unwrap();
    for rpc in waits.iter_mut().chain(std::iter::once(&mut replacement)) {
        assert_eq!(
            rpc.read(std::time::Duration::from_secs(3)).unwrap()["error"]["data"]["code"],
            "not_allowed"
        );
    }
    assert_eq!(wait_count(&db), 0);
}
#[cfg(feature = "test-seams")]
#[test]
fn work_grant_revoked_during_wait_refuses_and_cleans_slot() {
    let (mut sb, _s, id, _) = fixture();
    let tid = "t-20261214-120000-abcd";
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    store.insert(&json!({"id":tid,"rev":1,"state":"running","createdAt":now,"brief":{"repo":sb.repo(),"goal":"wait"},"attempts":[],"worktree":sb.repo(),"executor":"fixture"}),now).unwrap();
    let mut state = pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    state.tasks.connection().unwrap().execute("INSERT INTO work_nodes(task_id,parent_id,root_id,depth,options,dependencies) VALUES(?,NULL,?,0,?, '[]')",rusqlite::params![tid,tid,json!({"allowDelegation":true}).to_string()]).unwrap();
    let token =
        pacer_lifecycle::work_grants::issue_work_grant(store.connection().unwrap(), tid, 1, now)
            .unwrap();
    sb.set_env("PACER_WORK_GRANT", &token);
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", tid);
    let mut holder = sb.stdio();
    rpc_ok(&mut holder, "hello", json!({"protocol":3}));
    let a = rpc_ok(&mut holder, "canvas.attach", json!({"id":id}));
    let mut waiting = open_wait(&sb, &id, &a["attachment"]["lease"]);
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    assert!(sb.wait_until(std::time::Duration::from_secs(3), || wait_count(&db) == 1));
    db.execute("UPDATE work_grants SET revoked=1", []).unwrap();
    assert_eq!(
        waiting.read(std::time::Duration::from_secs(3)).unwrap()["error"]["data"]["code"],
        "not_allowed"
    );
    assert_eq!(wait_count(&db), 0);
}

#[cfg(unix)]
#[test]
fn direct_lane_reaches_the_pty_and_controller_contention_falls_back() {
    use std::time::Duration;
    let (mut sb, s, id, anchor) = fixture();
    let run = sb.scratch("lane");

    let capture = run.join("captured-input");
    sb.stub_script(
        "canvas-input",
        "#!/bin/sh\nwhile IFS= read -r line; do printf '%s\\n' \"$line\" >> \"$CAPTURE\"; done\n",
    );
    sb.set_env("CAPTURE", capture.to_str().unwrap());
    fs::write(run.join("session.json"),json!({"argv":[sb.stubs_dir().join("canvas-input")],"cwd":sb.repo(),"interactive":true,"pacerHome":sb.pacer_home()}).to_string()).unwrap();
    fs::write(run.join("interactive.json"), "{}").unwrap();
    let _host = sb.session(&run);
    assert!(
        sb.wait_until(Duration::from_secs(6), || run.join("session.sock").exists()
            || run.join("session.sock.path").exists())
    );
    let tid = "t-20261214-140000-abcd";
    pacer_store::TaskStore::open(sb.pacer_home()).unwrap().insert(&json!({"id":tid,"rev":1,"state":"running","createdAt":1.0,"interactionMode":"conversation","brief":{"repo":sb.repo(),"goal":"PTY fixture"},"attempts":[],"run":{"dir":run,"pid":_host.pid()}}),1.0).unwrap();
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.execute_batch(include_str!("../../canvas/src/comments.sql"))
        .unwrap();
    db.execute("INSERT INTO canvas_attachments(project_id,view,lease,participant,task_id,attached_at,last_seen_at) VALUES(?,'base','pty-lease',?,?,1,1)",rusqlite::params![id,format!("task:{tid}"),tid]).unwrap();
    ok(
        &sb,
        &s,
        "canvas.comment.add",
        json!({"id":id,"anchor":anchor,"text":"actual PTY input"}),
    );
    let sent = ok(&sb, &s, "canvas.comment.send", json!({"id":id}));
    assert_eq!(sent["batches"][0]["path"], "lane", "{sent}");
    assert_eq!(sent["threads"][0]["delivery"], "delivered");
    assert!(sb.wait_until(Duration::from_secs(3), || {
        fs::read_to_string(&capture)
            .unwrap_or_default()
            .contains("actual PTY input")
    }));
    assert_eq!(
        db.query_row("SELECT state FROM canvas_batches", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "delivered"
    );
    let before_scoped = fs::read(&capture).unwrap();
    for (name, value) in [
        ("PACER_ROLE", "executor".to_owned()),
        ("PACER_ROLE", "orchestrator".to_owned()),
        ("PACER_WORK_GRANT", format!("pwg_{}", "a".repeat(64))),
        ("PACER_RUN_GRANT", format!("prg_{}", "a".repeat(64))),
        ("PACER_ASSISTANT_GRANT", format!("pag_{}", "a".repeat(64))),
        ("PACER_ENFORCEMENT_TOKEN", "fixture-enforcement".to_owned()),
    ] {
        sb.set_env(name, &value);
        // C1's CLI gate refuses assistant credentials before opening stdio.
        if name == "PACER_ASSISTANT_GRANT" {
            let refused = sb.cli(&["api", "--stdio"]);
            assert_eq!(refused.code, 2, "{refused:?}");
            assert!(refused.stderr.contains("assistant grant"), "{refused:?}");
            sb.unset_env(name);
            continue;
        }
        let mut scoped = sb.stdio();
        rpc_ok(&mut scoped, "hello", json!({"protocol":3}));
        let reply = scoped.call(
            "task.send",
            json!({"id":tid,"text":"must not type","force":true}),
        );
        assert_eq!(
            reply["error"]["data"]["code"], "not_allowed",
            "{name}: {reply}"
        );
        sb.unset_env(name);
    }
    assert_eq!(fs::read(&capture).unwrap(), before_scoped);
    // Protocol-3 stdio must use the same native PTY lane with the core off.
    let mut rpc = sb.stdio();
    rpc_ok(&mut rpc, "hello", json!({"protocol":3}));
    rpc_ok(
        &mut rpc,
        "task.send",
        json!({"id":tid,"text":"stdio reaches the same PTY","force":true}),
    );
    assert!(sb.wait_until(Duration::from_secs(3), || {
        fs::read_to_string(&capture)
            .unwrap_or_default()
            .contains("stdio reaches the same PTY")
    }));
    // task.send's cooperative driving lease is shared with canvas's lane sender.
    ok(
        &sb,
        &s,
        "task.send",
        json!({"id":tid,"text":"controller owns the lane","force":true}),
    );
    assert!(sb.wait_until(Duration::from_secs(3), || {
        fs::read_to_string(&capture)
            .unwrap_or_default()
            .contains("controller owns the lane")
    }));
    let bytes = fs::read(&capture).unwrap();
    ok(
        &sb,
        &s,
        "canvas.comment.add",
        json!({"id":id,"anchor":anchor,"text":"held terminal goes to inbox"}),
    );
    let fallback = ok(&sb, &s, "canvas.comment.send", json!({"id":id}));
    assert_eq!(fallback["batches"][0]["path"], "queued", "{fallback}");
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM messages WHERE recipient=?",
            [format!("task:{tid}")],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(fs::read(&capture).unwrap(), bytes);
    // A session disappearing after route selection rolls back the lease and uses messaging.
    let previous = json!({"by":"canvas","at":1.0});
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .update_current(tid, 2.0, |t| {
            t["driving"] = previous.clone();
            Ok(())
        })
        .unwrap();
    fs::write(
        run.join("session.sock.path"),
        run.join("missing.sock").to_string_lossy().as_bytes(),
    )
    .unwrap();
    ok(
        &sb,
        &s,
        "canvas.comment.add",
        json!({"id":id,"anchor":anchor,"text":"unavailable socket falls back"}),
    );
    let unavailable = ok(&sb, &s, "canvas.comment.send", json!({"id":id}));
    assert_eq!(unavailable["batches"][0]["path"], "queued", "{unavailable}");
    let task = pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .read(tid)
        .unwrap()
        .unwrap();
    assert_eq!(task["driving"], previous);
    assert_eq!(fs::read(&capture).unwrap(), bytes);
}

#[cfg(unix)]
#[test]
fn negative_final_expired_unused_is_conflict_and_canvas_falls_back() {
    negative_final_ack("expired-unused", "conflict");
}

#[cfg(unix)]
#[test]
fn negative_final_expired_is_unavailable_and_canvas_falls_back() {
    negative_final_ack("expired", "unavailable");
}

// A real PTY host supplies liveness; a scripted protocol-1.2 socket supplies the
// final acknowledgement deterministically, after observing paste, Enter and done.
#[cfg(unix)]
fn negative_final_ack(cause: &'static str, code: &str) {
    use std::{
        io::{Read, Write},
        os::unix::net::{UnixListener, UnixStream},
        time::Duration,
    };
    let (sb, s, id, anchor) = fixture();
    let run = sb.scratch("negative-ack");
    sb.stub_script(
        "canvas-input",
        "#!/bin/sh\nwhile IFS= read -r line; do :; done\n",
    );
    fs::write(run.join("session.json"),json!({"argv":[sb.stubs_dir().join("canvas-input")],"cwd":sb.repo(),"interactive":true,"pacerHome":sb.pacer_home()}).to_string()).unwrap();
    fs::write(run.join("interactive.json"), "{}").unwrap();
    let host = sb.session(&run);
    assert!(
        sb.wait_until(Duration::from_secs(6), || run.join("session.sock").exists()
            || run.join("session.sock.path").exists())
    );
    let tid = "t-20261214-150000-abcd";
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let previous = json!({"by":"previous","at":1.0});
    store.insert(&json!({"id":tid,"rev":1,"state":"running","createdAt":1.0,"interactionMode":"conversation","brief":{"repo":sb.repo(),"goal":"negative acknowledgement fixture"},"attempts":[],"driving":previous,"run":{"dir":run,"pid":host.pid()}}),1.0).unwrap();
    // Keep the Unix socket name short on macOS; TempDir owns only this fixture.
    let sockets = tempfile::tempdir().unwrap();
    let socket = sockets.path().join("ack.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    fs::write(run.join("session.sock.path"), socket.to_str().unwrap()).unwrap();
    let scripted = std::thread::spawn(move || {
        fn frame(stream: &mut UnixStream) -> (u8, Vec<u8>) {
            let mut header = [0; 5];
            stream.read_exact(&mut header).unwrap();
            let size = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
            assert!(size < 65536);
            let mut data = vec![0; size];
            stream.read_exact(&mut data).unwrap();
            (header[0], data)
        }
        fn send(stream: &mut UnixStream, kind: u8, body: Value) {
            let data = body.to_string().into_bytes();
            stream.write_all(&[kind]).unwrap();
            stream
                .write_all(&(data.len() as u32).to_be_bytes())
                .unwrap();
            stream.write_all(&data).unwrap();
        }
        let mut pastes = Vec::new();
        for _ in 0..2 {
            let until = std::time::Instant::now() + Duration::from_secs(15);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            std::time::Instant::now() < until,
                            "missing delivery connection"
                        );
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            assert_eq!(frame(&mut stream).0, 1);
            send(&mut stream, 5, json!({"versions":[1,2]}));
            let (kind, body) = frame(&mut stream);
            assert_eq!(
                (kind, serde_json::from_slice::<Value>(&body).unwrap()),
                (13, json!({}))
            );
            send(&mut stream, 14, json!({}));
            let (kind, paste) = frame(&mut stream);
            assert_eq!(kind, 10);
            assert!(paste.starts_with(b"\x1b[200~") && paste.ends_with(b"\x1b[201~"));
            pastes.push(String::from_utf8(paste).unwrap());
            assert_eq!(frame(&mut stream), (10, b"\r".to_vec()));
            let (kind, body) = frame(&mut stream);
            assert_eq!(
                (kind, serde_json::from_slice::<Value>(&body).unwrap()),
                (13, json!({"done":true}))
            );
            send(
                &mut stream,
                15,
                json!({"ok":false,"cause":cause,"reason":"scripted window expiry"}),
            );
        }
        pastes
    });
    let reply = request(
        &sb,
        &s,
        "task.send",
        json!({"id":tid,"text":"public acknowledgement probe"}),
    );
    // Finish both connections before asserting the code, so the failing pre-fix
    // regression also verifies canvas fallback and joins its scripted host.
    let returned_code = reply.json()["error"]["code"].clone();
    assert_eq!(store.read(tid).unwrap().unwrap()["driving"], previous);
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.execute_batch(include_str!("../../canvas/src/comments.sql"))
        .unwrap();
    db.execute("INSERT INTO canvas_attachments(project_id,view,lease,participant,task_id,attached_at,last_seen_at) VALUES(?,'base','ack-lease',?,?,1,1)",rusqlite::params![id,format!("task:{tid}"),tid]).unwrap();
    ok(
        &sb,
        &s,
        "canvas.comment.add",
        json!({"id":id,"anchor":anchor,"text":"negative acknowledgement falls back"}),
    );
    let fallback = ok(&sb, &s, "canvas.comment.send", json!({"id":id}));
    let pastes = scripted.join().unwrap();
    assert_eq!(pastes.len(), 2);
    assert!(pastes[0].contains("public acknowledgement probe"));
    assert!(pastes[1].contains("negative acknowledgement falls back"));
    assert_eq!(fallback["batches"][0]["path"], "queued", "{fallback}");
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM messages WHERE recipient=?",
            [format!("task:{tid}")],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert_eq!(store.read(tid).unwrap().unwrap()["driving"], previous);
    assert_eq!(returned_code, code, "cause={cause}: {}", reply.body);
}
