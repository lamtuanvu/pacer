#![allow(clippy::unwrap_used)]
use super::*;
use pacer_status::{activity::ActivityRebuilds, login_path::LoginPaths, usage::NativeUsage};
use std::{collections::HashMap, os::unix::fs::PermissionsExt, path::Path};

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\n  codex: {}\n";

struct Fixture {
    _dir: tempfile::TempDir,
    ctx: Ctx,
    bin: std::path::PathBuf,
    rt: Arc<StatusRuntime>,
}

fn stub(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn fixture(env: &[(&str, &str)]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (home, pacer_home, bin) = (root.join("home"), root.join("pacer"), root.join("bin"));
    for d in [&home, &pacer_home, &bin] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(pacer_home.join("strategy.yaml"), STRATEGY).unwrap();
    let mut vars: HashMap<String, String> = HashMap::from([
        ("PATH".into(), format!("{}:/usr/bin:/bin", bin.display())),
        ("PACER_LOGIN_ENV".into(), "off".into()),
    ]);
    vars.extend(env.iter().map(|(k, v)| ((*k).into(), (*v).into())));
    let ctx = Ctx::with(home, pacer_home, vars, 1_800_000_000.0);
    let door = pacer_status::readers::BuiltinDoor::new();
    let rt = Arc::new(StatusRuntime {
        usage: NativeUsage::new(door.clone()),
        door,
        login: LoginPaths::new(),
        activity: ActivityRebuilds::new(),
    });
    Fixture {
        _dir: dir,
        ctx,
        bin,
        rt,
    }
}

/// No installed planner plugin, as the service answers it.
fn no_planner(_: Ctx) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send>> {
    Box::pin(async {
        Err(CoreError::new(
            Code::PluginUnavailable,
            "planner detection plugin unavailable",
        ))
    })
}

fn sign_in_codex(f: &Fixture) {
    let folder = f.ctx.home.join(".codex");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("auth.json"), "{}").unwrap();
}

async fn check(f: &Fixture, runner: &str) -> Value {
    let engine = pacer_jobs::engine(&f.ctx);
    engine.register(Arc::new(RunnerCheckJob(f.rt.clone(), no_planner)));
    engine
        .start(&f.ctx, "runner.check", runner, json!({}))
        .await
        .unwrap()
}

fn states(job: &Value) -> Vec<String> {
    job["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["state"].as_str().unwrap().to_owned())
        .collect()
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_in_codex_with_a_working_cli_passes_five_steps_and_is_stored_privately() {
    let f = fixture(&[]);
    sign_in_codex(&f);
    stub(&f.bin, "codex", "cat >/dev/null; printf ok > hello.txt");
    let job = check(&f, "codex").await;
    assert_eq!(job["state"], "passed", "{job}");
    assert_eq!(job["kind"], "runner.check");
    assert_eq!(job["target"], "codex");
    let names: Vec<_> = job["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, STEPS);
    assert_eq!(job["steps"][0]["detail"], "Codex on this Mac");
    assert_eq!(job["steps"][1]["detail"], "Account codex");
    assert_eq!(job["steps"][3]["state"], "skipped");
    assert_eq!(job["steps"][3]["detail"], "No model list for this agent");
    assert_eq!(job["steps"][4]["state"], "passed", "{job}");
    let file = store::path(&f.ctx);
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(file.parent().unwrap()), 0o700);
    let kept = store::read_check(&f.ctx, "codex").unwrap();
    assert_eq!(kept["passed"], true);
    assert_eq!(kept["detail"], "Executor is ready");
    assert_eq!(kept["at"], 1_800_000_000);
    // The disposable repository is gone.
    let scratch = f.ctx.pacer_home.join("scratch");
    assert_eq!(std::fs::read_dir(scratch).unwrap().count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_cli_fails_step_one_and_no_later_step_runs() {
    let f = fixture(&[]);
    sign_in_codex(&f);
    let job = check(&f, "codex").await;
    assert_eq!(job["state"], "failed", "{job}");
    assert_eq!(job["error"]["message"], "npm install -g @openai/codex");
    assert_eq!(
        states(&job),
        ["failed", "skipped", "skipped", "skipped", "skipped"]
    );
    assert_eq!(job["steps"][0]["detail"], "npm install -g @openai/codex");
    let kept = store::read_check(&f.ctx, "codex").unwrap();
    assert_eq!(kept["passed"], false);
    assert_eq!(kept["detail"], "npm install -g @openai/codex");
    // Nothing ran, so nothing was made.
    assert!(!f.ctx.pacer_home.join("scratch").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_out_account_fails_step_two_with_the_fix() {
    let f = fixture(&[]);
    stub(&f.bin, "codex", "printf ok > hello.txt");
    let job = check(&f, "codex").await;
    assert_eq!(job["state"], "failed", "{job}");
    assert_eq!(states(&job)[..2], ["passed", "failed"]);
    let message = job["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with("Sign in to account codex ("),
        "{message}"
    );
    assert!(message.contains("codex login"), "{message}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_test_task_fails_step_five_and_never_shows_a_secret() {
    let f = fixture(&[("OPENAI_API_KEY", "sk-secret-123")]);
    stub(
        &f.bin,
        "codex",
        "echo \"401 for sk-secret-123 from the provider\" >&2; exit 3",
    );
    let job = check(&f, "codex").await;
    assert_eq!(job["state"], "failed", "{job}");
    assert_eq!(job["steps"][4]["state"], "failed");
    let text = job.to_string();
    assert!(!text.contains("sk-secret-123"), "{text}");
    assert!(
        job["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("test task failed: 401 for "),
        "{job}"
    );
    let stored = std::fs::read_to_string(store::path(&f.ctx)).unwrap();
    assert!(!stored.contains("sk-secret-123"));
    assert_eq!(store::read_check(&f.ctx, "codex").unwrap()["passed"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_that_writes_the_wrong_file_fails() {
    let f = fixture(&[]);
    sign_in_codex(&f);
    stub(&f.bin, "codex", "printf nope > hello.txt");
    let job = check(&f, "codex").await;
    assert_eq!(
        job["error"]["message"],
        "test task failed: test task did not create hello.txt containing exactly: ok"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_runner_is_refused_before_any_job_exists() {
    let f = fixture(&[]);
    let engine = pacer_jobs::engine(&f.ctx);
    engine.register(Arc::new(RunnerCheckJob(f.rt.clone(), no_planner)));
    let error = engine
        .start(&f.ctx, "runner.check", "cursor", json!({}))
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::UnknownExecutor);
    assert!(pacer_jobs::store::list(&f.ctx).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn results_of_other_runners_are_kept_in_order() {
    let f = fixture(&[]);
    std::fs::create_dir_all(f.ctx.pacer_home.join("state")).unwrap();
    std::fs::write(
        store::path(&f.ctx),
        r#"{"other":{"at":1,"passed":true,"detail":"x"},"codex":{"at":1,"passed":true,"detail":"old"}}"#,
    )
    .unwrap();
    sign_in_codex(&f);
    let job = check(&f, "codex").await;
    assert_eq!(job["state"], "failed");
    let text = std::fs::read_to_string(store::path(&f.ctx)).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    let keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["other", "codex"]);
    assert_eq!(value["other"]["detail"], "x");
    assert_eq!(value["codex"]["passed"], false);
}

#[test]
fn claude_stream_telemetry_is_kept_only_when_complete() {
    let f = fixture(&[]);
    let folder = f.ctx.home.join("claude-work");
    let account = json!({"name": "claude", "kind": "claude", "source": "home", "usage": "quota",
        "home": folder.display().to_string()});
    let event =
        |info: Value| json!({"type": "rate_limit_event", "rate_limit_info": info}).to_string();
    // A lone single-window event is incomplete.
    let lone =
        event(json!({"rateLimitType": "seven_day", "utilization": 0.5, "resetsAt": 1_900_000_000}));
    assert!(!task::capture_claude_stream_usage(&f.ctx, &account, &lone));
    // A unified list with seven_day is complete.
    let unified = format!(
        "noise\n{}\n",
        event(
            json!({"unifiedWindows": {"seven_day": {"utilization": 0.4321, "resetsAt": "2030-01-01T00:00:00Z"}}})
        )
    );
    assert!(task::capture_claude_stream_usage(
        &f.ctx, &account, &unified
    ));
    // Filed in the usage ledger under the login (here, the folder) of the account.
    let owner = pacer_usage_ledger::claude_account_owner(&f.ctx, &account).unwrap();
    let file =
        pacer_usage_ledger::ledger_path(&f.ctx, pacer_usage_ledger::LedgerAgent::Claude, &owner.id)
            .unwrap();
    assert_eq!(mode(&file), 0o600);
    let kept =
        pacer_usage_ledger::read_ledger(&f.ctx, pacer_usage_ledger::LedgerAgent::Claude, &owner.id)
            .unwrap();
    assert_eq!(kept.windows[0].name, "weekly");
    assert_eq!(kept.windows[0].used_pct, Some(43.21));
    assert_eq!(kept.windows[0].resets_at, Some(1_893_456_000.0));
    assert_eq!(kept.source, "session-log");
    // An account whose folder cannot be found has nowhere to file it.
    assert!(!task::capture_claude_stream_usage(
        &f.ctx,
        &json!({"name": "x", "kind": "claude", "source": "pacer"}),
        &unified
    ));
    // Out-of-range utilization and other kinds are ignored.
    let bad = event(json!({"unifiedWindows": {"seven_day": {"utilization": 1.5}}}));
    assert!(!task::capture_claude_stream_usage(&f.ctx, &account, &bad));
    assert!(!task::capture_claude_stream_usage(
        &f.ctx,
        &json!({"kind": "codex"}),
        &unified
    ));
}

#[test]
fn the_executor_environment_withholds_the_core_and_the_account_variable() {
    let f = fixture(&[
        ("PACER_WORK_GRANT", "grant"),
        ("CODEX_HOME", "/not/mine"),
        ("CODEX_THREAD_ID", "t"),
        ("KEEP", "yes"),
    ]);
    let env = task::executor_env(
        &f.ctx,
        &HashMap::from([("CODEX_HOME".to_owned(), "/acct".to_owned())]),
    );
    assert_eq!(env.get("CODEX_HOME").map(String::as_str), Some("/acct"));
    assert_eq!(env.get("PACER_ROLE").map(String::as_str), Some("executor"));
    assert_eq!(env.get("KEEP").map(String::as_str), Some("yes"));
    for name in [
        "PACER_WORK_GRANT",
        "CODEX_THREAD_ID",
        "PACER_TASK_ID",
        "PWD",
    ] {
        assert!(!env.contains_key(name), "{name} reached the agent");
    }
}

const CURSOR: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  cursor: {kind: cursor, usage: reactive}\nrunners:\n  claude-code: {}\n  cursor: {}\n";

fn cursor_fixture() -> Fixture {
    let f = fixture(&[]);
    std::fs::write(f.ctx.pacer_home.join("strategy.yaml"), CURSOR).unwrap();
    let cursor = f.ctx.home.join(".cursor");
    std::fs::create_dir_all(&cursor).unwrap();
    std::fs::write(
        cursor.join("cli-config.json"),
        r#"{"authInfo":{"email":"x"}}"#,
    )
    .unwrap();
    f
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_runner_resolves_its_cli_identity_like_the_status_reads_do() {
    let f = cursor_fixture();
    stub(
        &f.bin,
        "cursor-agent",
        "case \"$1\" in --version) echo 2026.01.02-abcdef1;; *) printf ok > hello.txt;; esac",
    );
    let job = check(&f, "cursor").await;
    assert_eq!(job["state"], "passed", "{job}");
    assert_eq!(job["steps"][0]["detail"], "Cursor on this Mac");
    assert_eq!(states(&job)[4], "passed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_agent_that_is_not_the_cursor_cli_fails_step_one_with_its_reason() {
    let f = cursor_fixture();
    stub(&f.bin, "cursor-agent", "exit 1");
    let job = check(&f, "cursor").await;
    assert_eq!(job["state"], "failed", "{job}");
    assert_eq!(
        job["error"]["message"],
        "Could not verify the Cursor CLI with cursor-agent --version."
    );
    assert_eq!(
        states(&job),
        ["failed", "skipped", "skipped", "skipped", "skipped"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_cursor_cli_is_reported_in_the_shared_words() {
    let f = cursor_fixture();
    let job = check(&f, "cursor").await;
    assert_eq!(
        job["error"]["message"],
        "cursor-agent was not found. Install the Cursor CLI."
    );
}

const ENDPOINT: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  ep:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: http://127.0.0.1:9/v1\n      key: none\n      models: [{id: m1, context: 1000, output: 100, tools: true}]\nrunners:\n  claude-code: {}\n  opencode#ep: {model: m1}\n";

#[tokio::test(flavor = "multi_thread")]
async fn an_endpoint_runner_takes_the_endpoint_test_task_and_records_its_state() {
    let f = fixture(&[]);
    std::fs::write(f.ctx.pacer_home.join("strategy.yaml"), ENDPOINT).unwrap();
    // Signed in is OpenCode's own state: its auth file.
    let auth = f.ctx.home.join(".local/share/opencode");
    std::fs::create_dir_all(&auth).unwrap();
    std::fs::write(auth.join("auth.json"), "{}").unwrap();
    stub(&f.bin, "opencode", "printf ok > hello.txt");
    let job = check(&f, "opencode#ep").await;
    assert_eq!(job["state"], "passed", "{job}");
    assert_eq!(job["steps"][0]["detail"], "OpenCode on this Mac");
    // The listing is the connection's declaration: the model is offered.
    assert_eq!(job["steps"][3]["state"], "passed", "{job}");
    assert_eq!(job["steps"][3]["detail"], "pacer-ep/m1 is offered");
    let state = pacer_endpoints::read_endpoint_state(&f.ctx, "ep").unwrap();
    assert_eq!(state.state, pacer_endpoints::StateKind::Ready);
    // A failing task marks the endpoint not working, with the redacted reason.
    stub(&f.bin, "opencode", "echo boom >&2; exit 1");
    let job = check(&f, "opencode#ep").await;
    assert_eq!(job["state"], "failed", "{job}");
    assert_eq!(job["error"]["message"], "test task failed: boom");
    let state = pacer_endpoints::read_endpoint_state(&f.ctx, "ep").unwrap();
    assert_eq!(state.state, pacer_endpoints::StateKind::NotWorking);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_quota_account_collects_its_usage_from_the_test_task() {
    let f = fixture(&[]);
    std::fs::write(f.ctx.home.join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    let event = json!({"type": "rate_limit_event", "rate_limit_info": {"unifiedWindows": {
        "seven_day": {"utilization": 0.25, "resetsAt": 4_000_000_000u64}}}});
    stub(
        &f.bin,
        "claude",
        &format!("printf ok > hello.txt\necho '{event}'"),
    );
    std::fs::write(
        f.ctx.pacer_home.join("strategy.yaml"),
        "planner: codex\naccounts:\n  claude: {kind: claude, usage: quota}\n  codex: {kind: codex}\nrunners:\n  codex: {}\n  claude-code: {}\n",
    )
    .unwrap();
    let job = check(&f, "claude-code").await;
    assert_eq!(job["state"], "passed", "{job}");
    assert_eq!(job["steps"][2]["state"], "passed", "{job}");
    assert_eq!(job["steps"][2]["detail"], "Weekly window · 25% used");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_account_that_reports_no_usage_after_the_test_task_fails_the_usage_step() {
    let f = fixture(&[]);
    std::fs::write(f.ctx.home.join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    stub(&f.bin, "claude", "printf ok > hello.txt");
    std::fs::write(
        f.ctx.pacer_home.join("strategy.yaml"),
        "planner: codex\naccounts:\n  claude: {kind: claude, usage: quota}\n  codex: {kind: codex}\nrunners:\n  codex: {}\n  claude-code: {}\n",
    )
    .unwrap();
    let job = check(&f, "claude-code").await;
    assert_eq!(job["state"], "failed", "{job}");
    assert_eq!(job["error"]["message"], NO_USAGE_AFTER_TEST);
    assert_eq!(job["steps"][4]["state"], "passed");
    assert_eq!(job["steps"][2]["state"], "failed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claude_test_task_wires_the_managed_status_line_first() {
    let f = fixture(&[("PACER_BIN", "/opt/pacer/bin/pacer")]);
    let home = f.ctx.home.join("claude-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    stub(&f.bin, "claude", "printf ok > hello.txt");
    std::fs::write(
        f.ctx.pacer_home.join("strategy.yaml"),
        format!(
            "planner: codex\naccounts:\n  claude: {{kind: claude}}\n  work: {{kind: claude, source: pacer, home: {}}}\n  codex: {{kind: codex}}\nrunners:\n  codex: {{}}\n  claude-code: {{}}\n  claude-code#work: {{}}\n",
            home.display()
        ),
    )
    .unwrap();
    let job = check(&f, "claude-code#work").await;
    assert_eq!(job["steps"][4]["state"], "passed", "{job}");
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(home.join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(saved["statusLine"]["type"], "command", "{saved}");
}
