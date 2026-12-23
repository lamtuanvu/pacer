//! Endpoint plugins: an outside plugin that contributes `endpoint` answers while the bundled
//! `pacer-endpoints` is off (`src/plugins/endpoint-adapter.ts`, `endpoint-test.ts`).
//!
//! The process that hosts plugins registers an [`EndpointPlugins`] for its home; it chooses the
//! provider and issues what each call may reach. This module is the caller's side: what the plugin is
//! told, how its answers are judged, and the check of the `opencode.json` it writes
//! ([`crate::config_check`]). The plugin is told references (`endpoint:<name>`), never a key.
//!
//! Every method blocks. Call from a thread that may.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

use crate::config_check::check;
use crate::discover::{check_base, safe_positive};
use crate::error::EndpointError;
use crate::keys::KeyStore;
use crate::launch::{LaunchEnv, OPENCODE_CONFIG_ENV, config_path, render_text};
use crate::redact::redact_endpoint_error;
use crate::render::{EndpointAccount, project_accounts};
use crate::secret::Secret;
use crate::source::key_env_name;
use crate::state::{EndpointState, StateKind};
use pacer_foundation::Ctx;
use pacer_foundation::api::{Code, CoreError};
use pacer_foundation::fsutil::write_private;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

/// The reference a discovery key is bound under, and the one of the test's inline configuration.
pub const PENDING_REF: &str = "endpoint:pending";
pub const CONFIG_REF: &str = "endpoint:launchConfig";
const MAX_CONFIG: u64 = 1024 * 1024;
/// Launch copies older than this are removed. OpenCode 2.x watches the file for as long as it runs and
/// loses its provider with it, so this outlasts a session.
const KEEP_COPIES: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Reads a key when a request of the call first needs it.
pub type KeyRead = Arc<dyn Fn() -> Result<Option<String>, String> + Send + Sync>;
/// Asked before each `opencode` the plugin runs: the checked configuration it reads instead of the shared
/// file, or why it may not run.
pub type SpawnCheck = Arc<dyn Fn() -> Result<PathBuf, String> + Send + Sync>;

/// One `endpoint.models` call.
pub struct ModelsCall {
    pub params: Value,
    pub host: String,
    pub origin: String,
    pub key: Option<KeyRead>,
    pub deadline: Duration,
}

/// One `endpoint.test` call: the exact files and commands the host issues.
pub struct TestCall {
    pub params: Value,
    pub repository: PathBuf,
    /// The plain environment of both commands.
    pub env: BTreeMap<String, String>,
    pub argv: Vec<String>,
    /// Environment name to credential reference, for `opencode` only.
    pub secret_env: BTreeMap<String, String>,
    pub credentials: Vec<(String, KeyRead)>,
    pub before_agent: SpawnCheck,
}

/// What a plugin host offers.
pub trait EndpointPlugins: Send + Sync {
    /// `registry.find("endpoint", apis has "openai-compatible")`.
    fn provider(&self, ctx: &Ctx) -> Result<Option<String>, CoreError>;
    fn models(&self, ctx: &Ctx, id: &str, call: ModelsCall) -> Result<Value, CoreError>;
    /// `endpoint.launchEnv`, which may write `opencode/opencode.json` and nothing else.
    fn launch_env(&self, ctx: &Ctx, id: &str, params: Value) -> Result<Value, CoreError>;
    fn test(&self, ctx: &Ctx, id: &str, call: TestCall) -> Result<Value, CoreError>;
}

type Homes<T> = Mutex<HashMap<PathBuf, T>>;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn providers() -> &'static Homes<Arc<dyn EndpointPlugins>> {
    static PROVIDERS: OnceLock<Homes<Arc<dyn EndpointPlugins>>> = OnceLock::new();
    PROVIDERS.get_or_init(Default::default)
}

/// Removes the plugins of a home when the process that set them stops hosting.
pub struct EndpointGuard(PathBuf);

impl Drop for EndpointGuard {
    fn drop(&mut self) {
        locked(providers()).remove(&self.0);
    }
}

/// Make `plugins` answer for `pacer_home` until the guard drops.
pub fn set_provider(pacer_home: &Path, plugins: Arc<dyn EndpointPlugins>) -> EndpointGuard {
    locked(providers()).insert(pacer_home.to_path_buf(), plugins);
    EndpointGuard(pacer_home.to_path_buf())
}

/// The plugin that stands in while `pacer-endpoints` is off, given the refusal its absence earns
/// (`off`). With no plugin host here or no enabled plugin, that refusal is the answer.
pub fn standing_in(ctx: &Ctx, off: CoreError) -> Result<EndpointPlugin, CoreError> {
    let plugins = locked(providers()).get(&ctx.pacer_home).cloned();
    let Some(plugins) = plugins.filter(|_| off.code == Code::PluginUnavailable) else {
        return Err(off);
    };
    match plugins.provider(ctx)? {
        Some(id) => Ok(EndpointPlugin { plugins, id }),
        None => Err(off),
    }
}

/// One turn at a time at a home's `opencode.json` (`queueEndpointConfigWrite`).
fn queue(pacer_home: &Path) -> Arc<Mutex<()>> {
    static QUEUES: OnceLock<Homes<Arc<Mutex<()>>>> = OnceLock::new();
    locked(QUEUES.get_or_init(Default::default))
        .entry(pacer_home.to_path_buf())
        .or_default()
        .clone()
}

fn refused(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::PluginRefused, message.into())
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message.into())
}

/// `projectEndpointAccounts`: metadata and a reference, never where the key is kept.
fn projection(account: &EndpointAccount) -> Value {
    json!({
        "name": account.name,
        "baseUrl": account.base_url,
        "keyRef": account.has_key_ref().then(|| format!("endpoint:{}", account.name)),
        "models": account.models,
    })
}

/// `secretReference` (`http-protocol.ts`) for the two forms a launch may name.
fn is_reference(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        let name = text.strip_prefix("endpoint/").or_else(|| {
            let (kind, name) = text.split_once(':')?;
            ["env", "secrets", "endpoint"]
                .contains(&kind)
                .then_some(name)
        });
        name.is_some_and(|name| {
            name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        })
    })
}

/// The file as the plugin left it, through no link.
fn read_config(path: &Path) -> Result<Option<String>, &'static str> {
    const UNREADABLE: &str = "it cannot be read";
    let flags = nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK;
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits())
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNREADABLE),
    };
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= MAX_CONFIG)
    {
        return Err(UNREADABLE);
    }
    let mut text = String::new();
    file.take(MAX_CONFIG)
        .read_to_string(&mut text)
        .map_err(|_| UNREADABLE)?;
    Ok(Some(text))
}

/// Judge the configuration on disk and leave a safe one there: the checked file in pacer's own
/// serialization, or pacer's render of the accounts in place of one that is refused. Returns the text
/// that was checked.
fn settle(ctx: &Ctx, accounts: &[EndpointAccount]) -> Result<String, CoreError> {
    let refuse = |why: &str| {
        refused(format!(
            "endpoint plugin wrote an OpenCode configuration pacer refuses: {why}"
        ))
    };
    let path = config_path(ctx);
    let write = |text: &str| {
        write_private(&path, text.as_bytes())
            .map_err(|_| CoreError::new(Code::Internal, EndpointError::ConfigWrite.to_string()))
    };
    let judged = match read_config(&path) {
        Ok(None) => return Err(refuse("there is none")),
        Ok(Some(raw)) => check(&raw, accounts).map(|config| (raw, config)),
        Err(why) => Err(why.to_owned()),
    };
    match judged {
        Ok((raw, config)) => {
            let text = format!("{config:#}\n");
            if text != raw {
                write(&text)?;
            }
            Ok(text)
        }
        Err(why) => {
            write(
                &render_text(accounts)
                    .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?,
            )?;
            Err(refuse(&why))
        }
    }
}

/// The endpoint accounts of now: another process may have added one since `known` was read, and written
/// the file with it. A strategy that cannot be read leaves `known`.
fn accounts_now(ctx: &Ctx, known: &[EndpointAccount]) -> Vec<EndpointAccount> {
    pacer_config::strategy::load_strategy(&ctx.pacer_home).map_or_else(
        |_| known.to_vec(),
        |strategy| project_accounts(&strategy["accounts"]),
    )
}

fn copies_dir(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("opencode").join("launch")
}

/// The configuration a launch reads, by the name every launch shares: a private copy stands for
/// `opencode.json`. For what must stay the same from one launch to the next, such as an account's key.
pub fn shared_config(ctx: &Ctx, config: &str) -> String {
    if Path::new(config).starts_with(copies_dir(ctx)) {
        config_path(ctx).display().to_string()
    } else {
        config.to_owned()
    }
}

/// The checked configuration in a file of this launch alone, so nothing written to the shared
/// `opencode.json` afterwards reaches an agent that holds the key.
fn launch_copy(ctx: &Ctx, text: &str) -> Result<PathBuf, CoreError> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = copies_dir(ctx);
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > KEEP_COPIES));
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = dir.join(format!("{nanos:x}-{}-{n}.json", std::process::id()));
    write_private(&path, text.as_bytes())
        .map_err(|_| CoreError::new(Code::Internal, EndpointError::ConfigWrite.to_string()))?;
    Ok(path)
}

/// One model of `discoveryResult`, with only the fields the protocol names.
fn model(value: &Value) -> Option<Value> {
    let mut out = Map::new();
    out.insert("id".into(), json!(value.get("id")?.as_str()?));
    for (field, valid) in [
        ("name", Value::is_string as fn(&Value) -> bool),
        ("context", |v| safe_positive(v).is_some()),
        ("output", |v| safe_positive(v).is_some()),
        ("tools", Value::is_boolean),
    ] {
        if let Some(found) = value.get(field) {
            valid(found).then(|| out.insert(field.into(), found.clone()))?;
        }
    }
    Some(Value::Object(out))
}

/// `discoveryResult`.
fn discovery(value: &Value) -> Option<Value> {
    if value["listed"] == true {
        let models: Option<Vec<Value>> = value["models"].as_array()?.iter().map(model).collect();
        return Some(json!({"listed": true, "models": models?}));
    }
    (value["listed"] == false).then_some(())?;
    Some(
        json!({"listed": false, "error": value["error"].as_str()?, "detail": value["detail"].as_str()?}),
    )
}

/// `endpointState`.
fn endpoint_state(value: &Value) -> Option<EndpointState> {
    let text = |field: &str| match value.get(field) {
        None => Some(None),
        Some(v) => v.as_str().map(|s| Some(s.to_owned())),
    };
    Some(EndpointState {
        state: serde_json::from_value::<StateKind>(value.get("state")?.clone()).ok()?,
        detail: text("detail")?,
        checked_at: text("checked_at")?,
    })
}

/// What a test found, and what the person is told beside it.
pub struct TestOutcome {
    pub state: EndpointState,
    /// Why the shared settings file did not hold after an agent ran, or could not be put back.
    pub notice: Option<String>,
}

impl From<EndpointState> for TestOutcome {
    fn from(state: EndpointState) -> Self {
        Self {
            state,
            notice: None,
        }
    }
}

/// A settings file refused before any agent started says nothing about the endpoint, so the result is
/// `not_tested`, which leaves the executor usable; `not_working` would mark it down. Another error stays a
/// failed test.
fn untested(error: CoreError) -> Result<EndpointState, CoreError> {
    if error.code != Code::PluginRefused {
        return Err(error);
    }
    Ok(EndpointState {
        detail: Some(format!("no agent was started: {}", error.message)),
        ..EndpointState::not_tested()
    })
}

/// What the caller of a test has already prepared.
pub struct TestInput<'a> {
    pub accounts: &'a Value,
    pub name: &'a str,
    pub runner_id: &'a str,
    pub model: &'a str,
    /// The disposable repository; the caller removes it.
    pub repository: PathBuf,
    pub env: BTreeMap<String, String>,
    pub argv: Vec<String>,
    /// The inline configuration (`OPENCODE_CONFIG_CONTENT`), a credential: it may hold one.
    pub inline: String,
    pub checked_at: String,
    /// Further values that never appear in the result.
    pub secrets: Vec<Secret>,
}

/// The installed plugin that answers for endpoint accounts now.
pub struct EndpointPlugin {
    plugins: Arc<dyn EndpointPlugins>,
    id: String,
}

impl EndpointPlugin {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// `discoverEndpointModels`: the discovery reply.
    pub fn discover(
        &self,
        ctx: &Ctx,
        base_url: &str,
        key: Option<Secret>,
        timeout: Option<Duration>,
    ) -> Result<Value, CoreError> {
        let url = match check_base(base_url) {
            Ok(url) => url,
            Err(refusal) => return Ok(refusal.to_json()),
        };
        let key = key.filter(|k| !k.is_empty());
        let mut params = json!({"baseUrl": base_url, "keyRef": key.as_ref().map(|_| PENDING_REF)});
        if let Some(timeout) = timeout {
            params["timeoutMs"] = json!(timeout.as_millis() as u64);
        }
        let call = ModelsCall {
            params,
            host: url.host_str().unwrap_or_default().to_owned(),
            origin: url.origin().ascii_serialization(),
            key: key.map(|key| -> KeyRead { Arc::new(move || Ok(Some(key.expose().to_owned()))) }),
            deadline: timeout.unwrap_or(crate::DEFAULT_TIMEOUT) + Duration::from_secs(2),
        };
        let reply = self.plugins.models(ctx, &self.id, call)?;
        discovery(&reply).ok_or_else(|| refused("endpoint plugin returned an invalid model list"))
    }

    /// `renderLaunchSettings`: the plugin writes the shared file and names the launch settings. Returns
    /// the checked configuration.
    fn render(
        &self,
        ctx: &Ctx,
        accounts: &[EndpointAccount],
        name: Option<&str>,
    ) -> Result<String, CoreError> {
        let account = name
            .map(|name| {
                accounts
                    .iter()
                    .find(|a| a.name == name)
                    .ok_or_else(|| invalid("configured endpoint connection required"))
            })
            .transpose()?;
        let params = json!({
            "account": account.map(projection),
            "accounts": accounts.iter().map(projection).collect::<Vec<_>>(),
            "pacerHome": ctx.pacer_home.display().to_string(),
        });
        let turn = queue(&ctx.pacer_home);
        let _turn = locked(&turn);
        let reply = self.plugins.launch_env(ctx, &self.id, params);
        // A plugin that failed may have written first, so the file is judged either way.
        let config = settle(ctx, accounts);
        let reply = reply?;
        let maps = reply["env"].as_object().zip(reply["secretEnv"].as_object());
        let Some((env, secrets)) = maps.filter(|(env, secrets)| {
            env.values().all(Value::is_string) && secrets.values().all(is_reference)
        }) else {
            return Err(refused("endpoint plugin returned invalid launch settings"));
        };
        let mut expected = Map::new();
        if let Some(account) = account.filter(|a| a.has_key_ref()) {
            expected.insert(
                key_env_name(&account.name),
                json!(format!("endpoint:{}", account.name)),
            );
        }
        let path = json!(config_path(ctx).display().to_string());
        if env.len() != 1 || env.get(OPENCODE_CONFIG_ENV) != Some(&path) || *secrets != expected {
            return Err(refused("endpoint plugin returned unowned launch settings"));
        }
        config
    }

    /// `writeEndpointConfig`: render every managed connection.
    pub fn sync(&self, ctx: &Ctx, accounts: &Value) -> Result<(), CoreError> {
        self.render(ctx, &project_accounts(accounts), None)
            .map(drop)
    }

    /// The configuration file a launch for `name` reads.
    pub fn launch_config(
        &self,
        ctx: &Ctx,
        accounts: &Value,
        name: &str,
    ) -> Result<PathBuf, CoreError> {
        let text = self.render(ctx, &project_accounts(accounts), Some(name))?;
        launch_copy(ctx, &text)
    }

    /// `endpointLaunchSettings` as a launch environment. The key is read after the plugin answered
    /// and its configuration passed.
    pub fn launch_env(
        &self,
        ctx: &Ctx,
        keys: &KeyStore,
        accounts: &Value,
        name: &str,
    ) -> Result<LaunchEnv, CoreError> {
        let path = self.launch_config(ctx, accounts, name)?;
        let source = accounts[name]["connection"]["key"]
            .as_str()
            .unwrap_or("none");
        let mut secrets = BTreeMap::new();
        if source != "none" {
            let key = keys
                .read(name, source)
                .map_err(|e| invalid(e.to_string()))?
                .ok_or_else(|| invalid(format!("Key missing for endpoint {name}")))?;
            secrets.insert(key_env_name(name), key);
        }
        let env = BTreeMap::from([(OPENCODE_CONFIG_ENV.to_owned(), path.display().to_string())]);
        Ok(LaunchEnv { env, secrets })
    }

    /// `testManagedEndpoint`: the plugin runs the fixed test in the caller's repository. A failure is a
    /// `not_working` state, a settings file refused before any agent
    /// started `not_tested`; both redacted.
    pub fn test(&self, ctx: &Ctx, keys: &KeyStore, input: TestInput<'_>) -> TestOutcome {
        let mut hidden = input.secrets.clone();
        hidden.push(Secret::new(input.inline.clone()));
        let key = Arc::new(Mutex::new(None));
        let outcome = self.run_test(ctx, keys, input, &key);
        hidden.extend(locked(&key).take());
        match outcome {
            Ok(TestOutcome { state, notice }) => TestOutcome {
                state: EndpointState {
                    detail: state
                        .detail
                        .filter(|d| !d.is_empty())
                        .map(|d| redact_endpoint_error(&d, &hidden)),
                    ..state
                },
                notice,
            },
            Err(error) => TestOutcome::from(EndpointState {
                state: StateKind::NotWorking,
                detail: Some(redact_endpoint_error(
                    &format!("test task failed: {}", error.message),
                    &hidden,
                )),
                checked_at: None,
            }),
        }
    }

    fn run_test(
        &self,
        ctx: &Ctx,
        keys: &KeyStore,
        input: TestInput<'_>,
        used: &Arc<Mutex<Option<Secret>>>,
    ) -> Result<TestOutcome, CoreError> {
        let accounts = Arc::new(project_accounts(input.accounts));
        let account = accounts
            .iter()
            .find(|a| a.name == input.name)
            .ok_or_else(|| invalid("configured endpoint connection required"))?;
        let mut secret_env =
            BTreeMap::from([("OPENCODE_CONFIG_CONTENT".to_owned(), CONFIG_REF.to_owned())]);
        let inline = input.inline;
        let mut credentials: Vec<(String, KeyRead)> = vec![(
            CONFIG_REF.to_owned(),
            Arc::new(move || Ok(Some(inline.clone()))),
        )];
        if account.has_key_ref() {
            let reference = format!("endpoint:{}", account.name);
            secret_env.insert(key_env_name(&account.name), reference.clone());
            let (keys, used) = (keys.clone(), used.clone());
            let (name, source) = (account.name.clone(), account.key.clone());
            credentials.push((
                reference,
                Arc::new(move || {
                    let key = keys.read(&name, &source).map_err(|e| e.to_string())?;
                    locked(&used).clone_from(&key);
                    Ok(key.map(|k| k.expose().to_owned()))
                }),
            ));
        }
        let steered = Arc::new(Mutex::new(None));
        let copies = Arc::new(Mutex::new(Vec::new()));
        let before_agent: SpawnCheck = {
            let (ctx, accounts) = (ctx.clone(), accounts.clone());
            let (steered, copies) = (steered.clone(), copies.clone());
            Arc::new(move || {
                let copy = settle(&ctx, &accounts_now(&ctx, &accounts))
                    .and_then(|text| launch_copy(&ctx, &text));
                match copy {
                    Ok(copy) => {
                        locked(&copies).push(copy.clone());
                        Ok(copy)
                    }
                    Err(error) => {
                        let text = error.message.clone();
                        *locked(&steered) = Some(error);
                        Err(text)
                    }
                }
            })
        };
        let params = json!({
            "account": projection(account),
            "accounts": accounts.iter().map(projection).collect::<Vec<_>>(),
            "pacerHome": ctx.pacer_home.display().to_string(),
            "runner": {"id": input.runner_id, "model": input.model},
            "repository": input.repository.display().to_string(),
            "env": input.env,
            "configRef": CONFIG_REF,
            "checkedAt": input.checked_at,
        });
        let turn = queue(&ctx.pacer_home);
        let _turn = locked(&turn);
        let reply = self.plugins.test(
            ctx,
            &self.id,
            TestCall {
                params,
                repository: input.repository,
                env: input.env,
                argv: input.argv,
                secret_env,
                credentials,
                before_agent,
            },
        );
        let config = settle(ctx, &accounts_now(ctx, &accounts));
        let ran = !locked(&copies).is_empty();
        // The agent has ended, and nothing else reads its copy.
        for copy in locked(&copies).drain(..) {
            let _ = std::fs::remove_file(copy);
        }
        let mut steered = locked(&steered).take();
        if !ran && let Some(error) = steered.take() {
            return untested(error).map(TestOutcome::from);
        }
        let state = endpoint_state(&reply?)
            .ok_or_else(|| refused("endpoint plugin returned an invalid test state"))?;
        match config {
            Err(error) if !ran => untested(error).map(TestOutcome::from),
            // An agent that ran read its own checked copy: what became of the shared file is not its
            // result, but the person is told.
            config => Ok(TestOutcome {
                state,
                notice: steered.or(config.err()).map(|error| error.message),
            }),
        }
    }
}

#[cfg(test)]
#[path = "plugin/tests.rs"]
mod tests;
