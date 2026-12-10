//! Terminal registry effects ported from `src/terminal/workspace.ts` and `login-shell.ts`.
#![allow(clippy::result_large_err, clippy::type_complexity)]
use pacer_config::strategy::load_strategy;
use pacer_foundation::{Ctx, api::CoreError, fsutil::write_private};
use pacer_js_json::{js_semantics, quoted};
use pacer_lifecycle::files_search::executor_session;
use pacer_session_host::run_dir::{RunSpec, SessionMode, start_run, stop_run};
use pacer_sessions::{
    run::read_run,
    version::{SESSION_PROTOCOL, host_older, host_supported, read_session_version},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
};

use pacer_foundation::api::Code;

pub(crate) const INHERITED: [&str; 12] = [
    "__proto__",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
    "constructor",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "toString",
    "valueOf",
];

fn internal(error: impl std::fmt::Display) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

pub(crate) fn root(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("terminals")
}

pub(crate) fn terminal_id(id: &str) -> bool {
    id.len() == 36
        && id
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
}

pub(crate) fn read_stored(ctx: &Ctx, id: &str) -> Result<Map<String, Value>, CoreError> {
    let missing = || invalid("Terminal not found");
    if !terminal_id(id) {
        return Err(missing());
    }
    let bytes = fs::read(root(ctx).join(id).join("record.json")).map_err(|_| missing())?;
    match quoted::parse_file(&bytes) {
        Ok(Value::Object(record))
            if record.get("id").and_then(Value::as_str) == Some(id)
                && record.get("state").and_then(Value::as_str) != Some("closed") =>
        {
            Ok(record)
        }
        _ => Err(missing()),
    }
}

pub(crate) fn write_stored(
    ctx: &Ctx,
    id: &str,
    record: &Map<String, Value>,
) -> Result<(), CoreError> {
    let text = quoted::stringify(&Value::Object(record.clone()));
    write_private(&root(ctx).join(id).join("record.json"), text.as_bytes()).map_err(internal)
}

pub(crate) fn canonical_directory(path: &str) -> Result<String, CoreError> {
    if !path.starts_with('/') {
        return Err(invalid("Terminal folder must be absolute"));
    }
    fs::canonicalize(path)
        .ok()
        .filter(|resolved| resolved.is_dir())
        .map(|resolved| resolved.to_string_lossy().into_owned())
        .ok_or_else(|| invalid("Terminal folder is unavailable"))
}

pub(crate) fn new_id() -> String {
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex = |range: std::ops::Range<usize>| -> String {
        b[range].iter().map(|byte| format!("{byte:02x}")).collect()
    };
    format!(
        "{}-{}-{}-{}-{}",
        hex(0..4),
        hex(4..6),
        hex(6..8),
        hex(8..10),
        hex(10..16)
    )
}

const MAX_LIVE: u64 = 16;
const SCRUB_ENV: &[&str] = &[
    "PACER_HOST_SOCKET_KEY",
    "PACER_INTERNAL_TOKEN",
    "PACER_NATIVE_CONFIG_SYNC_KEY",
    "PACER_AUTH_TOKEN",
    "PACER_WORK_GRANT",
    "PACER_RUN_GRANT",
    "PACER_REPORT_TOKEN",
    "PACER_COMPLETION_NONCE",
    "PACER_ADMISSION_LEASE",
    "PACER_ADMISSION_TASK",
    "PACER_ADMISSION_SESSION",
    "PACER_ADMISSION_DIR",
    "PACER_RUN_DIR",
    "PACER_TRANSCRIPT_REPORT",
    "PACER_ROLE",
    "PACER_TASK_ID",
    "PACER_HOST_SOCKET",
];

pub struct ShellDeps<'a> {
    pub platform: &'a str,
    pub username: &'a str,
    pub uid: u32,
    pub lookup: &'a dyn Fn(&[&str]) -> Result<String, ()>,
    pub read_shells: &'a dyn Fn() -> Result<String, ()>,
    pub executable: &'a dyn Fn(&str) -> bool,
}

impl Default for ShellDeps<'_> {
    fn default() -> Self {
        Self {
            platform: if cfg!(target_os = "macos") {
                "darwin"
            } else if cfg!(target_os = "linux") {
                "linux"
            } else {
                "unknown"
            },
            username: "",
            uid: 0,
            lookup: &|_| Err(()),
            read_shells: &|| Err(()),
            executable: &|_| false,
        }
    }
}

fn default_shell_deps() -> (String, u32, Box<dyn Fn(&[&str]) -> Result<String, ()>>) {
    #[cfg(unix)]
    {
        let uid = nix::unistd::Uid::current().as_raw();
        let username = nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid))
            .ok()
            .flatten()
            .map(|u| u.name)
            .unwrap_or_else(|| "root".into());
        let lookup = Box::new(move |argv: &[&str]| {
            let program = argv.first().ok_or(())?;
            let output = std::process::Command::new(program)
                .args(&argv[1..])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .output()
                .map_err(|_| ())?;
            String::from_utf8(output.stdout).map_err(|_| ())
        });
        (username, uid, lookup)
    }
    #[cfg(not(unix))]
    {
        ("user".into(), 0, Box::new(|_| Err(())))
    }
}

/// Account-authoritative login shell (`src/terminal/login-shell.ts`).
pub fn login_shell(env: &BTreeMap<String, String>, overrides: Option<ShellDeps<'_>>) -> String {
    let (username, uid, default_lookup) = default_shell_deps();
    let read_shells = || fs::read_to_string("/etc/shells").map_err(|_| ());
    let executable = |path: &str| {
        fs::metadata(path)
            .ok()
            .is_some_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    let deps = overrides.unwrap_or(ShellDeps {
        username: &username,
        uid,
        lookup: &*default_lookup,
        read_shells: &read_shells,
        executable: &executable,
        ..ShellDeps::default()
    });

    let mut account_shell = None;
    if deps.platform == "darwin" {
        account_shell = (deps.lookup)(&[
            "/usr/bin/dscl",
            ".",
            "-read",
            &format!("/Users/{}", deps.username),
            "UserShell",
        ])
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("UserShell:").map(str::trim))
                .map(str::to_owned)
        });
    } else if deps.platform == "linux" {
        account_shell = (deps.lookup)(&["getent", "passwd", &deps.uid.to_string()])
            .ok()
            .and_then(|text| text.lines().next().map(|line| line.to_owned()))
            .and_then(|line| line.split(':').nth(6).map(str::to_owned));
    }

    let listed: Vec<String> = (deps.read_shells)()
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect();

    for candidate in [
        account_shell.as_deref(),
        env.get("SHELL").map(String::as_str),
        Some("/bin/sh"),
    ] {
        let Some(path) = candidate.filter(|path| !path.is_empty()) else {
            continue;
        };
        if !Path::new(path).is_absolute()
            || path.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n')
        {
            continue;
        }
        if listed.iter().any(|item| item == path) || (deps.executable)(path) {
            return path.to_owned();
        }
    }
    "/bin/sh".into()
}

fn providers(ctx: &Ctx) -> Vec<String> {
    load_strategy(&ctx.pacer_home)
        .ok()
        .and_then(|s| {
            s.get("providers")?
                .as_object()
                .map(|m| m.keys().cloned().collect())
        })
        .unwrap_or_default()
}

fn host_version_view(dir: &Path, current: &str) -> Value {
    let host = read_session_version(dir);
    json!({
        "pacer": host.as_ref().map(|h| json!(h.pacer.clone())).unwrap_or(Value::Null),
        "older": host_older(host.as_ref(), current),
        "supported": host_supported(host.as_ref(), current, SESSION_PROTOCOL),
    })
}

fn read_session_state(dir: &Path) -> (u64, u64) {
    let bytes = fs::read(dir.join("session.state")).unwrap_or_default();
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return (120, 40);
    };
    (
        value["cols"].as_u64().unwrap_or(120),
        value["rows"].as_u64().unwrap_or(40),
    )
}

pub fn presentation(ctx: &Ctx, id: &str) -> Result<Value, CoreError> {
    let stored = read_stored(ctx, id)?;
    let dir = root(ctx).join(id);
    let run = read_run(&dir);
    let (cols, rows) = read_session_state(&dir);
    let live = stored.get("state").and_then(Value::as_str) == Some("running") && run.alive;
    let current =
        std::env::var("PACER_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").into());
    Ok(json!({
        "id": id,
        "kind": stored.get("kind").cloned().unwrap_or(json!("shell")),
        "title": stored.get("title").cloned().unwrap_or(Value::Null),
        "cwd": stored.get("cwd").cloned().unwrap_or(Value::Null),
        "createdAt": stored.get("createdAt").cloned().unwrap_or(Value::Null),
        "rev": stored.get("rev").cloned().unwrap_or(json!(1)),
        "live": live,
        "exit": run.exit,
        "cols": cols,
        "rows": rows,
        "attach": { "ws": format!("/v3/terminals/{id}/session") },
        "hostVersion": host_version_view(&dir, &current),
    }))
}

pub fn list_live_terminals(ctx: &Ctx) -> Vec<Value> {
    let base = root(ctx);
    if fs::read_dir(&base).is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&base).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !terminal_id(&name) {
            continue;
        }
        if presentation(ctx, &name).is_ok() {
            out.push(presentation(ctx, &name).unwrap_or(Value::Null));
        }
    }
    out.sort_by(|a, b| {
        a["createdAt"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&b["createdAt"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

pub fn live_terminal_count(ctx: &Ctx) -> usize {
    let base = root(ctx);
    if fs::read_dir(&base).is_err() {
        return 0;
    }
    fs::read_dir(&base)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir() && terminal_id(&entry.file_name().to_string_lossy()))
        .filter(|entry| read_run(&entry.path()).alive)
        .count()
}

pub fn launch_env(
    ctx: &Ctx,
    argv: &[String],
    extra: Option<&BTreeMap<String, String>>,
    shell: bool,
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    env.extend(ctx.env.clone());
    if let Some(extra) = extra {
        env.extend(extra.clone());
    }
    env.insert("HOME".into(), ctx.home.to_string_lossy().into_owned());
    env.insert(
        "PACER_HOME".into(),
        ctx.pacer_home.to_string_lossy().into_owned(),
    );
    if shell && let Some(shell_path) = argv.first() {
        env.insert("SHELL".into(), shell_path.clone());
    }
    for name in SCRUB_ENV {
        env.remove(*name);
    }
    // An action terminal runs a command `open_terminal` was asked to start: it gets the executor
    // denylist and no keys. A person's own shell keeps the TypeScript scrub list.
    if !shell {
        env.retain(|name, _| !crate::opener::withheld(name));
    }
    env
}

pub fn shell_argv(ctx: &Ctx) -> Vec<String> {
    #[cfg(feature = "test-seams")]
    if let Some(shell) = ctx
        .env
        .get("PACER_TEST_TERMINAL_SHELL")
        .filter(|shell| shell.starts_with('/'))
    {
        return vec![shell.clone(), "-l".into()];
    }
    let env: BTreeMap<String, String> = ctx
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    vec![login_shell(&env, None), "-l".into()]
}

pub fn start_reserved_shell(ctx: &Ctx, id: &str) -> Result<Value, CoreError> {
    let stored = read_stored(ctx, id)?;
    if stored.get("kind").and_then(Value::as_str) != Some("shell")
        || stored.get("state").and_then(Value::as_str) != Some("starting")
    {
        return Err(CoreError::new(
            pacer_foundation::api::Code::Conflict,
            "Terminal is not waiting to start",
        ));
    }
    let argv = shell_argv(ctx);
    let cwd = stored
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| invalid("Terminal folder is unavailable"))?;
    let env = launch_env(ctx, &argv, None, true);
    let spec = RunSpec {
        dir: root(ctx).join(id),
        cwd,
        argv,
        env,
        session: Some(SessionMode::Interactive),
        terminal: true,
        ..RunSpec::default()
    };
    match start_run(&spec) {
        Ok(pid) => Ok(json!({"pid": pid})),
        Err(error) => Ok(json!({"error": error})),
    }
}

pub async fn stop_terminal_session(ctx: &Ctx, id: &str) -> Result<(), CoreError> {
    stop_run(&root(ctx).join(id), 2000)
        .await
        .map_err(internal)?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryJsError {
    Read(String),
    Write(String),
}

impl RegistryJsError {
    pub fn message(&self) -> &str {
        match self {
            Self::Read(msg) | Self::Write(msg) => msg,
        }
    }
}

pub fn reservation_get(value: &Value, key: &str) -> Result<Option<Value>, RegistryJsError> {
    if INHERITED.contains(&key) {
        return Ok(None);
    }
    match value {
        Value::Null => Err(RegistryJsError::Read(
            "null is not an object (evaluating 'reservations[input.requestId]')".into(),
        )),
        Value::Object(map) => Ok(map.get(key).cloned()),
        Value::Array(items) => {
            if key == "length" {
                // `Array#length` is not a reservation slot (`if (prior)` is false in JS).
                return Ok(None);
            }
            if let Ok(index) = key.parse::<usize>() {
                return Ok(items.get(index).cloned());
            }
            Ok(None)
        }
        Value::String(text) => {
            if key == "length" {
                return Ok(Some(json!(js_semantics::utf16_len(text))));
            }
            if let Ok(index) = key.parse::<usize>() {
                return Ok(text.chars().nth(index).map(|ch| json!(ch.to_string())));
            }
            Ok(None)
        }
        Value::Number(number) => {
            if key == "length" {
                return Ok(Some(json!(
                    pacer_js_json::quoted::js_string(value)
                        .unwrap_or_default()
                        .len()
                )));
            }
            Ok(number.as_f64().and_then(|n| {
                n.to_string()
                    .chars()
                    .nth(key.parse().ok()?)
                    .map(|ch| json!(ch.to_string()))
            }))
        }
        Value::Bool(_) => Ok(None),
    }
}

pub fn reservation_set(value: &Value, key: &str, entry: Value) -> Result<Value, RegistryJsError> {
    match value {
        Value::Object(map) => {
            let mut next = map.clone();
            next.insert(key.to_owned(), entry);
            Ok(Value::Object(next))
        }
        Value::Array(items) if key == "length" => {
            Err(RegistryJsError::Write("Invalid array length".into()))
        }
        // JavaScript allows `reservations[id] = …` on an array, but `JSON.stringify`
        // drops non-index properties, so the on-disk file stays unchanged.
        Value::Array(items) => Ok(Value::Array(items.clone())),
        Value::String(_) | Value::Number(_) | Value::Bool(_) => Err(RegistryJsError::Write(
            "Attempted to assign to readonly property.".into(),
        )),
        Value::Null => Err(RegistryJsError::Read(
            "null is not an object (evaluating 'reservations[input.requestId]')".into(),
        )),
    }
}

#[allow(clippy::result_unit_err)] // mirrors JS reservations read contract
pub fn read_reservations_raw(ctx: &Ctx) -> Result<Value, ()> {
    let path = root(ctx).join("requests.json");
    let Ok(bytes) = fs::read(path) else {
        return Ok(json!({}));
    };
    quoted::parse_file(&bytes).map_err(|_| ())
}

fn needs_core(bytes: &[u8]) -> bool {
    let escaped = bytes
        .windows(3)
        .any(|w| w[0] == b'\\' && w[1] == b'u' && matches!(w[2], b'd' | b'D'));
    escaped || matches!(quoted::parse_file(bytes), Err(e) if e == quoted::NESTING_FALLBACK)
}

pub fn read_stored_terminal(ctx: &Ctx, id: &str) -> Result<Map<String, Value>, CoreError> {
    read_stored(ctx, id)
}

pub fn read_terminal_list(ctx: &Ctx) -> Result<Vec<Value>, CoreError> {
    let base = root(ctx);
    if fs::read_dir(&base).is_err() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&base).into_iter().flatten().flatten() {
        let id = entry.file_name().to_string_lossy().into_owned();
        if !terminal_id(&id) {
            continue;
        }
        let path = entry.path().join("record.json");
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if needs_core(&bytes) {
            continue;
        }
        let Ok(Value::Object(record)) = quoted::parse_file(&bytes) else {
            continue;
        };
        if record.get("id").and_then(Value::as_str) != Some(id.as_str())
            || record.get("state").and_then(Value::as_str) == Some("closed")
        {
            continue;
        }
        if presentation(ctx, &id).is_ok() {
            out.push(presentation(ctx, &id)?);
        }
    }
    out.sort_by(|a, b| {
        a["createdAt"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&b["createdAt"].as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(out)
}

pub struct NativeParts;

impl NativeParts {
    pub async fn list(ctx: &Ctx) -> Result<Value, CoreError> {
        read_terminal_list(ctx).map(Value::Array)
    }

    pub fn live(ctx: &Ctx) -> Value {
        json!({"live": live_terminal_count(ctx)})
    }

    pub fn present(ctx: &Ctx, id: &str) -> Result<Value, CoreError> {
        presentation(ctx, id)
    }

    pub fn start(ctx: &Ctx, id: &str) -> Result<Value, CoreError> {
        start_reserved_shell(ctx, id)
    }

    pub async fn stop(ctx: &Ctx, id: &str) -> Result<Value, CoreError> {
        stop_terminal_session(ctx, id).await?;
        Ok(json!({"stopped": true}))
    }

    pub fn shell(ctx: &Ctx) -> Value {
        json!({"argv": shell_argv(ctx)})
    }
}

pub async fn create_action_terminal(
    ctx: &Ctx,
    request_id: &str,
    title: &str,
    cwd: &str,
    argv: Vec<String>,
    env: Option<BTreeMap<String, String>>,
) -> Result<Value, CoreError> {
    create_shell_or_action(ctx, request_id, title, cwd, argv, env, "action").await
}

async fn create_shell_or_action(
    ctx: &Ctx,
    request_id: &str,
    title: &str,
    cwd: &str,
    argv: Vec<String>,
    env: Option<BTreeMap<String, String>>,
    kind: &str,
) -> Result<Value, CoreError> {
    if executor_session(ctx, &ctx.home, || providers(ctx)) {
        return Err(CoreError::new(
            pacer_foundation::api::Code::NotAllowed,
            "Executor sessions cannot manage general terminals",
        ));
    }
    let cwd = canonical_directory(cwd)?;
    let details = quoted::stringify(&json!({
        "kind": kind,
        "title": title,
        "cwd": cwd,
        "argv": argv,
        "env": env,
    }));
    let payload: String = Sha256::digest(details.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();

    let mut failure: Option<String> = None;
    let presented = {
        let reservations_raw = read_reservations_raw(ctx).unwrap_or_else(|_| json!({}));
        let prior = reservation_get(&reservations_raw, request_id)
            .map_err(|error| internal(error.message()))?;
        if let Some(prior) = prior {
            if prior.get("payload").and_then(Value::as_str) != Some(payload.as_str()) {
                return Err(CoreError::new(
                    pacer_foundation::api::Code::Conflict,
                    "Terminal request ID was used with different details",
                ));
            }
            let id = prior["id"].as_str().unwrap_or_default();
            let stored = read_stored(ctx, id)?;
            if stored.get("state").and_then(Value::as_str) == Some("failed") {
                let refused = CoreError::new(
                    pacer_foundation::api::Code::Conflict,
                    "Terminal launch failed; start a new request",
                );
                return Err(match stored.get("error").and_then(Value::as_str) {
                    Some(error) => refused.hint(error),
                    None => refused,
                });
            }
            return presentation(ctx, id);
        }
        if live_terminal_count(ctx) >= MAX_LIVE as usize {
            return Err(CoreError::new(
                pacer_foundation::api::Code::NotAllowed,
                "Too many live terminals; close one before opening another",
            ));
        }
        let base = ensure_root(ctx)?;
        let id = new_id();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(base.join(&id))
            .map_err(internal)?;
        let record = quoted::from_utf8(json!({
            "id": id,
            "kind": kind,
            "title": title,
            "cwd": cwd,
            "createdAt": ctx.now,
            "rev": 1,
            "state": "starting",
        }));
        let Value::Object(mut record) = record else {
            return Err(internal("terminal record is not an object"));
        };
        write_stored(ctx, &id, &record)?;
        let updated = reservation_set(
            &reservations_raw,
            request_id,
            json!({"payload": payload, "id": id}),
        )
        .map_err(|error| internal(error.message()))?;
        let text = quoted::stringify(&updated);
        write_private(&base.join("requests.json"), text.as_bytes()).map_err(internal)?;
        let launch_env = launch_env(ctx, &argv, env.as_ref(), kind == "shell");
        let spec = RunSpec {
            dir: base.join(&id),
            cwd: PathBuf::from(&cwd),
            argv: argv.clone(),
            env: launch_env,
            session: Some(SessionMode::Interactive),
            terminal: true,
            ..RunSpec::default()
        };
        let started = start_run(&spec);
        let error = match &started {
            Ok(_) => None,
            Err(message) => Some(message.clone()),
        };
        if let Some(message) = error {
            record.insert("state".into(), json!("failed"));
            record.insert("error".into(), quoted::from_utf8(json!(message)));
            write_stored(ctx, &id, &record)?;
            failure = Some(message);
        } else {
            record.insert("state".into(), json!("running"));
            write_stored(ctx, &id, &record)?;
        }
        presentation(ctx, &id)?
    };

    if let Some(error) = failure {
        return Err(CoreError::new(
            pacer_foundation::api::Code::NotAllowed,
            "Could not start terminal",
        )
        .hint(error));
    }
    Ok(presented)
}

fn ensure_root(ctx: &Ctx) -> Result<PathBuf, CoreError> {
    let path = root(ctx);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)
        .map_err(internal)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).map_err(internal)?;
    Ok(path)
}
