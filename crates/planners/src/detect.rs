//! `agent.detect`: which agent CLIs are on `PATH`, their versions and install hints
//! (`src/install/detection.ts`, `planner.detect` of `plugins/pacer-planners`, the build-CLI
//! identity of `src/exec/cursor-cli.ts`).
//!
//! The probe policy and the hour-long cache stay byte-compatible with the TypeScript host: the
//! cache file name hashes `JSON.stringify([binaries, PATH, host])`, so a changed `PATH` or a
//! different binary is a different file, and either runtime reads what the other wrote.
use crate::check::{Detected, detect, install_hint};
use crate::external;
use crate::lease::ProviderLane;
use pacer_agent_connect::engine::which;
use pacer_agent_connect::plan::{CmdResult, CommandRunner};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const CACHE_S: f64 = 3600.0;
const PLANNER_PROBE: Duration = Duration::from_secs(5);
const BUILD_PROBE: Duration = Duration::from_secs(3);
/// `AGENT_BINS`, in declaration order.
const AGENTS: [(&str, &[&str]); 4] = [
    ("claude-code", &["claude"]),
    ("codex", &["codex"]),
    ("cursor", &["cursor-agent", "cursor"]),
    ("opencode", &["opencode"]),
];

fn received(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// `z.object({host: id.optional()})`, where `id` is a string of 1 to 128 UTF-16 units.
fn host_param(params: &Value) -> Result<Option<String>, CoreError> {
    let invalid = |message: String| CoreError::new(Code::InvalidInput, message);
    let map = match params {
        Value::Null => return Ok(None),
        Value::Object(map) => map,
        other => {
            return Err(invalid(format!(
                "params: Invalid input: expected object, received {}",
                received(other)
            )));
        }
    };
    match map.get("host") {
        None => Ok(None),
        Some(Value::String(host)) => match host.encode_utf16().count() {
            0 => Err(invalid(
                "host: Too small: expected string to have >=1 characters".into(),
            )),
            n if n > 128 => Err(invalid(
                "host: Too big: expected string to have <=128 characters".into(),
            )),
            _ => Ok(Some(host.clone())),
        },
        Some(other) => Err(invalid(format!(
            "host: Invalid input: expected string, received {}",
            received(other)
        ))),
    }
}

/// The captured output of a probe that exited 0 within the deadline and the output cap.
fn run_probe(path: &str, args: &[&str], ctx: &Ctx, limit: Duration, cap: usize) -> Option<String> {
    let mut child = Command::new(path)
        .args(args)
        .current_dir(&ctx.home)
        .env_clear()
        .env("HOME", &ctx.home)
        .env("PATH", ctx.env.get("PATH").map_or("", String::as_str))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.by_ref().take(cap as u64 + 1).read_to_end(&mut out);
                let _ = std::io::copy(&mut pipe, &mut std::io::sink());
            }
            out
        })
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let (out, err) = (out.join().ok()?, err.join().ok()?);
    (status.success() && out.len() <= cap && err.len() <= cap).then(|| {
        format!(
            "{}\n{}",
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(&err)
        )
    })
}

/// `^\d{4}\.\d{2}\.\d{2}-[0-9a-f]{7,40}$` (case-insensitive).
fn is_cursor_version(banner: &str) -> bool {
    let b = banner.as_bytes();
    let digits = |s: &[u8]| s.iter().all(u8::is_ascii_digit);
    b.len() >= 18
        && b.len() <= 51
        && digits(&b[0..4])
        && b[4] == b'.'
        && digits(&b[5..7])
        && b[7] == b'.'
        && digits(&b[8..10])
        && b[10] == b'-'
        && b[11..].iter().all(u8::is_ascii_hexdigit)
}

/// `^grok ([12]\.\d{1,5}\.\d{1,5})(?: \([\w .,\-]{1,80}\))?(?: \[unified\])?$` (case-insensitive):
/// the version, when the banner is a Grok Build one.
fn grok_version(banner: &str) -> Option<String> {
    let rest = banner
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("grok "))?;
    let _ = rest;
    let rest = &banner[5..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(rest.len());
    let (version, mut tail) = rest.split_at(end);
    let parts: Vec<&str> = version.split('.').collect();
    let ok = parts.len() == 3
        && matches!(parts[0], "1" | "2")
        && parts[1..]
            .iter()
            .all(|p| (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()));
    if !ok {
        return None;
    }
    if let Some(open) = tail.strip_prefix(" (") {
        let close = open.find(')')?;
        let inner = &open[..close];
        let fits = (1..=80).contains(&inner.chars().count())
            && inner
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ' ' | '.' | ',' | '-'));
        if !fits {
            return None;
        }
        tail = &open[close + 1..];
    }
    let tail = tail.strip_prefix(" [unified]").unwrap_or(tail);
    tail.is_empty().then(|| version.to_string())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Product {
    Cursor,
    Grok,
}

struct Build {
    path: String,
    version: String,
}

/// `resolveBuildVersion`: the first candidate (by canonical path) whose banner names the wanted
/// product; for Cursor, a Grok binary answers when nothing better is found.
fn resolve_build(ctx: &Ctx, want: Product) -> Option<(Product, Build)> {
    let search = ctx.env.get("PATH").map_or("", String::as_str);
    let names: &[&str] = match want {
        Product::Grok => &["grok", "cursor-agent", "agent"],
        Product::Cursor => &["cursor-agent", "agent"],
    };
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut migrated = None;
    for name in names {
        let Some(path) = which(name, search) else {
            continue;
        };
        let Ok(canonical) = std::fs::canonicalize(&path) else {
            continue;
        };
        if seen.contains(&canonical) {
            continue;
        }
        seen.push(canonical);
        let Some(banner) = run_probe(&path, &["--version"], ctx, BUILD_PROBE, 4096) else {
            continue;
        };
        let banner = banner.trim();
        let found = if is_cursor_version(banner) {
            Some((Product::Cursor, banner.to_string()))
        } else {
            grok_version(banner).map(|v| (Product::Grok, v))
        };
        let Some((kind, version)) = found else {
            continue;
        };
        if kind == want {
            return Some((kind, Build { path, version }));
        }
        if want == Product::Cursor && kind == Product::Grok && migrated.is_none() {
            migrated = Some((kind, Build { path, version }));
        }
    }
    migrated
}

fn row(d: &Detected) -> Value {
    json!({
        "agent": d.agent,
        "found": d.found,
        "version": d.version,
        "path": d.path,
        "install_hint": d.install_hint,
    })
}

type Binary = Option<(&'static str, String)>;

/// The first name of each agent found on `PATH` (none at all for a named host).
fn binaries(ctx: &Ctx, host: Option<&str>) -> Vec<Binary> {
    let search = ctx.env.get("PATH").map_or("", String::as_str);
    AGENTS
        .iter()
        .map(|(_, names)| {
            if host.is_some() {
                return None;
            }
            names
                .iter()
                .find_map(|name| which(name, search).map(|path| (*name, path)))
        })
        .collect()
}

/// One planner row per agent: found on `PATH`, its version where the agent is probed.
fn planner_rows(ctx: &Ctx, binaries: &[Binary]) -> Vec<Value> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = AGENTS
            .iter()
            .zip(binaries)
            .map(|((agent, _), binary)| {
                scope.spawn(move || {
                    let found = binary.as_ref().map(|(n, p)| (*n, p.as_str()));
                    row(&detect(agent, found, &|| {
                        let (_, path) = binary.as_ref()?;
                        let out = run_probe(path, &["--version"], ctx, PLANNER_PROBE, 1 << 20)?;
                        Some((0, out, String::new()))
                    }))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or(Value::Null))
            .collect()
    })
}

fn cache_path(ctx: &Ctx, binaries: &[Binary], host: Option<&str>) -> PathBuf {
    let key: Vec<Value> = binaries
        .iter()
        .map(|b| {
            b.as_ref().map_or(
                Value::Null,
                |(name, path)| json!({"name": name, "path": path}),
            )
        })
        .collect();
    let text = json!([key, ctx.env.get("PATH"), host]).to_string();
    ctx.pacer_home.join("cache").join(format!(
        "agent-detect-{}.json",
        hex::encode(Sha256::digest(text))
    ))
}

fn read_cache(file: &Path, now: f64) -> Option<Vec<Value>> {
    let cached: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    let age = now - cached.get("at")?.as_f64()?;
    if !(0.0..CACHE_S).contains(&age) {
        return None;
    }
    cached.get("rows")?.as_array().cloned()
}

/// Cache the planner rows. The data home is guarded like every other write of an install, so a
/// development build never writes the maintainer's real home; a refusal just skips the cache.
fn write_cache(ctx: &Ctx, file: &Path, rows: &[Value]) {
    let mut env = ctx.env.clone();
    env.insert("HOME".into(), ctx.home.to_string_lossy().into_owned());
    env.insert(
        "PACER_HOME".into(),
        ctx.pacer_home.to_string_lossy().into_owned(),
    );
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Ok(guard) = pacer_install::engine_guard(&env, &exe) else {
        return;
    };
    let body = json!({"at": ctx.now.floor() as i64, "rows": rows}).to_string();
    if let Some(dir) = file.parent()
        && guard.check_path(dir, "create a cache folder").is_ok()
    {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = pacer_install::atomic::write_atomic(&guard, file, body.as_bytes(), 0o600);
}

/// Where the planner rows come from: the compiled-in canonical bundle, or an installed planner
/// plugin (`detectAgents` asks the first plugin serving all four agents, bundle first).
#[derive(Clone, Copy)]
pub enum Source<'a> {
    Bundle,
    Provider(Option<&'a dyn ProviderLane>),
}

/// The version probe the host admits a provider's `planner.detect` to run.
struct ProbeRunner<'a>(&'a Ctx);

impl CommandRunner for ProbeRunner<'_> {
    fn run(&self, argv: &[String], _: &BTreeMap<String, String>) -> Result<CmdResult, String> {
        let (path, args) = argv.split_first().ok_or("no command")?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run_probe(path, &args, self.0, PLANNER_PROBE, 1 << 20)
            .map(|stdout| CmdResult {
                code: 0,
                stdout,
                stderr: String::new(),
            })
            .ok_or_else(|| "the probe failed".to_owned())
    }
}

/// The rows a provider answers, one `planner.detect` call per agent.
fn provider_rows(
    ctx: &Ctx,
    lane: Option<&dyn ProviderLane>,
    binaries: &[Binary],
) -> Result<Vec<Value>, CoreError> {
    let lane = lane.ok_or_else(|| {
        CoreError::new(
            Code::PluginUnavailable,
            "planner detection plugin unavailable",
        )
    })?;
    let provider = external::detection_provider(lane)?;
    let runner = ProbeRunner(ctx);
    std::thread::scope(|scope| {
        let handles: Vec<_> = AGENTS
            .iter()
            .zip(binaries)
            .map(|((agent, _), binary)| {
                let (provider, runner) = (&provider, &runner);
                scope.spawn(move || {
                    let found = binary.as_ref().map(|(n, p)| (*n, p.as_str()));
                    external::detect_row(ctx, lane, provider, agent, found, runner)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(CoreError::new(Code::Internal, "detection panicked")))
            })
            .collect()
    })
}

/// The public picker rows: the planner rows, Cursor's CLI identity from its banner, and the
/// executor-only Grok Build when one is installed.
pub fn detect_agents(ctx: &Ctx, host: Option<&str>) -> Vec<Value> {
    detect_agents_from(ctx, host, Source::Bundle).unwrap_or_default()
}

/// [`detect_agents`] with the planner rows from `source`.
pub fn detect_agents_from(
    ctx: &Ctx,
    host: Option<&str>,
    source: Source<'_>,
) -> Result<Vec<Value>, CoreError> {
    let found = binaries(ctx, host);
    let file = cache_path(ctx, &found, host);
    let mut rows = match read_cache(&file, ctx.now) {
        Some(rows) => rows,
        None => {
            let rows = match source {
                Source::Bundle => planner_rows(ctx, &found),
                Source::Provider(lane) => provider_rows(ctx, lane, &found)?,
            };
            if host.is_none() {
                write_cache(ctx, &file, &rows);
            }
            rows
        }
    };
    if host.is_some() {
        return Ok(rows);
    }
    let cursor = resolve_build(ctx, Product::Cursor);
    let grok = resolve_build(ctx, Product::Grok);
    let search = ctx.env.get("PATH").map_or("", String::as_str);
    let cursor_path = cursor
        .as_ref()
        .map(|(_, b)| b.path.clone())
        .or_else(|| which("cursor-agent", search));
    if let (Some(path), Some((_, build))) = (&cursor_path, &cursor) {
        for r in &mut rows {
            if r["agent"] == "cursor" {
                r["found"] = json!(true);
                r["path"] = json!(path);
                r["version"] = json!(build.version);
            }
        }
    }
    if let Some((_, build)) = grok {
        rows.push(json!({
            "agent": "grok",
            "found": true,
            "version": build.version,
            "path": build.path,
            "install_hint": "Install the Grok Build CLI",
        }));
    }
    Ok(rows)
}

/// The native `agent.detect` with the canonical bundle.
pub fn agent_detect(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    agent_detect_with(ctx, params, true, None)
}

/// The native `agent.detect`: the bundle's rows when it is on, otherwise an installed planner
/// plugin's (`lane`), and `plugin_unavailable` when there is none.
pub fn agent_detect_with(
    ctx: &Ctx,
    params: Value,
    bundle: bool,
    lane: Option<std::sync::Arc<dyn ProviderLane>>,
) -> OpFuture<'_> {
    Box::pin(async move {
        if ctx
            .env
            .get("PACER_ENFORCEMENT_TOKEN")
            .is_some_and(|token| !token.is_empty())
        {
            return Err(CoreError::new(
                Code::NotAllowed,
                "Enforcement identity only reports a native child denial",
            ));
        }
        let host = host_param(&params)?;
        let ctx = ctx.clone();
        tokio::task::spawn_blocking(move || {
            let source = if bundle {
                Source::Bundle
            } else {
                Source::Provider(lane.as_deref())
            };
            detect_agents_from(&ctx, host.as_deref(), source).map(Value::Array)
        })
        .await
        .map_err(|e| CoreError::new(Code::Internal, format!("agent detection failed: {e}")))?
    })
}

/// The install hint of one agent, for callers that render a row of their own.
pub fn hint(agent: &str) -> Option<&'static str> {
    install_hint(agent)
}
