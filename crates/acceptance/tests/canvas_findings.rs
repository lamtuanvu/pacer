//! S6.C4: native core-off check isolation, content gates and claimed-page uploads.
#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};
const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\nplugins:\n  installed:\n    fx-good: {version: 1.0.0, capabilities: [], canvasChecks: [design]}\n    fx-hang: {version: 1.0.0, capabilities: [], canvasChecks: [design]}\n";
const SCRIPT: &str = r#"#!/bin/sh
while IFS= read -r line; do
 id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
 case "$line" in
 *'"method":"plugin.hello"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"id":"%s","version":"1.0.0","protocol":"%s","contributes":[]}}\n' "$id" "$PACER_PLUGIN_ID" "$PACER_PLUGIN_PROTOCOL";;
 *'"method":"canvas.check"'*) echo check >> calls.txt
 [ "$(cat mode 2>/dev/null)" = hang ] && continue
 if [ "$(cat mode 2>/dev/null)" = error ]; then
 printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"the contrast check is failing"}}\n' "$id"
 continue
 fi
 printf '%s\n' "$line" > params.txt
 printf '{"jsonrpc":"2.0","id":%s,"result":{"findings":[{"rule":"contrast","message":"too dim","severity":"block"}]}}\n' "$id";;
 esac
done
"#;
fn sandbox() -> Sandbox {
    let mut opts = Opts::core_off();
    opts.strategy_yaml = Some(STRATEGY.into());
    let mut sb = Sandbox::new(opts);
    sb.set_env("PACER_TEST_CANVAS_CHECKS_PAUSED", "1");
    sb
}
fn plugin(sb: &Sandbox, id: &str, hang: bool) -> PathBuf {
    let dir = sb.pacer_home().join("plugins").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("pacer-plugin.json"),json!({"id":id,"version":"1.0.0","publisher":"fixture","host":">=1.13.0","entry":"run.sh","capabilities":[],"contributes":{"canvasCheck":{"kind":{"id":"design","title":"Design"}}}}).to_string()).unwrap();
    fs::write(dir.join("run.sh"), SCRIPT).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    if hang {
        fs::write(dir.join("mode"), "hang").unwrap();
    }
    dir
}
fn ok(sb: &Sandbox, s: &Service, op: &str, p: Value) -> Value {
    let r = sb.http(s, op, p);
    assert_eq!(r.status, 200, "{op}: {}", r.body);
    r.json()["result"].clone()
}
fn open(sb: &Sandbox, s: &Service) -> Value {
    let root = sb.repo().join("canvas");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("canvas.json"),json!({"v":1,"name":"Design","kind":"design","boards":[{"id":"one","file":"one.html","title":"One","x":0,"y":0,"w":320,"h":600,"status":"draft"}]}).to_string()).unwrap();
    fs::write(root.join("one.html"), "first").unwrap();
    ok(sb, s, "canvas.project.open", json!({"path":root}))
}
fn person(sb: &Sandbox, s: &Service, mut p: Value) -> Value {
    let token = "ab".repeat(32);
    let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    fs::create_dir_all(sb.pacer_home().join("app")).unwrap();
    fs::write(
        sb.pacer_home().join("app/sessions.json"),
        json!([{"hash":hash,"expiresAt":4102444800.0}]).to_string(),
    )
    .unwrap();
    p["expect_rev"] =
        ok(sb, s, "canvas.project.get", json!({"id":p["id"]}))["project"]["rev"].clone();
    let body = p.to_string();
    let r = sb.http_request(
        s,
        "POST",
        "/v3/ops/canvas.board.set",
        &[
            ("content-type", "application/json"),
            ("x-pacer-session", &token),
        ],
        Some(body.as_bytes()),
    );
    assert_eq!(r.status, 200, "{}", r.body);
    r.json()["result"].clone()
}
fn report_worker(sb: &Sandbox, s: &Service, id: &str) -> Value {
    ok(
        sb,
        s,
        "client.control.enroll",
        json!({"kind":"app","window":"main","features":[format!("canvas.report:{id}")]}),
    )
}
fn claim(sb: &Sandbox, s: &Service, w: &Value) -> Value {
    let mut got = Value::Null;
    assert!(sb.wait_until(Duration::from_secs(4), || {
        got = ok(
            sb,
            s,
            "client.control.claim",
            json!({"client_id":w["client_id"],"worker_token":w["worker_token"]}),
        );
        !got.is_null()
    }));
    got
}
fn upload(
    sb: &Sandbox,
    s: &Service,
    r: &Value,
    w: &Value,
    body: &[u8],
) -> pacer_acceptance::HttpReply {
    sb.http_request(
        s,
        "POST",
        &format!("/v3/canvas/report/{}", r["request_id"].as_str().unwrap()),
        &[("x-pacer-client-worker", w["worker_token"].as_str().unwrap())],
        Some(body),
    )
}
fn complete(sb: &Sandbox, s: &Service, r: &Value, w: &Value) {
    ok(
        sb,
        s,
        "client.control.complete",
        json!({"request_id":r["request_id"],"worker_token":w["worker_token"],"result":{"ok":true}}),
    );
}
fn element(text: &str) -> Value {
    json!({"selector":"body","tag":"body","rect":{"x":0,"y":0,"w":320,"h":600},"text":text,"color":"black","background":"white","fontFamily":"sans","fontSize":16,"fontWeight":400,"lineHeight":20,"radius":[0,0,0,0],"padding":[0,0,0,0],"gap":null,"overflowX":false,"overflowY":false,"clipped":false,"role":null,"name":null,"focusable":false,"href":null})
}
#[test]
fn hung_plugin_isolated_and_content_gate_override_is_person_and_content_only() {
    let sb = sandbox();
    plugin(&sb, "fx-good", false);
    let hang = plugin(&sb, "fx-hang", true);
    let s = sb.serve();
    let state = open(&sb, &s);
    let id = state["project"]["id"].as_str().unwrap();
    let got = ok(&sb, &s, "canvas.check.run", json!({"id":id}));
    let fs = got["findings"].as_array().unwrap();
    assert_eq!(got["checked"], 1);
    assert!(
        fs.iter()
            .any(|f| f["plugin"] == "fx-good" && f["rule"] == "contrast")
    );
    assert_eq!(
        fs.iter()
            .filter(|f| f["plugin"] == "fx-hang" && f["severity"] == "info")
            .count(),
        1
    );
    assert!(fs.iter().any(|f| f["rule"] == "render.unverified"));
    fs::write(hang.join("mode"), "").unwrap();
    let refused = sb.http(
        &s,
        "canvas.board.set",
        json!({"id":id,"board":"one","status":"ready","expect_rev":ok(&sb,&s,"canvas.project.get",json!({"id":id}))["project"]["rev"]}),
    );
    assert_eq!(refused.status, 409, "{}", refused.body);
    assert_eq!(refused.json()["error"]["data"]["reason"], "findings_block");
    let denied = sb.http(
        &s,
        "canvas.board.set",
        json!({"id":id,"board":"one","status":"ready","override_findings":true,"expect_rev":state["project"]["rev"]}),
    );
    assert_eq!(denied.json()["error"]["code"], "not_allowed");
    let approved = person(
        &sb,
        &s,
        json!({"id":id,"board":"one","status":"approved","override_findings":true}),
    );
    assert_eq!(approved["boards"][0]["status"], "approved");
    fs::write(sb.repo().join("canvas/one.html"), "changed").unwrap();
    assert_eq!(
        ok(&sb, &s, "canvas.finding.list", json!({"id":id}))["findings"],
        json!([])
    );
    let refused = sb.http(
        &s,
        "canvas.board.set",
        json!({"id":id,"board":"one","status":"ready","expect_rev":ok(&sb,&s,"canvas.project.get",json!({"id":id}))["project"]["rev"]}),
    );
    assert_eq!(refused.json()["error"]["code"], "conflict");
    assert!(sb.core_skips().is_empty());
}
#[test]
fn no_page_and_unknown_upload_are_refused() {
    let sb = sandbox();
    let s = sb.serve();
    let state = open(&sb, &s);
    let id = state["project"]["id"].as_str().unwrap();
    let r = sb.http(&s, "canvas.board.report", json!({"id":id,"board":"one"}));
    assert_eq!(r.json()["error"]["data"]["reason"], "no_renderer");
    let r = sb.http_request(
        &s,
        "POST",
        "/v3/canvas/report/00000000-0000-0000-0000-000000000000",
        &[],
        Some(b"{}"),
    );
    assert_eq!(r.status, 404, "{}", r.body);
    assert!(sb.core_skips().is_empty());
}
#[test]
fn report_upload_is_claimed_bounded_validated_redacted_and_cached() {
    let sb = sandbox();
    let s = sb.serve();
    let state = open(&sb, &s);
    let id = state["project"]["id"].as_str().unwrap();
    let w = report_worker(&sb, &s, id);
    let other = report_worker(&sb, &s, id);
    let result = std::thread::scope(|scope| {
        let request = scope.spawn(|| {
            ok(
                &sb,
                &s,
                "canvas.board.report",
                json!({"id":id,"board":"one","theme":"dark"}),
            )
        });
        let r = claim(&sb, &s, &w);
        assert_eq!(r["action"]["type"], "canvas.report");
        assert!(
            !r.to_string()
                .contains(state["project"]["token"].as_str().unwrap())
        );
        assert_eq!(upload(&sb, &s, &r, &other, b"{}").status, 403);
        let path = format!("/v3/canvas/report/{}", r["request_id"].as_str().unwrap());
        let huge = sb.http_request(
            &s,
            "POST",
            &path,
            &[
                ("x-pacer-client-worker", w["worker_token"].as_str().unwrap()),
                ("content-length", "2097153"),
            ],
            None,
        );
        assert_eq!(huge.status, 413, "{}", huge.body);
        assert_eq!(upload(&sb, &s, &r, &w, b"{}").status, 400);
        let body=json!({"v":1,"truncated":false,"elements":[element(state["project"]["token"].as_str().unwrap())]}).to_string();
        assert_eq!(upload(&sb, &s, &r, &w, body.as_bytes()).status, 200);
        assert_eq!(upload(&sb, &s, &r, &w, body.as_bytes()).status, 409);
        complete(&sb, &s, &r, &w);
        request.join().unwrap()
    });
    let path = PathBuf::from(result["path"].as_str().unwrap());
    assert_eq!(result["elements"], 1);
    let body = fs::read_to_string(&path).unwrap();
    assert!(body.contains("[token]"));
    assert!(!body.contains(state["project"]["token"].as_str().unwrap()));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        ok(
            &sb,
            &s,
            "canvas.board.report",
            json!({"id":id,"board":"one","theme":"dark"})
        ),
        result
    );
    assert!(sb.core_skips().is_empty());
}
#[test]
fn changed_board_rejects_upload_and_reports_conflict() {
    let sb = sandbox();
    let s = sb.serve();
    let state = open(&sb, &s);
    let id = state["project"]["id"].as_str().unwrap();
    let w = report_worker(&sb, &s, id);
    std::thread::scope(|scope| {
        let request =
            scope.spawn(|| sb.http(&s, "canvas.board.report", json!({"id":id,"board":"one"})));
        let r = claim(&sb, &s, &w);
        fs::write(sb.repo().join("canvas/one.html"), "changed").unwrap();
        assert_eq!(
            upload(
                &sb,
                &s,
                &r,
                &w,
                br#"{"v":1,"truncated":false,"elements":[]}"#
            )
            .status,
            409
        );
        assert_eq!(request.join().unwrap().json()["error"]["code"], "conflict");
    });
}

#[test]
fn checks_request_both_themes_and_pass_stored_report_references_to_plugins() {
    let sb = sandbox();
    let plugin = plugin(&sb, "fx-good", false);
    let s = sb.serve();
    let state = open(&sb, &s);
    let id = state["project"]["id"].as_str().unwrap();
    let w = report_worker(&sb, &s, id);
    let result = std::thread::scope(|scope| {
        let checking =
            scope.spawn(|| ok(&sb, &s, "canvas.check.run", json!({"id":id,"board":"one"})));
        let mut themes = vec![];
        for truncated in [true, false] {
            let r = claim(&sb, &s, &w);
            themes.push(r["action"]["theme"].clone());
            let body = json!({"v":1,"truncated":truncated,"elements":[]}).to_string();
            assert_eq!(upload(&sb, &s, &r, &w, body.as_bytes()).status, 200);
            complete(&sb, &s, &r, &w);
        }
        themes.sort_by_key(Value::to_string);
        assert_eq!(themes, vec![json!("dark"), json!("light")]);
        checking.join().unwrap()
    });
    let found = result["findings"].as_array().unwrap();
    assert!(
        found.iter().any(|f| f["rule"] == "render.unverified"
            && f["message"] == "Not verified: report truncated")
    );
    assert!(
        !found
            .iter()
            .any(|f| f["message"] == "Not verified: no renderer")
    );
    let call: Value =
        serde_json::from_slice(&fs::read(plugin.join("params.txt")).unwrap()).unwrap();
    let refs = call["params"]["reports"].as_array().unwrap();
    assert_eq!(refs.len(), 2);
    for r in refs {
        let path = PathBuf::from(r["path"].as_str().unwrap());
        assert!(path.starts_with(sb.pacer_home().join("canvas/reports")));
        assert!(path.is_file());
    }
}
#[test]
fn scheduler_polls_changed_content_with_lost_events_and_drops_disabled_findings() {
    let mut sb = sandbox();
    sb.unset_env("PACER_TEST_CANVAS_CHECKS_PAUSED");
    sb.set_env("PACER_TEST_CANVAS_LOST_EVENTS", "1");
    let plugin = plugin(&sb, "fx-good", false);
    let s = sb.serve();
    let state = open(&sb, &s);
    let id = state["project"]["id"].as_str().unwrap();
    sb.advance_clock(5.0);
    assert!(sb.wait_until(Duration::from_secs(8), || {
        !ok(&sb, &s, "canvas.finding.list", json!({"id":id}))["findings"]
            .as_array()
            .unwrap()
            .is_empty()
    }));
    let count = fs::read_to_string(plugin.join("calls.txt"))
        .unwrap()
        .lines()
        .count();
    sb.advance_clock(5.0);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        fs::read_to_string(plugin.join("calls.txt"))
            .unwrap()
            .lines()
            .count(),
        count
    );
    fs::write(sb.repo().join("canvas/one.html"), "second").unwrap();
    let hash = format!("{:x}", Sha256::digest(b"second"));
    sb.advance_clock(5.0);
    assert!(sb.wait_until(Duration::from_secs(8), || {
        ok(&sb, &s, "canvas.finding.list", json!({"id":id}))["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["hash"] == hash)
    }));
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        format!("{STRATEGY}  disabled: [fx-good]\n"),
    )
    .unwrap();
    sb.advance_clock(5.0);
    assert!(sb.wait_until(Duration::from_secs(8), || ok(
        &sb,
        &s,
        "canvas.finding.list",
        json!({"id":id})
    )["findings"]
        == json!([])));
}

#[test]
fn an_installed_checker_without_any_person_grant_does_not_apply() {
    let sb = sandbox();
    let plugin = plugin(&sb, "fx-ungranted", false);
    let s = sb.serve();
    let state = open(&sb, &s);
    let id = state["project"]["id"].as_str().unwrap();
    let got = ok(&sb, &s, "canvas.check.run", json!({"id":id}));
    assert_eq!(got["checked"], 0);
    assert_eq!(got["checkers"], json!([]));
    assert_eq!(got["findings"], json!([]));
    assert!(!plugin.join("calls.txt").exists());
    let ready = ok(
        &sb,
        &s,
        "canvas.board.set",
        json!({"id":id,"board":"one","status":"ready","expect_rev":state["project"]["rev"]}),
    );
    assert_eq!(ready["boards"][0]["status"], "ready");
}

#[test]
fn close_reopen_drops_findings_checks_overrides_and_requires_fresh_check() {
    let sb = sandbox();
    let plugin = plugin(&sb, "fx-good", false);
    let s = sb.serve();
    let state = open(&sb, &s);
    let id = state["project"]["id"].as_str().unwrap();
    ok(&sb, &s, "canvas.check.run", json!({"id":id}));
    person(
        &sb,
        &s,
        json!({"id":id,"board":"one","status":"ready","override_findings":true}),
    );
    let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
    let count = |table: &str| {
        db.query_row(
            &format!("SELECT count(*) FROM {table} WHERE project_id=?"),
            [id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    for table in [
        "canvas_findings",
        "canvas_checks",
        "canvas_finding_overrides",
    ] {
        assert!(count(table) > 0, "{table} must be populated before close");
    }
    ok(&sb, &s, "canvas.project.close", json!({"id":id}));
    for table in [
        "canvas_findings",
        "canvas_checks",
        "canvas_finding_overrides",
    ] {
        assert_eq!(count(table), 0, "close must clear {table}");
    }
    let ctx = pacer_foundation::Ctx::with(sb.home(), sb.pacer_home(), Default::default(), 1.0);
    let events = pacer_store::outbox::read_outbox_since(&ctx, 0.0).unwrap();
    assert!(
        events.iter().any(|e| {
            let d = &e["envelope"]["data"];
            d["kind"] == "canvas_finding"
                && d["id"] == format!("{id}/base/one")
                && d["removed"] == true
        }),
        "close must publish finding removal"
    );
    let reopened = ok(
        &sb,
        &s,
        "canvas.project.open",
        json!({"path":sb.repo().join("canvas")}),
    );
    assert_eq!(reopened["project"]["id"], id);
    assert_eq!(
        reopened["boards"][0]["status"], "draft",
        "unchanged ready board needs a fresh check"
    );
    assert_eq!(count("canvas_checks"), 0);
    let calls = || {
        fs::read_to_string(plugin.join("calls.txt"))
            .unwrap()
            .lines()
            .count()
    };
    let before = calls();
    let checked = ok(&sb, &s, "canvas.check.run", json!({"id":id}));
    assert!(calls() > before);
    assert_eq!(count("canvas_checks"), 1);
    assert!(
        checked["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["rule"] == "contrast")
    );
    assert_eq!(count("canvas_finding_overrides"), 0);
}

#[test]
fn plugin_error_words_do_not_impersonate_owner_failure() {
    let sb = sandbox();
    let plugin = plugin(&sb, "fx-good", false);
    let s = sb.serve();
    let state = open(&sb, &s);
    let id = state["project"]["id"].as_str().unwrap();
    ok(&sb, &s, "canvas.check.run", json!({"id":id}));
    fs::write(plugin.join("mode"), "error").unwrap();
    let result = ok(&sb, &s, "canvas.check.run", json!({"id":id}));
    let found = result["findings"].as_array().unwrap();
    let own: Vec<_> = found.iter().filter(|f| f["plugin"] == "fx-good").collect();
    assert_eq!(own.len(), 1);
    assert_eq!(own[0]["rule"], "check.failed");
    assert_eq!(own[0]["severity"], "info");
    assert!(!found.iter().any(|f| f["rule"] == "check.unavailable"));
}

#[test]
fn task_view_checker_uses_base_kind_and_view_local_paths() {
    let sb = sandbox();
    let plugin = plugin(&sb, "fx-good", false);
    let s = sb.serve();
    let state = open(&sb, &s);
    let id = state["project"]["id"].as_str().unwrap();
    let work = sb.home().join("task-work");
    let root = work.join("canvas");
    let gd = sb.repo().join(".git/worktrees/task");
    fs::create_dir_all(&gd).unwrap();
    fs::create_dir_all(root.join("local-assets")).unwrap();
    fs::write(gd.join("commondir"), "../..\n").unwrap();
    fs::write(gd.join("HEAD"), "ref: refs/heads/topic\n").unwrap();
    fs::write(work.join(".git"), format!("gitdir: {}\n", gd.display())).unwrap();
    fs::write(root.join("one.html"), "task board").unwrap();
    let tid = "t-20261214-100000-aaaa";
    pacer_store::TaskStore::open(sb.pacer_home()).unwrap().insert(&json!({"id":tid,"rev":1,"state":"done","createdAt":1.0,"brief":{"repo":sb.repo(),"goal":"fixture"},"attempts":[],"worktree":work,"executor":"fixture"}),1.0).unwrap();
    for kind in [Some("other"), None] {
        let mut index: Value =
            serde_json::from_slice(&fs::read(sb.repo().join("canvas/canvas.json")).unwrap())
                .unwrap();
        index.as_object_mut().unwrap().remove("kind");
        if let Some(kind) = kind {
            index["kind"] = json!(kind);
        }
        index["assets"] = json!("local-assets");
        fs::write(root.join("canvas.json"), index.to_string()).unwrap();
        ok(&sb, &s, "canvas.project.open", json!({"path":root}));
        ok(
            &sb,
            &s,
            "canvas.check.run",
            json!({"id":id,"view":format!("task:{tid}"),"board":"one"}),
        );
        let call: Value =
            serde_json::from_slice(&fs::read(plugin.join("params.txt")).unwrap()).unwrap();
        let p = &call["params"];
        assert_eq!(
            p["project"]["kind"], "design",
            "base kind must win over task kind {kind:?}"
        );
        assert_eq!(p["projectPath"], json!(root));
        assert_eq!(
            p["boardPath"],
            json!(root.join("one.html").canonicalize().unwrap())
        );
        assert_eq!(
            p["assetsPath"],
            json!(root.join("local-assets").canonicalize().unwrap())
        );
    }
}

#[test]
fn genuine_owner_failing_mark_still_holds_the_board() {
    let sb = sandbox();
    let plugin = plugin(&sb, "fx-good", false);
    // Three refused handshakes give the owner a persistent failing mark.
    fs::write(
        plugin.join("run.sh"),
        SCRIPT.replace(
            "\"id\":\"%s\",\"version\"",
            "\"id\":\"wrong-%s\",\"version\"",
        ),
    )
    .unwrap();
    let s = sb.serve();
    let state = open(&sb, &s);
    let id = state["project"]["id"].as_str().unwrap();
    for _ in 0..3 {
        ok(&sb, &s, "canvas.check.run", json!({"id":id}));
    }
    let result = ok(&sb, &s, "canvas.check.run", json!({"id":id}));
    assert!(
        result["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["plugin"] == "pacer"
                && f["rule"] == "check.unavailable"
                && f["severity"] == "block")
    );
    assert!(!plugin.join("calls.txt").exists());
}

#[test]
fn close_during_final_check_discards_its_writes_and_publication() {
    for reopen_before_resume in [false, true] {
        let sb = sandbox();
        let plugin = plugin(&sb, "fx-good", false);
        let s = sb.serve();
        let state = open(&sb, &s);
        let id = state["project"]["id"].as_str().unwrap();
        let pause = sb.pacer_home().join(".test-canvas-check-pause");
        let reached = sb.pacer_home().join(".test-canvas-check-ready");
        fs::write(&pause, "pause").unwrap();
        let ctx = pacer_foundation::Ctx::with(sb.home(), sb.pacer_home(), Default::default(), 1.0);
        let db = rusqlite::Connection::open(sb.pacer_home().join("state/tasks.db")).unwrap();
        std::thread::scope(|scope| {
            let request = scope.spawn(|| sb.http(&s, "canvas.check.run", json!({"id":id})));
            assert!(
                sb.wait_until(Duration::from_secs(8), || reached.exists()),
                "check must reach final identity/replacement seam"
            );
            ok(&sb, &s, "canvas.project.close", json!({"id":id}));
            let closed_seq = pacer_store::outbox::read_latest(&ctx)["seq"]
                .as_f64()
                .unwrap();
            if reopen_before_resume {
                ok(
                    &sb,
                    &s,
                    "canvas.project.open",
                    json!({"path":sb.repo().join("canvas")}),
                );
            }
            fs::remove_file(&pause).unwrap();
            let reply = request.join().unwrap();
            for table in [
                "canvas_findings",
                "canvas_checks",
                "canvas_finding_overrides",
            ] {
                let count: i64 = db
                    .query_row(
                        &format!("SELECT count(*) FROM {table} WHERE project_id=?"),
                        [id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    count, 0,
                    "in-flight check must not repopulate {table} after close (reopened={reopen_before_resume})"
                );
            }
            assert_eq!(
                reply.status,
                if reopen_before_resume { 200 } else { 404 },
                "{}",
                reply.body
            );
            let events = pacer_store::outbox::read_outbox_since(&ctx, closed_seq).unwrap();
            assert!(
                !events.iter().any(|e| {
                    let d = &e["envelope"]["data"];
                    d["kind"] == "canvas_finding"
                        && d["id"] == format!("{id}/base/one")
                        && d["removed"] != true
                }),
                "in-flight check must not publish findings after close"
            );
        });
        if !reopen_before_resume {
            ok(
                &sb,
                &s,
                "canvas.project.open",
                json!({"path":sb.repo().join("canvas")}),
            );
        }
        let calls = || {
            fs::read_to_string(plugin.join("calls.txt"))
                .unwrap()
                .lines()
                .count()
        };
        let before = calls();
        let checked = ok(&sb, &s, "canvas.check.run", json!({"id":id}));
        assert!(
            calls() > before,
            "reopened project requires a fresh checker call"
        );
        assert!(
            checked["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["rule"] == "contrast")
        );
    }
}

/// A bare `pacer api --stdio` process owns no plugin, so with the core off a design check asked there is
/// a fixed refusal (SW6-7); the CLI and the MCP server ask the service, which runs it.
#[test]
fn a_design_check_over_stdio_is_the_services_to_run() {
    let sb = sandbox();
    let dir = plugin(&sb, "fx-good", false);
    let s = sb.serve();
    let id = open(&sb, &s)["project"]["id"].clone();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol":3}));
    let reply = rpc.call("canvas.check.run", json!({"id":id}));
    assert_eq!(reply["error"]["data"]["code"], "unavailable", "{reply}");
    assert_eq!(
        reply["error"]["message"], "canvas checks need the service",
        "{reply}"
    );
    assert!(!dir.join("calls.txt").exists(), "a plugin ran");
    assert_eq!(
        ok(&sb, &s, "canvas.check.run", json!({"id":id}))["checked"],
        1
    );
}
