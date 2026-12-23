//! `account.models` and `account.test` (`src/core/endpoints.ts`,
//! `src/endpoints/test-task.ts`): discovery over HTTP and the throw-away test
//! task through `opencode`. The key is read at the moment of use, handed to the
//! HTTP bearer header or the child's environment and nowhere else; every text
//! that leaves here is redacted against it first.
use crate::{params, strategy_loads};
use pacer_config::strategy::load_strategy;
use pacer_endpoints::{
    EndpointState, KeyStore, Secret, StateKind, config_path, discover_models, iso_ms, key_env_name,
    plugin::{EndpointPlugin, TestInput, standing_in},
    read_endpoint_state, redact_endpoint_error, redact_endpoint_message, sync_config,
    write_endpoint_state,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_models::CoreProcess;
use serde_json::{Map, Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::AsyncReadExt;

const ENDPOINT_REQUIRED: &str = "a configured endpoint account is required";
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// `opencode run` for an endpoint test task.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(120);
const OUTPUT_CAP: usize = 1 << 20;
/// OpenCode reads no configuration from the working folder or its parents. An installed endpoint plugin
/// could put one there while the agent holds the key.
const NO_PROJECT_CONFIG: &str = "OPENCODE_DISABLE_PROJECT_CONFIG";
const PROMPT: &str = "Create a file named hello.txt containing exactly: ok";

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

fn account_of(ctx: &Ctx, name: &str) -> Result<Value, CoreError> {
    if !strategy_loads(ctx) {
        // The legacy schema is refused as `config get|set` refuse it (R7a).
        if let Err(error @ pacer_config::strategy::StrategyError::Legacy(_)) =
            load_strategy(&ctx.pacer_home)
        {
            return Err(error.into());
        }
        return Err(invalid("the strategy could not be read"));
    }
    let strategy = load_strategy(&ctx.pacer_home).map_err(|e| invalid(e.to_string()))?;
    strategy["accounts"]
        .get(name)
        .filter(|a| a["kind"] == "endpoint")
        .cloned()
        .ok_or_else(|| invalid(ENDPOINT_REQUIRED))
}

/// The plugin that answers for endpoint accounts: `None` is the compiled-in code while
/// `pacer-endpoints` is on, otherwise the installed plugin standing in for it, or TypeScript's refusal
/// when no enabled plugin serves endpoints.
pub fn endpoint_plugin(ctx: &Ctx) -> Result<Option<EndpointPlugin>, CoreError> {
    match pacer_plugin_ops::bundled::require(
        ctx,
        "pacer-endpoints",
        pacer_plugin_ops::bundled::NO_ENDPOINTS,
    ) {
        Ok(()) => Ok(None),
        Err(off) => standing_in(ctx, off).map(Some),
    }
}

/// `discoverEndpointModels`: the discovery reply. Blocking: call from `spawn_blocking`.
pub fn discover(
    ctx: &Ctx,
    base_url: &str,
    key: Option<Secret>,
    timeout: Option<Duration>,
) -> Result<Value, CoreError> {
    match endpoint_plugin(ctx)? {
        Some(plugin) => plugin.discover(ctx, base_url, key, timeout),
        None => Ok(discover_models(
            base_url,
            key.as_ref(),
            timeout.unwrap_or(pacer_endpoints::DEFAULT_TIMEOUT),
        )
        .to_json()),
    }
}

/// Read a key off the async workers (the Keychain tool and file reads block).
async fn read_key(ctx: &Ctx, name: &str, source: &str) -> Result<Option<Secret>, CoreError> {
    let (ctx, name, source) = (ctx.clone(), name.to_owned(), source.to_owned());
    tokio::task::spawn_blocking(move || KeyStore::from_ctx(&ctx).read(&name, &source))
        .await
        .map_err(|_| invalid("endpoint key read failed"))?
        .map_err(|e| invalid(e.to_string()))
}

struct ModelsInput {
    name: Option<String>,
    base_url: Option<String>,
    key: Option<String>,
}

fn models_input(raw: &Value) -> Result<ModelsInput, CoreError> {
    let bad = |field: &str| invalid(format!("params.{field}: invalid input"));
    let map = params::object(raw).ok_or_else(|| bad("params"))?;
    let name = match map.get("name") {
        None => None,
        Some(v) => Some(params::id(v).ok_or_else(|| bad("name"))?.to_owned()),
    };
    let base_url = match map.get("base_url") {
        None => None,
        Some(v) => Some(
            params::base_url(v)
                .ok_or_else(|| bad("base_url"))?
                .to_owned(),
        ),
    };
    let key = match map.get("key") {
        None => None,
        Some(Value::String(k)) if !k.is_empty() => Some(k.clone()),
        Some(Value::String(_)) => None,
        Some(_) => return Err(bad("key")),
    };
    Ok(ModelsInput {
        name,
        base_url,
        key,
    })
}

/// `listModels`: the reply is a discovery result, success or failure alike.
pub(crate) async fn models(ctx: &Ctx, raw: &Value) -> Result<Value, CoreError> {
    let input = models_input(raw)?;
    let supplied = input.key.clone();
    let result = list_models(ctx, input).await;
    // A supplied key never comes back in an error text.
    result.map_err(|e| {
        // The legacy-strategy refusal keeps its migration hint (R7a).
        if e.hint.as_deref() == Some(pacer_config::strategy::LEGACY_HINT) {
            return e;
        }
        let secrets: Vec<Secret> = supplied.iter().map(Secret::new).collect();
        CoreError::new(e.code, redact_endpoint_message(&e.message, &secrets))
    })
}

async fn list_models(ctx: &Ctx, input: ModelsInput) -> Result<Value, CoreError> {
    let connection = match &input.name {
        None => None,
        Some(name) => Some((name.clone(), account_of(ctx, name)?["connection"].clone())),
    };
    let connection = connection.filter(|(_, c)| c.is_object());
    let configured = connection
        .as_ref()
        .and_then(|(_, c)| c["base_url"].as_str());
    let base_url = input
        .base_url
        .as_deref()
        .or(configured)
        .filter(|u| !u.is_empty())
        .ok_or_else(|| invalid("endpoint base URL is required"))?
        .to_owned();
    let key: Option<Secret> = match (&input.key, &connection) {
        (Some(key), _) => Some(Secret::new(key.clone())),
        (None, Some((name, c))) => read_key(ctx, name, c["key"].as_str().unwrap_or("none")).await?,
        (None, None) => None,
    };
    if input.key.is_none()
        && connection.as_ref().is_some_and(|(_, c)| c["key"] != "none")
        && key.as_ref().is_none_or(Secret::is_empty)
    {
        return Err(invalid(
            "Key missing: configure the endpoint key before discovery",
        ));
    }
    let ctx = ctx.clone();
    tokio::task::spawn_blocking(move || discover(&ctx, &base_url, key, None))
        .await
        .map_err(|_| CoreError::new(Code::Internal, "model discovery failed"))?
}

/// What a bounded child produced.
pub enum Ran {
    Exited {
        code: i32,
        stdout: String,
        stderr: String,
    },
    TimedOut,
    Failed,
}

/// Kills the child's process group unless disarmed: a dropped (cancelled)
/// request must not leave `opencode` running.
struct Group(Option<u32>);

impl Group {
    fn kill(&self) {
        if let Some(pid) = self
            .0
            .and_then(|p| rustix::process::Pid::from_raw(p as i32))
        {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Removes the disposable repository however the task ends.
struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn drain<R: AsyncReadExt + Unpin>(reader: Option<R>) -> String {
    let mut bytes = Vec::new();
    if let Some(reader) = reader {
        let _ = reader.take(OUTPUT_CAP as u64).read_to_end(&mut bytes).await;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Run `argv` in `cwd` with exactly `env`, in its own process group, bounded in time and output.
async fn run(argv: &[String], env: &Map<String, Value>, cwd: &Path, timeout: Duration) -> Ran {
    run_with_stdin(argv, env, cwd, timeout, None).await
}

/// [`run`] with an optional prompt written to the child's stdin, which is then closed. Shared with
/// the runner check's test task so one bounded child runner owns the process-group kill.
pub async fn run_with_stdin(
    argv: &[String],
    env: &Map<String, Value>,
    cwd: &Path,
    timeout: Duration,
    stdin: Option<&str>,
) -> Ran {
    use std::os::unix::process::CommandExt as _;
    let Some((program, args)) = argv.split_first() else {
        return Ran::Failed;
    };
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().filter_map(|(k, v)| Some((k, v.as_str()?))))
        .current_dir(cwd)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    let Ok(mut child) = command.spawn() else {
        return Ran::Failed;
    };
    let mut group = Group(child.id());
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        use tokio::io::AsyncWriteExt as _;
        // A child that exits without reading closes the pipe: that is its answer, not ours.
        let _ = pipe.write_all(text.as_bytes()).await;
    }
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let work = async {
        let (out, err) = tokio::join!(drain(stdout), drain(stderr));
        let status = child.wait().await.ok()?;
        Some((status.code().unwrap_or(-1), out, err))
    };
    match tokio::time::timeout(timeout, work).await {
        Ok(Some((code, stdout, stderr))) => {
            // Finished: background grandchildren of the agent must not outlive it.
            group.kill();
            group.0 = None;
            Ran::Exited {
                code,
                stdout,
                stderr,
            }
        }
        Ok(None) => Ran::Failed,
        Err(_) => {
            drop(group);
            Ran::TimedOut
        }
    }
}

fn state(kind: StateKind, detail: Option<String>, checked_at: Option<String>) -> EndpointState {
    EndpointState {
        state: kind,
        detail,
        checked_at,
    }
}

/// `testManagedEndpoint`'s plain environment: only what `opencode` needs.
fn plain_env(ctx: &Ctx) -> Map<String, Value> {
    let mut env = Map::new();
    env.insert("HOME".into(), json!(ctx.home.display().to_string()));
    env.insert(
        "PATH".into(),
        json!(ctx.env.get("PATH").map_or("/usr/bin:/bin", String::as_str)),
    );
    env.insert("PACER_ROLE".into(), json!("executor"));
    for name in [
        "LANG",
        "LC_ALL",
        "TMPDIR",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "OPENCODE_DISABLE_MODELS_FETCH",
    ] {
        if let Some(v) = ctx.env.get(name) {
            env.insert(name.into(), json!(v));
        }
    }
    env
}

/// What TypeScript redacts besides the key: every `PACER_KEY_*` value the child
/// receives and every service variable named like a credential.
fn env_secrets(ctx: &Ctx, child: &Map<String, Value>) -> Vec<Secret> {
    let credential = |name: &str| {
        let n = name.to_ascii_lowercase();
        ["key", "token", "secret", "password"]
            .iter()
            .any(|w| n.contains(w))
    };
    let keys = child
        .iter()
        .filter(|(k, _)| k.starts_with("PACER_KEY_"))
        .filter_map(|(_, v)| v.as_str());
    let service = ctx
        .env
        .iter()
        .filter(|(k, _)| credential(k))
        .map(|(_, v)| v.as_str());
    keys.chain(service)
        .filter(|v| !v.is_empty())
        .map(Secret::new)
        .collect()
}

/// `{...inline, default_agent: "build", model?}` as the agent's inline config.
fn inline_config(ctx: &Ctx, model: &str) -> Result<String, String> {
    const BAD: &str = "Invalid OPENCODE_CONFIG_CONTENT: expected a JSON object";
    let source = ctx
        .env
        .get("OPENCODE_CONFIG_CONTENT")
        .map_or("{}", String::as_str);
    let Ok(Value::Object(mut config)) = serde_json::from_str::<Value>(source) else {
        return Err(BAD.into());
    };
    config.insert("default_agent".into(), json!("build"));
    if !model.is_empty() {
        config.insert("model".into(), json!(model));
    }
    Ok(Value::Object(config).to_string())
}

fn disposable_repo(ctx: &Ctx) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let root = ctx.pacer_home.join("endpoints");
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

/// The fixed test command.
fn test_argv(model: &str) -> Vec<String> {
    [
        "opencode",
        "run",
        "--standalone",
        "--agent",
        "build",
        "-m",
        model,
        "--auto",
        "--title",
        "pacer endpoint-test",
        PROMPT,
    ]
    .map(String::from)
    .to_vec()
}

/// `testManagedEndpoint` through the installed plugin. A caller that goes away does not stop it, as in
/// TypeScript; the repository is removed when it ends.
async fn plugin_test(
    ctx: &Ctx,
    plugin: EndpointPlugin,
    accounts: Value,
    name: &str,
    runner_id: String,
    model: String,
) -> Result<EndpointState, CoreError> {
    let failed = |text: &str| {
        let detail = redact_endpoint_error(text, &env_secrets(ctx, &Map::new()));
        state(StateKind::NotWorking, Some(detail), None)
    };
    let inline = match inline_config(ctx, &model) {
        Ok(inline) => inline,
        Err(text) => return Ok(failed(&text)),
    };
    let Ok(repo) = disposable_repo(ctx).map(Repo) else {
        return Ok(failed("could not create test directory"));
    };
    let mut env: std::collections::BTreeMap<String, String> = plain_env(ctx)
        .into_iter()
        .filter_map(|(k, v)| Some((k, v.as_str()?.to_owned())))
        .collect();
    env.insert(NO_PROJECT_CONFIG.into(), "1".into());
    let secrets = env_secrets(ctx, &Map::new());
    let (ctx, name) = (ctx.clone(), name.to_owned());
    tokio::task::spawn_blocking(move || {
        let input = TestInput {
            accounts: &accounts,
            name: &name,
            runner_id: &runner_id,
            model: &model,
            repository: repo.0.clone(),
            env,
            argv: test_argv(&model),
            inline,
            checked_at: iso_ms(ctx.now),
            secrets,
        };
        let found = plugin.test(&ctx, &KeyStore::from_ctx(&ctx), input);
        if let Some(why) = found.notice {
            let _ = pacer_store::append_activity(
                &ctx,
                json!({"kind": "config", "level": "warn", "text": format!(
                    "The OpenCode endpoint configuration was changed while account {name} was tested: {why}. The test used its own copy and is not affected."
                )}),
            );
        }
        found.state
    })
    .await
    .map_err(|_| CoreError::new(Code::Internal, "endpoint test failed"))
}

/// The task body. `Err` is the failure text (not yet redacted).
async fn run_task(
    ctx: &Ctx,
    env: Map<String, Value>,
    model: &str,
    timeout: Duration,
) -> Result<(), String> {
    let repo =
        Repo(disposable_repo(ctx).map_err(|_| "could not create test directory".to_owned())?);
    let git_env = plain_env(ctx);
    let init = [
        "git".to_owned(),
        "init".into(),
        "-q".into(),
        repo.0.display().to_string(),
    ];
    match run(&init, &git_env, &repo.0, GIT_TIMEOUT).await {
        Ran::Exited { code: 0, .. } => {}
        _ => return Err("could not create test git repo".into()),
    }
    match run(&test_argv(model), &env, &repo.0, timeout).await {
        Ran::TimedOut => return Err("test task timed out".into()),
        Ran::Failed => return Err("could not start the test task".into()),
        Ran::Exited {
            code,
            stdout,
            stderr,
        } if code != 0 => {
            let text = [stderr.trim(), stdout.trim()]
                .into_iter()
                .find(|t| !t.is_empty())
                .map_or_else(|| format!("test task exited {code}"), str::to_owned);
            return Err(text);
        }
        Ran::Exited { .. } => {}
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

/// `testEndpoint`: run the test task for an endpoint account and save its state.
pub async fn test_endpoint(ctx: &Ctx, name: &str) -> Result<Value, CoreError> {
    test_endpoint_with(ctx, name, TEST_TIMEOUT).await
}

/// [`test_endpoint`] with a chosen deadline for the `opencode run` step.
pub async fn test_endpoint_with(
    ctx: &Ctx,
    name: &str,
    timeout: Duration,
) -> Result<Value, CoreError> {
    test_endpoint_for(ctx, name, None, timeout).await
}

/// The test task of one OpenCode runner of the account (`runner.check`'s test step): its model,
/// its endpoint state. `None` takes the account's first OpenCode runner, as `account.test` does.
pub async fn test_endpoint_for(
    ctx: &Ctx,
    name: &str,
    runner_id: Option<&str>,
    timeout: Duration,
) -> Result<Value, CoreError> {
    let account = account_of(ctx, name)?;
    let strategy = load_strategy(&ctx.pacer_home).map_err(|e| invalid(e.to_string()))?;
    let connection = account["connection"].is_object();
    if !connection && account["source"] != "opencode" {
        return Err(invalid("a configured endpoint connection is required"));
    }
    // `writeEndpointConfig` renders through the endpoint plugin, which throws while none is on. A
    // runner check launches the agent itself (`runnerEnv`), so it takes the plugin's launch settings.
    let (blocking_ctx, accounts) = (ctx.clone(), strategy["accounts"].clone());
    let launch = (connection && runner_id.is_some()).then(|| name.to_owned());
    let (plugin, config) = tokio::task::spawn_blocking(move || {
        let ctx = &blocking_ctx;
        let plugin = endpoint_plugin(ctx)?;
        let config = match (&plugin, launch) {
            (None, _) => {
                sync_config(ctx).map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
                config_path(ctx)
            }
            (Some(plugin), Some(name)) => plugin.launch_config(ctx, &accounts, &name)?,
            (Some(plugin), None) => {
                plugin.sync(ctx, &accounts)?;
                config_path(ctx)
            }
        };
        Ok::<_, CoreError>((plugin, config))
    })
    .await
    .map_err(|_| CoreError::new(Code::Internal, "endpoint config write failed"))??;
    let process = process_for(ctx);
    if !connection && let Some(provider) = account["provider"].as_str() {
        let signed = pacer_models::signed_in_providers(&process).await;
        let configured = pacer_models::config_providers(
            &ctx.home,
            ctx.env.get("XDG_CONFIG_HOME").map(String::as_str),
        )
        .iter()
        .any(|(id, _)| id == provider);
        if let Some(signed) = signed
            && !configured
            && !signed.iter().any(|(id, _)| id == provider)
        {
            let missing = state(
                StateKind::KeyMissing,
                Some(format!("Run opencode auth login --standalone {provider}")),
                None,
            );
            return save(ctx, name, &missing);
        }
    }
    let runner = strategy["runners"]
        .as_object()
        .into_iter()
        .flat_map(|r| r.values())
        .find(|r| {
            r["account"] == name
                && r["agent"] == "opencode"
                && runner_id.is_none_or(|id| r["id"] == id)
        })
        .cloned()
        .ok_or_else(|| invalid("endpoint runner not configured"))?;
    // Unreachable defensive code: strategy validation rejects remote OpenCode
    // runners (`opencode#ep@host`), and TS has the same guard.
    if runner.get("host").is_some_and(|h| !h.is_null()) {
        let unsupported = state(
            StateKind::NotWorking,
            Some("remote runner test tasks are not supported yet".into()),
            None,
        );
        return save(ctx, name, &unsupported);
    }
    let model = runner["model"].as_str().unwrap_or("").to_owned();
    let installed = connection && plugin.is_some();
    if let (Some(plugin), true, None) = (plugin, connection, runner_id) {
        let id = runner["id"].as_str().unwrap_or_default().to_owned();
        let accounts = strategy["accounts"].clone();
        let result = plugin_test(ctx, plugin, accounts, name, id, model).await?;
        // Nothing was learned, so a stored failure stands: routing would use the executor again.
        let learned = result.state != StateKind::NotTested;
        let failed = || {
            read_endpoint_state(ctx, name).is_ok_and(|saved| saved.state == StateKind::NotWorking)
        };
        if !learned && failed() {
            return shown(&result);
        }
        return save(ctx, name, &result);
    }
    let mut secrets: Vec<Secret> = Vec::new();
    let outcome = async {
        let mut env: Map<String, Value> = if connection {
            plain_env(ctx)
        } else {
            // `executorEnv`: an executor session, never the planner's or the
            // service's account folders.
            let mut base: pacer_exec::login_env::Env = process
                .env
                .iter()
                .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v.to_str()?.to_owned())))
                .collect();
            pacer_exec::env::strip_inherited(&mut base, &[]);
            let mut env: Map<String, Value> =
                base.into_iter().map(|(k, v)| (k, json!(v))).collect();
            env.insert("PACER_ROLE".into(), json!("executor"));
            env
        };
        secrets.extend(env_secrets(ctx, &env));
        let inline = inline_config(ctx, &model)?;
        secrets.push(Secret::new(inline.clone()));
        env.insert("OPENCODE_CONFIG_CONTENT".into(), json!(inline));
        if connection {
            env.insert(
                "OPENCODE_CONFIG".into(),
                json!(config.display().to_string()),
            );
            if installed {
                env.insert(NO_PROJECT_CONFIG.into(), json!("1"));
            }
            let source = account["connection"]["key"].as_str().unwrap_or("none");
            if source != "none" {
                let key = read_key(ctx, name, source)
                    .await
                    .map_err(|e| e.message)?
                    .filter(|k| !k.is_empty())
                    .ok_or_else(|| format!("key missing for endpoint {name}"))?;
                env.insert(key_env_name(name), json!(key.expose()));
                secrets.push(key);
            }
        }
        run_task(ctx, env, &model, timeout).await
    }
    .await;
    let result = match outcome {
        Ok(()) => state(StateKind::Ready, None, Some(iso_ms(ctx.now))),
        Err(text) => state(
            StateKind::NotWorking,
            Some(redact_endpoint_error(
                &format!("test task failed: {text}"),
                &secrets,
            )),
            None,
        ),
    };
    save(ctx, name, &result)
}

fn save(ctx: &Ctx, name: &str, state: &EndpointState) -> Result<Value, CoreError> {
    write_endpoint_state(ctx, name, state)
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    shown(state)
}

fn shown(state: &EndpointState) -> Result<Value, CoreError> {
    serde_json::to_value(state).map_err(|_| CoreError::new(Code::Internal, "endpoint state failed"))
}

/// The environment `opencode` CLI calls get: the service environment minus
/// everything an agent must never see.
pub fn process_for(ctx: &Ctx) -> CoreProcess {
    let env: std::collections::BTreeMap<String, String> = ctx
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    CoreProcess::new(pacer_exec::env::denylisted(&env), ctx.home.clone())
}
