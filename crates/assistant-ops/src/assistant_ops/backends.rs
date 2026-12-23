//! What each assistant backend can run on: the agent CLI an account drives, what a harness can do,
//! the ask-mode check recorded for an account and CLI version, the models an account offers, and the
//! `candidates` rows (`service.ts`: `candidates`, `pacerRows`, `executorModels`, `checkModel`).
//!
//! The pacer backend is the compiled-in agent loop, so its rows are available. The executor backend
//! is offered only on an account whose ask-mode check passed for the CLI installed today.
use super::strategy::{entries, put};
use super::{READS, with_db};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_read_model::js::truth;
use pacer_store::assistant;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

pub(super) const PACER_UNAVAILABLE: &str =
    "Pacer's assistant needs an update or repair: its native binary is missing or outdated.";
/// The most models one list keeps (`MAX_MODELS`).
const MAX_MODELS: usize = 50;

/// The agent CLI an executor account is driven through.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Adapter {
    ClaudeCode,
    Codex,
    Opencode,
}

impl Adapter {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
        }
    }

    fn binary(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
        }
    }

    /// `askAdapterLiveTools`.
    fn live_tools(self) -> bool {
        matches!(self, Self::Opencode | Self::Codex)
    }

    /// `harnessFor(adapter).capabilities`: where the model list comes from, whether a session resumes.
    fn capabilities(self, proved: bool) -> Value {
        let (context, models) = match self {
            Self::ClaudeCode => (true, "reported"),
            Self::Codex => (false, "reported"),
            Self::Opencode => (false, "none"),
        };
        json!({"liveTools":proved,"resume":true,"contextUsage":context,"models":models})
    }
}

/// What the pacer backend declares (`harnessFor("pacer")`).
pub(crate) fn pacer_capabilities(proved: bool) -> Value {
    json!({"liveTools":proved,"resume":false,"contextUsage":false,"models":"configured"})
}

fn default_folder(ctx: &Ctx, kind: &str) -> PathBuf {
    let recorded = std::fs::read_to_string(
        ctx.pacer_home
            .join("state")
            .join("default-account-folders.json"),
    )
    .ok()
    .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    recorded
        .as_ref()
        .and_then(|m| m.get(kind))
        .and_then(Value::as_str)
        .filter(|v| v.starts_with('/'))
        .map_or_else(
            || {
                ctx.home
                    .join(if kind == "codex" { ".codex" } else { ".claude" })
            },
            PathBuf::from,
        )
}

/// The account's own folder for ask mode: never another account's credentials.
pub(crate) fn ask_folder(ctx: &Ctx, account: &Value, kind: &str) -> Option<PathBuf> {
    if account.get("source").and_then(Value::as_str) == Some("default") {
        return Some(default_folder(ctx, kind));
    }
    pacer_account_ops::account_folder(ctx, account)
}

/// `askAdapterFor`.
pub(crate) fn ask_adapter_for(ctx: &Ctx, account: &Value) -> Option<Adapter> {
    match account.get("kind").and_then(Value::as_str)? {
        "endpoint" => Some(Adapter::Opencode),
        "claude" => ask_folder(ctx, account, "claude").map(|_| Adapter::ClaudeCode),
        "codex" => ask_folder(ctx, account, "codex").map(|_| Adapter::Codex),
        _ => None,
    }
}

fn which(ctx: &Ctx, bin: &str) -> Option<PathBuf> {
    let path = ctx.env.get("PATH")?;
    std::env::split_paths(path)
        .map(|dir| dir.join(bin))
        .find(|p| is_executable(p))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Runs blocking work (the CLI version probe spawns a process) off the async workers.
pub(crate) async fn blocking<T: Send + 'static>(
    ctx: &Ctx,
    work: impl FnOnce(&Ctx) -> T + Send + 'static,
) -> T {
    let ctx = ctx.clone();
    match tokio::task::spawn_blocking(move || work(&ctx)).await {
        Ok(out) => out,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

/// The first line `bin --version` prints, run with the least environment and a 10 s limit.
fn version_line(ctx: &Ctx, bin: &Path) -> Option<String> {
    let mut child = Command::new(bin)
        .arg("--version")
        .env_clear()
        .env("HOME", &ctx.home)
        .env(
            "PATH",
            ctx.env.get("PATH").map_or("/usr/bin:/bin", String::as_str),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        let _ = stdout.by_ref().take(4096).read_to_string(&mut out);
        out
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if start.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let out = reader.join().unwrap_or_default();
    status
        .filter(|s| s.success())
        .and_then(|_| out.trim().lines().next().map(|l| l.trim().to_owned()))
        .filter(|l| !l.is_empty())
}

/// A version read once per binary file: a changed binary (modified time, size or inode) is read again.
type Versions = Mutex<HashMap<(PathBuf, u128, u64, u64), Option<String>>>;

fn probe(ctx: &Ctx, bin: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    static SEEN: OnceLock<Versions> = OnceLock::new();
    let meta = bin.metadata().ok()?;
    let stamp = u128::try_from(meta.mtime())
        .unwrap_or(0)
        .wrapping_mul(1_000_000_000)
        .wrapping_add(u128::try_from(meta.mtime_nsec()).unwrap_or(0));
    let key = (bin.to_path_buf(), stamp, meta.len(), meta.ino());
    let seen = SEEN.get_or_init(Mutex::default);
    if let Some(known) = seen.lock().ok().and_then(|m| m.get(&key).cloned()) {
        return known;
    }
    let line = version_line(ctx, bin);
    if let Ok(mut known) = seen.lock() {
        known.insert(key, line.clone());
    }
    line
}

/// The installed CLI's version as the ask-mode record keeps it, or `None`.
pub(crate) fn cli_version(ctx: &Ctx, adapter: Adapter) -> Option<String> {
    let line = probe(ctx, &which(ctx, adapter.binary())?)?;
    if adapter != Adapter::ClaudeCode {
        return Some(line);
    }
    static SEMVER: OnceLock<Option<Regex>> = OnceLock::new();
    let semver = SEMVER.get_or_init(|| Regex::new(r"(\d+\.\d+\.\d+\S*)").ok());
    semver.as_ref()?.captures(&line).map(|c| c[1].to_owned())
}

/// Whether ask mode may run on an account now (`selfTestStatus`): a passing record for the CLI installed today.
pub(crate) struct Check {
    pub ok: bool,
    pub reason: Option<String>,
    pub live_tools: bool,
}

fn refused(reason: String) -> Check {
    Check {
        ok: false,
        reason: Some(reason),
        live_tools: false,
    }
}

pub(crate) fn selftest_status(ctx: &Ctx, account: &str, adapter: Adapter) -> Check {
    let records =
        std::fs::read_to_string(ctx.pacer_home.join("state").join("assistant-selftest.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let Some(record) = records
        .as_ref()
        .and_then(|r| r.get(account))
        .filter(|r| r.is_object())
    else {
        return refused(format!("{account} has not passed the ask-mode check yet."));
    };
    if record.get("passed").and_then(Value::as_bool) != Some(true) {
        let why = record
            .get("reason")
            .and_then(Value::as_str)
            .filter(|r| !r.is_empty())
            .unwrap_or("no reason recorded");
        return refused(format!("{account} failed the ask-mode check: {why}"));
    }
    if let Some(binding) = record.get("accountIdentity").and_then(Value::as_str) {
        let current = super::strategy::load(ctx).ok();
        let identity = current
            .as_ref()
            .and_then(|s| s["accounts"].get(account))
            .map(|cfg| crate::selftest::identity(ctx, cfg));
        if identity.as_deref() != Some(binding) {
            return refused(format!(
                "{account} changed since it passed the ask-mode check."
            ));
        }
    }
    // Only a recorded pass can reach the version probe, so a home with no record never runs the CLI.
    let installed = cli_version(ctx, adapter);
    let same = match record.get("version") {
        Some(Value::String(v)) => installed.as_deref() == Some(v.as_str()),
        Some(Value::Null) => installed.is_none(),
        _ => false,
    };
    if !same {
        return refused(format!(
            "{} changed since {account} passed the ask-mode check.",
            adapter.binary()
        ));
    }
    let capabilities: Vec<String> = record["capabilities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let version = installed.as_deref().and_then(|v| {
        v.split_whitespace()
            .find(|s| s.chars().next().is_some_and(|c| c.is_ascii_digit()))
    });
    if let Err(reason) = pacer_agents::ask_profile::supported(
        super::executor::driver_adapter(adapter),
        version,
        &capabilities,
    ) {
        return refused(reason);
    }
    Check {
        ok: true,
        reason: None,
        live_tools: record
            .get("liveTools")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| adapter.live_tools()),
    }
}

/// One model entry, or `None` when its id is not a plain identifier (`cleanModel`).
fn clean_model(id: &Value, name: &Value) -> Option<Value> {
    static ID: OnceLock<Option<Regex>> = OnceLock::new();
    static CONTROL: OnceLock<Option<Regex>> = OnceLock::new();
    let id = id.as_str()?;
    if !ID
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/\-\[\]]{0,99}$").ok())
        .as_ref()?
        .is_match(id)
    {
        return None;
    }
    let spaced = CONTROL
        .get_or_init(|| Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]+").ok())
        .as_ref()?
        .replace_all(name.as_str().unwrap_or(""), " ")
        .into_owned();
    let line: String = spaced
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect();
    Some(json!({"id":id,"name":if line.is_empty() { id } else { &line }}))
}

/// `cleanModels(entries, m => [m.id, m.name])`.
pub(crate) fn clean_models(entries: &Value) -> Vec<Value> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for entry in entries.as_array().into_iter().flatten() {
        if !entry.is_object() {
            continue;
        }
        let Some(model) = clean_model(&entry["id"], &entry["name"]) else {
            continue;
        };
        if !seen.insert(model["id"].as_str().unwrap_or("").to_owned()) {
            continue;
        }
        out.push(model);
        if out.len() >= MAX_MODELS {
            break;
        }
    }
    out
}

/// Whether a model the user configured can be an argument's value as it is: one short word that is not a flag.
fn argument_safe(id: &str) -> bool {
    static SAFE: OnceLock<Option<Regex>> = OnceLock::new();
    id.encode_utf16().count() <= 100
        && SAFE
            .get_or_init(|| Regex::new(r"^[^\s\p{C}\-][^\s\p{C}]*$").ok())
            .as_ref()
            .is_some_and(|re| re.is_match(id))
}

/// The latest list `adapter` reported for an account. A list from another CLI is not this account's.
fn reported_models(ctx: &Ctx, account: &str, adapter: Adapter) -> Vec<Value> {
    let stored = with_db(ctx, |db| {
        assistant::account_models(db, account, adapter.id())
    });
    stored
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .map(|v| clean_models(&v))
        .unwrap_or_default()
}

fn runners_of<'a>(strategy: &'a Value, account: &'a str) -> impl Iterator<Item = &'a Value> {
    entries(strategy.get("runners"))
        .into_iter()
        .map(|(_, r)| r)
        .filter(move |r| r.get("account").and_then(Value::as_str) == Some(account))
}

/// The models of an account an agent CLI drives: the list its CLI last reported, then the configured and runner
/// models it did not name.
fn executor_models(
    ctx: &Ctx,
    strategy: &Value,
    name: &str,
    account: &Value,
    adapter: Adapter,
) -> Vec<Value> {
    let mut own: Vec<(String, String)> = Vec::new();
    for m in account["connection"]["models"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(id) = m.get("id").and_then(Value::as_str) {
            let shown = m.get("name").and_then(Value::as_str).unwrap_or(id);
            own.push((id.to_owned(), shown.to_owned()));
        }
    }
    let configured = account.get("model").and_then(Value::as_str);
    let from_runners = runners_of(strategy, name).map(|r| r.get("model").and_then(Value::as_str));
    for m in std::iter::once(configured)
        .chain(from_runners)
        .flatten()
        .filter(|m| !m.is_empty())
    {
        own.push((m.to_owned(), m.to_owned()));
    }
    let mut out = reported_models(ctx, name, adapter);
    out.extend(
        own.into_iter()
            .filter(|(id, _)| argument_safe(id))
            .map(|(id, name)| json!({"id":id,"name":name})),
    );
    let mut seen = HashSet::new();
    out.retain(|m| seen.insert(m["id"].as_str().unwrap_or("").to_owned()));
    out
}

/// Refuses a model the account does not offer (`checkModel`).
pub(crate) fn check_model(
    ctx: &Ctx,
    strategy: &Value,
    name: &str,
    backend: &str,
    model: &str,
) -> Result<(), CoreError> {
    let account = &strategy["accounts"][name];
    let adapter = (backend == "executor")
        .then(|| ask_adapter_for(ctx, account))
        .flatten();
    if adapter == Some(Adapter::Opencode) {
        return Err(CoreError::new(
            Code::InvalidInput,
            format!("The model of {name} is not chosen here."),
        )
        .hint("It comes from the agent in Settings › Dispatcher › Agents."));
    }
    let offered: Vec<String> = match adapter {
        Some(adapter) => executor_models(ctx, strategy, name, account, adapter)
            .iter()
            .filter_map(|m| m["id"].as_str().map(str::to_owned))
            .collect(),
        None => account["connection"]["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["id"].as_str().map(str::to_owned))
            .collect(),
    };
    let own_runner =
        runners_of(strategy, name).any(|r| r.get("model").and_then(Value::as_str) == Some(model));
    if offered.iter().any(|m| m == model)
        || (adapter.is_none()
            && (account.get("model").and_then(Value::as_str) == Some(model) || own_runner))
    {
        return Ok(());
    }
    Err(CoreError::new(
        Code::InvalidInput,
        format!("{name} does not offer that model."),
    )
    .hint(if offered.is_empty() {
        "Its models are listed after its first answer.".to_owned()
    } else {
        format!("Choose one of: {}.", offered.join(", "))
    }))
}

/// A runner with `enabled: false`, or one `blocked.json` holds, is not offered as an executor assistant row.
fn executor_hidden(ctx: &Ctx, strategy: &Value, name: &str) -> bool {
    let blocked: Value = std::fs::read_to_string(ctx.pacer_home.join("blocked.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    let held = |key: &str| {
        blocked.get(key).is_some_and(|b| {
            b.get("reason").is_some_and(Value::is_string)
                && match b.get("until") {
                    Some(Value::Null) => true,
                    Some(Value::Number(n)) => n.as_f64().is_some_and(|until| until > ctx.now),
                    _ => false,
                }
        })
    };
    held(name)
        || runners_of(strategy, name).any(|r| {
            r.get("enabled") == Some(&Value::Bool(false))
                || r.get("id").and_then(Value::as_str).is_some_and(held)
                || r.get("name").and_then(Value::as_str).is_some_and(held)
        })
}

fn model_rows(models: Option<&Value>) -> Vec<Value> {
    models
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|m| {
            let mut out = Map::new();
            put(&mut out, "id", m.get("id"));
            put(
                &mut out,
                "name",
                m.get("name").filter(|n| !n.is_null()).or(m.get("id")),
            );
            Value::Object(out)
        })
        .collect()
}

fn runner_rows(strategy: &Value, name: &str) -> Vec<Value> {
    runners_of(strategy, name)
        .map(|r| {
            let mut out = Map::new();
            put(&mut out, "id", r.get("id"));
            put(&mut out, "model", r.get("model"));
            Value::Object(out)
        })
        .collect()
}

fn is_planner(strategy: &Value, name: &str) -> bool {
    strategy.pointer("/planner/account").and_then(Value::as_str) == Some(name)
}

/// `pacerRows`: endpoint accounts the compiled-in agent loop answers on.
fn pacer_rows(ctx: &Ctx, strategy: &Value) -> Vec<Value> {
    // `servingReply(pacer)`: the engine is compiled in, so only the person's switch can take it away.
    let on = !pacer_plugin_ops::bundled::is_disabled(ctx, "assistant-pacer");
    entries(strategy.get("accounts"))
        .into_iter()
        .filter(|(_, a)| {
            a.get("kind").and_then(Value::as_str) == Some("endpoint")
                && a.get("connection").is_some_and(truth)
        })
        .map(|(name, a)| {
            let available = crate::assistant_ops::PACER_ENGINE && on;
            let mut row = Map::new();
            row.insert("account".into(), json!(name));
            row.insert("backend".into(), json!("pacer"));
            row.insert("available".into(), json!(available));
            row.insert("liveTools".into(), json!(available));
            row.insert("capabilities".into(), pacer_capabilities(available));
            if !available {
                row.insert("reason".into(), json!(PACER_UNAVAILABLE));
            }
            row.insert(
                "models".into(),
                json!(model_rows(a["connection"].get("models"))),
            );
            row.insert("runners".into(), json!(runner_rows(strategy, name)));
            row.insert("isPlanner".into(), json!(is_planner(strategy, name)));
            Value::Object(row)
        })
        .collect()
}

/// One executor row: the accounts an agent CLI drives, available only after the ask-mode check passed with today's CLI.
fn executor_row(ctx: &Ctx, strategy: &Value, name: &str, account: &Value) -> Option<Value> {
    if executor_hidden(ctx, strategy, name) {
        return None;
    }
    let base = |models: Vec<Value>| {
        let mut row = Map::new();
        row.insert("account".into(), json!(name));
        row.insert("backend".into(), json!("executor"));
        row.insert("models".into(), json!(models));
        row.insert("runners".into(), json!(runner_rows(strategy, name)));
        row.insert("isPlanner".into(), json!(is_planner(strategy, name)));
        row
    };
    let configured = || match account["connection"].get("models") {
        Some(Value::Array(_)) => model_rows(account["connection"].get("models")),
        _ => account
            .get("model")
            .filter(|m| truth(m))
            .map(|m| vec![json!({"id":m,"name":m})])
            .unwrap_or_default(),
    };
    let missing = |adapter: Adapter, reason: String| {
        let mut row = base(configured());
        row.insert("cli".into(), json!(adapter.id()));
        row.insert("available".into(), json!(false));
        row.insert("liveTools".into(), json!(false));
        row.insert("capabilities".into(), adapter.capabilities(false));
        row.insert("reason".into(), json!(reason));
        Value::Object(row)
    };
    match account.get("kind").and_then(Value::as_str) {
        Some("claude") if ask_folder(ctx, account, "claude").is_none() => {
            return Some(missing(
                Adapter::ClaudeCode,
                format!("{name} has no Claude config directory."),
            ));
        }
        Some("codex") if ask_folder(ctx, account, "codex").is_none() => {
            return Some(missing(
                Adapter::Codex,
                format!("{name} has no Codex home."),
            ));
        }
        _ => {}
    }
    let adapter = ask_adapter_for(ctx, account)?;
    let check = selftest_status(ctx, name, adapter);
    let live = check.ok && check.live_tools;
    let capabilities = adapter.capabilities(live);
    let models = if capabilities["models"] == "reported" {
        executor_models(ctx, strategy, name, account, adapter)
    } else {
        configured()
    };
    let mut row = base(models);
    row.insert("cli".into(), json!(adapter.id()));
    row.insert("available".into(), json!(check.ok));
    row.insert("liveTools".into(), json!(live));
    row.insert("capabilities".into(), capabilities);
    if let Some(reason) = check.reason.filter(|_| !check.ok) {
        row.insert("reason".into(), json!(reason));
    }
    Some(Value::Object(row))
}

/// `candidates`: the pacer rows, then the executor rows.
pub(crate) fn candidates(ctx: &Ctx, strategy: &Value) -> Vec<Value> {
    let mut rows = pacer_rows(ctx, strategy);
    // Executor rows need a plugin that answers `assistant.reply` for that backend (`replyProvider`).
    if pacer_plugin_ops::bundled::is_on(ctx, "assistant-executor") {
        rows.extend(
            entries(strategy.get("accounts"))
                .into_iter()
                .filter_map(|(name, account)| executor_row(ctx, strategy, name, account)),
        );
    }
    rows
}

/// The name the executor row of an account would carry for its CLI, for a status that must name it when the
/// row itself was filtered out (disabled or blocked).
pub(crate) fn account_cli(ctx: &Ctx, strategy: &Value, name: &str) -> Option<(Adapter, Value)> {
    let adapter = ask_adapter_for(ctx, strategy["accounts"].get(name)?)?;
    Some((adapter, adapter.capabilities(false)))
}

pub(crate) fn reads() -> Value {
    json!(READS)
}

/// Persist only plain, clipped model metadata after the turn's one redactor has removed secrets.
pub(crate) fn record_models(
    ctx: &Ctx,
    account: &str,
    models: Vec<Value>,
    redactor: &super::redact::Redactor,
) -> Result<(), CoreError> {
    let strategy = super::strategy::load(ctx)?;
    let Some(adapter) = ask_adapter_for(ctx, &strategy["accounts"][account]) else {
        return Ok(());
    };
    let models = redact_models(models, redactor);
    if models.is_empty() {
        return Ok(());
    }
    with_db(ctx, |db| {
        db.execute("INSERT INTO assistant_models(account,models,at,adapter) VALUES (?1,?2,?3,?4) ON CONFLICT(account) DO UPDATE SET models=excluded.models,at=excluded.at,adapter=excluded.adapter",
            (account, json!(models).to_string(), ctx.at_now().now, adapter.id())).map(|_| ()).map_err(pacer_store::StoreError::from)
    })
}

/// Redact raw labels before normalization can change or truncate an exact secret.
fn redact_models(models: Vec<Value>, redactor: &super::redact::Redactor) -> Vec<Value> {
    let raw: Vec<_> = models
        .into_iter()
        .filter_map(|model| {
            let id = model["id"].as_str()?;
            if redactor.text(id) != id {
                return None;
            }
            Some(json!({"id": id, "name": redactor.text(model["name"].as_str().unwrap_or(id))}))
        })
        .collect();
    clean_models(&json!(raw))
}

#[cfg(test)]
mod model_redaction_tests {
    use super::*;

    #[test]
    fn raw_names_are_redacted_before_clipping_and_character_normalization() {
        let secret = "boundary-private-value";
        let normalized_secret = "private\u{202e}\nvalue";
        let redactor = super::super::redact::Redactor::new(
            vec![secret.into(), normalized_secret.into()],
            String::new(),
        );
        let models = redact_models(
            vec![
                json!({"id":"boundary", "name":format!("{} {secret}", "a".repeat(69))}),
                json!({"id":"normalized", "name":format!("Model\n{normalized_secret}\u{202e} One")}),
                json!({"id":secret, "name":"rejected"}),
            ],
            &redactor,
        );
        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["name"], format!("{} [redacted]", "a".repeat(69)));
        assert_eq!(models[1]["name"], "Model [redacted] One");
    }
}
