#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::classify::{Ask, Classifier, Config, Decision, decide};
use serde_json::json;
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    time::Duration,
};

/// A local HTTP server that answers each request with the next canned reply and keeps the raw
/// requests it saw. It is the only network these tests use.
struct Stub {
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
}

fn read_request(stream: &mut TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&data).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            if body.len() >= length {
                break;
            }
        }
    }
    String::from_utf8_lossy(&data).into_owned()
}

/// `replies`: (status, extra header, body, delay in ms) per request, the last one repeating.
fn stub(replies: Vec<(u16, &'static str, String, u64)>) -> Stub {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    std::thread::spawn(move || {
        for (i, stream) in listener.incoming().enumerate() {
            let Ok(mut stream) = stream else { return };
            let request = read_request(&mut stream);
            record.lock().unwrap().push(request);
            let (status, header, body, delay) = replies[i.min(replies.len() - 1)].clone();
            std::thread::sleep(Duration::from_millis(delay));
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n{header}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    Stub { url, seen }
}

fn chat(content: &str) -> String {
    json!({"choices": [{"message": {"content": content}}]}).to_string()
}

fn ctx(dir: &tempfile::TempDir, env: &[(&str, &str)]) -> Ctx {
    let env: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect();
    Ctx::with(
        dir.path().join("home"),
        dir.path().join("pacer"),
        env,
        1000.0,
    )
}

fn strategy(extra: Value) -> Value {
    json!({"classifier": extra})
}

fn state() -> Value {
    json!({"goal": "write the parser", "planner_kind": null})
}

fn run(ctx: &Ctx, strategy: &Value, decision: Decision) -> crate::classify::Decided {
    let adapters = default_adapters(ctx, strategy);
    decide(
        ctx,
        &Config::from_strategy(strategy),
        &adapters,
        &Ask {
            decision,
            state: &state(),
            acted_on: true,
            task_id: None,
            use_adapter: None,
        },
    )
    .expect("decided")
}

fn log(ctx: &Ctx) -> Vec<Value> {
    std::fs::read_to_string(ctx.pacer_home.join("decisions.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn ollama_asks_the_chat_endpoint_and_parses_fenced_json() {
    let server = stub(vec![(
        200,
        "",
        chat("```json\n{\"choice\": \"docs\", \"confidence\": 0.9}\n```"),
        0,
    )]);
    let d = dir();
    let ctx = ctx(&d, &[]);
    let s = strategy(
        json!({"default": "ollama", "adapters": {"ollama": {"base_url": format!("{}/v1", server.url), "model": "m", "max_tokens": 64}}}),
    );
    let out = run(&ctx, &s, Decision::TaskKind);
    assert_eq!((out.adapter.as_str(), out.fallback), ("ollama", false));
    assert_eq!(out.answer.value, json!("docs"));
    let seen = server.seen.lock().unwrap();
    assert!(
        seen[0].starts_with("POST /v1/chat/completions "),
        "{}",
        seen[0]
    );
    let body: Value = serde_json::from_str(seen[0].split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["model"], "m");
    assert_eq!(body["max_tokens"], 64);
    assert_eq!(body["temperature"], 0);
    assert_eq!(body["response_format"]["json_schema"]["name"], "task_kind");
    assert_eq!(
        body["response_format"]["json_schema"]["schema"]["required"],
        json!(["choice", "confidence"])
    );
    let prompt = body["messages"][0]["content"].as_str().unwrap();
    assert!(
        prompt.starts_with("Which kind of task is this?\nCriteria: {"),
        "{prompt}"
    );
    assert!(
        prompt.contains("Return only JSON with choice and confidence"),
        "{prompt}"
    );
    assert!(
        prompt.ends_with("State:\n{\"goal\":\"write the parser\",\"planner_kind\":null}"),
        "{prompt}"
    );
    assert!(!seen[0].to_ascii_lowercase().contains("authorization"));
}

#[test]
fn ollama_score_and_boolean_answers_are_validated() {
    for (decision, content, ok) in [
        (
            Decision::Difficulty,
            "{\"score\": 0.4, \"confidence\": 0.9}",
            true,
        ),
        (
            Decision::Difficulty,
            "{\"score\": 3, \"confidence\": 0.9}",
            false,
        ),
        (
            Decision::Guard,
            "{\"answer\": true, \"confidence\": 0.9}",
            true,
        ),
        (
            Decision::Guard,
            "{\"answer\": \"yes\", \"confidence\": 0.9}",
            false,
        ),
        (
            Decision::TaskKind,
            "{\"choice\": \"nonsense\", \"confidence\": 0.9}",
            false,
        ),
        (
            Decision::Guard,
            "{\"answer\": true, \"confidence\": 1.5}",
            false,
        ),
        (Decision::Guard, "not json", false),
    ] {
        let server = stub(vec![(200, "", chat(content), 0)]);
        let d = dir();
        let ctx = ctx(&d, &[]);
        let s = strategy(
            json!({"default": "ollama", "adapters": {"ollama": {"base_url": server.url}}}),
        );
        let out = run(&ctx, &s, decision);
        assert_eq!(!out.fallback, ok, "{content}");
        assert_eq!(out.adapter == "ollama", ok, "{content}");
    }
}

/// S2.3 scenario 1 and the keyless-classifier regression (the closed PR that fixed the bridge
/// refusing keyless classifier calls): with an adapter that cannot answer, the decision still
/// answers from the rules and records the fallback. Nothing here crosses a bridge or a plugin.
#[test]
fn regression_an_unreachable_classifier_falls_back_to_the_rules() {
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let d = dir();
    let ctx = ctx(&d, &[]);
    let s = strategy(json!({"default": "ollama", "adapters": {"ollama": {"base_url": url}}}));
    let out = run(&ctx, &s, Decision::TaskKind);
    assert_eq!((out.adapter.as_str(), out.fallback), ("rules", true));
    let entries = log(&ctx);
    assert_eq!(entries[0]["fallback"], true);
    assert_eq!(entries[0]["fallback_from"], "ollama");
    assert_eq!(entries[0]["adapter"], "rules");
}

#[test]
fn regression_a_keyless_rules_decision_never_needs_a_key_or_a_network() {
    let d = dir();
    let ctx = ctx(&d, &[]);
    let out = run(
        &ctx,
        &strategy(json!({"default": "rules"})),
        Decision::TaskKind,
    );
    assert_eq!((out.adapter.as_str(), out.fallback), ("rules", false));
}

#[test]
fn hosted_without_its_key_sends_nothing_and_falls_back() {
    let server = stub(vec![(200, "", "{}".into(), 0)]);
    let d = dir();
    let ctx = ctx(&d, &[]);
    let s = strategy(
        json!({"default": "jev", "adapters": {"jev": {"base_url": server.url, "key_env": "S23_ABSENT_KEY"}}}),
    );
    let out = run(&ctx, &s, Decision::TaskKind);
    assert_eq!((out.adapter.as_str(), out.fallback), ("rules", true));
    assert!(
        server.seen.lock().unwrap().is_empty(),
        "a request was sent without a key"
    );
    assert!(
        log(&ctx)[0]["fallback_reason"]
            .as_str()
            .unwrap()
            .contains("Missing API key: S23_ABSENT_KEY")
    );
}

#[test]
fn hosted_sends_the_key_only_as_a_bearer_and_maps_a_choice_with_cost() {
    let reply = json!({"answers": {"task_kind": {"type": "choice", "choice": "tests", "probabilities": {"tests": 0.8, "docs": 0.2}}},
        "usage": {"input_tokens": 1000, "output_tokens": 500}}).to_string();
    let server = stub(vec![(200, "", reply, 0)]);
    let d = dir();
    let ctx = ctx(&d, &[("S23_KEY", "sk-secret-value-123")]);
    let s = strategy(
        json!({"default": "jev", "adapters": {"jev": {"base_url": format!("{}/", server.url), "key_env": "S23_KEY", "usd_per_mtok_in": 2.0, "usd_per_mtok_out": 4.0}}}),
    );
    let out = run(&ctx, &s, Decision::TaskKind);
    assert_eq!((out.adapter.as_str(), out.fallback), ("jev", false));
    assert_eq!(out.answer.value, json!("tests"));
    assert!((out.answer.confidence - 0.8).abs() < 1e-9);
    assert!((out.answer.cost_usd - 0.004).abs() < 1e-9);
    let seen = server.seen.lock().unwrap();
    assert!(seen[0].starts_with("POST /v1/systemone "), "{}", seen[0]);
    assert!(seen[0].contains("Bearer sk-secret-value-123"));
    let body = seen[0].split("\r\n\r\n").nth(1).unwrap();
    assert!(!body.contains("sk-secret"));
    let body: Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["questions"]["task_kind"]["type"], "choice");
    drop(seen);
    let logged = std::fs::read_to_string(ctx.pacer_home.join("decisions.jsonl")).unwrap();
    assert!(!logged.contains("sk-secret"));
}

#[test]
fn hosted_yesno_and_score_map_like_typescript() {
    let reply = |a: Value| json!({"answers": {"guard": a}}).to_string();
    let server = stub(vec![(
        200,
        "",
        reply(json!({"type": "probability", "probability": 0.2})),
        0,
    )]);
    let d = dir();
    let ctx = ctx(&d, &[("K", "abc")]);
    let s = strategy(
        json!({"default": "jev", "adapters": {"jev": {"base_url": server.url, "key_env": "K"}}}),
    );
    let out = run(&ctx, &s, Decision::Guard);
    assert_eq!(out.answer.value, json!(false));
    assert!((out.answer.confidence - 0.8).abs() < 1e-9);
    assert_eq!(out.answer.probabilities.unwrap()["yes"], json!(0.2));
    let server = stub(vec![(
        200,
        "",
        json!({"answers": {"difficulty": {"type": "score", "score": 9}}}).to_string(),
        0,
    )]);
    let s = strategy(
        json!({"default": "jev", "decisions": {"difficulty": {"min_confidence": 0.4}},
        "adapters": {"jev": {"base_url": server.url, "key_env": "K"}}}),
    );
    let out = run(&ctx, &s, Decision::Difficulty);
    assert_eq!(out.answer.value, json!(1.0));
    assert!((out.answer.confidence - 0.5).abs() < 1e-9);
}

/// Scenario 4: a confident-enough answer is required; below `min_confidence` the rules answer
/// and the attempt is logged.
#[test]
fn a_low_confidence_answer_is_replaced_by_the_rules_and_logged() {
    let server = stub(vec![(
        200,
        "",
        chat("{\"choice\": \"docs\", \"confidence\": 0.2}"),
        0,
    )]);
    let d = dir();
    let ctx = ctx(&d, &[]);
    let s =
        strategy(json!({"default": "ollama", "adapters": {"ollama": {"base_url": server.url}}}));
    let out = run(&ctx, &s, Decision::TaskKind);
    assert_eq!((out.adapter.as_str(), out.fallback), ("rules", true));
    let entry = &log(&ctx)[0];
    assert_eq!(entry["attempted"]["value"], "docs");
    assert!(
        entry["fallback_reason"]
            .as_str()
            .unwrap()
            .starts_with("confidence 0.2 below 0.6")
    );
}

/// Scenario 3: an external adapter is not called in shadow mode unless `shadow_external`.
#[test]
fn an_external_adapter_is_not_a_shadow_unless_allowed() {
    let reply =
        json!({"answers": {"task_kind": {"type": "choice", "choice": "docs", "confidence": 0.9}}})
            .to_string();
    let server = stub(vec![(200, "", reply, 0)]);
    let d = dir();
    let ctx = ctx(&d, &[("K", "abc")]);
    let adapters = json!({"jev": {"base_url": server.url, "key_env": "K"}});
    let off = strategy(json!({"default": "rules", "shadow": ["jev"], "adapters": adapters}));
    run(&ctx, &off, Decision::TaskKind);
    assert!(server.seen.lock().unwrap().is_empty());
    let on = strategy(
        json!({"default": "rules", "shadow": ["jev"], "shadow_external": true, "adapters": adapters}),
    );
    run(&ctx, &on, Decision::TaskKind);
    assert_eq!(server.seen.lock().unwrap().len(), 1);
    assert!(
        log(&ctx)
            .iter()
            .any(|e| e["shadow"] == true && e["adapter"] == "jev")
    );
}

#[test]
fn a_local_ollama_is_not_external_and_a_remote_one_is() {
    let d = dir();
    let ctx = ctx(&d, &[]);
    for (url, external) in [
        ("http://127.0.0.1:1/v1", false),
        ("http://localhost/v1", false),
        ("http://[::1]:5/v1", false),
        ("http://box.localhost/v1", false),
        ("https://example.com/v1", true),
    ] {
        let o = Ollama {
            base_url: Some(url.into()),
            model: "m".into(),
            max_tokens: 1,
            key_name: None,
            keys: Arc::new(EnvSecretsKeys::from_ctx(&ctx)),
        };
        assert_eq!(o.external(), external, "{url}");
    }
}

/// Scenario 5: `log_state: none` keeps the task text out of `decisions.jsonl`.
#[test]
fn log_state_none_logs_no_task_text() {
    let d = dir();
    let ctx = ctx(&d, &[]);
    run(
        &ctx,
        &strategy(json!({"log_state": "none"})),
        Decision::TaskKind,
    );
    let entries = log(&ctx);
    assert!(entries[0]["state"].is_null());
    assert!(
        !std::fs::read_to_string(ctx.pacer_home.join("decisions.jsonl"))
            .unwrap()
            .contains("write the parser")
    );
}

/// Scenario 6: a 100 KB state is cut to the cap before it is sent.
#[test]
fn a_large_state_is_bounded_in_the_request() {
    let server = stub(vec![(
        200,
        "",
        chat("{\"choice\": \"docs\", \"confidence\": 0.9}"),
        0,
    )]);
    let d = dir();
    let ctx = ctx(&d, &[]);
    let s =
        strategy(json!({"default": "ollama", "adapters": {"ollama": {"base_url": server.url}}}));
    let big = json!({"goal": "é".repeat(50_000), "planner_kind": null});
    let adapters = default_adapters(&ctx, &s);
    decide(
        &ctx,
        &Config::from_strategy(&s),
        &adapters,
        &Ask {
            decision: Decision::TaskKind,
            state: &big,
            acted_on: true,
            task_id: None,
            use_adapter: None,
        },
    )
    .unwrap();
    let seen = server.seen.lock().unwrap();
    let body: Value = serde_json::from_str(seen[0].split("\r\n\r\n").nth(1).unwrap()).unwrap();
    let prompt = body["messages"][0]["content"].as_str().unwrap();
    assert!(prompt.len() < MAX_STATE_BYTES + 2048, "{}", prompt.len());
    assert!(bounded_state(&big).len() <= MAX_STATE_BYTES);
}

#[test]
fn a_slow_server_times_out_and_falls_back() {
    let server = stub(vec![(
        200,
        "",
        chat("{\"choice\": \"docs\", \"confidence\": 0.9}"),
        1500,
    )]);
    let d = dir();
    let ctx = ctx(&d, &[]);
    let s = strategy(
        json!({"default": "ollama", "timeout_ms": 200, "adapters": {"ollama": {"base_url": server.url}}}),
    );
    let started = std::time::Instant::now();
    let out = run(&ctx, &s, Decision::TaskKind);
    assert!(started.elapsed() < Duration::from_millis(1400));
    assert_eq!((out.adapter.as_str(), out.fallback), ("rules", true));
    assert!(
        log(&ctx)[0]["fallback_reason"]
            .as_str()
            .unwrap()
            .contains("timed out")
    );
}

#[test]
fn an_error_status_never_echoes_the_key_and_a_redirect_is_not_followed() {
    let other = stub(vec![(200, "", "{}".into(), 0)]);
    let redirect = stub(vec![(
        302,
        Box::leak(format!("location: {}/x\r\n", other.url).into_boxed_str()),
        String::new(),
        0,
    )]);
    let d = dir();
    let ctx = ctx(&d, &[("K", "sk-never-appear-1234")]);
    let s = strategy(
        json!({"default": "jev", "adapters": {"jev": {"base_url": redirect.url, "key_env": "K"}}}),
    );
    let out = run(&ctx, &s, Decision::TaskKind);
    assert!(out.fallback);
    assert!(
        other.seen.lock().unwrap().is_empty(),
        "the key followed a redirect"
    );
    let logged = std::fs::read_to_string(ctx.pacer_home.join("decisions.jsonl")).unwrap();
    assert!(!logged.contains("never-appear"));
    assert!(logged.contains("HTTP 302"));
    let bad = stub(vec![(500, "", "boom sk-never-appear-1234".into(), 0)]);
    let s = strategy(
        json!({"default": "jev", "adapters": {"jev": {"base_url": bad.url, "key_env": "K"}}}),
    );
    run(&ctx, &s, Decision::TaskKind);
    assert!(
        !std::fs::read_to_string(ctx.pacer_home.join("decisions.jsonl"))
            .unwrap()
            .contains("never-appear")
    );
}

#[test]
fn an_optional_ollama_key_is_sent_when_present_and_skipped_when_absent() {
    let server = stub(vec![(
        200,
        "",
        chat("{\"choice\": \"docs\", \"confidence\": 0.9}"),
        0,
    )]);
    let d = dir();
    let s = strategy(
        json!({"default": "ollama", "adapters": {"ollama": {"base_url": server.url, "key_env": "OK_KEY"}}}),
    );
    run(&ctx(&d, &[]), &s, Decision::TaskKind);
    run(&ctx(&d, &[("OK_KEY", "token-1")]), &s, Decision::TaskKind);
    let seen = server.seen.lock().unwrap();
    assert!(!seen[0].to_ascii_lowercase().contains("authorization"));
    assert!(seen[1].contains("Bearer token-1"));
}

#[cfg(unix)]
#[test]
fn the_secrets_file_needs_mode_0600_and_is_read_after_the_environment() {
    use std::os::unix::fs::PermissionsExt;
    let d = dir();
    let ctx = ctx(&d, &[("FROM_ENV", "e")]);
    std::fs::create_dir_all(&ctx.pacer_home).unwrap();
    let path = ctx.pacer_home.join("secrets");
    std::fs::write(&path, "# c\nFROM_FILE = f\nFROM_ENV=file\n").unwrap();
    let keys = EnvSecretsKeys::from_ctx(&ctx);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(keys.key("FROM_FILE").unwrap_err().contains("mode 0600"));
    assert_eq!(keys.key("FROM_ENV").unwrap().as_deref(), Some("e"));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(keys.key("FROM_FILE").unwrap().as_deref(), Some("f"));
    assert_eq!(keys.key("NOPE").unwrap(), None);
}

#[test]
fn only_http_urls_with_a_host_and_no_user_info_are_valid() {
    assert!(http::parse_base_url("http://user:pw@host/v1").is_none());
    assert!(http::parse_base_url("http://user@host/v1").is_none());
    assert!(http::parse_base_url("ftp://host").is_none());
    assert!(http::parse_base_url("host:80").is_none());
    assert!(http::parse_base_url("https://host:8443/v1").is_some());
}

/// F2: an invalid or credentialed `base_url` fails closed. The default origin gets no request.
#[test]
fn an_invalid_base_url_fails_closed_and_never_reaches_the_default_origin() {
    for bad in [
        "not a url",
        "ftp://host/v1",
        "http://u:p@127.0.0.1:9/",
        "http://u@host/",
    ] {
        for adapter in ["jev", "ollama"] {
            let d = dir();
            let ctx = ctx(&d, &[("K", "sk-must-not-leak-9999")]);
            let s = strategy(json!({"default": adapter,
                "adapters": {adapter: {"base_url": bad, "key_env": "K"}}}));
            let out = run(&ctx, &s, Decision::TaskKind);
            assert_eq!(
                (out.adapter.as_str(), out.fallback),
                ("rules", true),
                "{adapter} {bad}"
            );
            let entry = &log(&ctx)[0];
            assert_eq!(
                entry["fallback_reason"], "invalid base_url",
                "{adapter} {bad}"
            );
            let logged = std::fs::read_to_string(ctx.pacer_home.join("decisions.jsonl")).unwrap();
            assert!(
                !logged.contains("must-not-leak") && !logged.contains("u:p"),
                "{logged}"
            );
        }
    }
}

/// F3: `secrets/` as a directory (the endpoint store layout) is "no file key", not an error.
#[test]
fn a_secrets_directory_means_no_file_key_and_ollama_goes_anonymous() {
    let server = stub(vec![(
        200,
        "",
        chat("{\"choice\": \"docs\", \"confidence\": 0.9}"),
        0,
    )]);
    let d = dir();
    let ctx = ctx(&d, &[]);
    std::fs::create_dir_all(ctx.pacer_home.join("secrets")).unwrap();
    assert_eq!(EnvSecretsKeys::from_ctx(&ctx).key("ANY").unwrap(), None);
    let s = strategy(
        json!({"default": "ollama", "adapters": {"ollama": {"base_url": server.url, "key_env": "UNSET"}}}),
    );
    let out = run(&ctx, &s, Decision::TaskKind);
    assert_eq!((out.adapter.as_str(), out.fallback), ("ollama", false));
    assert!(
        !server.seen.lock().unwrap()[0]
            .to_ascii_lowercase()
            .contains("authorization")
    );
}

/// N6a1: switching the bundled `pacer-classify` off (`plugins.disabled`) leaves no provider, so a
/// classification fails with the same text TypeScript's `find` gives, and a rules failure reaches
/// the caller instead of being answered by the built-in adapter.
#[test]
fn a_disabled_pacer_classify_provides_no_adapter() {
    let d = dir();
    let ctx = ctx(&d, &[]);
    std::fs::create_dir_all(&ctx.pacer_home).unwrap();
    std::fs::write(
        ctx.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\nplugins:\n  disabled: [pacer-classify]\n",
    )
    .unwrap();
    let s = strategy(json!({}));
    let adapters = default_adapters(&ctx, &s);
    let err = decide(
        &ctx,
        &Config::from_strategy(&s),
        &adapters,
        &Ask {
            decision: Decision::TaskKind,
            state: &state(),
            acted_on: true,
            task_id: None,
            use_adapter: None,
        },
    )
    .map(|_| ())
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("no enabled plugin provides classifier rules"),
        "{err}"
    );
}
