//! S2.6 scenarios over the real binary with the core off: endpoint discovery, the
//! test task, the connect flow's candidates and the available-models listing. Every server is a
//! stub on 127.0.0.1 and every agent CLI is a script first on `PATH`; no real provider is
//! contacted and no Keychain is read (keys live in a `file` store).
//!
//! The whole file needs the `test-seams` build: the catalog URL and the local probe ports are
//! overrides a plain build ignores, so a plain run would reach the real catalog host and the
//! real local model-server ports. Without the feature the file has no tests.
#![cfg(feature = "test-seams")]
use pacer_acceptance::{Opts, Sandbox, Service};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

const KEY: &str = "sk-endpoint-0123456789SECRET";

fn strategy(base_url: &str) -> String {
    format!(
        "planner: claude-code\naccounts:\n  claude: {{kind: claude}}\n  ep:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: {base_url}\n      key: file\n      models: [{{id: m1, context: 1000, output: 100, tools: true}}]\nrunners:\n  claude-code: {{}}\n  \"opencode#ep\": {{model: pacer-ep/m1}}\nrouting:\n  - default: [claude-code]\n"
    )
}

#[derive(Clone, Debug)]
struct Seen {
    path: String,
    auth: Option<String>,
}

/// Routes by path prefix: `/ok`, `/denied`, `/missing`, `/junk`.
fn stub_server() -> (u16, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = Vec::new();
            let mut byte = [0u8; 1];
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            while !buf.ends_with(b"\r\n\r\n") {
                if stream.read(&mut byte).unwrap_or(0) == 0 {
                    break;
                }
                buf.push(byte[0]);
            }
            let text = String::from_utf8_lossy(&buf).into_owned();
            let path = text
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("")
                .to_owned();
            let auth = text
                .lines()
                .find_map(|l| {
                    l.strip_prefix("authorization: ")
                        .or(l.strip_prefix("Authorization: "))
                })
                .map(str::to_owned);
            log.lock().unwrap_or_else(|e| e.into_inner()).push(Seen {
                path: path.clone(),
                auth,
            });
            let (status, body) = if path.starts_with("/denied") {
                (401, "no".to_owned())
            } else if path.starts_with("/missing") {
                (404, "no".to_owned())
            } else if path.starts_with("/junk") {
                (200, "<html>".to_owned())
            } else {
                (
                    200,
                    r#"{"data":[{"id":"big","context_length":200000,"max_output_tokens":8192},{"id":"small"}]}"#
                        .to_owned(),
                )
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (port, seen)
}

fn closed_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .map(|l| l.local_addr().map(|a| a.port()).unwrap_or(0))
        .unwrap_or(0)
}

fn write_key(home: &Path) {
    fs::create_dir_all(home.join("secrets")).unwrap_or_else(|e| panic!("{e}"));
    fs::set_permissions(home.join("secrets"), fs::Permissions::from_mode(0o700))
        .unwrap_or_else(|e| panic!("{e}"));
    let key = home.join("secrets/ep.key");
    fs::write(&key, KEY).unwrap_or_else(|e| panic!("{e}"));
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap_or_else(|e| panic!("{e}"));
}

fn sandbox() -> Sandbox {
    let mut sb = Sandbox::new(Opts::core_off());
    // Never merge a login-shell PATH: no real agent CLI can be resolved.
    sb.set_env("PACER_LOGIN_ENV", "off");
    // Status reads usage through the built-in readers (S1.5): no core link is reached.
    sb
}

fn call(sb: &Sandbox, service: &Service, op: &str, params: Value) -> Value {
    let reply = sb.http(service, op, params);
    assert_eq!(reply.status, 200, "{op}: {}", reply.body);
    reply.json()["result"].clone()
}

/// Spec S2.6 scenarios 1 to 3.
#[test]
fn discovery_lists_models_maps_failures_and_refuses_plain_http_to_a_public_host() {
    let sb = sandbox();
    let (port, seen) = stub_server();
    let home = sb.pacer_home();
    write_key(&home);
    fs::write(
        home.join("strategy.yaml"),
        strategy(&format!("http://127.0.0.1:{port}/ok/v1")),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();

    let reply = call(&sb, &service, "account.models", json!({"name": "ep"}));
    assert_eq!(reply["listed"], true);
    assert_eq!(
        reply["models"][0],
        json!({"id":"big","context":200000,"output":8192})
    );
    let requests = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/ok/v1/models");
    assert_eq!(
        requests[0].auth.as_deref(),
        Some(format!("Bearer {KEY}").as_str())
    );

    for (path, code) in [
        ("denied", "refused"),
        ("missing", "not_listed"),
        ("junk", "invalid_response"),
    ] {
        let reply = call(
            &sb,
            &service,
            "account.models",
            json!({"base_url": format!("http://127.0.0.1:{port}/{path}/v1"), "key": KEY}),
        );
        assert_eq!(reply["listed"], false, "{path}");
        assert_eq!(reply["error"], code, "{path}");
        assert!(!reply.to_string().contains(KEY));
    }

    let before = seen.lock().unwrap_or_else(|e| e.into_inner()).len();
    let reply = call(
        &sb,
        &service,
        "account.models",
        json!({"base_url": "http://models.example.invalid/v1", "key": KEY}),
    );
    assert_eq!(reply["error"], "invalid_url");
    assert_eq!(seen.lock().unwrap_or_else(|e| e.into_inner()).len(), before);
}

fn opencode_stub(sb: &Sandbox, log: &Path, run_body: &str) {
    sb.stub_script(
        "opencode",
        &format!(
            "#!/bin/sh\nLOG='{}'\ncase \"$1\" in\n  auth) echo '[{{\"id\":\"acme\",\"name\":\"Acme\"}}]' ;;\n  models) {{ echo models; env | sed 's/=.*//' | sort | sed 's/^/env:/'; }} >> \"$LOG\"; printf '%s\\n' acme/big acme/small other/x ;;\n  run) {{ echo \"argv:$*\"; env | sed 's/=.*//' | sort | sed 's/^/env:/'; }} >> \"$LOG\"; {run_body} ;;\nesac\n",
            log.display()
        ),
    );
}

fn test_dirs(home: &Path) -> Vec<PathBuf> {
    fs::read_dir(home.join("endpoints"))
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

/// Spec S2.6 scenario 4: ready, then not_working with no key in the text; and the key
/// never reaches argv, the state file or the strategy.
#[test]
fn the_test_task_is_ready_only_when_hello_txt_holds_ok() {
    let sb = sandbox();
    let home = sb.pacer_home();
    write_key(&home);
    fs::write(
        home.join("strategy.yaml"),
        strategy("http://127.0.0.1:9/v1"),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let log = sb.scratch("opencode").join("log");
    opencode_stub(&sb, &log, "printf ok > hello.txt");
    let service = sb.serve();

    let state = call(&sb, &service, "account.test", json!({"name": "ep"}));
    assert_eq!(state["state"], "ready", "{state}");
    let seen = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        seen.contains("argv:run --standalone --agent build -m pacer-ep/m1 --auto"),
        "{seen}"
    );
    assert!(seen.contains("env:PACER_KEY_EP"), "{seen}");
    assert!(!seen.contains(KEY));
    assert!(test_dirs(&home).is_empty());

    opencode_stub(
        &sb,
        &log,
        "echo \"denied: $PACER_KEY_EP\" >&2; printf nope > hello.txt; exit 1",
    );
    let state = call(&sb, &service, "account.test", json!({"name": "ep"}));
    assert_eq!(state["state"], "not_working");
    let detail = state["detail"].as_str().unwrap_or("");
    assert!(detail.starts_with("test task failed: denied:"), "{detail}");
    assert!(
        !detail.contains(KEY) && !detail.contains("0123456789"),
        "{detail}"
    );

    let mut stack = vec![home.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path != home.join("secrets/ep.key") {
                let text =
                    String::from_utf8_lossy(&fs::read(&path).unwrap_or_default()).into_owned();
                assert!(!text.contains(KEY), "key leaked into {}", path.display());
            }
        }
    }
}

/// Spec S2.6 scenario 8: the client goes away during a test task, so the request is
/// dropped; no `opencode` child and no temporary repository remain.
#[test]
fn a_client_that_disconnects_mid_test_leaves_no_child_and_no_repository() {
    let sb = sandbox();
    let home = sb.pacer_home();
    write_key(&home);
    fs::write(
        home.join("strategy.yaml"),
        strategy("http://127.0.0.1:9/v1"),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let pidfile = sb.scratch("opencode").join("pid");
    sb.stub_script(
        "opencode",
        &format!(
            "#!/bin/sh\necho $$ > '{}'\nsleep 120 &\nwait\n",
            pidfile.display()
        ),
    );
    let service = sb.serve();
    let body = json!({"name": "ep"}).to_string();
    let mut stream =
        TcpStream::connect(("127.0.0.1", service.port)).unwrap_or_else(|e| panic!("{e}"));
    write!(
        stream,
        "POST /v3/ops/account.test HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        service.port,
        service.token,
        body.len()
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let started = sb.wait_until(Duration::from_secs(30), || pidfile.exists());
    if !started {
        let mut head = [0u8; 512];
        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
        let n = stream.read(&mut head).unwrap_or(0);
        panic!(
            "the agent did not start; reply: {}",
            String::from_utf8_lossy(&head[..n])
        );
    }
    let pid: i32 = fs::read_to_string(&pidfile)
        .unwrap_or_default()
        .trim()
        .parse()
        .unwrap_or(0);
    assert!(pid > 1);
    assert!(
        !test_dirs(&home).is_empty(),
        "the repository exists while the task runs"
    );
    drop(stream);
    let gone = sb.wait_until(Duration::from_secs(20), || {
        let alive = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        !alive && test_dirs(&home).is_empty()
    });
    assert!(gone, "child {pid} or the repository outlived the request");
}

/// Spec S2.6 scenarios 5 and 6: a stale catalog is used while its host is down, a closed local
/// port gives no local group, and an open one does. The catalog URL and the local probe ports are
/// `test-seams` overrides: a plain build ignores them and would reach the real catalog host and
/// the real local model-server ports.
#[test]
fn candidates_use_the_stale_catalog_and_probe_local_servers_without_delay() {
    let mut sb = sandbox();
    let home = sb.pacer_home();
    fs::write(
        home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    fs::create_dir_all(home.join("cache")).unwrap_or_else(|e| panic!("{e}"));
    fs::write(
        home.join("cache/models.json"),
        json!({"fetchedAt": 1.0, "providers": {"acme": {"id":"acme","name":"Acme","env":[],"api":null,
            "models":[{"id":"big","name":"Big","toolCall":true,"input":["text"],"output":["text"],
            "context":200000,"outputLimit":null,"costIn":1,"costOut":2,"release":null}]}}})
        .to_string(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    opencode_stub(&sb, &sb.scratch("opencode").join("log"), "true");
    let (open, _) = stub_server();
    sb.set_env(
        "PACER_TEST_CATALOG_URL",
        &format!("http://127.0.0.1:{}/api.json", closed_port()),
    );
    sb.set_env(
        "PACER_TEST_LOCAL_SERVER_PORTS",
        &format!("{},{}", closed_port(), closed_port()),
    );
    let service = sb.serve();

    let started = std::time::Instant::now();
    let out = call(&sb, &service, "executor.setup.candidates", json!({}));
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(out["catalog"], "stale");
    assert_eq!(out["opencode"], true);
    let groups: Vec<(&str, &str)> = out["candidates"]
        .as_array()
        .map(|c| {
            c.iter()
                .map(|c| {
                    (
                        c["group"].as_str().unwrap_or(""),
                        c["provider"].as_str().unwrap_or(""),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        groups,
        [("signed_in", "acme")],
        "no local group, and the stale catalog's acme is already signed in"
    );

    drop(service);
    let mut sb = sb;
    sb.set_env(
        "PACER_TEST_LOCAL_SERVER_PORTS",
        &format!("{open},{}", closed_port()),
    );
    let service = sb.serve();
    let out = call(&sb, &service, "executor.setup.candidates", json!({}));
    let local: Vec<&Value> = out["candidates"]
        .as_array()
        .map(|c| c.iter().filter(|c| c["group"] == "local").collect())
        .unwrap_or_default();
    assert_eq!(local.len(), 1, "{out}");
    assert_eq!(local[0]["provider"], "ollama");
    assert_eq!(local[0]["models"], 2);
}

/// Spec S2.6 scenario 7: no cache, an OpenCode runner, the core off: the stub `opencode models`
/// runs with the denylisted environment and the answer is cached.
#[test]
fn available_models_run_opencode_with_a_denylisted_environment_and_cache_the_answer() {
    let mut sb = sandbox();
    let home = sb.pacer_home();
    fs::write(
        home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  go:\n    kind: endpoint\n    source: opencode\n    provider: acme\n    usage: metered\nrunners:\n  claude-code: {}\n  \"opencode#go\": {model: acme/big}\nrouting:\n  - default: [claude-code]\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let log = sb.scratch("opencode").join("log");
    opencode_stub(&sb, &log, "true");
    // Names an agent must never receive.
    sb.set_env("PACER_REPORT_TOKEN", "report-secret");
    sb.set_env("CLAUDECODE", "1");
    let service = sb.serve();

    let out = call(
        &sb,
        &service,
        "executor.models.available",
        json!({"runner": "opencode#go"}),
    );
    let ids: Vec<&str> = out["models"]
        .as_array()
        .map(|m| m.iter().filter_map(|m| m["id"].as_str()).collect())
        .unwrap_or_default();
    assert_eq!(ids, ["acme/big", "acme/small"], "{out}");
    let seen = fs::read_to_string(&log).unwrap_or_default();
    assert!(seen.contains("env:PATH"), "{seen}");
    assert!(
        !seen.contains("PACER_REPORT_TOKEN") && !seen.contains("CLAUDECODE"),
        "{seen}"
    );
    let again = call(
        &sb,
        &service,
        "executor.models.available",
        json!({"runner": "opencode#go"}),
    );
    assert_eq!(again["models"], out["models"]);
    let calls = fs::read_to_string(&log)
        .unwrap_or_default()
        .matches("models\n")
        .count();
    assert_eq!(calls, 1, "the second answer comes from the 10 minute cache");
    assert!(home.join("cache/available-models").is_dir());
}

/// `pacer-endpoints` off: nothing that uses the endpoint starts. The connection test runs no agent
/// with the key and writes no config, and no model server is asked.
#[test]
fn a_connection_test_starts_nothing_while_pacer_endpoints_is_off() {
    let mut sb = sandbox();
    let (port, seen) = stub_server();
    let home = sb.pacer_home();
    write_key(&home);
    let on = strategy(&format!("http://127.0.0.1:{port}/v1"));
    let log = sb.scratch("opencode").join("log");
    opencode_stub(&sb, &log, "printf ok > hello.txt");
    sb.set_env("PACER_TEST_LOCAL_SERVER_PORTS", &format!("{port},{port}"));
    sb.set_env("PACER_TEST_CATALOG_URL", "http://127.0.0.1:9/api.json");
    let ran = || {
        fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("argv:run")
    };
    let config = home.join("opencode/opencode.json");
    fs::write(
        home.join("strategy.yaml"),
        format!("{on}plugins:\n  disabled: [pacer-endpoints]\n"),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    for (op, params) in [
        ("account.test", json!({"name": "ep"})),
        (
            "executor.setup.models",
            json!({"provider": "ollama", "group": "local", "base_url": format!("http://127.0.0.1:{port}/v1")}),
        ),
    ] {
        let reply = sb.http(&service, op, params);
        assert_eq!(reply.status, 503, "{op}: {}", reply.body);
        let error = reply.json()["error"].clone();
        assert_eq!(error["code"], "plugin_unavailable", "{op}: {error}");
        assert_eq!(
            error["message"], "no enabled plugin provides OpenAI-compatible endpoints",
            "{op}: {error}"
        );
    }
    // The candidates still answer, without the local servers.
    call(&sb, &service, "executor.setup.candidates", json!({}));
    assert!(!ran(), "the test task ran");
    assert!(!config.exists(), "a config was rendered");
    assert!(test_dirs(&home).is_empty());
    assert_eq!(seen.lock().map(|v| v.len()).unwrap_or(99), 0);
    drop(service);
    // The same request with the plugin on runs the task, so the checks above can fail.
    fs::write(home.join("strategy.yaml"), on).unwrap_or_else(|e| panic!("{e}"));
    let service = sb.serve();
    let state = call(&sb, &service, "account.test", json!({"name": "ep"}));
    assert_eq!(state["state"], "ready", "{state}");
    assert!(ran());
    assert!(config.exists());
}
