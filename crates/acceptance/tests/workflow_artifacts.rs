#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
//! Core-off step artifacts, jailed files, evidence and authenticated downloads.
use pacer_acceptance::{Opts, Rpc, Sandbox, Service};
use pacer_foundation::Ctx;
use pacer_workflow_run::{artifacts, db};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
};
const DEF: &str = "id: captures\nversion: 1\nsteps:\n  gate:\n    type: human\n    decision: must\n    question: {text: Proceed?, kind: yes_no}\n  worker:\n    type: agent\n    kind: debug\n    code: false\n    prompt: Capture\n    result: evidence\n  end:\n    type: end\nedges:\n  - [gate, worker]\n  - [worker, end]\n";
fn ctx(sb: &Sandbox) -> Ctx {
    Ctx::with(
        sb.home(),
        sb.pacer_home(),
        Default::default(),
        1_800_000_000.0,
    )
}
fn ok(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = sb.http(s, op, p);
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}
fn setup() -> (Sandbox, Service, String, String, PathBuf) {
    let sb = Sandbox::new(Opts::core_off());
    for tool in [
        "claude",
        "codex",
        "opencode",
        "cursor-agent",
        "ssh",
        "gh",
        "launchctl",
        "systemctl",
    ] {
        sb.stub_script(tool, "#!/bin/sh\nexit 97\n");
    }
    fs::write(sb.pacer_home().join("strategy.yaml"), "planner: codex\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n").unwrap();
    let s = sb.serve();
    ok(&sb, &s, "workflow.add", json!({"source":DEF}));
    let run = ok(
        &sb,
        &s,
        "run.start",
        json!({"workflow":"captures","repo":sb.repo(),"brief":"fixture"}),
    );
    let run = run["id"].as_str().unwrap().to_owned();
    let task = "t-20261214-120000-aabb".to_owned();
    let wt = sb.scratch("worktree");
    pacer_store::TaskStore::open(sb.pacer_home()).unwrap().insert(&json!({"id":task,"rev":1,"createdAt":1800000000,"title":"capture","brief":{"goal":"capture","repo":sb.repo()},"kind":"debug","state":"running","attempts":[],"worktree":wt,"workflowStep":true}),1800000000.0).unwrap();
    let conn = db::open(&ctx(&sb)).unwrap();
    conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,task_id,status,started_at) VALUES (?,'worker',1,'',?,'running',1800000000)",rusqlite::params![run,task]).unwrap();
    (sb, s, run, task, wt)
}
fn worker(sb: &mut Sandbox, task: &str) -> Rpc {
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", task);
    let mut rpc = sb.stdio();
    assert!(rpc.call("hello", json!({"protocol":3}))["error"].is_null());
    rpc
}
fn attach(rpc: &mut Rpc, path: &std::path::Path) -> Value {
    rpc.call("step.artifact", json!({"path":path,"label":"  capture  "}))
}
fn code(r: &Value) -> &str {
    r["error"]["data"]["code"].as_str().unwrap_or("")
}
#[test]
fn jailed_copy_caps_permissions_and_metadata() {
    let (mut sb, s, run, task, wt) = setup();
    let evidence = artifacts::evidence_dir(&ctx(&sb), &run, "request").unwrap();
    fs::write(wt.join("report.txt"), "hello").unwrap();
    let mut rpc = worker(&mut sb, &task);
    sb.advance_clock(3600.0);
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let a = attach(&mut rpc, &wt.join("report.txt"));
    assert!(a["error"].is_null(), "{a}");
    assert_eq!(a["result"]["label"], "capture");
    assert!(a["result"].get("absPath").is_none());
    let id = a["result"]["id"].as_str().unwrap();
    let blob = sb
        .pacer_home()
        .join("runs")
        .join(&run)
        .join("artifacts")
        .join(id);
    assert_eq!(fs::read(&blob).unwrap(), b"hello");
    assert_eq!(
        fs::metadata(&blob).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(blob.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let outside = sb.scratch("outside").join("secret");
    fs::write(&outside, "no").unwrap();
    symlink(&outside, wt.join("link")).unwrap();
    assert_eq!(code(&attach(&mut rpc, &wt.join("link"))), "not_allowed");
    symlink(outside.parent().unwrap(), wt.join("escaped-parent")).unwrap();
    assert_eq!(
        code(&attach(&mut rpc, &wt.join("escaped-parent/secret"))),
        "not_allowed"
    );
    assert_eq!(code(&attach(&mut rpc, &outside)), "not_allowed");
    assert_eq!(
        code(&attach(&mut rpc, &wt.join("../outside/secret"))),
        "not_allowed"
    );
    assert_eq!(code(&attach(&mut rpc, &wt)), "not_allowed");
    let fifo = wt.join("fifo");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRUSR).unwrap();
    assert_eq!(code(&attach(&mut rpc, &fifo)), "not_allowed");
    let large = wt.join("large");
    fs::File::create(&large)
        .unwrap()
        .set_len(artifacts::FILE_LIMIT + 1)
        .unwrap();
    assert_eq!(code(&attach(&mut rpc, &large)), "too_large");
    fs::write(evidence.join("proof.json"), "{}").unwrap();
    assert!(attach(&mut rpc, &evidence.join("proof.json"))["error"].is_null());
    let conn = db::open(&ctx(&sb)).unwrap();
    conn.execute(
        "UPDATE workflow_artifacts SET size = ? WHERE id = ?",
        rusqlite::params![artifacts::RUN_LIMIT as i64, id],
    )
    .unwrap();
    assert_eq!(code(&attach(&mut rpc, &wt.join("report.txt"))), "too_large");
    assert_eq!(fs::read_dir(blob.parent().unwrap()).unwrap().count(), 2);
    drop(rpc);
    sb.unset_env("PACER_ROLE");
    sb.unset_env("PACER_TASK_ID");
    let got = ok(&sb, &s, "run.get", json!({"id":run}));
    assert_eq!(got["artifacts"].as_array().unwrap().len(), 2);
    assert_eq!(got["artifacts"][0]["stepId"], "worker");
    let created = got["artifacts"][0]["createdAt"].as_f64().unwrap();
    assert!(
        created >= wall + 3600.0 && created < wall + 3630.0,
        "injected clock: {created} vs {wall}"
    );
    assert!(
        !got["artifacts"]
            .to_string()
            .contains(sb.home().to_str().unwrap())
    );
}
#[test]
fn evidence_validation_requires_matching_counts_and_own_run_ids() {
    let (mut sb, _s, run, task, wt) = setup();
    fs::write(wt.join("report.md"), "proof").unwrap();
    let mut rpc = worker(&mut sb, &task);
    let a = attach(&mut rpc, &wt.join("report.md"));
    assert!(a["error"].is_null(), "{a}");
    let id = a["result"]["id"].clone();
    let mut value = json!({"summary":"capture","passed":1,"failed":0,"unverified":0,"surfaces":[{"name":"http","status":"pass","steps":["fetch"],"artifacts":["art_aaaaaaaaaa"]}],"report":id});
    let bad = rpc.call("step.result", json!({"result":value}));
    assert_eq!(code(&bad), "invalid_input");
    assert!(bad.to_string().contains("unknown artifact"));
    value["surfaces"][0]["artifacts"] = json!([id]);
    value["passed"] = json!(0);
    let bad = rpc.call("step.result", json!({"result":value}));
    assert_eq!(code(&bad), "invalid_input");
    assert!(bad.to_string().contains("does not match"));
    value["passed"] = json!(1);
    let conn = db::open(&ctx(&sb)).unwrap();
    conn.execute(
        "UPDATE workflow_artifacts SET run_id = 'run_aaaaaaaaaa' WHERE id = ?",
        [id.as_str().unwrap()],
    )
    .unwrap();
    assert_eq!(
        code(&rpc.call("step.result", json!({"result":value}))),
        "invalid_input"
    );
    conn.execute(
        "UPDATE workflow_artifacts SET run_id = ? WHERE id = ?",
        rusqlite::params![run, id.as_str().unwrap()],
    )
    .unwrap();
    let good = rpc.call("step.result", json!({"result":value}));
    assert!(good["error"].is_null(), "{good}");
    assert!(rpc.call("step.result", json!({"result":value}))["error"].is_object());
}
#[test]
fn downloads_apply_mime_csp_disposition_and_run_isolation() {
    let (mut sb, s, run, task, wt) = setup();
    let mut rpc = worker(&mut sb, &task);
    for (name, mime, attachment) in [
        ("<unsafe>.html", "text/html; charset=utf-8", true),
        ("image.svg", "image/svg+xml", true),
        ("report.pdf", "application/pdf", true),
        ("note.txt", "text/plain; charset=utf-8", false),
        ("data.json", "application/json", false),
        ("image.png", "image/png", false),
    ] {
        fs::write(wt.join(name), "proof").unwrap();
        let a = attach(&mut rpc, &wt.join(name));
        assert!(a["error"].is_null(), "{a}");
        let id = a["result"]["id"].as_str().unwrap();
        let path = format!("/v3/runs/{run}/artifacts/{id}");
        let r = sb.http_raw(&s, "GET", &path);
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.body, "proof");
        assert_eq!(r.header("content-type"), Some(mime));
        assert_eq!(r.header("content-length"), Some("5"));
        if name.starts_with("<") {
            assert!(
                r.header("content-disposition")
                    .unwrap()
                    .contains("%3Cunsafe%3E.html")
            );
        }
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
        assert!(
            r.header("content-disposition")
                .unwrap()
                .starts_with(if attachment { "attachment;" } else { "inline;" })
        );
        if name.ends_with("html") || name.ends_with("svg") {
            assert!(
                r.header("content-security-policy")
                    .unwrap()
                    .contains("sandbox")
            );
        }
        assert_eq!(sb.http_raw(&s, "POST", &path).status, 405);
        assert_eq!(
            sb.http_raw(
                &s,
                "GET",
                &format!("/v3/runs/run_aaaaaaaaaa/artifacts/{id}")
            )
            .status,
            404
        );
        // Auth is checked before the native artifact route.
        use std::io::{Read, Write};
        let mut socket = std::net::TcpStream::connect(("127.0.0.1", s.port)).unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        write!(socket,"GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer invalid\r\nConnection: close\r\n\r\n",s.port).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 401"), "{response}");
        fs::remove_file(
            sb.pacer_home()
                .join("runs")
                .join(&run)
                .join("artifacts")
                .join(id),
        )
        .unwrap();
        assert_eq!(sb.http_raw(&s, "GET", &path).status, 404);
    }
}
#[test]
fn concurrent_copies_cannot_overrun_run_quota() {
    let (sb, _s, run, task, wt) = setup();
    fs::write(wt.join("seed.txt"), "s").unwrap();
    let seed = artifacts::store(
        &ctx(&sb),
        &task,
        wt.join("seed.txt").to_str().unwrap(),
        "seed",
    )
    .unwrap();
    let conn = db::open(&ctx(&sb)).unwrap();
    conn.execute(
        "UPDATE workflow_artifacts SET size = ? WHERE id = ?",
        rusqlite::params![
            artifacts::RUN_LIMIT as i64 - 3,
            seed["id"].as_str().unwrap()
        ],
    )
    .unwrap();
    fs::write(wt.join("new.txt"), "two").unwrap();
    let barrier = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    artifacts::store(
                        &ctx(&sb),
                        &task,
                        wt.join("new.txt").to_str().unwrap(),
                        "concurrent",
                    )
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert!(
        results
            .iter()
            .filter_map(|r| r.as_ref().err())
            .all(|e| e.code == pacer_foundation::api::Code::TooLarge),
        "{results:?}"
    );
    assert_eq!(artifacts::list(&conn, &run).unwrap().len(), 2);
    let root = sb.pacer_home().join("runs").join(&run).join("artifacts");
    assert_eq!(fs::read_dir(root).unwrap().count(), 2);
}
#[test]
fn delegated_steps_receive_private_evidence_metadata() {
    let (sb, s, run, task, _wt) = setup();
    let conn = db::open(&ctx(&sb)).unwrap();
    conn.execute("DELETE FROM tasks WHERE id = ?", [&task])
        .unwrap();
    conn.execute("DELETE FROM workflow_steps WHERE task_id = ?", [task])
        .unwrap();
    let before = ok(&sb, &s, "run.get", json!({"id":run}));
    ok(
        &sb,
        &s,
        "run.answer",
        json!({"id":run,"step":"gate","answer":"yes","expect_rev":before["run"]["rev"]}),
    );
    let rows = db::steps_of_run(&conn, &run).unwrap();
    let row = rows.iter().find(|r| r.key.step_id == "worker").unwrap();
    assert!(
        row.task_id.is_some(),
        "{row:?}; run {:?}",
        db::require_run(&conn, &run).unwrap()
    );
    let task = db::read_task(&conn, row.task_id.as_deref().unwrap())
        .unwrap()
        .unwrap();
    let expected = artifacts::evidence_dir(
        &ctx(&sb),
        &run,
        &pacer_workflow_run::model::step_request_id(&row.key),
    )
    .unwrap();
    assert_eq!(task["brief"]["evidenceDir"], json!(expected));
    assert_eq!(
        fs::metadata(&expected).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(
        task["brief"]["context"]
            .as_str()
            .unwrap()
            .contains(expected.to_str().unwrap())
    );
    assert_eq!(task["brief"]["repo"], json!(sb.repo()));
}
#[test]
fn artifact_identity_comes_from_worker_not_params() {
    let (mut sb, s, _run, task, wt) = setup();
    fs::write(wt.join("report.txt"), "proof").unwrap();
    let p = json!({"path":wt.join("report.txt"),"label":"proof","task_id":task});
    assert_eq!(sb.http(&s, "step.artifact", p.clone()).status, 403);
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", &task);
    sb.set_env("PACER_WORK_GRANT", &format!("pwg_{}", "0".repeat(64)));
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol":3}));
    assert_eq!(code(&rpc.call("step.artifact", p.clone())), "not_allowed");
    drop(rpc);
    sb.unset_env("PACER_WORK_GRANT");
    sb.set_env("PACER_TASK_ID", "t-20261214-120000-dead");
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol":3}));
    assert_eq!(code(&rpc.call("step.artifact", p)), "not_found");
}
