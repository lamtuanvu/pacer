//! S1.0 scenarios: the core-off switch, the tripwire, and the same sandbox with the core on.
//! Needs `cargo build -p pacer`; the harness builds it when it is missing.
use pacer_acceptance::{Mode, Opts, Recipe, Sandbox};
use serde_json::json;
use std::time::Duration;

fn off() -> Sandbox {
    Sandbox::new(Opts::core_off())
}

#[test]
fn core_off_serve_answers_hello_and_starts_no_core() {
    let sb = off();
    let service = sb.serve();
    let reply = sb.http_raw(&service, "GET", "/v3/hello");
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.header("x-pacer"), Some("1"));
    assert_eq!(reply.json()["protocol"], "3.0.0");
    assert!(!sb.marker_present(), "the tripwire ran");
    // The service is the only process in its group: no core child, no node, no bun.
    let group = sb.group_processes(service.pid);
    assert_eq!(group.len(), 1, "unexpected processes: {group:?}");
    // Health stays up with no core to probe.
    let health = sb.http_raw(&service, "GET", "/health");
    assert_eq!(health.status, 200, "{}", health.body);
}

#[test]
fn core_off_native_op_answers_over_http_and_stdio() {
    let sb = off();
    let service = sb.serve();
    let reply = sb.http(&service, "version.get", json!({}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert!(
        reply.json()["result"]["pacer"].is_string(),
        "{}",
        reply.body
    );
    let mut rpc = sb.stdio();
    let hello = rpc.call("hello", json!({"protocol": 3}));
    assert_eq!(hello["result"]["protocol"], "3.0.0", "{hello}");
    let version = rpc.call("version.get", json!({}));
    assert!(version["result"]["pacer"].is_string(), "{version}");
    assert_eq!(rpc.finish(), Some(0));
    assert!(!sb.marker_present());
}

/// S8.2: protocol 2 is gone. Over HTTP every method and path under `/v2` is a 404 naming `/v3`.
fn assert_v2_is_gone(sb: &Sandbox, service: &pacer_acceptance::Service) {
    for (method, path) in [
        ("GET", "/v2/hello"),
        ("GET", "/v2/snapshot"),
        ("POST", "/v2/ops/version.get"),
        ("GET", "/v2/events"),
    ] {
        let reply = sb.http_raw(service, method, path);
        assert_eq!(reply.status, 404, "{method} {path}: {}", reply.body);
        assert_eq!(reply.json()["error"]["code"], "unknown_op", "{path}");
        assert!(
            reply.json()["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("/v3")),
            "{path}: {}",
            reply.body
        );
        assert_eq!(reply.header("deprecation"), None, "{path}");
        assert_eq!(reply.header("sunset"), None, "{path}");
    }
    // `/v3/hello` still answers and no longer carries the overlap fields.
    let hello = sb.http_raw(service, "GET", "/v3/hello");
    assert_eq!(hello.status, 200, "{}", hello.body);
    assert_eq!(hello.header("deprecation"), None);
    for field in ["previous", "previousRemovedIn", "removedIn"] {
        assert!(hello.json().get(field).is_none(), "{field}: {}", hello.body);
    }
}

/// S8.2: stdio negotiates protocol 3 only. Protocol 2 and every request before a successful
/// `hello` are `invalid_input` errors that name v3.
fn assert_stdio_is_v3_only(sb: &Sandbox) {
    let mut rpc = sb.stdio();
    let before = rpc.call("version.get", json!({}));
    assert_eq!(before["error"]["data"]["code"], "invalid_input", "{before}");
    assert!(
        before["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("v3")),
        "{before}"
    );
    for params in [json!({"protocol": 2}), json!({}), json!({"protocol": 4})] {
        let reply = rpc.call("hello", params.clone());
        assert_eq!(reply["error"]["data"]["code"], "invalid_input", "{reply}");
        assert!(
            reply["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("v3")),
            "{params}: {reply}"
        );
    }
    let still_refused = rpc.call("version.get", json!({}));
    assert_eq!(
        still_refused["error"]["data"]["code"], "invalid_input",
        "{still_refused}"
    );
    let hello = rpc.call("hello", json!({"protocol": 3}));
    assert_eq!(hello["result"]["protocol"], "3.0.0", "{hello}");
    for field in ["previous", "previousRemovedIn", "removedIn"] {
        assert!(hello["result"].get(field).is_none(), "{field}: {hello}");
    }
    // A later protocol 2 hello is refused and leaves the negotiated session working.
    let refused = rpc.call("hello", json!({"protocol": 2}));
    assert_eq!(
        refused["error"]["data"]["code"], "invalid_input",
        "{refused}"
    );
    let version = rpc.call("version.get", json!({}));
    assert!(version["result"]["pacer"].is_string(), "{version}");
}

#[test]
fn core_off_v2_is_gone_over_http() {
    let sb = off();
    let service = sb.serve();
    assert_v2_is_gone(&sb, &service);
    assert!(!sb.marker_present(), "the tripwire ran");
}

#[test]
fn core_off_stdio_serves_protocol_3_only() {
    let sb = off();
    assert_stdio_is_v3_only(&sb);
    assert!(!sb.marker_present(), "the tripwire ran");
}

#[test]
fn core_on_v2_is_gone_and_stdio_serves_protocol_3_only() {
    let sb = Sandbox::new(Opts::core_on());
    let service = sb.serve();
    // The 404 is the front door's own answer: it never reaches the fake core.
    assert_v2_is_gone(&sb, &service);
    assert_stdio_is_v3_only(&sb);
}

#[test]
fn core_off_forwarded_op_is_unavailable_and_names_its_slice() {
    let mut sb = off();
    sb.allow_core_reach("canvas.board.screenshot");
    sb.allow_core_reach("_internal.host-read.parts");
    let service = sb.serve();
    let reply = sb.http(&service, "canvas.board.screenshot", json!({}));
    assert_eq!(reply.status, 503, "{}", reply.body);
    let error = &reply.json()["error"];
    assert_eq!(error["code"], "unavailable");
    assert_eq!(
        error["message"],
        "canvas.board.screenshot is not available in this build yet"
    );
    assert_eq!(error["data"]["slice"], "S6");
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("canvas.board.screenshot", json!({}));
    assert_eq!(reply["error"]["data"]["code"], "unavailable", "{reply}");
    assert_eq!(reply["error"]["data"]["slice"], "S6", "{reply}");
    // A native op whose bridge to the absent core fails answers unavailable too, naming its slice.
    let reply = rpc.call("host.list", json!({}));
    assert_eq!(reply["error"]["data"]["code"], "unavailable", "{reply}");
    assert_eq!(reply["error"]["data"]["slice"], "S5", "{reply}");
    // Over HTTP the same op names its slice.
    let reply = sb.http(&service, "host.list", json!({}));
    assert_eq!(reply.status, 503, "{}", reply.body);
    assert_eq!(
        reply.json()["error"]["data"]["slice"],
        "S5",
        "{}",
        reply.body
    );
    drop(rpc);
    assert!(!sb.marker_present());
}

#[test]
fn core_off_cli_verb_without_a_native_handler_exits_69() {
    let sb = off();
    let output = sb.cli(&["status"]);
    assert_eq!(output.code, 69, "{}", output.stderr);
    assert!(
        output
            .stderr
            .contains("`status` is not available in this build yet"),
        "{}",
        output.stderr
    );
    let version = sb.cli(&["--version"]);
    assert_eq!(version.code, 0);
    assert!(!sb.marker_present(), "the tripwire ran");
}

#[test]
fn core_off_ignores_forward_ops_with_a_warning() {
    let mut sb = off();
    sb.set_env("PACER_FORWARD_OPS", "*");
    let output = sb.cli(&["api", "--stdio"]);
    assert_eq!(output.code, 0, "{}", output.stderr);
    assert!(
        output.stderr.contains("PACER_FORWARD_OPS is ignored"),
        "{}",
        output.stderr
    );
    let service = sb.serve();
    // `*` would have forwarded every op; core-off still answers natively.
    let reply = sb.http(&service, "version.get", json!({}));
    assert_eq!(reply.status, 200, "{}", reply.body);
}

#[test]
fn core_off_event_stream_opens() {
    let sb = off();
    let service = sb.serve();
    let events = sb.events(&service, None);
    assert_eq!(events.status, 200);
    assert!(
        events
            .content_type()
            .is_some_and(|t| t.starts_with("text/event-stream"))
    );
}

#[test]
fn dropping_a_core_off_sandbox_fails_when_the_tripwire_ran() {
    let sb = off();
    std::fs::write(sb.marker(), "spawned\n").unwrap_or_else(|e| panic!("{e}"));
    let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(sb)));
    assert!(dropped.is_err(), "the Drop check did not fire");
}

#[test]
fn core_on_the_same_sandbox_still_forwards() {
    let sb = Sandbox::new(Opts::core_on());
    assert_eq!(sb.mode(), Mode::CoreOn);
    let service = sb.serve();
    // The fake core is announced asynchronously; the door answers 502 until it is.
    let mut reply = sb.http(&service, "canvas.board.screenshot", json!({}));
    sb.wait_until(Duration::from_secs(20), || {
        reply = sb.http(&service, "canvas.board.screenshot", json!({}));
        reply.status == 200
    });
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.json()["result"]["forwarded"], true);
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("canvas.board.screenshot", json!({}));
    assert_eq!(reply["result"]["forwarded"], true, "{reply}");
    // A native op is still native with the core on.
    let version = rpc.call("version.get", json!({}));
    assert!(version["result"]["pacer"].is_string(), "{version}");
}

#[test]
fn stub_agents_play_their_recipes() {
    let sb = off();
    sb.stub("claude", Recipe::Ok);
    let output = sb.run_on_path("claude", &[]);
    assert_eq!(output.code, 0, "{}", output.stderr);
    assert!(
        output.stdout.contains(r#""status":"completed""#),
        "{}",
        output.stdout
    );
    assert_eq!(
        std::fs::read_to_string(sb.repo().join("out.txt"))
            .ok()
            .as_deref(),
        Some("done\n")
    );
    sb.stub("codex", Recipe::Broken);
    assert_eq!(sb.run_on_path("codex", &[]).code, 127);
    sb.stub("opencode", Recipe::Limit);
    let limit = sb.run_on_path("opencode", &[]);
    assert_eq!(limit.code, 1);
    assert!(limit.stdout.contains("resets in 2h"), "{}", limit.stdout);
}

#[test]
fn the_sandbox_has_a_repository_and_a_bare_origin() {
    let sb = off();
    assert!(sb.repo().join("README.md").is_file());
    assert!(sb.origin().join("HEAD").is_file());
    let temp = std::env::temp_dir().canonicalize().unwrap_or_default();
    let home = sb.home().canonicalize().unwrap_or_default();
    assert!(home.starts_with(&temp), "{home:?} is not under {temp:?}");
    assert_ne!(sb.pacer_home(), sb.home().join(".pacer"));
    // Never the developer's real home.
    assert_ne!(Some(sb.home().into_os_string()), std::env::var_os("HOME"));
}

/// The reviewer's case: a message to the human commits natively, but its notify effect needs the core.
#[test]
fn core_off_msg_send_does_not_pass_silently_when_a_core_effect_is_skipped() {
    let mut sb = off();
    let service = sb.serve();
    let reply = sb.http(&service, "msg.send", json!({"to": "human", "body": "hi"}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    // The write stands, and the result says which Core effect did not run.
    assert_eq!(
        reply.json()["result"]["coreEffectsSkipped"],
        json!(["notify"]),
        "{}",
        reply.body
    );
    assert!(
        sb.wait_until(Duration::from_secs(5), || { !sb.core_skips().is_empty() }),
        "no skip line: {:?}",
        sb.core_skips()
    );
    // One attempt, one line, named by the bridge that found no core.
    assert_eq!(
        sb.core_skips(),
        vec!["bridge pacer_core_bridge::msg_write_sync".to_owned()]
    );
    sb.allow_core_reach("bridge pacer_core_bridge::msg_write_sync");
}

#[test]
fn an_unallowed_core_reach_fails_the_sandbox_on_drop() {
    let sb = off();
    let service = sb.serve();
    let reply = sb.http(&service, "msg.send", json!({"to": "human", "body": "hi"}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert!(sb.wait_until(Duration::from_secs(5), || !sb.core_skips().is_empty()));
    drop(service);
    let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(sb)));
    assert!(
        dropped.is_err(),
        "the Drop check did not see the skipped effect"
    );
}

#[test]
fn core_off_stdio_msg_send_reports_the_skipped_effect_too() {
    let mut sb = off();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("msg.send", json!({"to": "human", "body": "hi"}));
    assert_eq!(
        reply["result"]["coreEffectsSkipped"],
        json!(["notify"]),
        "{reply}"
    );
    drop(rpc);
    sb.allow_core_reach("_internal.msg.effects");
}

#[test]
fn an_allowance_is_the_whole_skip_text_not_a_substring() {
    let mut sb = off();
    sb.allow_core_reach("canvas"); // a prefix of `canvas.board.screenshot`: must not match it
    let service = sb.serve();
    let reply = sb.http(&service, "canvas.board.screenshot", json!({}));
    assert_eq!(reply.status, 503, "{}", reply.body);
    drop(service);
    let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(sb)));
    assert!(dropped.is_err(), "a substring allowance let the skip pass");
}

#[test]
fn a_dot_allowance_does_not_allow_everything() {
    let mut sb = off();
    sb.allow_core_reach(".");
    let service = sb.serve();
    sb.http(&service, "canvas.board.screenshot", json!({}));
    drop(service);
    let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(sb)));
    assert!(dropped.is_err(), "`.` allowed an unrelated skip");
}

#[test]
fn an_empty_allowance_panics() {
    let mut sb = off();
    for what in ["", "  "] {
        let tried =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sb.allow_core_reach(what)));
        assert!(tried.is_err(), "{what:?} was accepted");
    }
}

#[test]
fn an_allowance_that_matched_nothing_fails_the_sandbox_on_drop() {
    let mut sb = off();
    sb.allow_core_reach("canvas.board.screenshot");
    let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(sb)));
    assert!(dropped.is_err(), "a stale allowance went unnoticed");
}

#[test]
fn core_off_self_repair_is_refused() {
    let sb = off();
    let output = sb.cli(&["self-repair"]);
    assert_eq!(output.code, 69, "{}", output.stderr);
}

#[cfg(feature = "test-seams")]
#[test]
fn seam_kills_the_service_and_its_port_goes_quiet() {
    use pacer_acceptance::{Seam, SeamStep, Who};
    let sb = off();
    let mut service = sb.serve();
    assert_eq!(sb.http(&service, "version.get", json!({})).status, 200);
    sb.seam(
        &mut service,
        Seam::Kill {
            who: Who::Serve,
            after: SeamStep::Immediately,
        },
    );
    assert!(
        sb.wait_until(Duration::from_secs(5), || {
            std::net::TcpStream::connect(("127.0.0.1", service.port)).is_err()
        }),
        "the killed service still accepts connections"
    );
}
