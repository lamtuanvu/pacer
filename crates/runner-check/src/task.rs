//! The scratch test task of a runner (`runTestTask`, `src/endpoints/test-task.ts`, and
//! `launchFor`, `src/exec/launch.ts`): the agent writes `hello.txt` in a disposable git
//! repository under `$PACER_HOME/scratch`, in its executor environment, bounded in time and
//! output. OpenCode runners take the endpoint path (`pacer_account_ops::net`) instead.
use pacer_account_ops::net::{Ran, run_with_stdin};
use pacer_foundation::Ctx;
use pacer_status::{cursor_cli, signin::local_account_folder};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

const PROMPT: &str = "Create a file named hello.txt containing exactly: ok";
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// `runInTestRepo(..., "scratch", 180000)`.
pub const TIMEOUT: Duration = Duration::from_secs(180);

/// Removes the disposable repository however the task ends.
struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch_repo(ctx: &Ctx) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let root = ctx.pacer_home.join("scratch");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)?;
    for _ in 0..16 {
        let nonce: u64 = rand::random();
        let path = root.join(format!("test-{nonce:016x}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free test directory"))
}

/// `runnerEnv` for the agents that are not OpenCode: the account's own folder variable.
///
/// # Errors
/// The account's folder cannot be found.
pub fn account_env(ctx: &Ctx, account: &Value) -> Result<HashMap<String, String>, String> {
    let name = account["name"].as_str().unwrap_or("");
    let own = !matches!(
        account["source"].as_str(),
        Some("default" | "endpoint" | "opencode")
    );
    let variable = match account["kind"].as_str() {
        Some("claude") => "CLAUDE_CONFIG_DIR",
        Some("codex") => "CODEX_HOME",
        _ => return Ok(HashMap::new()),
    };
    if !own {
        return Ok(HashMap::new());
    }
    match local_account_folder(ctx, account) {
        Ok(Some(folder)) => Ok(HashMap::from([(
            variable.to_owned(),
            folder.display().to_string(),
        )])),
        _ => Err(format!("account folder not found: {name}")),
    }
}

/// `executorEnv(ctx.env, account)`: the service environment less what an agent must never see,
/// the account's variables, and the executor role.
pub fn executor_env(ctx: &Ctx, account: &HashMap<String, String>) -> HashMap<String, String> {
    let service: pacer_exec::login_env::Env = ctx
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let account: pacer_exec::login_env::Env = account
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let base = pacer_exec::login_env::TerminalEnv::Service {
        reason: "runner check".into(),
    };
    let mut env: HashMap<String, String> =
        pacer_exec::env::executor_env(&base, &service, &account, "", Path::new("/"))
            .env
            .into_iter()
            .collect();
    // `executorEnv` without a task adds neither.
    env.remove("PACER_TASK_ID");
    env.remove("PWD");
    env
}

/// What `launchFor` builds for a headless one-shot run.
struct Launch {
    argv: Vec<String>,
    stdin: Option<String>,
}

fn write_prompt_file(repo: &Path) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = repo.join("prompt.md");
    let temp = repo.join(format!(".pacer-{:016x}.tmp", rand::random::<u64>()));
    let result = (|| {
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        out.write_all(PROMPT.as_bytes())?;
        std::fs::rename(&temp, &file)
    })();
    let _ = std::fs::remove_file(&temp);
    result.map(|()| file)
}

fn launch(agent: &str, model: Option<&str>, repo: &Path) -> Result<Launch, String> {
    let r = repo.display().to_string();
    let model_args = |flag: &str| -> Vec<String> {
        model
            .filter(|m| !m.is_empty())
            .map(|m| vec![flag.to_owned(), m.to_owned()])
            .unwrap_or_default()
    };
    let strings = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    Ok(match agent {
        "codex" => {
            let last = repo
                .join("endpoint-test.codex-last.md")
                .display()
                .to_string();
            let mut argv = strings(&[
                "codex",
                "exec",
                "-C",
                &r,
                "--dangerously-bypass-approvals-and-sandbox",
                "--skip-git-repo-check",
                "-o",
                &last,
            ]);
            argv.extend(model_args("-m"));
            argv.push("-".into());
            Launch {
                argv,
                stdin: Some(PROMPT.into()),
            }
        }
        "cursor" => {
            let mut argv = strings(&[
                "cursor-agent",
                "-p",
                "--output-format",
                "text",
                "--force",
                "--trust",
                "--sandbox",
                "disabled",
                "--workspace",
                &r,
            ]);
            argv.extend(model_args("--model"));
            argv.push(PROMPT.into());
            Launch { argv, stdin: None }
        }
        "grok" => {
            let file = write_prompt_file(repo).map_err(|e| e.to_string())?;
            let mut argv = strings(&["grok", "--cwd", &r, "--always-approve"]);
            argv.extend(model_args("--model"));
            argv.extend(strings(&[
                "--output-format",
                "plain",
                "--prompt-file",
                &file.display().to_string(),
            ]));
            Launch { argv, stdin: None }
        }
        "agy" => {
            let mut argv = strings(&["agy", "--dangerously-skip-permissions", "--add-dir", &r]);
            argv.extend(model_args("--model"));
            argv.extend(strings(&["-p", PROMPT]));
            Launch { argv, stdin: None }
        }
        "claude-code" => {
            let mut argv = strings(&[
                "claude",
                "-p",
                "--dangerously-skip-permissions",
                "--output-format",
                "stream-json",
                "--verbose",
            ]);
            argv.extend(model_args("--model"));
            argv.push(PROMPT.into());
            Launch { argv, stdin: None }
        }
        other => return Err(format!("no launcher for provider \"{other}\"")),
    })
}

/// `parseTs`: unix seconds from a number, a numeric string or an RFC 3339 time.
fn parse_ts(value: &Value) -> Option<f64> {
    let secs = |v: f64| if v > 1e12 { v / 1000.0 } else { v };
    match value {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()).map(secs),
        Value::String(text) => {
            let text = text.trim();
            if let Ok(v) = text.parse::<f64>() {
                return v.is_finite().then(|| secs(v));
            }
            let at = chrono::DateTime::parse_from_rfc3339(text).ok()?;
            Some(at.timestamp_millis() as f64 / 1000.0)
        }
        _ => None,
    }
}

/// `captureClaudeStreamUsage`: public quota telemetry from Claude's own stream, never its
/// credentials. Returns whether a complete snapshot was written.
pub fn capture_claude_stream_usage(ctx: &Ctx, account: &Value, stdout: &str) -> bool {
    if account["kind"] != "claude" {
        return false;
    }
    let mut windows = Map::new();
    // `unifiedWindows` is the server's full window list; a bare `rateLimitType` event names one.
    let mut unified_list = false;
    for line in stdout.split('\n') {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if event["type"] != "rate_limit_event" || !event["rate_limit_info"].is_object() {
            continue;
        }
        let info = &event["rate_limit_info"];
        if info["unifiedWindows"]["seven_day"].is_object() {
            unified_list = true;
        }
        let unified = &info["unifiedWindows"];
        for name in ["seven_day", "five_hour"] {
            let window = match &unified[name] {
                w if w.is_object() => w,
                _ if info["rateLimitType"] == name => info,
                _ => continue,
            };
            let Some(used) = window["utilization"]
                .as_f64()
                .filter(|u| u.is_finite() && (0.0..=1.0).contains(u))
            else {
                continue;
            };
            let resets = parse_ts(&window["resetsAt"]).map_or(Value::Null, |r| json!(r));
            windows.insert(
                name.into(),
                json!({"used_percentage": (used * 10_000.0).round() / 100.0, "resets_at": resets}),
            );
        }
    }
    // Do not replace a complete account snapshot with incomplete telemetry. Since Claude Code
    // 2.1.332 the unified list carries no five_hour window, so a unified list with seven_day is
    // complete; a lone single-window event is not.
    if !windows.contains_key("seven_day") || (!unified_list && !windows.contains_key("five_hour")) {
        return false;
    }
    windows.insert("captured_at".into(), pacer_jobs::store::num(ctx.now));
    windows.insert("source".into(), json!("session-log"));
    let file = pacer_status::folders::claude_cache_file(ctx, Some(account));
    pacer_foundation::fsutil::write_json_atomic(&file, &Value::Object(windows)).is_ok()
}

/// The text of a failed exit: stderr, else stdout, else the code.
fn exit_text(code: i32, stdout: &str, stderr: &str) -> String {
    [stderr.trim(), stdout.trim()]
        .into_iter()
        .find(|t| !t.is_empty())
        .map_or_else(|| format!("test task exited {code}"), str::to_owned)
}

/// Runs the test task. `Err` is the failure text, not yet redacted.
///
/// # Errors
/// Whatever stops the agent from writing `hello.txt` containing exactly `ok`.
pub async fn run(
    ctx: &Ctx,
    runner: &Value,
    account: &Value,
    timeout: Duration,
) -> Result<(), String> {
    if runner["agent"] == "claude-code" {
        // Like the TypeScript `runnerEnv`: a pacer-owned Claude folder gets its managed status
        // line before the task runs, so the account can report usage.
        let _ = pacer_account_ops::ensure_managed_claude_status_line(ctx, account);
    }
    let repo = Repo(scratch_repo(ctx).map_err(|_| "could not create test directory".to_owned())?);
    let env = executor_env(ctx, &account_env(ctx, account)?);
    let json_env = |env: &HashMap<String, String>| -> Map<String, Value> {
        env.iter().map(|(k, v)| (k.clone(), json!(v))).collect()
    };
    let git_env = json_env(&executor_env(ctx, &HashMap::new()));
    let init = [
        "git".to_owned(),
        "init".into(),
        "-q".into(),
        repo.0.display().to_string(),
    ];
    match run_with_stdin(&init, &git_env, &repo.0, GIT_TIMEOUT, None).await {
        Ran::Exited { code: 0, .. } => {}
        _ => return Err("could not create test git repo".into()),
    }
    let agent = runner["agent"].as_str().unwrap_or("");
    let mut effective = agent;
    let mut path: Option<PathBuf> = None;
    if cursor_cli::is_cursor_family(agent) {
        let (cli_ctx, cli_env, search, name) = (
            ctx.clone(),
            env.clone(),
            env.get("PATH").cloned(),
            agent.to_owned(),
        );
        let identity = tokio::task::spawn_blocking(move || {
            cursor_cli::resolve_build_cli(&cli_ctx, search.as_deref(), &cli_env, &name, true)
        })
        .await
        .map_err(|_| "the CLI identity check failed".to_owned())?;
        if let Some(reason) = identity.reason {
            return Err(reason);
        }
        if identity.kind == Some("grok") {
            effective = "grok";
        }
        path = identity.path;
    }
    let model = runner["model"].as_str();
    let mut launch = launch(effective, model, &repo.0)?;
    if let Some(path) = path {
        launch.argv[0] = path.display().to_string();
    }
    let ran = run_with_stdin(
        &launch.argv,
        &json_env(&env),
        &repo.0,
        timeout,
        launch.stdin.as_deref(),
    )
    .await;
    match ran {
        Ran::Failed => return Err("could not start the test task".into()),
        Ran::TimedOut => return Err("test task timed out".into()),
        Ran::Exited {
            code,
            stdout,
            stderr,
        } => {
            if agent == "claude-code" {
                capture_claude_stream_usage(ctx, account, &stdout);
            }
            if code != 0 {
                return Err(exit_text(code, &stdout, &stderr));
            }
        }
    }
    let file = repo.0.join("hello.txt");
    let valid = std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file())
        && std::fs::read(&file).is_ok_and(|b| b == b"ok");
    if valid {
        Ok(())
    } else {
        Err("test task did not create hello.txt containing exactly: ok".into())
    }
}
