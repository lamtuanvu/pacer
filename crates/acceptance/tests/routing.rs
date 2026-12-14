#![allow(clippy::unwrap_used)]
//! S1.6 scenarios R1-R3, R7-R9, R11 and S4: routing answered natively with the core off.
//! `routing.route`, `dispatch.preview`, `dispatch.explain` and `task.retry_options` run on the
//! strategy, status and policy files under the sandbox `HOME` and `PACER_HOME`; the agents are
//! stubs on `PATH` and nothing here reaches a core, a network or a real agent.
//!
//! Not covered here: R4, R5 and R6 end to end and the drain half of R2. The queue and the
//! machine guard belong to the drain (S1.9a); their rules are unit-tested in `pacer-routing`.
use pacer_acceptance::{Opts, Recipe, Sandbox, Service};
use serde_json::{Value, json};
use std::fs;

fn setup(strategy: &str) -> Sandbox {
    let sb = Sandbox::new(Opts::core_off());
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    for agent in ["claude", "codex", "grok", "cursor", "agy"] {
        sb.stub(agent, Recipe::Ok);
    }
    // Signed in: the login indicators the status reads (`.claude.json`, `.codex/auth.json`).
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    sb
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

fn ids(list: &Value) -> Vec<String> {
    list.as_array()
        .unwrap_or_else(|| panic!("not a list: {list}"))
        .iter()
        .map(|e| e["id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn excluded<'a>(route: &'a Value, id: &str) -> &'a Value {
    route["excluded"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == id))
        .unwrap_or_else(|| panic!("{id} is not excluded: {route}"))
}

const TWO: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\n  grok: {kind: grok, usage: reactive, usage_source: reactive}\nrunners:\n  grok: {}\n  codex: {}\nrouting:\n  - default: [codex]\n";

/// R1: `routing: [{default: [codex]}]` with two runners puts codex first.
#[test]
fn r1_the_routing_default_puts_codex_first() {
    let sb = setup(TWO);
    let service = sb.serve();
    let route = ok(&sb, &service, "routing.route", json!({}));
    let ranked = ids(&route["ranked"]);
    assert_eq!(ranked.first().map(String::as_str), Some("codex"), "{route}");
    assert!(route["kind"].is_null(), "{route}");
    // The same ranking whatever the kind: the default rule is the only one.
    let tests = ok(&sb, &service, "routing.route", json!({"kind": "tests"}));
    assert_eq!(
        ids(&tests["ranked"]).first().map(String::as_str),
        Some("codex")
    );
    assert_eq!(tests["kind"], "tests");
}

/// R2 (route half): a goal with no kind is classified by the rules classifier; one the rules
/// cannot place leaves the kind null. The drain half needs S1.9a.
#[test]
fn r2_a_goal_is_classified_by_the_rules() {
    let sb = setup(TWO);
    let service = sb.serve();
    let route = ok(
        &sb,
        &service,
        "routing.route",
        json!({"goal": "fix the flaky parser"}),
    );
    assert_eq!(route["kind"], "debug", "{route}");
    // A given kind is never overridden by the goal.
    let given = ok(
        &sb,
        &service,
        "routing.route",
        json!({"kind": "docs", "goal": "fix the flaky parser"}),
    );
    assert_eq!(given["kind"], "docs", "{given}");
    // "fix the flaky test" names two kinds, so no rule is confident: no kind, same ranking.
    let two = ok(
        &sb,
        &service,
        "routing.route",
        json!({"goal": "fix the flaky test"}),
    );
    assert!(two["kind"].is_null(), "{two}");
    // The same goal gives the same kind again: the answer is a function of the goal.
    let again = ok(
        &sb,
        &service,
        "routing.route",
        json!({"goal": "fix the flaky parser"}),
    );
    assert_eq!(again["kind"], route["kind"]);
    // The decision log records the decision.
    let log = fs::read_to_string(sb.pacer_home().join("decisions.jsonl")).unwrap_or_default();
    assert!(log.contains("task_kind"), "{log}");
}

fn decisions(sb: &Sandbox) -> Vec<Value> {
    fs::read_to_string(sb.pacer_home().join("decisions.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// A loopback address nothing listens on.
fn dead_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

/// S2.3 scenario 1 and the keyless-classifier regression: `classifier: default: ollama` with an
/// unreachable URL, core off. `routing.route` still answers, from the rules, and the decision
/// log records `fallback: true`. No plugin, bridge or core is involved to refuse the call.
#[test]
fn s23_an_unreachable_ollama_falls_back_to_the_rules() {
    let url = dead_url();
    let sb = setup(&format!(
        "{TWO}classifier:\n  default: ollama\n  adapters:\n    ollama: {{base_url: \"{url}/v1\"}}\n"
    ));
    let service = sb.serve();
    let route = ok(
        &sb,
        &service,
        "routing.route",
        json!({"goal": "fix the flaky parser"}),
    );
    assert_eq!(route["kind"], "debug", "{route}");
    let entries = decisions(&sb);
    let entry = entries
        .iter()
        .find(|e| e["decision"] == "task_kind")
        .unwrap_or_else(|| panic!("{entries:?}"));
    assert_eq!(entry["fallback"], true, "{entry}");
    assert_eq!(entry["fallback_from"], "ollama");
    // Only the adapter says this; an adapter missing from the build says "not available".
    assert_eq!(entry["fallback_reason"], "connection refused", "{entry}");
    assert_eq!(entry["adapter"], "rules");
}

/// S2.3 scenario 2: the hosted adapter without its key sends no request and the decision
/// falls back. The stub counts connections.
#[test]
fn s23_the_hosted_adapter_without_its_key_sends_nothing() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&hits);
    std::thread::spawn(move || {
        for _ in listener.incoming() {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });
    let mut sb = setup(&format!(
        "{TWO}classifier:\n  default: jev\n  adapters:\n    jev: {{base_url: \"{url}\", key_env: ACCEPT_NO_SUCH_KEY}}\n"
    ));
    sb.unset_env("ACCEPT_NO_SUCH_KEY");
    let service = sb.serve();
    let route = ok(
        &sb,
        &service,
        "routing.route",
        json!({"goal": "fix the flaky parser"}),
    );
    assert_eq!(route["kind"], "debug", "{route}");
    let entries = decisions(&sb);
    let entry = entries
        .iter()
        .find(|e| e["decision"] == "task_kind")
        .unwrap_or_else(|| panic!("{entries:?}"));
    assert_eq!(entry["fallback"], true, "{entry}");
    assert_eq!(entry["fallback_from"], "jev");
    let reason = entry["fallback_reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("Missing API key: ACCEPT_NO_SUCH_KEY"),
        "{entry}"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "a request was sent without a key"
    );
}

/// An answering `ollama` adapter decides the kind of a goal the rules cannot place, and the
/// decision log records the adapter and not a fallback.
#[test]
fn s23_a_working_ollama_answers_the_kind() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            // Read the whole request: closing with unread bytes would reset the connection.
            loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&data).into_owned();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .to_ascii_lowercase()
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if body.len() >= length {
                        break;
                    }
                }
            }
            let content = json!({"choices": [{"message": {"content": "{\"choice\": \"performance\", \"confidence\": 0.95}"}}]}).to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{content}",
                content.len()
            );
        }
    });
    let sb = setup(&format!(
        "{TWO}classifier:\n  default: ollama\n  adapters:\n    ollama: {{base_url: \"{url}/v1\"}}\n"
    ));
    let service = sb.serve();
    let route = ok(
        &sb,
        &service,
        "routing.route",
        json!({"goal": "make it quicker"}),
    );
    assert_eq!(route["kind"], "performance", "{route}");
    let entries = decisions(&sb);
    let entry = entries
        .iter()
        .find(|e| e["decision"] == "task_kind")
        .unwrap_or_else(|| panic!("{entries:?}"));
    assert_eq!(
        (entry["adapter"].as_str(), entry["fallback"].as_bool()),
        (Some("ollama"), Some(false)),
        "{entry}"
    );
}

/// R3: a runner in `blocked.json` is excluded "Blocked by you" and never ranked.
#[test]
fn r3_a_blocked_runner_is_excluded() {
    let sb = setup(TWO);
    fs::write(
        sb.pacer_home().join("blocked.json"),
        json!({"codex": {"until": null, "reason": "Paused by user"}}).to_string(),
    )
    .unwrap();
    let service = sb.serve();
    let route = ok(&sb, &service, "routing.route", json!({}));
    assert!(
        !ids(&route["ranked"]).contains(&"codex".to_owned()),
        "{route}"
    );
    assert_eq!(
        excluded(&route, "codex")["reason"],
        "Blocked by you",
        "{route}"
    );
}

const HOSTED: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nhosts:\n  devbox: {ssh: devbox, repos: {}}\nrunners:\n  codex: {}\n  codex@devbox: {}\nrouting:\n  - default: [codex, codex@devbox]\n";

/// R7: a runner on a host is excluded "remote hosts not available" by `route` and by a
/// preview; the local runner still ranks.
#[test]
fn r7_a_host_runner_is_excluded() {
    let sb = setup(HOSTED);
    let service = sb.serve();
    let route = ok(&sb, &service, "routing.route", json!({}));
    assert_eq!(
        excluded(&route, "codex@devbox")["reason"],
        "remote hosts not available",
        "{route}"
    );
    assert_eq!(ids(&route["ranked"]), ["codex"], "{route}");
    let repo = sb.repo().to_string_lossy().into_owned();
    let preview = ok(
        &sb,
        &service,
        "dispatch.preview",
        json!({"repo": repo, "goal": "add a test", "kind": "tests"}),
    );
    assert_eq!(
        excluded(&preview, "codex@devbox")["reason"],
        "remote hosts not available",
        "{preview}"
    );
}

const COMPLEX: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  claude-code:\n    models: [{id: big, tier: frontier}]\n  codex:\n    models: [{id: small-model, tier: small}]\n";

/// R8: complex work with only small-tier executors ranks the planner first, with a
/// `tierFallback` marker; simple work keeps the executor.
#[test]
fn r8_complex_work_falls_back_to_the_planner() {
    let sb = setup(COMPLEX);
    let service = sb.serve();
    let complex = ok(
        &sb,
        &service,
        "routing.route",
        json!({"difficulty": "complex"}),
    );
    let first = &complex["ranked"][0];
    assert_eq!(first["id"], "claude-code", "{complex}");
    assert_eq!(first["tierFallback"]["targetTier"], "frontier", "{complex}");
    let simple = ok(&sb, &service, "routing.route", json!({}));
    assert_eq!(ids(&simple["ranked"]), ["codex"], "{simple}");
    let bad = refused(
        &sb,
        &service,
        "routing.route",
        json!({"difficulty": "hard"}),
    );
    assert_eq!(bad["code"], "invalid_input", "{bad}");
}

/// R9: `dispatch.preview` ends its uncertainty list with the no-reservation sentence and
/// records no `work_reservations` row.
#[test]
fn r9_a_preview_reserves_nothing() {
    let sb = setup(TWO);
    let service = sb.serve();
    let repo = sb.repo().to_string_lossy().into_owned();
    let preview = ok(
        &sb,
        &service,
        "dispatch.preview",
        json!({"repo": repo, "goal": "add a test", "kind": "tests"}),
    );
    let uncertainty = preview["uncertainty"].as_array().unwrap();
    assert_eq!(
        uncertainty.last().unwrap(),
        "Preview uses cached observations and makes no reservation; dispatch may differ.",
        "{preview}"
    );
    let db = sb.pacer_home().join("state/pacer.db");
    if db.exists() {
        let conn =
            rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        let rows: i64 = conn
            .query_row("select count(*) from work_reservations", [], |r| r.get(0))
            .unwrap_or(0);
        assert_eq!(rows, 0);
    }
}

const UNSUPPORTED: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\n  viaorca: {kind: codex, orca_account: w, usage: unmetered, usage_source: unmetered}\n  cursor: {kind: cursor, usage: reactive, usage_source: reactive}\n  agy: {kind: agy, usage: reactive, usage_source: reactive}\nrunners:\n  codex: {}\n  codex#viaorca: {}\n  cursor: {}\n  agy: {}\nrouting:\n  - default: [codex, codex#viaorca, cursor, agy]\n";

/// R11: an `agy` runner, an orca-backed runner and an unverified cursor runner are each
/// excluded with their own message; the plain codex runner still ranks.
#[test]
fn r11_unsupported_drivers_are_excluded_with_their_messages() {
    let sb = setup(UNSUPPORTED);
    let service = sb.serve();
    let route = ok(&sb, &service, "routing.route", json!({}));
    assert_eq!(
        excluded(&route, "agy")["reason"],
        "agy has no structured agent protocol; not available in this build",
        "{route}"
    );
    assert_eq!(
        excluded(&route, "cursor")["reason"],
        "cursor ACP not verified in this build",
        "{route}"
    );
    assert_eq!(
        excluded(&route, "codex#viaorca")["reason"],
        "orca backend not available in this build",
        "{route}"
    );
    assert_eq!(ids(&route["ranked"]), ["codex"], "{route}");
}

/// B4: `routing.status` applies the build's exclusions, so
/// the budget block never offers a runner `routing.route` refuses (agy, cursor, orca-backed).
#[test]
fn r11_status_does_not_offer_what_route_excludes() {
    let sb = setup(UNSUPPORTED);
    let service = sb.serve();
    let route = ok(&sb, &service, "routing.route", json!({}));
    let status = ok(&sb, &service, "routing.status", json!({}));
    let status = status["executors"].clone();
    let offered = |doc: &Value| {
        let mut all = ids(&doc["ranked"]);
        all.extend(ids(&doc["uncertain"]));
        all
    };
    for id in ["agy", "cursor", "codex#viaorca"] {
        assert!(!offered(&route).contains(&id.to_owned()), "{route}");
        assert!(!offered(&status).contains(&id.to_owned()), "{id}: {status}");
    }
    assert_eq!(
        excluded(&status, "agy")["reason"],
        "agy has no structured agent protocol; not available in this build",
        "{status}"
    );
    assert_eq!(
        excluded(&status, "cursor")["reason"],
        "cursor ACP not verified in this build",
        "{status}"
    );
    assert_eq!(
        excluded(&status, "codex#viaorca")["reason"],
        "orca backend not available in this build",
        "{status}"
    );
}

/// S4: a project that allows only codex lists the other runners as excluded
/// "project policy (<key>)" and ranks only codex; the policy block names the key.
#[test]
fn s4_a_project_policy_lists_the_runners_it_leaves_out() {
    let sb = setup(TWO);
    let service = sb.serve();
    let repo = sb.repo().to_string_lossy().into_owned();
    let set = ok(
        &sb,
        &service,
        "project.strategy.set",
        json!({"repo": repo, "executors": ["codex"], "expect_rev": 0}),
    );
    assert_eq!(set["rev"], 1, "{set}");
    let route = ok(&sb, &service, "routing.route", json!({"repo": repo}));
    assert_eq!(ids(&route["ranked"]), ["codex"], "{route}");
    let key = route["policy"]["repoKey"].as_str().unwrap().to_owned();
    assert_eq!(route["policy"]["source"], "project", "{route}");
    assert_eq!(
        excluded(&route, "grok")["reason"],
        format!("project policy ({key})"),
        "{route}"
    );
    // Without a repository there is no policy to apply.
    let global = ok(&sb, &service, "routing.route", json!({}));
    assert!(global.get("policy").is_none(), "{global}");
}

/// R3 (preview side): the preview reads the same guards natively: a blocked runner is
/// excluded "Blocked by you".
#[test]
fn r3_a_preview_excludes_blocked_runners() {
    let sb = setup(TWO);
    fs::write(
        sb.pacer_home().join("blocked.json"),
        json!({"codex": {"until": null, "reason": "Paused by user"}}).to_string(),
    )
    .unwrap();
    let service = sb.serve();
    let repo = sb.repo().to_string_lossy().into_owned();
    let preview = ok(
        &sb,
        &service,
        "dispatch.preview",
        json!({"repo": repo, "goal": "add a test", "kind": "tests"}),
    );
    let reasons: Vec<(String, String)> = preview["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["id"].as_str().unwrap_or_default().to_owned(),
                e["reason"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    assert!(
        reasons.contains(&("codex".to_owned(), "Blocked by you".to_owned())),
        "{preview}"
    );
}

/// `task.retry_options` marks a host runner like `route` does, with no forwarding: an unknown
/// task is the native `unknown_task` error even with a host runner configured.
#[test]
fn retry_options_answer_natively_with_host_runners() {
    let sb = setup(HOSTED);
    let service = sb.serve();
    let error = refused(
        &sb,
        &service,
        "task.retry_options",
        json!({"id": "t-20990101-000000-abcd"}),
    );
    assert_eq!(error["code"], "unknown_task", "{error}");
}
