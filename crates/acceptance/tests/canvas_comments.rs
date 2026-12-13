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
    sb.advance_clock(301.0);
    drop(s);
    let s = sb.serve();
    let mut rpc = sb.stdio();
    rpc_ok(&mut rpc, "hello", json!({"protocol":3}));
    let a = rpc_ok(&mut rpc, "canvas.attach", json!({"id":id}));
    let wait = rpc_ok(
        &mut rpc,
        "canvas.comment.wait",
        json!({"id":id,"lease":a["attachment"]["lease"],"timeout_s":1}),
    );
    assert_eq!(wait["threads"].as_array().unwrap().len(), 1);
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
