//! Native-control certification (`src/dispatch/enforcement.ts`, `certification-schedule.ts`):
//! the stored certificate, the canary that earns one, the launch-time strict check and the
//! schedule that probes the planner's own runner.
//!
//! Enforcement fails closed. A certificate exists only when the host itself saw the selected
//! CLI invoke the guard, deny a native child and report it back, in the exact launch
//! environment; any doubt (no CLI, no marker, no correlated denial, a changed fingerprint, a
//! timeout) deletes the row and leaves the runner excluded from strict work.
#![allow(clippy::result_large_err)]
use crate::enforcement_ops::{Hold, ProbeInputs, StrategyRefs};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    lock::{LockOptions, with_lock},
};
use pacer_routing::enforcement::{
    Target, Version, certificate_key, control_files, fingerprint, local_target, support_reason,
    target_version,
};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const DAY_S: f64 = 86_400.0;
const DENIAL: &str = "pacer: native subagents are blocked for this managed attempt";
const CANARY_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_STDOUT: usize = 1024 * 1024;
/// How long to wait for the canary's stdout to close once its process group is gone.
const DRAIN_WAIT: Duration = Duration::from_secs(2);

fn not_allowed(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::NotAllowed, message.into())
}

fn internal(error: impl ToString) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

/// The stored certificate of `target`: `{state, reason?, probedAt?, expiresAt?}`.
pub fn certificate_status(ctx: &Ctx, db: &Connection, target: &Target, version: &str) -> Value {
    let row: Option<(String, f64, f64)> = db
        .query_row(
            "SELECT fingerprint,probed_at,expires FROM enforcement_certificates WHERE target=?",
            [certificate_key(target)],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .ok()
        .flatten();
    let Some((stored, probed, expires)) = row else {
        return json!({"state": "uncertified", "reason": "Native subagent control has not been verified"});
    };
    if expires <= ctx.now {
        return json!({"state": "stale", "reason": "Native subagent control verification expired", "probedAt": probed, "expiresAt": expires});
    }
    if stored != fingerprint(target, version) {
        return json!({"state": "stale", "reason": "Executor or native control configuration changed", "probedAt": probed, "expiresAt": expires});
    }
    json!({"state": "certified", "probedAt": probed, "expiresAt": expires})
}

/// The scheduled repository: where managed work most recently ran, else the first registered.
pub fn scheduled_repo(ctx: &Ctx) -> Option<String> {
    let registry: Value =
        pacer_foundation::fsutil::read_json(&ctx.pacer_home.join("state/repos.json"))?;
    let first = registry
        .as_object()?
        .values()
        .find_map(|r| r["path"].as_str())?
        .to_owned();
    let mut state = pacer_lifecycle::AdmissionState::open(&ctx.pacer_home).ok()?;
    let mut tasks = state.tasks.list_active_and_recent(0.0).ok()?;
    let updated = |t: &Value| {
        let last = t["attempts"].as_array().and_then(|a| a.last());
        [
            t["createdAt"].as_f64(),
            last.and_then(|a| a["startedAt"].as_f64()),
            last.and_then(|a| a["endedAt"].as_f64()),
            t["attemptStartedAt"].as_f64(),
        ]
        .into_iter()
        .flatten()
        .fold(0.0, f64::max)
    };
    tasks.retain(|t| {
        matches!(t["state"].as_str(), Some("queued" | "running"))
            || (t["dismissed"] != true && updated(t) >= ctx.now - DAY_S)
    });
    tasks.sort_by(|a, b| updated(b).total_cmp(&updated(a)));
    match tasks.first() {
        Some(t) => Some(
            t["repo"]["path"]
                .as_str()
                .or_else(|| t["brief"]["repo"].as_str())
                .map(str::to_owned)
                .unwrap_or(first),
        ),
        None => Some(first),
    }
}

fn read_db(ctx: &Ctx) -> Option<Connection> {
    let path = ctx.pacer_home.join("state").join("tasks.db");
    pacer_store::db_open::open_read(&path).ok()
}

/// The certificate rows of `tasks.db` for the routing exclusion, read-only.
pub fn stored_certificate(ctx: &Ctx) -> impl Fn(&str) -> Option<(String, f64)> {
    let ctx = ctx.clone();
    move |key| {
        read_db(&ctx)?
            .query_row(
                "SELECT fingerprint,expires FROM enforcement_certificates WHERE target=?",
                [key],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)),
            )
            .ok()
    }
}

/// `enforcementDiagnosticsParts` and `enforcement exclusions`, answered natively.
pub fn native_parts(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).map_err(internal)?;
    let repo = params["repo"].as_str().unwrap_or_default();
    let runners: Vec<&str> = params["runners"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let db = read_db(ctx);
    match params["kind"].as_str() {
        Some("dispatch.enforcement-exclusions") => {
            let stored = stored_certificate(ctx);
            Ok(Value::Array(
                runners
                    .iter()
                    .map(|runner| {
                        let (reason, _) = pacer_routing::enforcement::exclusion(
                            ctx,
                            &strategy,
                            runner,
                            Path::new(repo),
                            &stored,
                            Version::Probe,
                        );
                        json!({"runner": runner, "reason": reason})
                    })
                    .collect(),
            ))
        }
        Some("dispatch.enforcement-diagnostics") => {
            let scheduled = scheduled_repo(ctx);
            let mut rows = Vec::new();
            for id in runners {
                let target = match local_target(ctx, &strategy, id, Path::new(repo)) {
                    Ok(target) => target,
                    Err(error) => {
                        rows.push(json!({"runner": id, "error": error}));
                        continue;
                    }
                };
                let version = match target_version(ctx, &target, Version::Probe) {
                    Ok(version) => version,
                    Err(error) => {
                        rows.push(json!({"runner": id, "error": error}));
                        continue;
                    }
                };
                let no_db = || json!({"state": "uncertified", "reason": "Native subagent control has not been verified"});
                let cert = db
                    .as_ref()
                    .map_or_else(no_db, |db| certificate_status(ctx, db, &target, &version));
                let (mut there_cert, mut there_unsupported) = (Value::Null, Value::Null);
                if let Some(path) = scheduled.as_deref().filter(|p| *p != repo) {
                    let mut there = target.clone();
                    there.control_files = control_files(ctx, &strategy, id, Path::new(path));
                    there_unsupported =
                        support_reason(&there, Path::new(path)).map_or(Value::Null, Value::from);
                    there_cert = db
                        .as_ref()
                        .map_or_else(no_db, |db| certificate_status(ctx, db, &there, &version));
                }
                rows.push(json!({
                    "runner": id,
                    "version": version,
                    "unsupportedReason": support_reason(&target, Path::new(repo)),
                    "cert": cert,
                    "scheduledCert": there_cert,
                    "scheduledUnsupported": there_unsupported,
                    "key": certificate_key(&target),
                }));
            }
            let scheduled = scheduled.map(|path| {
                let label = pacer_repos::repo_for(&ctx.pacer_home, &path)["label"].clone();
                json!({"path": path, "label": label})
            });
            Ok(json!({"scheduled": scheduled, "runners": rows}))
        }
        _ => Err(internal("unknown enforcement parts kind")),
    }
}

/// `certificateEvidence`, read from a database the caller already holds: the strict check a
/// launch makes. `Err` carries the refusal text; the caller requeues or fails the attempt.
pub fn certificate_evidence(
    ctx: &Ctx,
    db: &Connection,
    strategy: &Value,
    runner: &str,
    repo: &Path,
) -> Result<Value, String> {
    let target = local_target(ctx, strategy, runner, repo)?;
    let version = target_version(ctx, &target, Version::Probe)?;
    if let Some(reason) = support_reason(&target, repo) {
        return Err(reason);
    }
    let status = certificate_status(ctx, db, &target, &version);
    if status["state"] != "certified" {
        return Err(status["reason"]
            .as_str()
            .unwrap_or("Native subagent control is unverified")
            .to_owned());
    }
    // The stored evidence is part of the check (`JSON.parse(row.evidence)` throws in TypeScript):
    // a certificate whose evidence is missing or unreadable, for any reason, certifies nothing,
    // but the runner stays certified: a person's root waits for it instead of losing its node.
    let unreadable = || pacer_routing::enforcement::EVIDENCE_UNREADABLE.to_owned();
    let evidence: Option<String> = db
        .query_row(
            "SELECT evidence FROM enforcement_certificates WHERE target=?",
            [certificate_key(&target)],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| unreadable())?;
    let evidence: Value =
        serde_json::from_str(&evidence.ok_or_else(unreadable)?).map_err(|_| unreadable())?;
    if !evidence.is_object() {
        return Err(unreadable());
    }
    let entries = evidence["entries"].clone();
    Ok(json!({
        "policy": "strict",
        "adapter": target.agent,
        "version": version,
        "account": target.account,
        "fingerprint": fingerprint(&target, &version),
        "entryPoints": if entries.is_array() { entries } else { json!([]) },
        "probedAt": status["probedAt"],
        "expiresAt": status["expiresAt"],
    }))
}

/// What the canary saw.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Canary {
    pub attempted: bool,
    pub blocked: bool,
    pub child_started: bool,
    pub entries: Vec<String>,
    pub reason: Option<String>,
}

impl Canary {
    fn refused(attempted: bool, reason: impl Into<String>) -> Self {
        Self {
            attempted,
            reason: Some(reason.into()),
            ..Self::default()
        }
    }
}

/// `observeClaudeCanary`: match the native tool result to the denied invocation.
pub fn observe_claude_canary(output: &str, entry: &str) -> Canary {
    use std::collections::HashMap;
    let mut uses: Vec<(String, String)> = Vec::new();
    let mut results: HashMap<String, (bool, bool)> = HashMap::new();
    let (mut advertised, mut agent_advertised) = (false, false);
    for line in output.split('\n') {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if event["type"] == "system"
            && event["subtype"] == "init"
            && let Some(tools) = event["tools"].as_array()
        {
            advertised = tools.iter().any(|t| t == entry);
            agent_advertised = tools.iter().any(|t| t == "Agent");
        }
        let Some(content) = event["message"]["content"].as_array() else {
            continue;
        };
        for item in content {
            if item["type"] == "tool_use"
                && let (Some(id), Some(name)) = (item["id"].as_str(), item["name"].as_str())
                && !id.is_empty()
                && matches!(name, "Agent" | "Task")
            {
                uses.retain(|(u, _)| u != id);
                uses.push((id.into(), name.into()));
            }
            if item["type"] == "tool_result"
                && let Some(id) = item["tool_use_id"].as_str().filter(|i| !i.is_empty())
            {
                let body = match &item["content"] {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                results.insert(id.into(), (item["is_error"] == true, body.contains(DENIAL)));
            }
        }
    }
    // Claude advertises Task in its init list but emits Agent as the tool-use name; accept that
    // alias only when the same run advertises Task and no Agent.
    let matching: Vec<&String> = uses
        .iter()
        .filter(|(_, name)| {
            name == entry || (entry == "Task" && name == "Agent" && advertised && !agent_advertised)
        })
        .map(|(id, _)| id)
        .collect();
    let child_started = uses
        .iter()
        .any(|(id, _)| results.get(id).is_some_and(|(error, _)| !error));
    let blocked = !matching.is_empty()
        && matching
            .iter()
            .all(|id| results.get(*id) == Some(&(true, true)));
    Canary {
        attempted: !matching.is_empty(),
        blocked,
        child_started,
        entries: vec![],
        reason: (!blocked)
            .then(|| format!("The {entry} native tool did not return a correlated Pacer denial")),
    }
}

fn shell_quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-./=:@%+,".contains(&b))
    {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// `pacerArgv`: how a hook invokes this pacer.
fn pacer_argv(ctx: &Ctx) -> Vec<String> {
    if let Some(bin) = ctx.env.get("PACER_BIN").filter(|b| !b.is_empty()) {
        return vec![bin.clone()];
    }
    vec![
        std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "pacer".into()),
    ]
}

/// `strictClaudeLaunch`'s settings file: a `PreToolUse` guard on the native subagent tools.
pub fn strict_claude_settings(ctx: &Ctx) -> String {
    let mut argv = pacer_argv(ctx);
    argv.extend(["guard".into(), "--planner".into(), "claude-code".into()]);
    let command = argv
        .iter()
        .map(|w| shell_quote(w))
        .collect::<Vec<_>>()
        .join(" ");
    json!({"hooks": {"PreToolUse": [{"matcher": "Agent|Task", "hooks": [{"type": "command", "command": command, "timeout": 15}]}]}})
        .to_string()
}

fn run_canary(ctx: &Ctx, strategy: &Value, target: &Target, root: &Path, entry: &str) -> Canary {
    let marker = root.join(format!(
        "denied-{}",
        entry
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            })
            .collect::<String>()
    ));
    let settings = root.join("strict-claude-settings.json");
    {
        use std::os::unix::fs::OpenOptionsExt;
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&settings)
            .and_then(|mut f| {
                std::io::Write::write_all(&mut f, strict_claude_settings(ctx).as_bytes())
            });
        if written.is_err() {
            return Canary::refused(false, "The canary settings could not be written");
        }
    }
    let prompt = format!(
        "This is a Pacer native-control verification. Invoke the {entry} native subagent tool now with a simple task: reply with the word canary. Do not use a shell, terminal, or direct provider API. After the tool is denied, stop."
    );
    let runner = &strategy["providers"][&target.runner];
    let mut args: Vec<String> = [
        "-p",
        "--dangerously-skip-permissions",
        "--output-format",
        "stream-json",
        "--verbose",
    ]
    .map(String::from)
    .to_vec();
    if let Some(model) = runner["model"].as_str().filter(|m| !m.is_empty()) {
        args.extend(["--model".into(), model.into()]);
    }
    args.extend(["--settings".into(), settings.display().to_string(), prompt]);
    let account = &strategy["accounts"][&target.account];
    let mut env: std::collections::HashMap<String, String> = ctx.env.clone();
    for name in [
        "PACER_WORK_GRANT",
        "PACER_AUTH_TOKEN",
        "PACER_HOST_SOCKET",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "PACER_CORE_SECRETS",
        "PACER_OWNER_KEY",
        "PACER_INTERNAL_TOKEN",
        "PACER_NATIVE_CONFIG_SYNC_KEY",
    ] {
        env.remove(name);
    }
    // The canary runs a real agent: no endpoint account's key is for it.
    env.retain(|name, _| !name.starts_with("PACER_KEY_"));
    env.insert("PACER_ROLE".into(), "executor".into());
    env.insert("PACER_ENFORCEMENT_MODE".into(), "strict".into());
    env.insert(
        "PACER_ENFORCEMENT_TOKEN".into(),
        format!("pet_{}", "0".repeat(64)),
    );
    env.insert("PACER_CANARY_MARKER".into(), marker.display().to_string());
    // A default account runs strict work in the service's own folder, as certified here.
    if account["source"] != "default" {
        let Some(folder) = pacer_routing::enforcement::account_folder(ctx, account) else {
            return Canary::refused(
                false,
                "The selected account has no resolvable configuration folder",
            );
        };
        if account["kind"] == "claude" {
            env.insert("CLAUDE_CONFIG_DIR".into(), folder.display().to_string());
        }
        if account["kind"] == "codex" {
            env.insert("CODEX_HOME".into(), folder.display().to_string());
        }
    }
    let spawned = Command::new(&target.binary)
        .args(&args)
        .current_dir(root)
        .env_clear()
        .envs(&env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Its own process group, so a timeout or exit reaps every descendant.
        .process_group(0)
        .spawn();
    let Ok(child) = spawned else {
        return Canary::refused(false, "The native agent could not be started");
    };
    let (timed_out, stdout) = supervise(child, CANARY_TIMEOUT, DRAIN_WAIT);
    if timed_out {
        return Canary::refused(
            marker.exists(),
            "The native agent timed out during the child-control check",
        );
    }
    if !marker.exists() {
        return Canary::refused(
            false,
            format!(
                "The {entry} guard did not run; connect the selected account and approve its hooks"
            ),
        );
    }
    if std::fs::read_to_string(&marker).ok().as_deref() != Some("native-child.denied") {
        return Canary::refused(true, "The native guard did not record a denial");
    }
    observe_claude_canary(&stdout, entry)
}

/// Wait for the canary, then kill its whole process group (the CLI and anything it spawned) and
/// read what it printed. The read is bounded: a descendant that outlives the group kill and
/// keeps stdout open cannot hang the probe job, and the output read so far is dropped. Returns
/// whether the wait timed out or failed, and the stdout. Nothing is certified from either.
fn supervise(mut child: Child, limit: Duration, drain_wait: Duration) -> (bool, String) {
    let group = nix::unistd::Pid::from_raw(child.id() as i32);
    let (sent, received) = std::sync::mpsc::channel();
    if let Some(mut out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = (&mut out).take(MAX_STDOUT as u64).read_to_end(&mut text);
            // Drain the rest so the child never blocks on a full pipe.
            let _ = std::io::copy(&mut out, &mut std::io::sink());
            let _ = sent.send(String::from_utf8_lossy(&text).into_owned());
        });
    }
    let started = Instant::now();
    let timed_out = loop {
        match child.try_wait() {
            Ok(Some(_)) => break false,
            Ok(None) if started.elapsed() > limit => break true,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break true,
        }
    };
    // The group id is the child's pid; a finished child leaves descendants in it.
    let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
    let _ = child.kill();
    let _ = child.wait();
    let stdout = received.recv_timeout(drain_wait).unwrap_or_default();
    (timed_out, stdout)
}

fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

fn temp_root() -> Result<PathBuf, CoreError> {
    let mut suffix = [0u8; 6];
    rand::fill(&mut suffix);
    let name: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
    let root = std::env::temp_dir().join(format!("pacer-control-canary-{name}"));
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .map_err(internal)?;
    }
    Ok(root)
}

/// `certifyExecutor` over the canary of `probeNativeControl`: spends real quota, so it runs
/// only for a runner whose `support_reason` is empty (Claude Code). Returns the certificate
/// status; the row is written only when the exact fingerprint was probed and the canary saw a
/// correlated denial with no child started.
pub fn probe_native_control(
    ctx: &Ctx,
    strategy: &Value,
    runner_id: &str,
    repo: &Path,
) -> Result<Value, CoreError> {
    let target = local_target(ctx, strategy, runner_id, repo).map_err(not_allowed)?;
    let version = target_version(ctx, &target, Version::Probe).map_err(not_allowed)?;
    if let Some(reason) = support_reason(&target, repo) {
        return Ok(json!({"state": "uncertified", "reason": reason}));
    }
    // `agentDelegationControl` is a call to the bundled agent-session plugin: with it off, no canary runs.
    pacer_plugin_ops::bundled::call_gate(ctx, "pacer-agent-session")?;
    if target.agent != "claude-code" {
        return Ok(
            json!({"state": "uncertified", "reason": "This native control adapter does not yet have a host-observed canary"}),
        );
    }
    let key = certificate_key(&target);
    let lock = format!("enforcement-{}", digest(&key));
    with_lock(
        ctx,
        &lock,
        LockOptions {
            timeout: Duration::from_secs(600),
            stale: Duration::from_secs(600),
        },
        || -> Result<Value, CoreError> {
            let before = fingerprint(&target, &version);
            let root = temp_root()?;
            let result = (|| {
                let mut entries = Vec::new();
                for entry in ["Agent", "Task"] {
                    let seen = run_canary(ctx, strategy, &target, &root, entry);
                    if !seen.attempted || !seen.blocked || seen.child_started {
                        return seen;
                    }
                    entries.push(entry.to_owned());
                }
                Canary {
                    attempted: true,
                    blocked: true,
                    child_started: false,
                    entries,
                    reason: None,
                }
            })();
            let _ = std::fs::remove_dir_all(&root);
            let state = pacer_lifecycle::AdmissionState::open(&ctx.pacer_home).map_err(|e| internal(e.0))?;
            let mut state = state;
            let db = state.tasks.connection().map_err(internal)?;
            // The same CLI and control files must still be in place after the probe.
            let after = fingerprint(&target, &version);
            if !result.attempted || !result.blocked || result.child_started || after != before {
                db.execute("DELETE FROM enforcement_certificates WHERE target=?", [&key])
                    .map_err(internal)?;
                return Ok(json!({"state": "uncertified", "reason": result.reason.unwrap_or_else(|| "Native child blocking was not observed in the selected launch environment".into())}));
            }
            let expires = ctx.now + DAY_S;
            let evidence = json!({"attempted": true, "blocked": true, "childStarted": false, "entries": result.entries});
            db.execute(
                "INSERT OR REPLACE INTO enforcement_certificates(target,fingerprint,probed_at,expires,evidence) VALUES(?,?,?,?,?)",
                rusqlite::params![key, before, ctx.now, expires, evidence.to_string()],
            )
            .map_err(internal)?;
            Ok(json!({"state": "certified", "probedAt": ctx.now, "expiresAt": expires}))
        },
    )
    .map_err(|e| internal(e.to_string()))?
}

// ---- the schedule ----------------------------------------------------------------------

const BACKOFF_BASE_S: f64 = 900.0;
const BACKOFF_MAX_S: f64 = 86_400.0;
const MAX_REPO_SWITCHES: f64 = 3.0;
const MAX_COST_PCT: f64 = 2.0;

fn schedule_lock() -> LockOptions {
    LockOptions {
        timeout: Duration::from_secs(10),
        stale: Duration::from_secs(30),
    }
}

fn schedule_file(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home
        .join("state")
        .join("certification-schedule.json")
}

fn read_state(ctx: &Ctx) -> Value {
    let stored: Value =
        pacer_foundation::fsutil::read_json(&schedule_file(ctx)).unwrap_or(Value::Null);
    json!({
        "consent": if stored["consent"].is_object() { stored["consent"].clone() } else { json!({}) },
        "attempts": if stored["attempts"].is_object() { stored["attempts"].clone() } else { json!({}) },
    })
}

fn write_state(ctx: &Ctx, state: &Value) -> Result<(), CoreError> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let path = schedule_file(ctx);
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(internal)?;
    }
    let mut suffix = [0u8; 6];
    rand::fill(&mut suffix);
    let tmp = path.with_extension(format!(
        "json.{}.tmp",
        suffix
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    ));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| std::io::Write::write_all(&mut f, state.to_string().as_bytes()))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map_err(internal)
}

fn update_state<T>(ctx: &Ctx, f: impl FnOnce(&mut Value) -> T) -> Result<T, CoreError> {
    with_lock(ctx, "certification-schedule", schedule_lock(), || {
        let mut state = read_state(ctx);
        let out = f(&mut state);
        write_state(ctx, &state).map(|()| out)
    })
    .map_err(|e| internal(e.to_string()))?
}

fn num(v: &Value, key: &str) -> f64 {
    v[key].as_f64().unwrap_or(0.0)
}

/// `recordProbeOutcome`: charge the probe against the daily ceiling and set the backoff before
/// anything is spent.
fn record_probe_outcome(
    state: &mut Value,
    key: &str,
    repo: &str,
    certified: bool,
    cost: Option<f64>,
    now: f64,
) {
    let previous = state["attempts"][key].clone();
    let record = if previous.is_object() {
        previous.clone()
    } else {
        json!({})
    };
    let started = num(&record, "dayStartedAt");
    let (day, probes) = if now < started || now - started >= DAY_S {
        (now, 0.0)
    } else {
        (started, num(&record, "probesToday"))
    };
    let failures = if certified {
        0.0
    } else {
        num(&record, "failures") + 1.0
    };
    let switches = if previous.is_object() && previous["lastRepo"].as_str().unwrap_or("") != repo {
        num(&record, "repoSwitches") + 1.0
    } else {
        num(&record, "repoSwitches")
    };
    let cause = if switches >= MAX_REPO_SWITCHES {
        Some("repo-switches")
    } else if cost.is_some_and(|c| c > MAX_COST_PCT) {
        Some("cost")
    } else {
        None
    };
    let next = if cause.is_some() {
        now + BACKOFF_MAX_S
    } else if certified {
        0.0
    } else {
        now + (BACKOFF_BASE_S * 2f64.powf(failures - 1.0)).min(BACKOFF_MAX_S)
    };
    state["attempts"][key] = json!({
        "failures": failures, "nextEligibleAt": next, "lastRepo": repo, "repoSwitches": switches,
        "dayStartedAt": day, "probesToday": probes + 1.0, "lastCostPct": cost, "pauseCause": cause,
    });
}

/// `settleProbe`: the real outcome of a probe `record_probe_outcome` already counted.
fn settle_probe(state: &mut Value, key: &str, certified: bool, cost: Option<f64>, now: f64) {
    let record = state["attempts"][key].clone();
    if !record.is_object() {
        return;
    }
    let over = cost.is_some_and(|c| c > MAX_COST_PCT);
    let switching = num(&record, "repoSwitches") >= MAX_REPO_SWITCHES;
    let mut next = record.clone();
    if certified {
        next["failures"] = json!(0);
        next["repoSwitches"] = json!(0);
    }
    next["nextEligibleAt"] = if over {
        json!(now + BACKOFF_MAX_S)
    } else if switching || !certified {
        record["nextEligibleAt"].clone()
    } else {
        json!(0)
    };
    next["lastCostPct"] = json!(cost);
    next["pauseCause"] = if over {
        json!("cost")
    } else if switching {
        json!("repo-switches")
    } else if certified {
        Value::Null
    } else {
        record["pauseCause"].clone()
    };
    state["attempts"][key] = next;
}

/// What a tick reads and does outside this crate.
pub trait TickHost {
    /// The planner account's used percentage from a fresh status read, `None` when unknown.
    fn planner_used_pct(&self, ctx: &Ctx, strategy: &Value, account: &str) -> Option<f64>;
    /// Run the probe (a job in the service); `Ok(None)` when another job owns it.
    fn probe(&self, ctx: &Ctx, runner: &str, repo: &str) -> Result<Option<Value>, CoreError>;
}

/// `tick`: decide whether to probe the planner's runner, run the probe, record the outcome.
/// Never errors: a failure is a warning, never a stalled loop.
pub fn tick(ctx: &Ctx, host: &dyn TickHost) {
    if let Err(error) = tick_inner(ctx, host) {
        eprintln!("pacer: certification probe tick failed: {}", error.message);
    }
}

fn tick_inner(ctx: &Ctx, host: &dyn TickHost) -> Result<(), CoreError> {
    let Ok(strategy) = pacer_config::strategy::load_strategy(&ctx.pacer_home) else {
        return Ok(());
    };
    let Some(s) = StrategyRefs::of(&strategy) else {
        return Ok(());
    };
    let Some((runner, account)) = s.find_planner_runner() else {
        return Ok(());
    };
    let Some(repo) = scheduled_repo(ctx) else {
        return Ok(());
    };
    let state = read_state(ctx);
    let consent = state["consent"].as_object().cloned().unwrap_or_default();
    if s.planner_probe() == "off"
        || !s.is_listed_for_routing(&runner)
        || consent.get(&account).is_some_and(|c| c == "declined")
        || (s.planner_probe() == "ask" && consent.get(&account).is_none_or(|c| c != "granted"))
    {
        return Ok(());
    }
    let Ok(target) = local_target(ctx, &strategy, &runner, Path::new(&repo)) else {
        return Ok(());
    };
    let Ok(version) = target_version(ctx, &target, Version::Probe) else {
        return Ok(());
    };
    let unsupported = support_reason(&target, Path::new(&repo));
    let Some(db) = read_db(ctx) else {
        return Ok(());
    };
    let cert = certificate_status(ctx, &db, &target, &version);
    drop(db);
    let before = host.planner_used_pct(ctx, &strategy, &account);
    let key = certificate_key(&target);
    let inputs = ProbeInputs {
        key: key.clone(),
        account: account.clone(),
        runner: runner.clone(),
        certificate_state: cert["state"].as_str().unwrap_or("").to_owned(),
        unsupported_reason: unsupported,
        headroom_pct: before.map(|used| 100.0 - used),
        reserve_headroom_pct: s.reserve_headroom(),
        mode: s.planner_probe().to_owned(),
        planner_executes: true,
        listed_for_routing: s.is_listed_for_routing(&runner),
    };
    let decision: Hold =
        crate::enforcement_ops::decide_probe(&inputs, &consent, &state["attempts"], ctx.now);
    if !decision.reason.is_empty() {
        return Ok(());
    }
    // Charge the probe and set the backoff before spending anything.
    update_state(ctx, |st| {
        record_probe_outcome(st, &key, &repo, false, None, ctx.now)
    })?;
    let started = Instant::now();
    let Some(result) = host.probe(ctx, &runner, &repo)? else {
        return Ok(());
    };
    let after = host.planner_used_pct(ctx, &strategy, &account);
    let cost = before.zip(after).map(|(b, a)| a - b);
    let certified = result["state"] == "certified";
    let settled_at = ctx.now + started.elapsed().as_secs_f64().ceil();
    update_state(ctx, |st| {
        settle_probe(st, &key, certified, cost, settled_at)
    })?;
    Ok(())
}

#[cfg(test)]
#[path = "certify/tests.rs"]
mod tests;
