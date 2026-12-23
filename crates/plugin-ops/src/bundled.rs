//! The plugins compiled into pacer, as data: one table every consumer reads.
//!
//! `bundled/index.json` is the ordered list (the order of `plugins/bundled.ts`, which imports the
//! same file) and `bundled/<id>.json` is each manifest; `assistant-pacer` keeps its manifest next
//! to the crate that builds it. Both hosts read these files, so they cannot drift.
//!
//! A row's state is derived from the strategy file exactly as `PluginRegistry.refresh` does for a
//! bundled entry: `refused` (host range, or the native sibling is missing), `disabled`
//! (`plugins.disabled`, or off by default with no stored grant), `needs_grant` (off by default and the
//! stored grant does not cover the manifest), else `idle`. No process is involved: an on built-in is
//! always reported `idle`. A bundled plugin is trusted with the capability names its manifest
//! declares (see [`granted`]) and nothing else.
//!
//! [`Builtin`] is the seam for a bundled plugin the host runs in-process (class B): the registry
//! calls it for a request addressed to its id, and everything it does to the world goes through
//! [`BuiltinCaps`], which the registry answers with the same broker an installed plugin's
//! `capability.*` requests get.
#![allow(clippy::result_large_err)]
use crate::public::Entry;
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::{Value, json};
use std::{collections::HashMap, future::Future, pin::Pin, sync::OnceLock, time::Duration};

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const INDEX: &str = include_str!("../bundled/index.json");
/// Every manifest, by id. A test holds this equal to the index.
const MANIFESTS: &[(&str, &str)] = &[
    (
        "pacer-planners",
        include_str!("../bundled/pacer-planners.json"),
    ),
    (
        "pacer-endpoints",
        include_str!("../bundled/pacer-endpoints.json"),
    ),
    ("pacer-notify", include_str!("../bundled/pacer-notify.json")),
    (
        "pacer-classify",
        include_str!("../bundled/pacer-classify.json"),
    ),
    ("pacer-usage", include_str!("../bundled/pacer-usage.json")),
    (
        "pacer-agent-session",
        include_str!("../bundled/pacer-agent-session.json"),
    ),
    (
        "assistant-pacer",
        include_str!("../../assistant-pacer/manifest.json"),
    ),
    (
        "assistant-executor",
        include_str!("../bundled/assistant-executor.json"),
    ),
    ("pacer-ssh", include_str!("../bundled/pacer-ssh.json")),
    (
        "pacer-remote-caller",
        include_str!("../bundled/pacer-remote-caller.json"),
    ),
    (
        "pacer-exec-direct",
        include_str!("../bundled/pacer-exec-direct.json"),
    ),
    (
        "pacer-exec-orca",
        include_str!("../bundled/pacer-exec-orca.json"),
    ),
    ("pacer-dev", include_str!("../bundled/pacer-dev.json")),
    ("pacer-design", include_str!("../bundled/pacer-design.json")),
];

/// The native sibling binary of `assistant-pacer`, beside `pacer-core`.
const SIBLING_ENV: &str = "PACER_ASSISTANT_PACER_BIN";

/// One bundled plugin.
#[derive(Debug, Clone)]
pub struct Row {
    pub id: String,
    /// Off until the person turns on the canvas kind it serves.
    pub off_by_default: bool,
    /// A native sibling binary that must sit next to `pacer-core`.
    pub executable: Option<String>,
    pub manifest: Value,
}

/// The table, in `index.json` order. An unreadable embedded file yields no row; the drift tests
/// fail on it.
pub fn rows() -> &'static [Row] {
    static ROWS: OnceLock<Vec<Row>> = OnceLock::new();
    ROWS.get_or_init(|| {
        let index: Vec<Value> = serde_json::from_str(INDEX).unwrap_or_default();
        index
            .iter()
            .filter_map(|row| {
                let id = row["id"].as_str()?;
                let text = MANIFESTS.iter().find(|(name, _)| *name == id)?.1;
                Some(Row {
                    id: id.to_owned(),
                    off_by_default: row["offByDefault"] == true,
                    executable: row["executable"].as_str().map(str::to_owned),
                    manifest: serde_json::from_str(text).ok()?,
                })
            })
            .collect()
    })
}

/// The embedded `(id, manifest text)` pairs, for the tests that hold them equal to `index.json`.
pub fn sources() -> (&'static str, &'static [(&'static str, &'static str)]) {
    (INDEX, MANIFESTS)
}

pub fn row(id: &str) -> Option<&'static Row> {
    rows().iter().find(|row| row.id == id)
}

pub fn is_bundled(id: &str) -> bool {
    row(id).is_some()
}

pub fn off_by_default(id: &str) -> bool {
    row(id).is_some_and(|row| row.off_by_default)
}

pub fn manifest(id: &str) -> Option<&'static Value> {
    row(id).map(|row| &row.manifest)
}

/// The capability names a bundled plugin runs with (TypeScript `bundled ? manifest.capabilities.map(name)`):
/// every name its manifest declares, with no consent. Scopes and resources stay per call.
pub fn granted(id: &str) -> Vec<String> {
    manifest(id)
        .and_then(|m| m["capabilities"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|c| c["name"].as_str().map(str::to_owned))
        .collect()
}

/// A row as the plugin operations see it: `bundled: true`, no process.
pub fn entry(row: &Row, manifest: Value, grant: Value, state: &State) -> Entry {
    Entry {
        id: row.id.clone(),
        manifest: Some(manifest),
        bundled: true,
        off_by_default: row.off_by_default,
        grant,
        state: state.state.to_owned(),
        error: state.error.clone(),
        pid: None,
        served: vec![],
        protocol: None,
        restarts: 0,
    }
}

/// The grant `plugin.enable` records for bundled plugin `id`: what covers its manifest (TypeScript
/// `setPluginGrant` as `registry.enable` calls it). For an offByDefault row this is what turns it on.
pub fn covering_grant(id: &str) -> Option<Value> {
    let row = row(id)?;
    let probe = entry(
        row,
        row.manifest.clone(),
        Value::Null,
        &State {
            state: "idle",
            error: None,
        },
    );
    let mut grant = json!({
        "version": row.manifest["version"],
        "capabilities": probe.needs(),
        "policy": row.manifest["contributes"].get("policy").is_some(),
    });
    let surfaces = probe.kinds();
    if !surfaces.is_empty() {
        grant["surfaces"] = json!(surfaces);
    }
    for (field, names) in probe
        .named_lists()
        .iter()
        .filter(|(_, names)| !names.is_empty())
    {
        grant[*field] = json!(names);
    }
    Some(grant)
}

/// What a row is, and why when it is not simply on or off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub state: &'static str,
    pub error: Option<String>,
}

impl State {
    pub fn is_on(&self) -> bool {
        self.state == "idle"
    }
}

/// The state of row `row` given the `plugins:` section `config`. `None` for `expected` skips the
/// sibling's version comparison (the sibling must still exist).
pub fn state_in(ctx: &Ctx, row: &Row, config: &Value) -> State {
    let refused = |error: String| State {
        state: "refused",
        error: Some(error),
    };
    let range = row.manifest["host"].as_str().unwrap_or("*");
    if !host_range_accepts(range, pacer_plugin_protocol::VERSION) {
        return refused(format!(
            "needs host {range}; this pacer serves {}",
            pacer_plugin_protocol::VERSION
        ));
    }
    if let Some(name) = &row.executable
        && let Some(error) = sibling_refusal(ctx, name)
    {
        return refused(error);
    }
    let grant = &config["installed"][&row.id];
    let disabled = config["disabled"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id == &row.id))
        || (row.off_by_default && grant.is_null());
    if disabled {
        return State {
            state: "disabled",
            error: None,
        };
    }
    let probe = entry(
        row,
        row.manifest.clone(),
        Value::Null,
        &State {
            state: "idle",
            error: None,
        },
    );
    if !row.off_by_default || probe.covered_by(grant) {
        return State {
            state: "idle",
            error: None,
        };
    }
    State {
        state: "needs_grant",
        error: Some(format!("needs a grant for {}", probe.needs_text())),
    }
}

/// The state of bundled plugin `id`, from the strategy file. `None` when `id` is not bundled.
pub fn state(ctx: &Ctx, id: &str) -> Result<Option<State>, CoreError> {
    let Some(row) = row(id) else {
        return Ok(None);
    };
    let config = crate::config::read_config(ctx)?;
    Ok(Some(state_in(ctx, row, &config)))
}

/// Whether bundled plugin `id` is on: the one switch every consumer of a built-in asks. An
/// unreadable strategy file means off, as in TS: `pluginsConfig` throws, so no consumer finds a plugin.
pub fn is_on(ctx: &Ctx, id: &str) -> bool {
    matches!(state(ctx, id), Ok(Some(s)) if s.is_on())
}

/// Whether the person switched bundled plugin `id` off (`plugins.disabled`, or never turned on).
/// A consumer that runs compiled-in code in place of a sibling process that cannot start (`refused`) asks this.
/// An unreadable strategy file counts as disabled.
pub fn is_disabled(ctx: &Ctx, id: &str) -> bool {
    match state(ctx, id) {
        Ok(state) => state.is_some_and(|s| s.state == "disabled"),
        Err(_) => true,
    }
}

/// Why a call to bundled plugin `id` cannot be made: the text `PluginRegistry.call` throws while the
/// row is not on (`plugin <id> is <state>[: <why>]`). `None` while it is on.
/// An unreadable strategy file gives the read error's text.
pub fn unavailable(ctx: &Ctx, id: &str) -> Option<String> {
    match state(ctx, id) {
        Ok(state) => refusal(id, state?),
        Err(e) => Some(e.message),
    }
}

/// `plugin <id> is <state>[: <why>]` while the row is not on.
fn refusal(id: &str, state: State) -> Option<String> {
    (!state.is_on()).then(|| {
        format!(
            "plugin {id} is {}{}",
            state.state,
            state.error.map_or(String::new(), |e| format!(": {e}"))
        )
    })
}

/// What `find("endpoint", openai-compatible)` finding nothing says (`src/plugins/endpoint-adapter.ts`).
pub const NO_ENDPOINTS: &str = "no enabled plugin provides OpenAI-compatible endpoints";

/// `PluginRegistry.call` on bundled plugin `id`: `plugin_unavailable` with the registry's text while it is not on.
/// An unreadable strategy file propagates its read error, as `pluginsConfig` throws.
pub fn call_gate(ctx: &Ctx, id: &str) -> Result<(), CoreError> {
    match state(ctx, id)?.and_then(|state| refusal(id, state)) {
        None => Ok(()),
        Some(text) => Err(CoreError::new(
            pacer_foundation::api::Code::PluginUnavailable,
            text,
        )),
    }
}

/// `pluginAvailabilityReason` (`src/remote/eligibility.ts`): why remote hosts cannot be used because
/// the SSH remote caller or host runner plugin is not on. `None` while both are. A strategy file that
/// cannot be read is a reason too, worded as the check's `catch` words it.
pub fn ssh_unavailable_reason(ctx: &Ctx) -> Option<String> {
    [
        ("pacer-remote-caller", "SSH remote caller"),
        ("pacer-ssh", "SSH host runner"),
    ]
    .into_iter()
    .find_map(|(id, label)| {
        let state = match state(ctx, id) {
            Ok(state) => state?,
            Err(e) => {
                // `String(error)` starts with the error's class name.
                let class = if e.message.starts_with("invalid strategy ") {
                    "StrategyError"
                } else {
                    "Error"
                };
                return Some(format!(
                    "SSH plugin availability check failed: {class}: {}",
                    e.message
                ));
            }
        };
        (!state.is_on()).then(|| {
            format!(
                "{label} plugin {id} is {}{}",
                state.state,
                state.error.map_or(String::new(), |e| format!(": {e}"))
            )
        })
    })
}

/// The none-branch of a consumer's `registry.find`: `plugin_unavailable` with `none` while `id` is not on.
/// An unreadable strategy file propagates its read error, as `pluginsConfig` throws.
pub fn require(ctx: &Ctx, id: &str, none: &str) -> Result<(), CoreError> {
    if state(ctx, id)?.is_some_and(|s| s.is_on()) {
        Ok(())
    } else {
        Err(CoreError::new(
            pacer_foundation::api::Code::PluginUnavailable,
            none,
        ))
    }
}

/// `src/plugins/manifest.ts` `hostRangeAccepts`: `*`, `=`, `>=`, `^` and `~` over up to three plain numbers.
fn host_range_accepts(range: &str, host: &str) -> bool {
    fn parse(text: &str) -> Option<[u64; 3]> {
        let parts: Vec<&str> = text.split('.').collect();
        if parts.is_empty()
            || parts.len() > 3
            || parts
                .iter()
                .any(|p| p.is_empty() || (p.len() > 1 && p.starts_with('0')))
        {
            return None;
        }
        let mut out = [0; 3];
        for (i, part) in parts.iter().enumerate() {
            out[i] = part.parse().ok()?;
        }
        Some(out)
    }
    let Some(actual) = parse(host) else {
        return false;
    };
    if range == "*" {
        return true;
    }
    let (op, floor) = if let Some(v) = range.strip_prefix(">=") {
        (">=", v)
    } else if let Some(v) = range.strip_prefix('^') {
        ("^", v)
    } else if let Some(v) = range.strip_prefix('~') {
        ("~", v)
    } else {
        ("=", range)
    };
    let Some(floor) = parse(floor) else {
        return false;
    };
    match op {
        "=" => actual == floor,
        ">=" => actual >= floor,
        "^" => actual >= floor && actual[0] == floor[0],
        _ => actual >= floor && actual[0] == floor[0] && actual[1] == floor[1],
    }
}

/// `inspectBundledNativeExecutable` + `nativeSiblingRefusal`: the sibling must be next to
/// `pacer-core` (or the running binary) and report this build's version. An explicit
/// `PACER_ASSISTANT_PACER_BIN` skips the version guard, as in TypeScript.
fn sibling_refusal(ctx: &Ctx, name: &str) -> Option<String> {
    if let Some(explicit) = ctx.env.get(SIBLING_ENV)
        && !explicit.is_empty()
        && std::path::Path::new(explicit).exists()
    {
        return None;
    }
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Some(argv) = ctx.env.get("PACER_CORE_ARGV")
        && let Ok(Value::Array(argv)) = serde_json::from_str::<Value>(argv)
        && let Some(first) = argv.first().and_then(Value::as_str)
        && let path = std::path::Path::new(first)
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "pacer-core" || n.starts_with("pacer-core-"))
        && let Some(dir) = path.parent()
    {
        dirs.push(dir.to_path_buf());
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && exe
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n != "bun")
    {
        dirs.push(dir.to_path_buf());
    }
    for dir in dirs {
        let path = dir.join(name);
        if !path.exists() {
            continue;
        }
        let expected = current_version();
        let reported = sibling_version(&path);
        if reported.as_deref() == Some(expected) {
            return None;
        }
        return Some(format!(
            "native executable {name} is outdated (reports {}, pacer is {expected})",
            reported.as_deref().unwrap_or("unknown")
        ));
    }
    Some(format!(
        "native executable {name} is not installed next to pacer-core"
    ))
}

/// `currentVersion()` (`src/update/version.ts`): the build define, else the package version.
/// `pacer-update` is a layer above this crate, so the same two sources are read here.
fn current_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        if let Some(version) = option_env!("PACER_BUILD_VERSION") {
            return version.to_owned();
        }
        serde_json::from_str::<Value>(include_str!("../../../package.json"))
            .ok()
            .and_then(|pkg| pkg["version"].as_str().map(str::to_owned))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "0.0.0-dev".to_owned())
    })
}

/// How long a sibling's `--version` may take, as in TypeScript.
const SIBLING_TIMEOUT: Duration = Duration::from_secs(5);

/// `pacer <version>` from a sibling's `--version`, cached by file identity. A sibling that does not
/// answer in time is killed and cached as unusable, so it delays one caller once; one that could not
/// be started is asked again next time, as in TypeScript. The cache stays locked during the check:
/// callers that arrive meanwhile share its answer and start no process.
fn sibling_version(path: &std::path::Path) -> Option<String> {
    use std::sync::{Mutex, PoisonError};
    use std::time::UNIX_EPOCH;
    type Cache = Mutex<HashMap<std::path::PathBuf, (u128, u64, Option<String>)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let meta = std::fs::metadata(path).ok()?;
    let stamp = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some((at, size, reported)) = cache.get(path)
        && *at == stamp
        && *size == meta.len()
    {
        return reported.clone();
    }
    let text = version_output(path, SIBLING_TIMEOUT)
        .ok()?
        .unwrap_or_default();
    let words: Vec<&str> = text.split_whitespace().collect();
    let reported = (words.len() == 2 && words[0] == "pacer").then(|| words[1].to_owned());
    cache.insert(path.to_path_buf(), (stamp, meta.len(), reported.clone()));
    reported
}

/// The output of `<path> --version`, or `None` when it fails or takes longer than `timeout`; it is
/// killed then. `Err` when it could not be started. It shares the service's process group, so a
/// signal to the group ends it too. Only the sibling itself is killed here: a process it started may
/// run on, also after the service stopped, as in TypeScript.
fn version_output(path: &std::path::Path, timeout: Duration) -> std::io::Result<Option<String>> {
    use std::{io::Read, process::Stdio, sync::mpsc, thread, time::Instant};
    let deadline = Instant::now() + timeout;
    let mut child = std::process::Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take();
    let (send, output) = mpsc::channel();
    // A reader of its own: a process the sibling left behind may hold the pipe open for ever.
    let reading = thread::Builder::new()
        .name("pacer-sibling-version".into())
        .spawn(move || {
            let mut bytes = Vec::new();
            // A version line is short; more than this is not one.
            if let Some(stdout) = stdout {
                let _ = stdout.take(4096).read_to_end(&mut bytes);
            }
            let _ = send.send(bytes);
        })
        .is_ok();
    let mut pause = Duration::from_millis(1);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if reading && Instant::now() < deadline => {}
            _ => {
                let _ = child.kill();
                // Reaped elsewhere: a process stuck in the kernel must not hold the caller.
                let _ = thread::Builder::new().spawn(move || child.wait());
                return Ok(None);
            }
        }
        thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(20));
    };
    let bytes = output.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    Ok(bytes
        .ok()
        .filter(|_| status.success())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
}

/// What a built-in's `capability.*` requests reach: the registry answers each exactly as it
/// answers an installed plugin's request (declared, granted, issued by the call's seal, within
/// its deadline), and records a refusal the same way. `Err` is the refusal's `(code, message)`.
pub trait BuiltinCaps: Send {
    fn capability<'a>(
        &'a mut self,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, (String, String)>>;
}

/// A bundled plugin the host runs in-process. Registered per host by id.
pub trait Builtin: Send + Sync {
    /// The contribution points it answers, beyond `diagnostic`.
    fn served(&self) -> &'static [&'static str];
    fn call<'a>(
        &'a self,
        ctx: &'a Ctx,
        method: &'a str,
        params: Value,
        caps: &'a mut dyn BuiltinCaps,
    ) -> BoxFuture<'a, Result<Value, CoreError>>;
}

/// `diagnostic.ping` for a built-in that answers nothing else: the same `{}` a plugin gives.
pub fn ping() -> Value {
    json!({})
}

#[cfg(test)]
mod tests;
