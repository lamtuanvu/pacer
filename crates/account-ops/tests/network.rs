//! S2.6: `account.models` and `account.test` against local stubs only. The
//! `opencode` on PATH is a script in the fixture; no real agent CLI is
//! resolvable, and the Keychain is never touched (file keys only).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use pacer_account_ops::{account_add, account_models, account_test, net::test_endpoint_with};
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const KEY: &str = "sk-live-0123456789abcdefSECRET";

struct Fx {
    dir: tempfile::TempDir,
    ctx: Ctx,
}

impl Fx {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let mut env = HashMap::new();
        env.insert("PATH".into(), format!("{}:/usr/bin:/bin", bin.display()));
        env.insert("HOME".into(), home.display().to_string());
        // A hostile service environment: none of this may reach the agent.
        env.insert("PACER_AUTH_TOKEN".into(), "service-token".into());
        env.insert("PACER_LOGIN_ENV".into(), "off".into());
        let ctx = Ctx::with(home, dir.path().join("pacer"), env, 1_000.0);
        std::fs::create_dir_all(&ctx.pacer_home).unwrap();
        std::fs::write(
            ctx.pacer_home.join("strategy.yaml"),
            "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: quota}\nrunners:\n  claude-code: {}\n",
        )
        .unwrap();
        Self { dir, ctx }
    }

    fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }

    fn log(&self) -> PathBuf {
        self.dir.path().join("opencode.log")
    }

    fn script(&self, name: &str, body: &str) {
        let path = self.bin().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Add `ep` against `base_url`; its key is the environment variable `EP_KEY`
    /// of the service (file and Keychain key writes belong to S2.5).
    async fn endpoint(&mut self, base_url: &str) {
        let add = json!({"name": "ep", "kind": "endpoint", "base_url": base_url,
            "key_source": "env", "env_var": "EP_KEY", "usage": "unmetered", "test": false,
            "models": [{"id": "m1", "context": 1000, "output": 100, "tools": true}]});
        account_add(&self.ctx, add).await.unwrap();
        self.ctx.env.insert("EP_KEY".into(), KEY.into());
    }

    fn drop_key(&mut self) {
        self.ctx.env.remove("EP_KEY");
    }
}

#[derive(Clone, Debug)]
struct Seen {
    line: String,
    auth: Option<String>,
}

fn stub(status: u16, body: &'static str) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/v1",
        listener.local_addr().unwrap().port()
    );
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut buf = Vec::new();
            let mut b = [0u8; 1];
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            while !buf.ends_with(b"\r\n\r\n") {
                if s.read(&mut b).unwrap_or(0) == 0 {
                    break;
                }
                buf.push(b[0]);
            }
            let text = String::from_utf8_lossy(&buf).into_owned();
            let line = text.lines().next().unwrap_or("").to_owned();
            let auth = text
                .lines()
                .find_map(|l| {
                    l.strip_prefix("authorization: ")
                        .or(l.strip_prefix("Authorization: "))
                })
                .map(str::to_owned);
            log.lock().unwrap().push(Seen { line, auth });
            let reply = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(reply.as_bytes());
        }
    });
    (url, seen)
}

#[tokio::test]
async fn models_come_back_with_context_sizes_and_the_stored_key_is_only_the_header() {
    let mut fx = Fx::new();
    let (url, seen) = stub(
        200,
        r#"{"data":[{"id":"big","context_length":200000,"max_output_tokens":8192},{"id":"small"}]}"#,
    );
    fx.endpoint(&url).await;
    let reply = account_models(&fx.ctx, json!({"name": "ep"}))
        .await
        .unwrap();
    assert_eq!(reply["listed"], true);
    assert_eq!(
        reply["models"][0],
        json!({"id":"big","context":200000,"output":8192})
    );
    assert_eq!(reply["models"][1], json!({"id":"small"}));
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].line, "GET /v1/models HTTP/1.1");
    assert_eq!(
        seen[0].auth.as_deref(),
        Some(format!("Bearer {KEY}").as_str())
    );
    assert!(!reply.to_string().contains(KEY));
}

#[tokio::test]
async fn failures_are_replies_with_fixed_codes() {
    for (status, body, code) in [
        (401, "no", "refused"),
        (404, "no", "not_listed"),
        (200, "<html>", "invalid_response"),
    ] {
        let fx = Fx::new();
        let (url, _) = stub(status, body);
        let reply = account_models(&fx.ctx, json!({"base_url": url, "key": KEY}))
            .await
            .unwrap();
        assert_eq!(reply["listed"], false);
        assert_eq!(reply["error"], code);
        assert!(!reply.to_string().contains(KEY));
    }
}

#[tokio::test]
async fn plain_http_to_a_public_name_is_refused_before_any_request() {
    let fx = Fx::new();
    // `.invalid` never resolves: had the policy let this through it could not reach a server.
    let reply = account_models(
        &fx.ctx,
        json!({"base_url": "http://models.example.invalid/v1", "key": KEY}),
    )
    .await
    .unwrap();
    assert_eq!(reply["error"], "invalid_url");
    assert!(!reply.to_string().contains(KEY));
}

#[tokio::test]
async fn refusals_name_the_missing_piece_and_never_echo_a_supplied_key() {
    let mut fx = Fx::new();
    let e = account_models(&fx.ctx, json!({"name": "claude"}))
        .await
        .unwrap_err();
    assert_eq!(e.message, "a configured endpoint account is required");
    let e = account_models(&fx.ctx, json!({})).await.unwrap_err();
    assert_eq!(e.message, "endpoint base URL is required");
    fx.endpoint("http://127.0.0.1:9/v1").await;
    fx.drop_key();
    let e = account_models(&fx.ctx, json!({"name": "ep"}))
        .await
        .unwrap_err();
    assert!(e.message.starts_with("Key missing"), "{}", e.message);
    let e = account_models(&fx.ctx, json!({"key": 5}))
        .await
        .unwrap_err();
    assert!(!e.message.contains(KEY));
    // A supplied key discovers without a stored one.
    let (url, seen) = stub(200, r#"{"data":[{"id":"x"}]}"#);
    let reply = account_models(&fx.ctx, json!({"name": "ep", "base_url": url, "key": KEY}))
        .await
        .unwrap();
    assert_eq!(reply["listed"], true);
    assert_eq!(
        seen.lock().unwrap()[0].auth.as_deref(),
        Some(format!("Bearer {KEY}").as_str())
    );
}

fn test_dirs(fx: &Fx) -> Vec<PathBuf> {
    std::fs::read_dir(fx.ctx.pacer_home.join("endpoints"))
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

const WRITES_OK: &str = r#"
{ echo "argv:$*"; echo "pwd:$PWD"; env | sed 's/=.*//' | sort | sed 's/^/env:/'; } > "$LOG"
printf ok > hello.txt
"#;

fn with_log(fx: &Fx, body: &str) {
    let log = fx.log();
    fx.script("opencode", &format!("LOG='{}'\n{body}", log.display()));
}

fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[tokio::test]
async fn a_test_task_that_writes_ok_is_ready_and_the_key_stays_off_argv_and_disk() {
    let mut fx = Fx::new();
    fx.endpoint("http://127.0.0.1:9/v1").await;
    with_log(&fx, WRITES_OK);
    let reply = account_test(&fx.ctx, json!({"name": "ep"})).await.unwrap();
    assert_eq!(reply["state"], "ready");
    assert_eq!(reply["checked_at"], "1970-01-01T00:16:40.000Z");
    let log = text(&fx.log());
    assert!(log.contains("argv:run --standalone --agent build -m pacer-ep/m1 --auto --title pacer endpoint-test Create a file named hello.txt containing exactly: ok"), "{log}");
    assert!(
        log.contains("env:PACER_KEY_EP"),
        "the key reaches the agent as an env name"
    );
    assert!(log.contains("env:OPENCODE_CONFIG\n"), "{log}");
    assert!(
        !log.contains("PACER_AUTH_TOKEN") && !log.contains("EP_KEY"),
        "only the minimal environment reaches the agent"
    );
    assert!(!log.contains(KEY));
    let state = text(&fx.ctx.pacer_home.join("endpoints/state.json"));
    assert!(
        state.contains("\"ready\"") && !state.contains(KEY),
        "{state}"
    );
    let config = text(&fx.ctx.pacer_home.join("opencode/opencode.json"));
    assert!(
        config.contains("{env:PACER_KEY_EP}") && !config.contains(KEY),
        "{config}"
    );
    assert!(test_dirs(&fx).is_empty(), "the disposable repo is gone");
}

#[tokio::test]
async fn other_content_or_a_failing_agent_is_not_working_with_no_key_in_the_reason() {
    let mut fx = Fx::new();
    fx.endpoint("http://127.0.0.1:9/v1").await;
    fx.script("opencode", "printf nope > hello.txt");
    let reply = account_test(&fx.ctx, json!({"name": "ep"})).await.unwrap();
    assert_eq!(reply["state"], "not_working");
    assert_eq!(
        reply["detail"],
        "test task failed: test task did not create hello.txt containing exactly: ok"
    );
    // The agent prints the key it was given and the inline config: both are redacted.
    fx.script(
        "opencode",
        "echo \"auth failed for $PACER_KEY_EP at Bearer $PACER_KEY_EP\" >&2\nexit 3",
    );
    let reply = account_test(&fx.ctx, json!({"name": "ep"})).await.unwrap();
    assert_eq!(reply["state"], "not_working");
    let detail = reply["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("test task failed: auth failed"),
        "{detail}"
    );
    assert!(
        !detail.contains(KEY) && !detail.contains("0123456789abcdef"),
        "{detail}"
    );
    let state = text(&fx.ctx.pacer_home.join("endpoints/state.json"));
    assert!(!state.contains(KEY), "{state}");
    assert!(test_dirs(&fx).is_empty());
}

#[tokio::test]
async fn a_missing_key_is_not_working_and_a_slow_agent_times_out() {
    let mut fx = Fx::new();
    fx.endpoint("http://127.0.0.1:9/v1").await;
    fx.drop_key();
    let reply = account_test(&fx.ctx, json!({"name": "ep"})).await.unwrap();
    assert_eq!(reply["state"], "not_working");
    assert!(reply["detail"].as_str().unwrap().contains("key missing"));
    fx.ctx.env.insert("EP_KEY".into(), KEY.into());
    fx.script("opencode", "exec sleep 30");
    let started = std::time::Instant::now();
    let reply = test_endpoint_with(&fx.ctx, "ep", Duration::from_millis(500))
        .await
        .unwrap();
    assert_eq!(reply["detail"], "test task failed: test task timed out");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(test_dirs(&fx).is_empty());
}

fn alive(pid: i32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[tokio::test]
async fn a_cancelled_test_task_leaves_no_child_and_no_repository() {
    let mut fx = Fx::new();
    fx.endpoint("http://127.0.0.1:9/v1").await;
    let pidfile = fx.dir.path().join("pid");
    fx.script(
        "opencode",
        &format!("echo $$ > '{}'\nsleep 60 &\nwait", pidfile.display()),
    );
    // The request is dropped while the agent runs.
    let outcome = tokio::time::timeout(
        Duration::from_millis(1500),
        account_test(&fx.ctx, json!({"name": "ep"})),
    )
    .await;
    assert!(outcome.is_err(), "the task was still running");
    let pid: i32 = text(&pidfile).trim().parse().expect("the agent started");
    for _ in 0..50 {
        if !alive(pid) && test_dirs(&fx).is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("child {pid} alive={} dirs={:?}", alive(pid), test_dirs(&fx));
}

#[tokio::test]
async fn refusals_for_test() {
    let fx = Fx::new();
    let e = account_test(&fx.ctx, json!({"name": "claude"}))
        .await
        .unwrap_err();
    assert_eq!(e.message, "a configured endpoint account is required");
    let e = account_test(&fx.ctx, json!({})).await.unwrap_err();
    assert!(e.message.contains("name"));
    let _: Value = json!(null);
}

const PROVIDER_KEY: &str = "sk-provider-0987654321OTHER";

fn opencode_source_fixture(fx: &Fx, run_body: &str) {
    std::fs::write(
        fx.ctx.pacer_home.join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude, usage: quota}\n  go:\n    kind: endpoint\n    source: opencode\n    provider: acme\n    usage: metered\nrunners:\n  claude-code: {}\n  \"opencode#go\": {model: acme/big}\n",
    )
    .unwrap();
    let log = fx.log();
    fx.script(
        "opencode",
        &format!(
            "LOG='{}'\ncase \"$1\" in\n  auth) echo '[{{\"id\":\"acme\",\"name\":\"Acme\"}}]' ;;\n  run) env | sort > \"$LOG\"; {run_body} ;;\nesac",
            log.display()
        ),
    );
}

#[tokio::test]
async fn an_opencode_source_test_runs_as_an_executor_and_redacts_service_credentials() {
    let mut fx = Fx::new();
    fx.ctx
        .env
        .insert("PACER_ROLE".into(), "orchestrator".into());
    fx.ctx
        .env
        .insert("CLAUDE_CONFIG_DIR".into(), "/planner/claude".into());
    fx.ctx
        .env
        .insert("CODEX_HOME".into(), "/planner/codex".into());
    fx.ctx.env.insert("PACER_API".into(), "inprocess".into());
    fx.ctx
        .env
        .insert("PACER_TASK_ID".into(), "planner-task".into());
    fx.ctx
        .env
        .insert("OPENAI_API_KEY".into(), PROVIDER_KEY.into());
    opencode_source_fixture(&fx, "echo \"auth failed with $OPENAI_API_KEY\" >&2; exit 2");
    let reply = account_test(&fx.ctx, json!({"name": "go"})).await.unwrap();
    assert_eq!(reply["state"], "not_working");
    let seen = text(&fx.log());
    assert!(seen.contains("PACER_ROLE=executor\n"), "{seen}");
    assert!(!seen.contains("orchestrator"), "{seen}");
    assert!(
        !seen.contains("CLAUDE_CONFIG_DIR") && !seen.contains("CODEX_HOME"),
        "{seen}"
    );
    assert!(!seen.contains("PACER_AUTH_TOKEN"), "{seen}");
    assert!(
        !seen.contains("PACER_API") && !seen.contains("PACER_TASK_ID"),
        "{seen}"
    );
    let detail = reply["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("test task failed: auth failed"),
        "{detail}"
    );
    assert!(
        !detail.contains(PROVIDER_KEY) && !detail.contains("0987654321"),
        "{detail}"
    );
    let state = text(&fx.ctx.pacer_home.join("endpoints/state.json"));
    assert!(!state.contains("0987654321"), "{state}");
}

#[tokio::test]
async fn an_empty_supplied_key_is_no_key() {
    let mut fx = Fx::new();
    fx.endpoint("http://127.0.0.1:9/v1").await;
    fx.drop_key();
    let e = account_models(&fx.ctx, json!({"name": "ep", "key": ""}))
        .await
        .unwrap_err();
    assert!(e.message.starts_with("Key missing"), "{}", e.message);
    let (url, seen) = stub(200, r#"{"data":[{"id":"x"}]}"#);
    account_models(&fx.ctx, json!({"base_url": url, "key": ""}))
        .await
        .unwrap();
    assert!(
        seen.lock().unwrap()[0].auth.is_none(),
        "no Authorization header"
    );
}

#[tokio::test]
async fn the_strategy_loader_refuses_a_remote_opencode_runner() {
    let mut fx = Fx::new();
    fx.endpoint("http://127.0.0.1:9/v1").await;
    assert!(pacer_config::strategy::load_strategy(&fx.ctx.pacer_home).is_ok());
    let path = fx.ctx.pacer_home.join("strategy.yaml");
    let strategy = text(&path);
    std::fs::write(&path, strategy.replace("opencode#ep", "opencode#ep@far")).unwrap();
    let err = pacer_config::strategy::load_strategy(&fx.ctx.pacer_home).err();
    assert!(err.is_some(), "a remote opencode runner must be refused");
}

#[tokio::test]
async fn a_normal_exit_kills_background_grandchildren() {
    let fx = Fx::new();
    let mut fx = fx;
    fx.endpoint("http://127.0.0.1:9/v1").await;
    let pidfile = fx.dir.path().join("grandchild");
    fx.script(
        "opencode",
        &format!(
            "sleep 60 >/dev/null 2>&1 &\necho $! > '{}'\nprintf ok > hello.txt",
            pidfile.display()
        ),
    );
    let reply = account_test(&fx.ctx, json!({"name": "ep"})).await.unwrap();
    assert_eq!(reply["state"], "ready", "{reply}");
    let pid: i32 = text(&pidfile).trim().parse().unwrap();
    for _ in 0..30 {
        if !alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("grandchild {pid} survived");
}
