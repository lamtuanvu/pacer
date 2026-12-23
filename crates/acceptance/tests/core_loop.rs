//! S1.0 scenarios: the core-off switch, the tripwire, and the same sandbox with the core on.
//! Needs `cargo build -p pacer`; the harness builds it when it is missing.
use pacer_acceptance::{Mode, Opts, Recipe, Sandbox};
use serde_json::json;
use std::time::Duration;

fn off() -> Sandbox {
    Sandbox::new(Opts::core_off())
}

/// The first of the two children a core-off service may have: listing the bundled plugins asks the assistant
/// binary beside it for its version, as TypeScript does.
fn version_check(pacer: &std::path::Path) -> String {
    let assistant = pacer.with_file_name("pacer-assistant-pacer");
    format!("{} --version", assistant.display())
}

/// How macOS `ps` shows that check while it starts or exits: its name alone, cut to 16 bytes.
const CHECK_WITHOUT_ARGUMENTS: &str = "(pacer-assistant-)";

/// The second, on macOS: the service asks `ps` for the start time it writes into its lock files
/// (`probe_ps` in pacer-foundation's `lock.rs`), once, whichever lock comes first.
fn is_lock_probe(command: &str) -> bool {
    command == "(ps)"
        || command
            .strip_prefix("/bin/ps -o stat=,lstart= -p ")
            .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
}

/// The processes of a service's group that are none of these: the service, its one version check
/// and its one lock probe.
fn unexpected(group: &[String], service: &str, check: &str) -> Vec<String> {
    let mut group = group.to_vec();
    let allowed: [&dyn Fn(&str) -> bool; 3] = [
        &|command| command == service,
        &|command| command == check || command == CHECK_WITHOUT_ARGUMENTS,
        &is_lock_probe,
    ];
    for allowed in allowed {
        if let Some(at) = group.iter().position(|command| allowed(command)) {
            group.remove(at);
        }
    }
    group
}

/// The service ends up alone in its group: no core child, no node, no bun. Until then nothing but
/// the version check, which ends within its own 5 s limit, and the lock probe may appear beside it.
fn only_the_service(sb: &Sandbox, service: &pacer_acceptance::Service) {
    let serve = format!("{} serve --port 0", sb.pacer_bin().display());
    let check = version_check(sb.pacer_bin());
    let mut group = Vec::new();
    let alone = sb.wait_until(Duration::from_secs(10), || {
        group = sb.group_processes(service.pid);
        let others = unexpected(&group, &serve, &check);
        assert!(others.is_empty(), "unexpected processes: {others:?}");
        group == [serve.as_str()]
    });
    assert!(alone, "the service is not alone in its group: {group:?}");
}

#[test]
fn only_the_assistant_version_check_and_the_lock_probe_are_excused() {
    let (serve, check) = (
        "/x/pacer serve --port 0",
        "/x/pacer-assistant-pacer --version",
    );
    let probe = "/bin/ps -o stat=,lstart= -p 4242";
    let extra = |command: &str| {
        let group = [serve, check, probe, command].map(str::to_owned);
        unexpected(&group, serve, check)
    };
    let group = [serve, check].map(str::to_owned);
    assert!(unexpected(&group, serve, check).is_empty());
    let group = [serve, check, probe].map(str::to_owned);
    assert!(unexpected(&group, serve, check).is_empty());
    let ending = [serve, CHECK_WITHOUT_ARGUMENTS, "(ps)"].map(str::to_owned);
    assert!(unexpected(&ending, serve, check).is_empty());
    for command in [
        "/usr/local/bin/bun /x/src/cli.ts serve",
        "bun --version",
        "/x/pacer-core serve",
        "/x/pacer-core --version",
        "node core.js",
        "(bun)",
        "(pacer-core)",
        "/x/pacer-assistant-pacer",
        "/x/pacer-assistant-pacer reply",
        "/y/pacer-assistant-pacer --version",
        // A second service, or a second check at the same time.
        serve,
        check,
        CHECK_WITHOUT_ARGUMENTS,
        // A second probe.
        probe,
        "(ps)",
    ] {
        assert_eq!(extra(command), [command], "{command} was excused");
    }
    // Not the probe: judged with no probe beside them that could take its place.
    for command in [
        "/bin/ps",
        "/bin/ps -A -o pid=,command=",
        "/bin/ps -o stat=,lstart= -p",
        "/bin/ps -o stat=,lstart= -p ",
        "/bin/ps -o stat=,lstart= -p 4242 -A",
        "/bin/ps -o stat=,lstart= -p 42,43",
        "/bin/ps -o stat=,lstart= -p x",
        "/bin/ps -o command= -p 4242",
        "/tmp/ps -o stat=,lstart= -p 4242",
        "ps -o stat=,lstart= -p 4242",
        "(psx)",
        "(bun)",
        "(pacer-core)",
    ] {
        let group = [serve, command].map(str::to_owned);
        assert_eq!(
            unexpected(&group, serve, check),
            [command],
            "{command} was excused"
        );
    }
}

/// A service with an assistant binary beside it runs the check, and nothing else.
#[test]
fn core_off_serve_with_an_assistant_beside_it_only_checks_its_version() {
    let mut sb = off();
    let install = sb.use_install_copy();
    let assistant = install.with_file_name("pacer-assistant-pacer");
    // `pacer --version` prints what the assistant prints.
    std::fs::copy(&install, &assistant).unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    let done = std::sync::atomic::AtomicBool::new(false);
    let reply = std::thread::scope(|scope| {
        let list = scope.spawn(|| {
            let reply = sb.http(&service, "plugin.list", json!({}));
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            reply
        });
        while !done.load(std::sync::atomic::Ordering::SeqCst) {
            only_the_service(&sb, &service);
        }
        list.join()
            .unwrap_or_else(|_| panic!("plugin.list panicked"))
    });
    assert_eq!(reply.status, 200, "{}", reply.body);
    let reply = reply.json();
    let row = reply["result"]["plugins"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == "assistant-pacer").cloned());
    assert!(
        row.as_ref().is_some_and(|r| r["state"] == "idle"),
        "{row:?}"
    );
    assert!(!sb.marker_present(), "the tripwire ran");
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
    only_the_service(&sb, &service);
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
    sb.allow_core_reach("question.convert_prompt");
    std::fs::create_dir_all(sb.pacer_home()).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sb.pacer_home().join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    let reply = sb.http(&service, "question.convert_prompt", json!({}));
    assert_eq!(reply.status, 503, "{}", reply.body);
    let error = &reply.json()["error"];
    assert_eq!(error["code"], "unavailable");
    assert_eq!(
        error["message"],
        "question.convert_prompt is not available in this build yet"
    );
    assert_eq!(error["data"]["slice"], "S5");
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("question.convert_prompt", json!({}));
    assert_eq!(reply["error"]["data"]["code"], "unavailable", "{reply}");
    assert_eq!(reply["error"]["data"]["slice"], "S5", "{reply}");
    // Host reads no longer need a bridge (S5.10): both doors answer them natively.
    let reply = rpc.call("host.list", json!({}));
    assert_eq!(reply["result"], json!([]), "{reply}");
    let reply = sb.http(&service, "host.list", json!({}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.json()["result"], json!([]));
    drop(rpc);
    assert!(!sb.marker_present());
}

#[test]
fn core_off_cli_verb_without_a_native_handler_exits_69() {
    let sb = off();
    let output = sb.cli(&["strategy", "build"]);
    assert_eq!(output.code, 69, "{}", output.stderr);
    assert!(
        output
            .stderr
            .contains("`strategy` is not available in this build yet"),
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
    let mut reply = sb.http(&service, "run.list", json!({}));
    sb.wait_until(Duration::from_secs(20), || {
        reply = sb.http(&service, "run.list", json!({}));
        reply.status == 200
    });
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.json()["result"]["forwarded"], true);
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("run.list", json!({}));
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

/// S5.6 moved the notify effect into the native owner: no Core skip is expected.
#[test]
fn core_off_msg_send_uses_native_delivery_without_a_core_effect() {
    let sb = off();
    let service = sb.serve();
    let reply = sb.http(&service, "msg.send", json!({"to":"human","body":"hi"}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.json()["result"]["delivery"], "pull");
    assert_eq!(reply.json()["result"]["message"]["body"], "hi");
    assert!(reply.json()["result"].get("coreEffectsSkipped").is_none());
    assert!(sb.core_skips().is_empty());
}
#[test]
fn an_unallowed_core_reach_fails_the_sandbox_on_drop() {
    let sb = off();
    // `question.convert_prompt` has no native handler yet (S5), so it still forwards.
    let service = sb.serve();
    let reply = sb.http(&service, "question.convert_prompt", json!({}));
    assert_eq!(reply.status, 503, "{}", reply.body);
    assert!(sb.wait_until(Duration::from_secs(5), || !sb.core_skips().is_empty()));
    drop(service);
    let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(sb)));
    assert!(
        dropped.is_err(),
        "the Drop check did not see the skipped operation"
    );
}
#[test]
fn core_off_stdio_msg_send_uses_native_delivery_too() {
    let sb = off();
    let mut rpc = sb.stdio();
    rpc.call("hello", json!({"protocol": 3}));
    let reply = rpc.call("msg.send", json!({"to": "human", "body": "hi"}));
    assert_eq!(reply["result"]["delivery"], "pull", "{reply}");
    assert_eq!(reply["result"]["message"]["body"], "hi");
    assert!(reply["result"].get("coreEffectsSkipped").is_none());
    assert_eq!(rpc.finish(), Some(0));
    assert!(sb.core_skips().is_empty());
}

#[test]
fn an_allowance_is_the_whole_skip_text_not_a_substring() {
    let mut sb = off();
    sb.allow_core_reach("question"); // a prefix of `question.convert_prompt`: must not match it
    let service = sb.serve();
    let reply = sb.http(&service, "question.convert_prompt", json!({}));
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
    sb.http(&service, "question.convert_prompt", json!({}));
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
    sb.allow_core_reach("run.list");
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
