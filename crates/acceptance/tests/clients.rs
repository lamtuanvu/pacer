//! S5.3 scenarios: client registry and client control, answered natively with the core off.
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    time::Duration,
};

fn off() -> Sandbox {
    Sandbox::new(Opts::core_off())
}

fn ok(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

fn refused(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert!(reply.status >= 400, "{op} should fail: {}", reply.body);
    reply.json()["error"].clone()
}

fn enroll(sb: &Sandbox, service: &Service) -> (String, String) {
    let reply = ok(
        sb,
        service,
        "client.control.enroll",
        json!({"kind": "app", "window": "main"}),
    );
    (
        reply["client_id"].as_str().unwrap_or_default().to_owned(),
        reply["worker_token"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    )
}

/// 1: a client past its lease is absent from `client.list`.
#[test]
fn k1_a_client_past_its_lease_is_absent() {
    let sb = off();
    let service = sb.serve();
    let live = ok(
        &sb,
        &service,
        "client.register",
        json!({"kind": "tui", "version": "1"}),
    );
    let stale = ok(
        &sb,
        &service,
        "client.register",
        json!({"kind": "cli", "version": "1"}),
    );
    assert_eq!(live["lease_s"], 30, "{live}");
    assert_eq!(
        ok(&sb, &service, "client.list", json!({}))
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    // Age one entry's heartbeat past the 45 s lapse, as a client that went quiet.
    let path = sb.pacer_home().join("state").join("clients.json");
    let mut entries: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap_or_default())
        .unwrap_or_else(|e| panic!("{e}"));
    for entry in entries.as_array_mut().into_iter().flatten() {
        if entry["client_id"] == stale["client_id"] {
            entry["heartbeatAt"] = json!(1);
        }
    }
    fs::write(&path, entries.to_string()).unwrap_or_else(|e| panic!("{e}"));
    let list = ok(&sb, &service, "client.list", json!({}));
    let ids: Vec<&Value> = list
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| &c["client_id"])
        .collect();
    assert_eq!(ids, vec![&live["client_id"]], "{list}");
    // A heartbeat for the live one still works, an unknown one is invalid.
    ok(
        &sb,
        &service,
        "client.heartbeat",
        json!({"client_id": live["client_id"]}),
    );
    let error = refused(
        &sb,
        &service,
        "client.heartbeat",
        json!({"client_id": "nope"}),
    );
    assert_eq!(error["code"], "invalid_input", "{error}");
    // A desktop client may enrol a capture worker (S4.14); anything else is refused.
    let desktop = ok(
        &sb,
        &service,
        "client.register",
        json!({"kind": "desktop", "version": "1", "capture": true}),
    );
    assert_eq!(
        desktop["capture_worker"].as_str().map(str::len),
        Some(64),
        "{desktop}"
    );
    let error = refused(
        &sb,
        &service,
        "client.register",
        json!({"kind": "app", "version": "1", "capture": true}),
    );
    assert_eq!(error["code"], "invalid_input", "{error}");
}

/// 2: a wrong worker token is `not_allowed` and the request stays pending.
#[test]
fn k2_a_wrong_token_is_not_allowed_and_the_request_stays_pending() {
    let sb = off();
    let service = sb.serve();
    let (id, token) = enroll(&sb, &service);
    let targets = ok(&sb, &service, "client.control.targets", json!({}));
    assert_eq!(targets[0]["client_id"], json!(id), "{targets}");
    assert!(targets[0].get("worker_token").is_none(), "{targets}");
    let request = ok(
        &sb,
        &service,
        "client.control.request",
        json!({"client_id": id, "action": {"type": "theme.set", "value": "dark"}}),
    );
    let rid = request["request_id"].clone();
    let error = refused(
        &sb,
        &service,
        "client.control.claim",
        json!({"client_id": id, "worker_token": "0".repeat(64)}),
    );
    assert_eq!(error["code"], "not_allowed", "{error}");
    let seen = ok(
        &sb,
        &service,
        "client.control.result",
        json!({"request_id": rid}),
    );
    assert_eq!(seen["status"], "pending", "{seen}");
    // The right token claims it, completes it, and the result reads back.
    let claimed = ok(
        &sb,
        &service,
        "client.control.claim",
        json!({"client_id": id, "worker_token": token}),
    );
    assert_eq!(
        claimed["action"],
        json!({"type": "theme.set", "value": "dark"}),
        "{claimed}"
    );
    let done = ok(
        &sb,
        &service,
        "client.control.complete",
        json!({"request_id": rid, "worker_token": token, "result": {"ok": true}}),
    );
    assert_eq!(done["status"], "complete", "{done}");
    assert_eq!(done["result"], json!({"ok": true}), "{done}");
}

/// 3: a claimed request never completed fails `client_timeout` after its deadline (clock seam).
#[cfg(feature = "test-seams")]
#[test]
fn k3_a_claimed_request_never_completed_times_out() {
    let sb = off();
    let service = sb.serve();
    let (id, token) = enroll(&sb, &service);
    let request = ok(
        &sb,
        &service,
        "client.control.request",
        json!({"client_id": id, "action": {"type": "theme.get"}}),
    );
    let rid = request["request_id"].clone();
    ok(
        &sb,
        &service,
        "client.control.claim",
        json!({"client_id": id, "worker_token": token}),
    );
    // The deadline is 30 s; the worker lease (60 s) outlives it.
    sb.advance_clock(31.0);
    let seen = ok(
        &sb,
        &service,
        "client.control.result",
        json!({"request_id": rid}),
    );
    assert_eq!(seen["status"], "failed", "{seen}");
    assert_eq!(seen["error"], "client_timeout", "{seen}");
}

/// 1b: wall-clock expiry through the clock seam: a client that stops beating drops out of the list.
#[cfg(feature = "test-seams")]
#[test]
fn k1b_a_client_expires_with_the_clock() {
    let sb = off();
    let service = sb.serve();
    let quiet = ok(
        &sb,
        &service,
        "client.register",
        json!({"kind": "cli", "version": "1"}),
    );
    sb.advance_clock(30.0);
    let live = ok(
        &sb,
        &service,
        "client.register",
        json!({"kind": "tui", "version": "1"}),
    );
    sb.advance_clock(20.0);
    ok(
        &sb,
        &service,
        "client.heartbeat",
        json!({"client_id": live["client_id"]}),
    );
    let list = ok(&sb, &service, "client.list", json!({}));
    let ids: Vec<&Value> = list
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| &c["client_id"])
        .collect();
    assert_eq!(ids, vec![&live["client_id"]], "{list} vs {quiet}");
}

/// 4: with the worker cap reached the next enrol is `conflict`.
#[test]
fn k4_the_worker_cap_makes_the_next_enrol_a_conflict() {
    let sb = off();
    let service = sb.serve();
    for _ in 0..64 {
        enroll(&sb, &service);
    }
    let error = refused(
        &sb,
        &service,
        "client.control.enroll",
        json!({"kind": "app", "window": "main"}),
    );
    assert_eq!(error["code"], "conflict", "{error}");
}

/// 5: after a service restart an old token is rejected.
#[test]
fn k5_an_old_token_is_rejected_after_a_restart() {
    let sb = off();
    let service = sb.serve();
    let (id, token) = enroll(&sb, &service);
    drop(service);
    let service = sb.serve();
    let error = refused(
        &sb,
        &service,
        "client.control.claim",
        json!({"client_id": id, "worker_token": token}),
    );
    assert_eq!(error["code"], "not_allowed", "{error}");
    assert_eq!(
        ok(&sb, &service, "client.control.targets", json!({})),
        json!([])
    );
}

/// 6: under a work grant every `client.*` operation is refused, over stdio and HTTP, never forwarded.
#[test]
fn k6_a_work_grant_is_refused_never_forwarded() {
    const OPS: [&str; 9] = [
        "client.register",
        "client.heartbeat",
        "client.list",
        "client.control.enroll",
        "client.control.targets",
        "client.control.request",
        "client.control.result",
        "client.control.claim",
        "client.control.complete",
    ];
    let mut sb = off();
    // The native scoped session answers hello; no operation may reach the core.
    sb.set_env("PACER_WORK_GRANT", &format!("pwg_{}", "a".repeat(64)));
    let mut rpc = sb.stdio();
    let hello = rpc.call("hello", json!({"protocol": 3}));
    assert_eq!(hello["result"]["protocol"], "3.0.0", "{hello}");
    for op in OPS {
        let reply = rpc.call(op, json!({}));
        assert_eq!(
            reply["error"]["data"]["code"], "not_allowed",
            "{op}: {reply}"
        );
    }
    assert_eq!(rpc.finish(), Some(0));
    // C1 refuses starting a listener under a work grant. Start an owner
    // listener, then present the scoped bearer to its authenticated HTTP door.
    let refused = sb.cli(&["serve", "--port", "0"]);
    assert_eq!(refused.code, 2, "{refused:?}");
    assert!(
        refused
            .stderr
            .contains("work grants only allow scoped dispatch")
    );
    sb.unset_env("PACER_WORK_GRANT");
    let service = sb.serve();
    let grant = format!("pwg_{}", "b".repeat(64));
    for op in OPS {
        let body = "{}";
        let request = format!(
            "POST /v3/ops/{op} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {grant}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            service.port,
            body.len()
        );
        let mut stream =
            TcpStream::connect(("127.0.0.1", service.port)).unwrap_or_else(|e| panic!("{e}"));
        stream
            .write_all(request.as_bytes())
            .unwrap_or_else(|e| panic!("{e}"));
        let mut text = String::new();
        stream
            .read_to_string(&mut text)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(text.starts_with("HTTP/1.1 401"), "{op}: {text}");
        assert!(text.contains("not_allowed"), "{op}: {text}");
    }
    assert!(!sb.marker_present());
}

/// 7: with the core on, a canvas report worker is the core's (S6.C6): its enrol, and the claim
/// and complete of a worker the Rust broker does not hold, are forwarded; the rest stays native.
#[test]
fn k7_canvas_report_workers_are_forwarded_to_the_core() {
    let sb = Sandbox::new(Opts::core_on());
    let service = sb.serve();
    // The fake core is announced asynchronously; the door answers 502 until it is.
    assert!(
        sb.wait_until(Duration::from_secs(30), || {
            sb.http(&service, "canvas.finding.list", json!({})).status == 200
        }),
        "the fake core never came up"
    );
    let enrol = ok(
        &sb,
        &service,
        "client.control.enroll",
        json!({"kind": "app", "window": "main", "features": ["canvas.report:cnv_abcdefghij"]}),
    );
    assert_eq!(enrol["forwarded"], true, "{enrol}");
    let claim = ok(
        &sb,
        &service,
        "client.control.claim",
        json!({"client_id": "11111111-1111-4111-8111-111111111111", "worker_token": "a".repeat(64)}),
    );
    assert_eq!(claim["forwarded"], true, "{claim}");
    let complete = ok(
        &sb,
        &service,
        "client.control.complete",
        json!({"request_id": "11111111-1111-4111-8111-111111111111", "worker_token": "a".repeat(64)}),
    );
    assert_eq!(complete["forwarded"], true, "{complete}");
    // A page worker, and the registry, never leave Rust.
    let page = ok(
        &sb,
        &service,
        "client.control.enroll",
        json!({"kind": "app", "window": "main"}),
    );
    assert!(page["worker_token"].is_string(), "{page}");
    let listed = ok(&sb, &service, "client.list", json!({}));
    assert!(listed.is_array(), "{listed}");
}
