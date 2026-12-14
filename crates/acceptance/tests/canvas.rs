#![allow(clippy::unwrap_used)]
//! S6.C1: real core-off doors, disk edits, outbox and scheduler. Every file/process
//! belongs to Sandbox; no agent is launched and Service's drop guard stops serve.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
fn off() -> Sandbox {
    Sandbox::new(Opts::core_off())
}
fn ok(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = sb.http(s, op, p);
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}
fn refused(sb: &Sandbox, s: &Service, op: &str, p: Value, code: &str) {
    let r = sb.http(s, op, p);
    assert!(r.status >= 400, "{op}: {}", r.body);
    assert_eq!(r.json()["error"]["code"], code, "{}", r.body);
}
fn id(s: &Value) -> &str {
    s["project"]["id"].as_str().unwrap()
}
fn rev(s: &Value) -> i64 {
    s["project"]["rev"].as_i64().unwrap()
}
fn index(root: &Path) {
    fs::create_dir_all(root).unwrap();
    fs::write(root.join("canvas.json"),json!({"v":1,"name":"Design","boards":[{"id":"one","file":"one.html","title":"One","x":0,"y":0,"w":320,"h":600,"status":"draft"}]}).to_string()).unwrap();
    fs::write(root.join("one.html"), "first").unwrap();
}
fn root(sb: &Sandbox) -> PathBuf {
    sb.repo().join("design")
}
fn open(sb: &Sandbox, s: &Service, root: &Path) -> Value {
    ok(sb, s, "canvas.project.open", json!({"path":root}))
}
fn git(sb: &Sandbox, args: &[&str]) {
    let out = Command::new("/usr/bin/git")
        .args(args)
        .current_dir(sb.repo())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", sb.home())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
#[test]
fn c1_missing_create_conflict_close_reopen() {
    let sb = off();
    let s = sb.serve();
    fs::create_dir_all(root(&sb)).unwrap();
    refused(
        &sb,
        &s,
        "canvas.project.open",
        json!({"path":root(&sb)}),
        "not_found",
    );
    let state = ok(
        &sb,
        &s,
        "canvas.project.create",
        json!({"path":root(&sb),"name":"Design"}),
    );
    assert_eq!(state["boards"], json!([]));
    refused(
        &sb,
        &s,
        "canvas.project.create",
        json!({"path":root(&sb),"name":"Design"}),
        "conflict",
    );
    ok(&sb, &s, "canvas.project.close", json!({"id":id(&state)}));
    let again = open(&sb, &s, &root(&sb));
    assert_eq!(id(&state), id(&again));
    let list = ok(&sb, &s, "canvas.project.list", json!({}));
    assert_eq!(list["projects"].as_array().unwrap().len(), 1);
}
#[test]
fn c2_main_and_task_worktree_are_one_project_with_two_views() {
    let mut sb = off();
    let base = root(&sb);
    index(&base);
    let work = sb.home().join("task-worktree");
    git(
        &sb,
        &[
            "worktree",
            "add",
            "-b",
            "canvas-task",
            work.to_str().unwrap(),
        ],
    );
    index(&work.join("design"));
    fs::write(work.join("design/one.html"), "incoming").unwrap();
    pacer_store::TaskStore::open(sb.pacer_home()).unwrap().insert(&json!({"id":"t-20261211-100000-aaaa","rev":1,"state":"done","createdAt":1.0,"brief":{"repo":sb.repo(),"goal":"design"},"attempts":[],"worktree":work,"executor":"fixture"}),1.0).unwrap();
    let s = sb.serve();
    let first = open(&sb, &s, &base);
    let other = open(&sb, &s, &work.join("design"));
    assert_eq!(id(&first), id(&other));
    assert_eq!(other["views"].as_array().unwrap().len(), 2);
    assert_eq!(other["boards"][1]["incoming"], true);
    // A real stdio executor session, without a work grant (finding 10 remains).
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", "t-20261211-100000-aaaa");
    let mut rpc = sb.stdio();
    assert!(rpc.call("hello", json!({"protocol":3}))["error"].is_null());
    let own = rpc.call("canvas.board.get", json!({"id":id(&first),"board":"one"}));
    assert_eq!(
        own["result"]["view"], "task:t-20261211-100000-aaaa",
        "{own}"
    );
    let denied = rpc.call("canvas.project.close", json!({"id":id(&first)}));
    assert_eq!(denied["error"]["data"]["code"], "not_allowed", "{denied}");
    let denied = rpc.call("canvas.project.open", json!({"path":base}));
    assert_eq!(denied["error"]["data"]["code"], "not_allowed", "{denied}");
    drop(rpc);
    let repo = ok(&sb, &s, "repo.add", json!({"path":sb.repo()}));
    refused(
        &sb,
        &s,
        "repo.remove",
        json!({"key":repo["key"]}),
        "conflict",
    );
}
#[test]
fn c3_revisions_restore_and_corrupt_blob_refusal() {
    let sb = off();
    let root = root(&sb);
    index(&root);
    let s = sb.serve();
    let first = open(&sb, &s, &root);
    fs::write(root.join("one.html"), "second").unwrap();
    let second = open(&sb, &s, &root);
    let history = ok(
        &sb,
        &s,
        "canvas.board.revisions",
        json!({"id":id(&first),"board":"one"}),
    );
    assert_eq!(history["revisions"].as_array().unwrap().len(), 2);
    let hash = first["boards"][0]["hash"].as_str().unwrap();
    assert_eq!(hash, format!("{:x}", Sha256::digest(b"first")));
    let restored = ok(
        &sb,
        &s,
        "canvas.board.restore",
        json!({"id":id(&first),"board":"one","hash":hash,"expect_rev":rev(&second)}),
    );
    assert_eq!(fs::read(root.join("one.html")).unwrap(), b"first");
    let history = ok(
        &sb,
        &s,
        "canvas.board.revisions",
        json!({"id":id(&first),"board":"one"}),
    );
    assert_eq!(history["revisions"][2]["author"], "restore");
    fs::write(
        sb.pacer_home()
            .join("canvas/blobs")
            .join(&hash[..2])
            .join(hash),
        "damaged",
    )
    .unwrap();
    fs::write(root.join("one.html"), "untouched").unwrap();
    refused(
        &sb,
        &s,
        "canvas.board.restore",
        json!({"id":id(&first),"board":"one","hash":hash,"expect_rev":rev(&restored)}),
        "not_found",
    );
    assert_eq!(fs::read(root.join("one.html")).unwrap(), b"untouched");
}
#[test]
fn c4_symlink_and_oversize_are_not_read_or_revisioned() {
    let sb = off();
    let root = root(&sb);
    index(&root);
    let outside = sb.home().join("outside.html");
    fs::write(&outside, "outside secret").unwrap();
    fs::remove_file(root.join("one.html")).unwrap();
    symlink(&outside, root.join("one.html")).unwrap();
    let s = sb.serve();
    let state = open(&sb, &s, &root);
    assert_eq!(state["boards"][0]["problem"], "missing_file");
    assert!(state["boards"][0]["hash"].is_null());
    let revisions = ok(
        &sb,
        &s,
        "canvas.board.revisions",
        json!({"id":id(&state),"board":"one"}),
    );
    assert_eq!(revisions["revisions"], json!([]));
    let secret_hash = format!("{:x}", Sha256::digest(b"outside secret"));
    assert!(
        !sb.pacer_home()
            .join("canvas/blobs")
            .join(&secret_hash[..2])
            .join(&secret_hash)
            .exists()
    );
    let token = "ab".repeat(32);
    let session_hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    fs::create_dir_all(sb.pacer_home().join("app")).unwrap();
    fs::write(
        sb.pacer_home().join("app/sessions.json"),
        json!([{"hash":session_hash,"expiresAt":4102444800.0}]).to_string(),
    )
    .unwrap();
    let body = json!({"id":id(&state),"board":"one","status":"approved","expect_rev":rev(&state)})
        .to_string();
    let refused_read = sb.http_request(
        &s,
        "POST",
        "/v3/ops/canvas.board.set",
        &[
            ("content-type", "application/json"),
            ("x-pacer-session", &token),
        ],
        Some(body.as_bytes()),
    );
    assert_eq!(
        refused_read.json()["error"]["code"],
        "invalid_input",
        "{}",
        refused_read.body
    );
    fs::remove_file(root.join("one.html")).unwrap();
    let f = fs::File::create(root.join("one.html")).unwrap();
    f.set_len(5 * 1024 * 1024 + 1).unwrap();
    let state = open(&sb, &s, &root);
    assert_eq!(state["boards"][0]["problem"], "too_large");
    assert_eq!(fs::read(outside).unwrap(), b"outside secret");
}
fn person(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let token = "ab".repeat(32);
    let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    let app = sb.pacer_home().join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(
        app.join("sessions.json"),
        json!([{"hash":hash,"expiresAt":4102444800.0}]).to_string(),
    )
    .unwrap();
    let body = p.to_string();
    let r = sb.http_request(
        s,
        "POST",
        &format!("/v3/ops/{op}"),
        &[
            ("content-type", "application/json"),
            ("x-pacer-session", &token),
        ],
        Some(body.as_bytes()),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    r.json()["result"].clone()
}
#[test]
fn c5_stale_revision_conflicts_and_only_person_can_approve() {
    let sb = off();
    let root = root(&sb);
    index(&root);
    let s = sb.serve();
    let state = open(&sb, &s, &root);
    let changed = ok(
        &sb,
        &s,
        "canvas.board.set",
        json!({"id":id(&state),"board":"one","title":"Changed","expect_rev":rev(&state)}),
    );
    refused(
        &sb,
        &s,
        "canvas.board.set",
        json!({"id":id(&state),"board":"one","title":"Stale","expect_rev":rev(&state)}),
        "conflict",
    );
    refused(
        &sb,
        &s,
        "canvas.board.set",
        json!({"id":id(&state),"board":"one","status":"approved","expect_rev":rev(&changed)}),
        "not_allowed",
    );
    let approved = person(
        &sb,
        &s,
        "canvas.board.set",
        json!({"id":id(&state),"board":"one","status":"approved","expect_rev":rev(&changed)}),
    );
    assert_eq!(approved["boards"][0]["status"], "approved");
    let cleared = person(
        &sb,
        &s,
        "canvas.board.set",
        json!({"id":id(&state),"board":"one","status":"ready","expect_rev":rev(&approved)}),
    );
    let mut idx: Value =
        serde_json::from_slice(&fs::read(root.join("canvas.json")).unwrap()).unwrap();
    idx["boards"][0]["status"] = "approved".into();
    fs::write(root.join("canvas.json"), idx.to_string()).unwrap();
    let current = open(&sb, &s, &root);
    assert_eq!(current["boards"][0]["status"], "ready");
    assert!(rev(&current) > rev(&cleared));
}
fn ctx(sb: &Sandbox) -> pacer_foundation::Ctx {
    pacer_foundation::Ctx::with(sb.home(), sb.pacer_home(), Default::default(), 1.0)
}
fn changes(sb: &Sandbox, hash: &str) -> Vec<Value> {
    pacer_store::outbox::read_outbox_since(&ctx(sb), 0.0)
        .unwrap()
        .into_iter()
        .filter(|e| {
            e["envelope"]["data"]["kind"] == "canvas_board"
                && e["envelope"]["data"]["value"]["hash"] == hash
        })
        .collect()
}
#[test]
fn c6_disk_edit_publishes_once_from_watcher_without_a_read() {
    let sb = off();
    let root = root(&sb);
    index(&root);
    let s = sb.serve();
    open(&sb, &s, &root);
    // Give the scheduler one short turn to install its new root watch.
    std::thread::sleep(Duration::from_millis(300));
    fs::write(root.join("one.html"), "watched").unwrap();
    let hash = format!("{:x}", Sha256::digest(b"watched"));
    let start = Instant::now();
    while changes(&sb, &hash).is_empty() && start.elapsed() < Duration::from_millis(1500) {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        changes(&sb, &hash).len(),
        1,
        "watch missed edit in {:?}",
        start.elapsed()
    );
    assert!(
        start.elapsed() < Duration::from_millis(1500),
        "watcher exceeded TS latency bound"
    );
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(changes(&sb, &hash).len(), 1);
}
#[cfg(feature = "test-seams")]
#[test]
fn c6_lost_watch_events_are_caught_by_five_second_poll_with_clock_seam() {
    let mut sb = off();
    sb.set_env("PACER_TEST_CANVAS_LOST_EVENTS", "1");
    let root = root(&sb);
    index(&root);
    let s = sb.serve();
    open(&sb, &s, &root);
    std::thread::sleep(Duration::from_millis(200));
    fs::write(root.join("one.html"), "polled").unwrap();
    let hash = format!("{:x}", Sha256::digest(b"polled"));
    sb.advance_clock(6.0);
    let start = Instant::now();
    while changes(&sb, &hash).is_empty() && start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(changes(&sb, &hash).len(), 1);
}
#[test]
fn c7_export_refuses_bad_targets_copies_assets_and_omits_unsent_comments() {
    let sb = off();
    let root = root(&sb);
    index(&root);
    fs::create_dir(root.join("system")).unwrap();
    fs::write(root.join("system/font.woff"), "font").unwrap();
    let s = sb.serve();
    let state = open(&sb, &s, &root);
    let out = sb.home().join("export");
    refused(
        &sb,
        &s,
        "canvas.project.export",
        json!({"id":id(&state),"out":root.join("nested")}),
        "invalid_input",
    );
    fs::create_dir(&out).unwrap();
    fs::write(out.join("occupied"), "keep").unwrap();
    refused(
        &sb,
        &s,
        "canvas.project.export",
        json!({"id":id(&state),"out":out}),
        "conflict",
    );
    fs::remove_file(out.join("occupied")).unwrap();
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    db.execute_batch("CREATE TABLE canvas_threads(id TEXT,project_id TEXT,anchor TEXT,state TEXT,delivery TEXT,rev INTEGER,created_at REAL,updated_at REAL);CREATE TABLE canvas_comments(id TEXT,thread_id TEXT,author TEXT,text TEXT,at REAL,revision TEXT,seq INTEGER,sent INTEGER);").unwrap();
    db.execute(
        "INSERT INTO canvas_threads VALUES('thread',?1,?2,'open','queued',1,1,1)",
        rusqlite::params![
            id(&state),
            json!({"view":"base","board":"one","file":"one.html","boardX":0,"boardY":0})
                .to_string()
        ],
    )
    .unwrap();
    db.execute_batch("INSERT INTO canvas_comments VALUES('sent','thread','human','public',1,NULL,1,1);INSERT INTO canvas_comments VALUES('unsent','thread','human','private draft',2,NULL,2,0);").unwrap();
    let result = ok(
        &sb,
        &s,
        "canvas.project.export",
        json!({"id":id(&state),"out":out}),
    );
    assert_eq!(result["files"], 4);
    assert!(out.join("canvas.json").exists());
    assert_eq!(fs::read(out.join("one.html")).unwrap(), b"first");
    assert_eq!(fs::read(out.join("system/font.woff")).unwrap(), b"font");
    let comments = fs::read_to_string(out.join("comments.json")).unwrap();
    assert!(comments.contains("public"));
    assert!(!comments.contains("private draft"));
}

#[test]
fn c4_real_fifo_and_socket_are_skipped_without_blocking_scan_or_export() {
    use nix::{sys::stat::Mode, unistd::mkfifo};
    use std::os::unix::net::UnixListener;
    let sb = off();
    let root = root(&sb);
    index(&root);
    fs::remove_file(root.join("one.html")).unwrap();
    mkfifo(&root.join("one.html"), Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
    fs::create_dir(root.join("system")).unwrap();
    mkfifo(&root.join("system/pipe"), Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
    // Keep the Unix socket path short enough on macOS, still inside the sandbox.
    let _socket = UnixListener::bind(root.join("system/sock")).unwrap();
    let s = sb.serve();
    let state = open(&sb, &s, &root);
    assert_eq!(state["boards"][0]["problem"], "missing_file");
    let revisions = ok(
        &sb,
        &s,
        "canvas.board.revisions",
        json!({"id":id(&state),"board":"one"}),
    );
    assert_eq!(revisions["revisions"], json!([]));
    fs::remove_file(root.join("one.html")).unwrap();
    fs::write(root.join("one.html"), "regular").unwrap();
    let out = sb.home().join("export-special");
    let result = ok(
        &sb,
        &s,
        "canvas.project.export",
        json!({"id":id(&state),"out":out}),
    );
    assert_eq!(result["files"], 3);
    assert!(!out.join("system/pipe").exists());
    assert!(!out.join("system/sock").exists());
}

#[test]
fn c1_core_on_forwards_all_thirteen_operations_over_http_and_stdio() {
    // The harness fake core is a sentinel on the TS side of the forwarding boundary.
    let sb = Sandbox::new(Opts::core_on());
    let s = sb.serve();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol":3}));
    for op in [
        "canvas.project.open",
        "canvas.project.create",
        "canvas.project.close",
        "canvas.project.get",
        "canvas.project.list",
        "canvas.project.set",
        "canvas.project.export",
        "canvas.board.get",
        "canvas.board.list",
        "canvas.board.set",
        "canvas.board.remove",
        "canvas.board.revisions",
        "canvas.board.restore",
    ] {
        let response = ok(&sb, &s, op, json!({}));
        assert_eq!(response["forwarded"], true, "{op}: {response}");
        assert_eq!(response["path"], format!("/v3/ops/{op}"));
        let response = rpc.call(op, json!({}));
        assert_eq!(response["result"]["forwarded"], true, "{op}: {response}");
        assert_eq!(response["result"]["method"], op);
    }
}

#[test]
fn c11_literal_unix_filename_and_exact_approval_refusals() {
    let sb = off();
    let s = sb.serve();
    let root = root(&sb);
    index(&root);
    let name = r"one\draft.html";
    let mut idx: Value =
        serde_json::from_slice(&fs::read(root.join("canvas.json")).unwrap()).unwrap();
    idx["boards"][0]["file"] = json!(name);
    fs::write(root.join("canvas.json"), idx.to_string()).unwrap();
    fs::write(root.join(name), b"literal filename").unwrap();
    let state = open(&sb, &s, &root);
    let board = ok(
        &sb,
        &s,
        "canvas.board.get",
        json!({"id":id(&state),"board":"one"}),
    );
    assert_eq!(
        board["hash"],
        format!("{:x}", Sha256::digest(b"literal filename"))
    );
    person(
        &sb,
        &s,
        "canvas.project.set",
        json!({"id":id(&state),"send_mode":"batch"}),
    );
    fs::remove_file(root.join(name)).unwrap();
    for (status, override_findings, code, message) in [
        (
            "approved",
            None,
            "invalid_input",
            format!("{name} cannot be read, so it cannot be approved"),
        ),
        (
            "approved",
            None,
            "too_large",
            format!("{name} is larger than 5242880 bytes and cannot be approved"),
        ),
        (
            "draft",
            Some(false),
            "invalid_input",
            "override_findings applies when the status is set to ready or approved".to_owned(),
        ),
    ] {
        if code == "too_large" {
            fs::File::create(root.join(name))
                .unwrap()
                .set_len(5 * 1024 * 1024 + 1)
                .unwrap();
        }
        let state = open(&sb, &s, &root);
        let mut p = json!({"id":id(&state),"board":"one","status":status,"expect_rev":rev(&state)});
        if let Some(value) = override_findings {
            p["override_findings"] = json!(value);
        }
        let body = p.to_string();
        let token = "ab".repeat(32);
        let reply = sb.http_request(
            &s,
            "POST",
            "/v3/ops/canvas.board.set",
            &[
                ("content-type", "application/json"),
                ("x-pacer-session", &token),
            ],
            Some(body.as_bytes()),
        );
        assert!(reply.status >= 400, "{}", reply.body);
        assert_eq!(reply.json()["error"]["code"], code);
        assert_eq!(reply.json()["error"]["message"], message);
    }
}
