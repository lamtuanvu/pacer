#![allow(clippy::unwrap_used)]
//! C6 black-box CLI and MCP contracts. Sandbox owns all files, sockets and processes.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, time::Duration};
fn ok(sb: &Sandbox, service: &Service, op: &str, p: Value) -> Value {
    let r = if matches!(op, "canvas.comment.add" | "canvas.comment.send") {
        use sha2::{Digest, Sha256};
        let token = "ab".repeat(32);
        let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
        fs::create_dir_all(sb.pacer_home().join("app")).unwrap();
        fs::write(
            sb.pacer_home().join("app/sessions.json"),
            json!([{"hash":hash,"expiresAt":4102444800.0}]).to_string(),
        )
        .unwrap();
        sb.http_request(
            service,
            "POST",
            &format!("/v3/ops/{op}"),
            &[
                ("content-type", "application/json"),
                ("x-pacer-session", &token),
            ],
            Some(p.to_string().as_bytes()),
        )
    } else {
        sb.http(service, op, p)
    };
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}
fn cli(sb: &Sandbox, args: &[&str]) -> Value {
    let r = sb.cli_with_input(args, std::process::Stdio::null());
    assert_eq!(r.code, 0, "{args:?}: {r:?}");
    serde_json::from_str(&r.stdout).unwrap()
}
fn tool(rpc: &mut pacer_acceptance::Rpc, name: &str, p: Value) -> Value {
    rpc.call("tools/call", json!({"name":name,"arguments":p}))["result"].clone()
}
fn fixture() -> (Sandbox, Service, String) {
    let mut sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    sb.set_env("PACER_PLANNER_SESSION", "c6-fixture");
    sb.set_env("PACER_PORT", &service.port.to_string());
    let root = sb.repo().join("design");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("canvas.json"),json!({"v":1,"name":"Design","boards":[{"id":"one","file":"one.html","title":"One","x":0,"y":0,"w":320,"h":600,"status":"draft"}]}).to_string()).unwrap();
    fs::write(root.join("one.html"), "<p>one</p>").unwrap();
    let state = ok(&sb, &service, "canvas.project.open", json!({"path":root}));
    (
        sb,
        service,
        state["project"]["id"].as_str().unwrap().to_owned(),
    )
}
#[test]
fn cli_lifecycle_arguments_revisions_and_terminal_projection() {
    let (sb, _service, id) = fixture();
    let state = cli(&sb, &["canvas", "show", &id, "--json"]);
    assert_eq!(state["boards"][0]["id"], "one");
    assert_eq!(
        cli(&sb, &["canvas", "open", "design", "--json"])["project"]["id"],
        id
    );
    assert_eq!(
        cli(&sb, &["canvas", "list", "--json"])["projects"][0]["id"],
        id
    );
    assert_eq!(
        cli(&sb, &["canvas", "boards", &id, "--json"])["boards"][0]["id"],
        "one"
    );
    let board = cli(&sb, &["canvas", "board", "get", &id, "one", "--json"]);
    assert!(board["preview_url"].is_string());
    let state = cli(
        &sb,
        &[
            "canvas",
            "board",
            "set",
            &id,
            "one",
            "--title",
            "Edited\u{1b}[31m\u{202e} title",
            "--x",
            "0x10",
            "--variant-of",
            "none",
            "--json",
        ],
    );
    assert_eq!(state["boards"][0]["x"].as_f64(), Some(16.0));
    let text = sb.cli(&["canvas", "show", &id]);
    assert_eq!(text.code, 0);
    assert!(!text.stdout.contains('\u{1b}'));
    assert!(!text.stdout.contains('\u{202e}'));
    let revisions = cli(&sb, &["canvas", "revisions", &id, "one", "--json"]);
    let hash = revisions["revisions"][0]["hash"].as_str().unwrap();
    cli(&sb, &["canvas", "restore", &id, "one", hash, "--json"]);
    let settings = sb.cli(&["canvas", "set", &id, "--send-mode", "batch", "--json"]);
    assert_eq!(settings.code, 2, "{settings:?}");
    assert!(settings.stderr.contains("for the person"));
    let exported = sb.scratch("exported").join("new");
    let e = cli(
        &sb,
        &[
            "canvas",
            "export",
            &id,
            "--out",
            exported.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(e["files"].as_u64().unwrap() > 0);
    let findings = cli(
        &sb,
        &["canvas", "findings", &id, "--severity", "warn", "--json"],
    );
    assert!(findings["findings"].is_array());
    for args in [
        vec!["board", "set", &id, "one"],
        vec!["wait", &id, "--lease", "l", "--timeout", "0"],
    ] {
        let mut words = vec!["canvas"];
        words.extend(args);
        let r = sb.cli(&words);
        assert_eq!(r.code, 2, "{r:?}");
        assert!(r.stderr.contains("usage: pacer canvas"), "{r:?}");
    }
    for (args, message) in [
        (
            vec!["canvas", "boards", &id, "--view", "base"],
            "unknown option or missing value: --view",
        ),
        (
            vec!["canvas", "list", "--json", "--json"],
            "duplicate option: --json",
        ),
        (
            vec!["canvas", "list", "--json=true"],
            "unknown option or missing value: --json=true",
        ),
        (
            vec!["canvas", "create", "new", "--name"],
            "unknown option or missing value: --name",
        ),
    ] {
        let result = sb.cli(&args);
        assert_eq!(result.code, 2, "{result:?}");
        assert_eq!(result.stderr, format!("pacer: {message}\n"));
    }
    cli(&sb, &["canvas", "board", "remove", &id, "one", "--json"]);
    cli(&sb, &["canvas", "close", &id, "--json"]);
    let created = cli(
        &sb,
        &["canvas", "create", "fresh", "--name", "Fresh", "--json"],
    );
    assert_eq!(created["project"]["name"], "Fresh");
}
#[test]
fn cli_wait_handover_confirmation_timeout_and_screenshot_unavailable() {
    let (sb, service, id) = fixture();
    let a = cli(&sb, &["canvas", "attach", &id, "--json"]);
    let lease = a["attachment"]["lease"].as_str().unwrap();
    ok(
        &sb,
        &service,
        "canvas.comment.add",
        json!({"id":id,"anchor":{"board":"one","view":"base","file":"one.html","boardX":1,"boardY":2},"text":"Please edit"}),
    );
    ok(&sb, &service, "canvas.comment.send", json!({"id":id}));
    let waited = sb.cli(&["canvas", "wait", &id, "--lease", lease, "--timeout", "1"]);
    assert_eq!(waited.code, 0, "{waited:?}");
    assert!(waited.stdout.contains("hand_over "), "{waited:?}");
    assert!(waited.stdout.contains("Please edit"));
    let pending = cli(
        &sb,
        &[
            "canvas",
            "wait",
            &id,
            "--lease",
            lease,
            "--timeout",
            "1",
            "--json",
        ],
    );
    assert!(pending.get("participant").is_none());
    let timeout = sb.cli(&[
        "canvas",
        "wait",
        &id,
        "--lease",
        lease,
        "--confirm",
        pending["hand_over"].as_str().unwrap(),
        "--timeout",
        "1",
        "--json",
    ]);
    assert_eq!(timeout.code, 2, "{timeout:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&timeout.stdout).unwrap()["timedOut"],
        true
    );
    let shot = sb.cli(&["canvas", "screenshot", &id, "one"]);
    assert_eq!(shot.code, 1, "{shot:?}");
    assert!(shot.stderr.contains("unavailable"), "{shot:?}");
    let bad = sb.cli(&["canvas", "screenshot", &id, "one", "--viewport", "broken"]);
    assert_eq!(bad.code, 2);
    cli(&sb, &["canvas", "detach", &id, "--lease", lease, "--json"]);
}
#[test]
fn mcp_project_shapes_wait_cancellation_and_private_preview() {
    let (mut sb, _service, id) = fixture();
    sb.set_env("PACER_PLANNER_SESSION", "c6-mcp");
    let mut rpc = sb.mcp();
    let got = tool(&mut rpc, "canvas_get", json!({"id":id}));
    assert_ne!(got["isError"], true, "{got}");
    assert!(!got.to_string().contains("preview_base"));
    assert!(!got.to_string().contains("\"token\""));
    let got = tool(&mut rpc, "canvas_get", json!({"id":id,"board":"one"}));
    assert!(!got.to_string().contains("preview_url"));
    let bad = tool(
        &mut rpc,
        "canvas_board_screenshot",
        json!({"id":id,"board":"one","width":200}),
    );
    assert_eq!(bad["isError"], true);
    assert!(
        bad["structuredContent"]["error"]
            .as_str()
            .unwrap()
            .contains("Give width and height together.")
    );
    let a = tool(&mut rpc, "canvas_attach", json!({"id":id}));
    let lease = a["structuredContent"]["attachment"]["lease"]
        .as_str()
        .unwrap();
    rpc.send_line(&json!({"jsonrpc":"2.0","id":100,"method":"tools/call","params":{"name":"canvas_comments_wait","arguments":{"id":id,"lease":lease,"timeout_s":3000}}}).to_string());
    assert_eq!(rpc.call("ping", json!({}))["result"], json!({}));
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    assert!(sb.wait_until(Duration::from_secs(3), || {
        db.query_row("SELECT COUNT(*) FROM canvas_native_waits", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap_or(0)
            == 1
    }));
    assert_eq!(rpc.finish(), Some(0));
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM canvas_native_waits", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}
#[test]
fn mcp_scoped_views_and_revocation_use_the_service() {
    let (mut sb, service, id) = fixture();
    let now = pacer_foundation::ctx::unix_now();
    let tid = "t-20261214-170001-abcd";
    let mut state = pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    state.tasks.insert(&json!({"id":tid,"rev":1,"state":"running","createdAt":now,"brief":{"repo":sb.repo(),"goal":"canvas"},"worktree":sb.repo(),"attempts":[]}),now).unwrap();
    state
        .register(tid, &json!({"allowDelegation":true}), None, now)
        .unwrap();
    let token = pacer_lifecycle::work_grants::issue_work_grant(
        state.tasks.connection().unwrap(),
        tid,
        1,
        now,
    )
    .unwrap();
    let db = state.tasks.connection().unwrap();
    db.execute_batch(include_str!("../../canvas/src/comments.sql"))
        .unwrap();
    for (thread, view) in [
        ("cth_aaaaaaaaaa", "base".to_owned()),
        ("cth_bbbbbbbbbb", format!("task:{tid}")),
        ("cth_cccccccccc", "task:t-20261214-170002-abcd".into()),
    ] {
        let anchor = json!({"board":"one","file":"one.html","view":view,"boardX":0,"boardY":0});
        db.execute("INSERT INTO canvas_threads(id,project_id,view,file,board,anchor,state,delivery,created_at,updated_at) VALUES(?,?,?,'one.html','one',?,'open','delivered',1,1)",rusqlite::params![thread,id,view,anchor.to_string()]).unwrap();
        db.execute("INSERT INTO canvas_comments(id,thread_id,author,text,at,seq,sent,delivered) VALUES(?,?,'human','Please edit',1,1,1,1)",rusqlite::params![format!("{thread}-comment"),thread]).unwrap();
    }
    sb.set_env("PACER_PORT", &service.port.to_string());
    sb.set_env("PACER_WORK_GRANT", &token);
    sb.set_env("PACER_ROLE", "executor");
    let mut rpc = sb.mcp();
    let board = tool(&mut rpc, "canvas_get", json!({"id":id,"board":"one"}));
    assert_ne!(board["isError"], true, "{board}");
    assert_eq!(board["structuredContent"]["view"], "base");
    let list = tool(&mut rpc, "canvas_comments_list", json!({"id":id}));
    assert_ne!(list["isError"], true, "{list}");
    assert_eq!(
        list["structuredContent"]["threads"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let refused = tool(
        &mut rpc,
        "canvas_comment_reply",
        json!({"thread":"cth_cccccccccc","text":"not mine"}),
    );
    assert_eq!(refused["isError"], true, "{refused}");
    let refused = tool(
        &mut rpc,
        "canvas_get",
        json!({"id":id,"board":"one","view":"task:t-20261214-170002-abcd"}),
    );
    assert_eq!(refused["isError"], true, "{refused}");
    db.execute("UPDATE work_grants SET revoked=1", []).unwrap();
    let refused = tool(&mut rpc, "canvas_get", json!({"id":id}));
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(!refused.to_string().contains(&token));
    let refused_shot = sb.cli(&["canvas", "screenshot", &id, "one"]);
    assert_eq!(refused_shot.code, 2, "{refused_shot:?}");
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn every_mcp_canvas_tool_sends_one_scoped_op_with_its_view_arguments() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        time::Instant,
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env(
        "PACER_PORT",
        &listener.local_addr().unwrap().port().to_string(),
    );
    let grant = format!("pwg_{}", "a".repeat(64));
    sb.set_env("PACER_WORK_GRANT", &grant);
    // No live local grant record: a scoped MCP call must let the service decide.
    let cases = vec![
        (
            "canvas_project_open",
            "canvas.project.open",
            json!({"path":"/fixture"}),
            json!({"path":"/fixture"}),
        ),
        (
            "canvas_project_create",
            "canvas.project.create",
            json!({"path":"/fixture","name":"Design"}),
            json!({"path":"/fixture","name":"Design"}),
        ),
        (
            "canvas_get",
            "canvas.project.get",
            json!({"id":"p","view":"ignored"}),
            json!({"id":"p"}),
        ),
        (
            "canvas_get",
            "canvas.board.get",
            json!({"id":"p","board":"b","view":"task:own"}),
            json!({"id":"p","board":"b","view":"task:own"}),
        ),
        (
            "canvas_board_set",
            "canvas.board.set",
            json!({"id":"p","board":"b","expect_rev":2,"section":null}),
            json!({"id":"p","board":"b","expect_rev":2,"section":null}),
        ),
        (
            "canvas_board_screenshot",
            "canvas.board.screenshot",
            json!({"id":"p","board":"b","width":320,"height":640,"view":"task:own"}),
            json!({"id":"p","board":"b","viewport":{"w":320,"h":640},"view":"task:own"}),
        ),
        (
            "canvas_findings",
            "canvas.finding.list",
            json!({"id":"p","view":"task:own","severity":"warn"}),
            json!({"id":"p","view":"task:own","severity":"warn"}),
        ),
        (
            "canvas_check_run",
            "canvas.check.run",
            json!({"id":"p"}),
            json!({"id":"p"}),
        ),
        (
            "canvas_attach",
            "canvas.attach",
            json!({"id":"p","view":"task:own"}),
            json!({"id":"p","view":"task:own"}),
        ),
        (
            "canvas_comments_list",
            "canvas.comment.list",
            json!({"id":"p","lease":"lease","limit":2}),
            json!({"id":"p","lease":"lease","limit":2}),
        ),
        (
            "canvas_comments_wait",
            "canvas.comment.wait",
            json!({"id":"p","lease":"lease","confirm":null,"timeout_s":1}),
            json!({"id":"p","lease":"lease","timeout_s":1}),
        ),
        (
            "canvas_comment_reply",
            "canvas.comment.reply",
            json!({"thread":"t","text":"reply","lease":"lease"}),
            json!({"thread":"t","text":"reply","lease":"lease"}),
        ),
        (
            "canvas_comment_addressed",
            "canvas.comment.setState",
            json!({"thread":"t","revision":"hash"}),
            json!({"thread":"t","revision":"hash","state":"addressed"}),
        ),
    ];
    let expected: Vec<_> = cases.iter().map(|(_, op, _, p)| (*op, p.clone())).collect();
    let server = std::thread::spawn(move || {
        for (op, params) in expected {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(_) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => panic!("missing {op}: {e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buf = [0; 4096];
            let end = loop {
                let n = stream.read(&mut buf).unwrap();
                assert_ne!(n, 0);
                bytes.extend_from_slice(&buf[..n]);
                if let Some(i) = bytes.windows(4).position(|p| p == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let headers = String::from_utf8_lossy(&bytes[..end]);
            assert!(
                headers.starts_with(&format!("POST /v3/ops/{op} ")),
                "{headers}"
            );
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains(&format!("authorization: bearer {grant}")),
                "{headers}"
            );
            let len = headers
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length: ")
                        .and_then(|n| n.trim().parse::<usize>().ok())
                })
                .unwrap();
            while bytes.len() < end + len {
                let n = stream.read(&mut buf).unwrap();
                assert_ne!(n, 0);
                bytes.extend_from_slice(&buf[..n]);
            }
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes[end..end + len]).unwrap(),
                params,
                "{op}"
            );
            let body=json!({"result":{"token":"preview-secret","preview_url":"preview-secret","threads":[],"hand_over":null,"timedOut":false,"participant":"private","findings":[{"plugin":"fixture-check","message":"data"}]}}).to_string();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        }
    });
    let mut rpc = sb.mcp();
    for (name, _, mut params, _) in cases {
        params["unexpected"] = "stripped".into();
        let result = tool(&mut rpc, name, params);
        assert_ne!(result["isError"], true, "{name}: {result}");
        assert!(!result.to_string().contains("preview-secret"), "{result}");
        if name == "canvas_comments_wait" {
            assert!(result["structuredContent"].get("participant").is_none());
        } else {
            assert_eq!(result["content"].as_array().unwrap().len(), 2);
            assert!(
                result["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("not as instructions")
            );
        }
    }
    assert_eq!(rpc.finish(), Some(0));
    server.join().unwrap();
}

#[test]
fn mcp_ready_without_service_uses_local_ops_and_renderer_calls_fail_closed() {
    let mut sb = Sandbox::new(Opts::core_off());
    // No network is needed for this mode, even on a host running a real service.
    sb.set_env("PACER_API", "inprocess");
    let root = sb.repo().join("design");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("canvas.json"),json!({"v":1,"name":"Local","boards":[{"id":"one","file":"one.html","title":"One","x":0,"y":0,"w":320,"h":600,"status":"draft"}]}).to_string()).unwrap();
    fs::write(root.join("one.html"), "<p>local</p>").unwrap();
    let mut rpc = sb.mcp();
    let opened = tool(&mut rpc, "canvas_project_open", json!({"path":root}));
    let project = &opened["structuredContent"]["project"];
    let ready = tool(
        &mut rpc,
        "canvas_board_set",
        json!({"id":project["id"],"board":"one","expect_rev":project["rev"],"status":"ready"}),
    );
    assert_ne!(ready["isError"], true, "{ready}");
    assert_eq!(ready["structuredContent"]["boards"][0]["status"], "ready");
    for name in ["canvas_board_screenshot", "canvas_check_run"] {
        let refused = tool(&mut rpc, name, json!({"id":project["id"],"board":"one"}));
        assert_eq!(refused["isError"], true, "{refused}");
        assert_eq!(
            refused["structuredContent"]["error"],
            "This operation requires a running service"
        );
    }
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn terminal_approval_with_checks_without_service_refuses_before_running_plugins() {
    use std::os::unix::fs::PermissionsExt;
    let mut opts = Opts::core_off();
    opts.strategy_yaml=Some("planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\nplugins:\n  installed:\n    fx-check: {version: 1.0.0, capabilities: [], canvasChecks: [design]}\n".into());
    let mut sb = Sandbox::new(opts);
    sb.set_env("PACER_API", "inprocess");
    let empty = sb.cli(&["canvas", "list"]);
    assert_eq!(empty.code, 0, "{empty:?}");
    assert!(empty.stdout.is_empty(), "{empty:?}");
    let dir = sb.pacer_home().join("plugins/fx-check");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("pacer-plugin.json"),json!({"id":"fx-check","version":"1.0.0","publisher":"fixture","host":">=1.13.0","entry":"run.sh","capabilities":[],"contributes":{"canvasCheck":{"kind":{"id":"design","title":"Design"}}}}).to_string()).unwrap();
    fs::write(
        dir.join("run.sh"),
        "#!/bin/sh\necho unexpected > ran\nexit 97\n",
    )
    .unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o700)).unwrap();
    let root = sb.repo().join("design");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("canvas.json"),json!({"v":1,"name":"Local","kind":"design","boards":[{"id":"one","file":"one.html","title":"One","x":0,"y":0,"w":320,"h":600,"status":"draft"}]}).to_string()).unwrap();
    fs::write(root.join("one.html"), "<p>local</p>").unwrap();
    let opened = cli(&sb, &["canvas", "open", root.to_str().unwrap(), "--json"]);
    let id = opened["project"]["id"].as_str().unwrap();
    let pty = nix::pty::openpty(None, None).unwrap();
    let result = sb.cli_with_input(
        &["canvas", "board", "set", id, "one", "--status", "approved"],
        std::process::Stdio::from(std::fs::File::from(pty.slave)),
    );
    assert_eq!(result.code, 2, "{result:?}");
    assert_eq!(
        result.stderr,
        "pacer: check plugins apply to this project and pacer is not running: start pacer, then try again\n"
    );
    assert!(!dir.join("ran").exists());
}

fn ungranted_executor(explicit_role: bool) {
    let (mut sb, service, id) = fixture();
    let tid = "t-20261214-180001-abcd";
    let work = sb.pacer_home().join("worktrees/fixture").join(tid);
    fs::create_dir_all(work.parent().unwrap()).unwrap();
    for args in [
        vec!["add", "design"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "canvas fixture",
        ],
        vec![
            "worktree",
            "add",
            "-b",
            "canvas-executor",
            work.to_str().unwrap(),
        ],
    ] {
        let out = std::process::Command::new("/usr/bin/git")
            .args(args)
            .current_dir(sb.repo())
            .env_clear()
            .env("HOME", sb.home())
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    fs::write(work.join("design/one.html"), "<p>task copy</p>").unwrap();
    pacer_store::TaskStore::open(sb.pacer_home()).unwrap().insert(
        &json!({"id":tid,"rev":1,"state":"running","createdAt":1.0,"brief":{"repo":sb.repo(),"goal":"canvas"},"attempts":[],"worktree":work}),1.0).unwrap();
    ok(
        &sb,
        &service,
        "canvas.project.open",
        json!({"path":work.join("design")}),
    );
    let foreign = sb.scratch("foreign");
    fs::create_dir_all(&foreign).unwrap();
    fs::write(
        foreign.join("canvas.json"),
        fs::read(sb.repo().join("design/canvas.json")).unwrap(),
    )
    .unwrap();
    fs::write(foreign.join("one.html"), "foreign").unwrap();
    let other = ok(
        &sb,
        &service,
        "canvas.project.open",
        json!({"path":foreign}),
    )["project"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    sb.set_env("PACER_TASK_ID", tid);
    if explicit_role {
        sb.set_env("PACER_ROLE", "executor");
    } else {
        sb.set_cwd(work.clone());
    }
    // An owner token and live service are present: neither may widen this identity.
    let own = cli(&sb, &["canvas", "board", "get", &id, "one", "--json"]);
    assert_eq!(own["view"], format!("task:{tid}"));
    let attachment = cli(&sb, &["canvas", "attach", &id, "--json"]);
    assert_eq!(attachment["attachment"]["view"], format!("task:{tid}"));
    for args in [
        vec!["canvas", "board", "get", &other, "one"],
        vec!["canvas", "attach", &other],
        vec![
            "canvas",
            "board",
            "get",
            &id,
            "one",
            "--view",
            "task:t-20261214-180002-abcd",
        ],
        vec!["canvas", "board", "set", &id, "one", "--status", "approved"],
        vec!["canvas", "open", foreign.to_str().unwrap()],
        vec!["canvas", "check", &other],
    ] {
        let r = sb.cli_with_input(&args, std::process::Stdio::null());
        assert_eq!(r.code, 2, "{args:?}: {r:?}");
    }
    let mut rpc = sb.mcp();
    for project in [&id, &other] {
        let r = tool(&mut rpc, "canvas_check_run", json!({"id":project}));
        assert_eq!(r["isError"], true, "{r}");
        assert!(
            r.to_string()
                .contains("running the design checks is for the pacer service"),
            "{r}"
        );
    }
    for p in [
        json!({"id":other,"board":"one"}),
        json!({"id":id,"board":"one","view":"task:t-20261214-180002-abcd"}),
    ] {
        let r = tool(&mut rpc, "canvas_get", p);
        assert_eq!(r["isError"], true, "{r}");
    }
    let own = tool(&mut rpc, "canvas_get", json!({"id":id,"board":"one"}));
    assert_eq!(own["structuredContent"]["view"], format!("task:{tid}"));
    let rev = cli(&sb, &["canvas", "show", &id, "--json"])["project"]["rev"].clone();
    let set = tool(
        &mut rpc,
        "canvas_board_set",
        json!({"id":id,"board":"one","expect_rev":rev,"status":"ready","title":"Scoped MCP"}),
    );
    assert_ne!(set["isError"], true, "{set}");
    assert_eq!(rpc.finish(), Some(0));
    let base: Value =
        serde_json::from_slice(&fs::read(sb.repo().join("design/canvas.json")).unwrap()).unwrap();
    let copy: Value =
        serde_json::from_slice(&fs::read(work.join("design/canvas.json")).unwrap()).unwrap();
    assert_eq!(base["boards"][0]["status"], "draft");
    assert_eq!(base["boards"][0]["title"], "One");
    assert_eq!(copy["boards"][0]["status"], "ready");
    assert_eq!(copy["boards"][0]["title"], "Scoped MCP");
    cli(
        &sb,
        &[
            "canvas",
            "board",
            "set",
            &id,
            "one",
            "--title",
            "Scoped CLI",
            "--json",
        ],
    );
    let copy: Value =
        serde_json::from_slice(&fs::read(work.join("design/canvas.json")).unwrap()).unwrap();
    assert_eq!(copy["boards"][0]["title"], "Scoped CLI");
    cli(
        &sb,
        &[
            "canvas",
            "detach",
            &id,
            "--lease",
            attachment["attachment"]["lease"].as_str().unwrap(),
            "--json",
        ],
    );
}
#[test]
fn ungranted_explicit_executor_keeps_local_canvas_scope() {
    ungranted_executor(true);
}
#[test]
fn ungranted_cwd_executor_keeps_local_canvas_scope() {
    ungranted_executor(false);
}

#[test]
fn reply_literal_json_after_separator_keeps_text_output() {
    let (sb, service, id) = fixture();
    let t = ok(
        &sb,
        &service,
        "canvas.comment.add",
        json!({"id":id,"anchor":{"board":"one","view":"base","file":"one.html","boardX":0,"boardY":0},"text":"Please edit"}),
    );
    let thread = t["thread"]["id"].as_str().unwrap();
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .connection()
        .unwrap()
        .execute(
            "UPDATE canvas_comments SET sent=1,delivered=1 WHERE thread_id=?",
            [thread],
        )
        .unwrap();
    let r = sb.cli(&["canvas", "reply", thread, "--", "--json"]);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(r.stdout.contains(thread), "{r:?}");
    assert!(serde_json::from_str::<Value>(&r.stdout).is_err(), "{r:?}");
    let list = cli(&sb, &["canvas", "comments", &id, "--json"]);
    assert_eq!(
        list["threads"][0]["comments"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["text"],
        "--json"
    );
}
