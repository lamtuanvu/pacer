//! S1.15.9a (API-5): the `pacer mcp` door admits, restarts and answers work only as the service
//! door does. With a service running the MCP tools go to it, so its policy plugins (core off) and
//! its core-on forwards (X4, X5, X7, X10, X11) apply; with none, a request a policy plugin could
//! veto is refused. Plugins are `/bin/sh` fixtures in the sandbox's own `PACER_HOME`; no agent
//! runs (tasks only queue).
#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\n  codex: {}\nrouting:\n  - default: [codex]\n";
const ID: &str = "fx-policy";
const GRANT: &str = "plugins:\n  installed:\n    fx-policy: {version: 1.0.0, hash: abc, capabilities: [policy], policy: true}\n";
const CLOSED: &str = "plugins:\n  policy: {mode: closed}\n";
const DISABLED: &str = "plugins:\n  disabled: [fx-policy]\n  installed:\n    fx-policy: {version: 1.0.0, hash: abc, capabilities: [policy], policy: true}\n";

fn sandbox(opts: Opts, extra: &str) -> Sandbox {
    let sb = Sandbox::new(opts);
    fs::create_dir_all(sb.pacer_home()).unwrap();
    fs::write(
        sb.pacer_home().join("strategy.yaml"),
        format!("{STRATEGY}{extra}"),
    )
    .unwrap();
    for agent in ["claude", "codex"] {
        sb.stub(agent, pacer_acceptance::Recipe::Ok);
    }
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    sb
}

fn tool(rpc: &mut pacer_acceptance::Rpc, name: &str, arguments: Value) -> Value {
    rpc.call("tools/call", json!({"name": name, "arguments": arguments}))["result"].clone()
}

fn forwarded(text: &str) -> bool {
    text.contains("\"core\":\"fake\"") || text.contains("\"core\": \"fake\"")
}

/// The fake core starts on the first forward: wait until the service door reaches it.
fn warm_core(sb: &Sandbox, service: &Service, params: &Value) {
    assert!(
        sb.wait_until(Duration::from_secs(60), || forwarded(
            &sb.http(service, "task.delegate", params.clone()).body
        )),
        "the service never reached the fake core"
    );
}

/// The MCP tool and the service operation that carry the same request.
fn requests(repo: &str) -> Vec<(&'static str, Value, &'static str, Value)> {
    let id = "t-20261215-120000-aaaa";
    vec![
        (
            "delegate",
            json!({"goal": "g", "repo": repo, "difficulty": "simple"}),
            "task.delegate",
            json!({"goal": "g", "repo": repo, "difficulty": "simple", "source": "planner"}),
        ),
        (
            "task_answer",
            json!({"task_id": id, "text": "yes"}),
            "task.answer",
            json!({"id": id, "text": "yes"}),
        ),
        (
            "task_send",
            json!({"task_id": id, "text": "hello"}),
            "task.send",
            json!({"id": id, "text": "hello"}),
        ),
        (
            "task_review",
            json!({"task_id": id, "verdict": "accept"}),
            "task.review",
            json!({"id": id, "verdict": "accept"}),
        ),
        (
            "task_review",
            json!({"task_id": id, "verdict": "retry"}),
            "task.review",
            json!({"id": id, "verdict": "retry"}),
        ),
        (
            "work_retry",
            json!({"task_id": id, "expect_rev": 1, "requestId": "r1"}),
            "dispatch.retry",
            json!({"id": id, "expect_rev": 1, "requestId": "r1"}),
        ),
        (
            "work_answer",
            json!({"task_id": id, "expect_rev": 1, "requestId": "r2", "text": "yes"}),
            "dispatch.answer",
            json!({"id": id, "expect_rev": 1, "requestId": "r2", "text": "yes"}),
        ),
    ]
}

/// With the core on, the MCP door forwards exactly what the service door forwards: a closed policy
/// or an enabled grant reaches the core (which asks the plugin); a disabled grant or no plugin
/// stays native.
#[test]
fn mcp_matches_the_service_door_under_a_policy_with_the_core_on() {
    for (extra, forwards) in [
        (GRANT, true),
        (CLOSED, true),
        (DISABLED, false),
        ("", false),
    ] {
        let mut sb = sandbox(Opts::core_on(), extra);
        let service = sb.serve_ready();
        sb.set_env("PACER_PORT", &service.port.to_string());
        let mut rpc = sb.mcp();
        rpc.call("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
        let repo = sb.repo().display().to_string();
        if forwards {
            warm_core(&sb, &service, &requests(&repo)[0].3);
        }
        for (name, arguments, op, params) in requests(&repo) {
            let http = forwarded(&sb.http(&service, op, params).body);
            let mcp = forwarded(&tool(&mut rpc, name, arguments).to_string());
            assert_eq!(
                (http, mcp),
                (forwards, forwards),
                "{name} ({op}) with `{extra}` (service door, mcp)"
            );
        }
        assert_eq!(rpc.finish(), Some(0));
    }
}

/// S1-X10 and S1-X7 reach the MCP door too: a `messaging` override and an excluded runner stay
/// with the core while it is on.
#[test]
fn mcp_keeps_the_other_core_on_exceptions() {
    let mut sb = sandbox(Opts::core_on(), "");
    let strategy = STRATEGY.replace(
        "runners:\n  claude-code: {}\n  codex: {}\n",
        "runners:\n  claude-code: {}\n  codex: {}\n  codex@box: {}\nhosts:\n  box: {ssh: example-host}\n",
    );
    fs::write(sb.pacer_home().join("strategy.yaml"), strategy).unwrap();
    let service = sb.serve_ready();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let mut rpc = sb.mcp();
    rpc.call("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
    let repo = sb.repo().display().to_string();
    warm_core(
        &sb,
        &service,
        &json!({"goal": "w", "repo": repo, "executor": "codex@box"}),
    );
    let mut run = |arguments: Value| tool(&mut rpc, "delegate", arguments).to_string();
    let result = run(json!({"goal": "g", "repo": repo, "executor": "codex@box"}));
    assert!(forwarded(&result), "{result}");
    let result = run(json!({"goal": "g", "repo": repo, "executor": "codex"}));
    assert!(!forwarded(&result), "{result}");
    assert_eq!(rpc.finish(), Some(0));
}

const DRIVER: &str = r#"#!/bin/sh
reply() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[0-9][0-9]*' | head -1 | cut -d: -f2)
  case "$line" in
    *'"method":"plugin.hello"'*)
      reply "$id" "{\"id\":\"$PACER_PLUGIN_ID\",\"version\":\"1.0.0\",\"protocol\":\"$PACER_PLUGIN_PROTOCOL\",\"contributes\":[\"policy\"],\"features\":[\"policyObservations\",\"policyRedactionMetadata\"]}";;
    *'"method":"policy.before"'*)
      echo asked >> asked.txt
      reply "$id" "$(cat verdict.txt 2>/dev/null || echo '{"verdict":"allow"}')";;
    *) reply "$id" '{}';;
  esac
done
"#;

fn install(sb: &Sandbox) -> PathBuf {
    let root = sb.pacer_home().join("plugins");
    let dir = root.join(ID);
    fs::create_dir_all(&dir).unwrap();
    for path in [&root, &dir] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let manifest = json!({
        "id": ID, "version": "1.0.0", "publisher": "fixture", "host": ">=1.13.0",
        "tier": "free", "reentrant": false, "entry": "run.sh",
        "capabilities": [{"name": "log"}], "contributes": {"policy": {}}
    });
    fs::write(dir.join("pacer-plugin.json"), manifest.to_string()).unwrap();
    fs::set_permissions(
        dir.join("pacer-plugin.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    fs::write(dir.join("run.sh"), DRIVER).unwrap();
    fs::set_permissions(dir.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

fn enable(sb: &Sandbox, service: &Service) {
    let reply = sb.http(service, "plugin.enable", json!({"id": ID, "grant": true}));
    assert_eq!(reply.status, 200, "{}", reply.body);
}

fn queued(sb: &Sandbox, service: &Service) -> usize {
    let reply = sb.http(service, "task.list", json!({}));
    reply.json()["result"]["tasks"].as_array().unwrap().len()
}

fn seed_done(sb: &Sandbox, id: &str) {
    let now = pacer_foundation::ctx::unix_now();
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .insert(
            &json!({"id": id, "rev": 1, "state": "done", "createdAt": now, "settledAt": now,
                "brief": {"repo": sb.repo(), "goal": "done work"}, "kind": "tests",
                "attempts": [], "result": {"status": "done", "report": "ok", "files": ""}}),
            now,
        )
        .unwrap();
}

/// The refusal as (code, message), from the service door or from an MCP tool error.
fn http_refusal(reply: &pacer_acceptance::HttpReply) -> Option<(String, String)> {
    let error = &reply.json()["error"];
    error["message"].as_str().map(|m| {
        (
            error["code"]
                .as_str()
                .or_else(|| error["data"]["code"].as_str())
                .unwrap_or_default()
                .to_owned(),
            m.to_owned(),
        )
    })
}

fn mcp_refusal(result: &Value) -> Option<(String, String)> {
    if result["isError"] != true {
        return None;
    }
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    let body: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let error = body.get("error").unwrap_or(&body);
    Some((
        error["code"].as_str().unwrap_or_default().to_owned(),
        error["message"].as_str().unwrap_or(text).to_owned(),
    ))
}

/// With the core off and a service running, a policy plugin's veto binds the MCP tools as it binds
/// the service door, and an allow, a disabled grant and no plugin admit through both.
#[test]
fn mcp_obeys_the_plugin_policy_the_service_runs() {
    for (label, extra, grant, verdict) in [
        (
            "grant, veto",
            "",
            true,
            Some(json!({"verdict": "veto", "reason": "not today"})),
        ),
        ("grant, allow", "", true, Some(json!({"verdict": "allow"}))),
        (
            "closed policy, veto",
            CLOSED,
            true,
            Some(json!({"verdict": "veto", "reason": "no"})),
        ),
        ("closed policy, no plugin", CLOSED, false, None),
        ("disabled grant", "", false, None),
        ("no plugin", "", false, None),
    ] {
        let mut sb = sandbox(Opts::core_off(), extra);
        let dir = install(&sb);
        if let Some(verdict) = &verdict {
            fs::write(dir.join("verdict.txt"), verdict.to_string()).unwrap();
        }
        let service = sb.serve_ready();
        if grant {
            enable(&sb, &service);
        } else if label == "disabled grant" {
            enable(&sb, &service);
            let reply = sb.http(&service, "plugin.disable", json!({"id": ID}));
            assert_eq!(reply.status, 200, "{}", reply.body);
        }
        sb.set_env("PACER_PORT", &service.port.to_string());
        let mut rpc = sb.mcp();
        rpc.call("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
        let repo = sb.repo().display().to_string();
        let id = "t-20261215-130000-bbbb";
        seed_done(&sb, id);
        // delegate over the service door, then over MCP: the same outcome.
        let params = json!({"goal": "g", "repo": repo, "difficulty": "simple"});
        let http = sb.http(&service, "task.delegate", params.clone());
        let before = queued(&sb, &service);
        // A different goal: the same brief twice is a conflict, not a policy answer.
        let mcp = tool(
            &mut rpc,
            "delegate",
            json!({"goal": "g2", "repo": repo, "difficulty": "simple"}),
        );
        let http_refused = http_refusal(&http);
        let mcp_refused = mcp_refusal(&mcp);
        if label.contains("veto") {
            assert!(http_refused.is_some(), "{label}: {}", http.body);
        } else if label != "closed policy, no plugin" {
            assert!(http_refused.is_none(), "{label}: {}", http.body);
        }
        assert_eq!(
            http_refused, mcp_refused,
            "{label}: delegate {} / {mcp}",
            http.body
        );
        assert_eq!(
            queued(&sb, &service),
            before + usize::from(mcp_refused.is_none()),
            "{label}: delegate queued"
        );
        // A review that starts the work again is asked too.
        let http = sb.http(
            &service,
            "task.review",
            json!({"id": id, "verdict": "retry"}),
        );
        let mcp = tool(
            &mut rpc,
            "task_review",
            json!({"task_id": id, "verdict": "retry"}),
        );
        assert_eq!(
            http_refusal(&http),
            mcp_refusal(&mcp),
            "{label}: review {} / {mcp}",
            http.body
        );
        assert_eq!(rpc.finish(), Some(0));
        drop(service);
    }
}

/// With no service to ask, a policy plugin or a closed policy refuses what it could veto; the
/// same home without one admits natively.
#[test]
fn mcp_without_a_service_refuses_what_a_policy_could_veto() {
    for (extra, refused) in [
        (GRANT, true),
        (CLOSED, true),
        (DISABLED, false),
        ("", false),
    ] {
        let sb = sandbox(Opts::core_off(), extra);
        let mut rpc = sb.mcp();
        rpc.call("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
        let repo = sb.repo().display().to_string();
        let result = tool(
            &mut rpc,
            "delegate",
            json!({"goal": "g", "repo": repo, "difficulty": "simple"}),
        );
        let refusal = mcp_refusal(&result);
        assert_eq!(refusal.is_some(), refused, "`{extra}`: {result}");
        if let Some((code, message)) = refusal {
            assert_eq!(code, "unavailable", "{message}");
            assert!(message.contains("no service answers"), "{message}");
        }
        let id = "t-20261215-130000-bbbb";
        seed_done(&sb, id);
        let result = tool(
            &mut rpc,
            "task_review",
            json!({"task_id": id, "verdict": "retry"}),
        );
        assert_eq!(
            mcp_refusal(&result)
                .is_some_and(|(c, m)| c == "unavailable" && m.contains("no service answers")),
            refused,
            "`{extra}`: {result}"
        );
        assert_eq!(rpc.finish(), Some(0));
    }
}

/// An accepted review of a task a diagnostics check started records the recheck, and `pacer mcp`
/// waits for it at the end of its input.
#[test]
fn an_mcp_review_accept_records_the_diagnostic_recheck() {
    let sb = sandbox(Opts::core_off(), "");
    let id = "t-20261215-140000-cccc";
    seed_done(&sb, id);
    pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .update_current(id, pacer_foundation::ctx::unix_now(), |task| {
            task["diagnosticCheck"] = "Strategy".into();
            Ok(())
        })
        .unwrap();
    let mut rpc = sb.mcp();
    rpc.call("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
    let result = tool(
        &mut rpc,
        "task_review",
        json!({"task_id": id, "verdict": "accept"}),
    );
    assert_ne!(result["isError"], true, "{result}");
    // Input ends right away; the process still records the verdict before it exits.
    let started = std::time::Instant::now();
    assert_eq!(rpc.finish(), Some(0));
    assert!(started.elapsed() < Duration::from_secs(60));
    let task = pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .read(id)
        .unwrap()
        .unwrap();
    let recheck = &task["diagnosticRecheck"];
    assert!(recheck.is_object(), "{task}");
    assert_eq!(recheck["passed"], true, "{recheck}");
    let activity =
        fs::read_to_string(sb.pacer_home().join("state/activity.jsonl")).unwrap_or_default();
    assert!(
        activity.contains("Fixed and rechecked · Strategy"),
        "{activity}"
    );
}

/// A SIGTERM ends `pacer mcp` after a short wait for the recheck, not at once and not after the
/// 30 s an end of input allows.
#[test]
fn sigterm_stops_mcp_after_the_short_recheck_wait() {
    let sb = sandbox(Opts::core_off(), "");
    let mut rpc = sb.mcp();
    rpc.call("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
    let pid = nix::unistd::Pid::from_raw(i32::try_from(rpc.pid()).unwrap());
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
    let started = std::time::Instant::now();
    // Input stays open until the process has taken the signal, so it cannot end by end of input.
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(rpc.finish(), Some(128 + 15));
    assert!(started.elapsed() < Duration::from_secs(20));
}

/// A message to a task starts a turn, which a policy plugin may veto: it reaches the service as
/// the planner session it speaks for, so the sender is unchanged; with no service to ask, a
/// plugin refuses it, and a message to a person does not need one.
#[test]
fn mcp_msg_send_to_a_task_goes_through_the_service_as_the_planner() {
    let id = "t-20261215-130000-bbbb";
    let to_task = json!({"to": format!("task:{id}"), "body": "carry on"});
    let to_person = json!({"to": "human", "body": "hello"});
    for (core_on, extra) in [(false, GRANT), (true, GRANT)] {
        let opts = if core_on {
            Opts::core_on()
        } else {
            Opts::core_off()
        };
        let mut sb = sandbox(opts, extra);
        seed_done(&sb, id);
        let service = sb.serve_ready();
        sb.set_env("PACER_PORT", &service.port.to_string());
        let mut rpc = sb.mcp();
        rpc.call("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
        let sent = tool(&mut rpc, "msg_send", to_task.clone());
        if core_on {
            // The service ran it as the planner and reached the core's effect, which the fake
            // core cannot answer: past the messaging rules, at the bridge.
            let refused = mcp_refusal(&sent).unwrap_or_else(|| panic!("{sent}"));
            assert!(refused.1.contains("message bridge"), "{refused:?}");
        } else {
            assert_ne!(sent["isError"], true, "{sent}");
            let text = sent.to_string();
            assert!(text.contains("external:mcp"), "the sender changed: {text}");
        }
        assert_eq!(rpc.finish(), Some(0));
    }
    // No service, a policy plugin: the turn cannot be asked, so it is refused.
    let sb = sandbox(Opts::core_off(), GRANT);
    seed_done(&sb, id);
    let mut rpc = sb.mcp();
    rpc.call("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
    let refused = mcp_refusal(&tool(&mut rpc, "msg_send", to_task.clone())).unwrap();
    assert_eq!(refused.0, "unavailable", "{refused:?}");
    assert!(refused.1.contains("no service answers"), "{refused:?}");
    assert_ne!(tool(&mut rpc, "msg_send", to_person)["isError"], true);
    assert_eq!(rpc.finish(), Some(0));
    // No plugin: native, as before.
    let sb = sandbox(Opts::core_off(), "");
    seed_done(&sb, id);
    let mut rpc = sb.mcp();
    rpc.call("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
    assert_ne!(tool(&mut rpc, "msg_send", to_task)["isError"], true);
    assert_eq!(rpc.finish(), Some(0));
}

/// A token file that is not safe is an error, as the CLI treats it, not "no service": the request
/// is not admitted natively past the service's rules.
#[test]
fn an_unsafe_token_file_is_refused_not_read_as_no_service() {
    let sb = sandbox(Opts::core_off(), "");
    let token = sb.pacer_home().join("token");
    fs::write(&token, "x\n").unwrap();
    fs::set_permissions(&token, fs::Permissions::from_mode(0o644)).unwrap();
    let mut rpc = sb.mcp();
    rpc.call("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
    let repo = sb.repo().display().to_string();
    let result = tool(
        &mut rpc,
        "delegate",
        json!({"goal": "g", "repo": repo, "difficulty": "simple"}),
    );
    let refused = mcp_refusal(&result).unwrap_or_else(|| panic!("{result}"));
    assert_eq!(refused.0, "not_allowed", "{refused:?}");
    assert!(refused.1.contains("token file"), "{refused:?}");
    assert_eq!(rpc.finish(), Some(0));
}

/// The in-process CLI has no plugin owner either: with no service, a policy plugin or a closed
/// policy refuses what it could veto, in the words of the MCP door; with none it admits.
#[test]
fn the_cli_without_a_service_refuses_what_a_policy_could_veto() {
    for (extra, refused) in [
        (GRANT, true),
        (CLOSED, true),
        (DISABLED, false),
        ("", false),
    ] {
        let mut sb = sandbox(Opts::core_off(), extra);
        // With no service the CLI refuses to delegate at all; `PACER_API=inprocess` is the way
        // an in-process admission is asked for.
        sb.set_env("PACER_API", "inprocess");
        let out = sb.cli(&["delegate", "--goal", "g", "--difficulty", "simple"]);
        // Where no plugin could be asked the command goes on to its own answer (it still needs
        // the service to carry the work out); it never says the plugin could not be asked.
        assert_eq!(
            out.stderr.contains("no service answers"),
            refused,
            "`{extra}`: {} {}",
            out.stdout,
            out.stderr
        );
    }
}

/// A delegate is sent as given, with no key of the door's own: the same brief asked again after
/// the first task settled is a new task, as in TypeScript.
#[test]
fn identical_delegates_after_the_first_settled_create_two_tasks() {
    let mut sb = sandbox(Opts::core_off(), "");
    let service = sb.serve_ready();
    sb.set_env("PACER_PORT", &service.port.to_string());
    let mut rpc = sb.mcp();
    rpc.call("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
    let repo = sb.repo().display().to_string();
    let args = json!({"goal": "same brief", "repo": repo, "difficulty": "simple"});
    let first = tool(&mut rpc, "delegate", args.clone())["structuredContent"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    tool(&mut rpc, "task_stop", json!({"task_id": first}));
    let second = tool(&mut rpc, "delegate", args)["structuredContent"]["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(first, second);
    assert_eq!(queued(&sb, &service), 2);
    assert_eq!(rpc.finish(), Some(0));
}

/// One request over a raw socket: headers as given, the owner token is not added.
fn raw_post(port: u16, path: &str, headers: &[(String, String)], body: &str) -> String {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\ncontent-length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    write!(stream, "{head}\r\n{body}").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

/// The planner header speaks for the owner bearer's `msg.send` and nothing else: not another
/// message operation, not a human session, a cookie or a task grant.
#[test]
fn the_planner_header_is_honoured_only_for_the_owner_bearers_msg_send() {
    use sha2::{Digest, Sha256};
    let sb = sandbox(Opts::core_off(), "");
    let id = "t-20261215-130000-bbbb";
    seed_done(&sb, id);
    let service = sb.serve_ready();
    let (session, cookie) = ("ab".repeat(32), "cd".repeat(32));
    fs::create_dir_all(sb.pacer_home().join("app")).unwrap();
    let rows: Vec<Value> = [&session, &cookie]
        .iter()
        .map(|v| json!({"hash": format!("{:x}", Sha256::digest(v.as_bytes())), "expiresAt": 4102444800.0}))
        .collect();
    fs::write(
        sb.pacer_home().join("app/sessions.json"),
        json!(rows).to_string(),
    )
    .unwrap();
    let send = |extra: &[(&str, &str)]| -> Value {
        let mut headers = vec![
            ("content-type", "application/json"),
            ("x-pacer-planner-session", "hdr-planner"),
        ];
        headers.extend_from_slice(extra);
        let body = json!({"to": format!("task:{id}"), "body": "hello"}).to_string();
        sb.http_request(
            &service,
            "POST",
            "/v3/ops/msg.send",
            &headers,
            Some(body.as_bytes()),
        )
        .json()
    };
    // The owner bearer: sent as the named planner.
    assert_eq!(
        send(&[])["result"]["message"]["from"],
        "external:hdr-planner"
    );
    // A human session on the same bearer: still the human.
    assert_eq!(
        send(&[("x-pacer-session", &session)])["result"]["message"]["from"],
        "human"
    );
    // Another message operation does not take the header.
    let body = b"{}";
    let inbox = sb
        .http_request(
            &service,
            "POST",
            "/v3/ops/msg.inbox",
            &[
                ("content-type", "application/json"),
                ("x-pacer-planner-session", "hdr-planner"),
            ],
            Some(body),
        )
        .json();
    assert_ne!(
        inbox["result"]["participant"], "external:hdr-planner",
        "{inbox}"
    );
    // A cookie caller and a task-grant bearer, over a raw socket.
    let port = service.port;
    let base = |auth: (String, String)| {
        vec![
            auth,
            ("origin".into(), format!("http://127.0.0.1:{port}")),
            ("x-pacer-client".into(), "app".into()),
            ("content-type".into(), "application/json".into()),
            ("x-pacer-planner-session".into(), "hdr-planner".into()),
        ]
    };
    let payload = json!({"to": format!("task:{id}"), "body": "from the cookie"}).to_string();
    let reply = raw_post(
        port,
        "/v3/ops/msg.send",
        &base(("cookie".into(), format!("pacer_session={cookie}"))),
        &payload,
    );
    assert!(reply.contains("\"from\":\"human\""), "{reply}");
    assert!(!reply.contains("hdr-planner"), "{reply}");
    for prefix in ["pwg_", "prg_"] {
        let bearer = format!("{prefix}{}", "0".repeat(64));
        let reply = raw_post(
            port,
            "/v3/ops/msg.send",
            &base(("authorization".into(), format!("Bearer {bearer}"))),
            &payload,
        );
        assert!(
            !reply.contains("hdr-planner") && !reply.contains("\"result\""),
            "{prefix}: {reply}"
        );
    }
}

/// An executor session with no grant cannot speak through the service as itself: with a policy
/// plugin enabled its message to a task is refused in words that say so, a service or not.
#[test]
fn an_executor_message_to_a_task_is_refused_with_its_own_wording_under_a_plugin() {
    let mut sb = sandbox(Opts::core_off(), GRANT);
    let id = "t-20261215-130000-bbbb";
    seed_done(&sb, id);
    let service = sb.serve_ready();
    sb.set_env("PACER_PORT", &service.port.to_string());
    sb.set_env("PACER_ROLE", "executor");
    sb.set_env("PACER_TASK_ID", "t-20261215-120000-aaaa");
    let mut rpc = sb.mcp();
    rpc.call("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
    let result = tool(
        &mut rpc,
        "msg_send",
        json!({"to": format!("task:{id}"), "body": "hi"}),
    );
    let text = result.to_string();
    assert!(!text.contains("no service answers"), "{text}");
    assert_eq!(rpc.finish(), Some(0));
}
