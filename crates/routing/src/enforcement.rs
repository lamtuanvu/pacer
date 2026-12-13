//! The enforcement exclusion (`src/dispatch/enforcement.ts`): whether a runner may take strict
//! work, from its installed CLI, the support for native child control and the stored
//! certificate.
//!
//! Previews read the certificate; they never write one. Certification is S1.14's. Every attempt
//! is headless over a structured protocol (R38), so the interactive-launch refusal of the
//! PTY era no longer exists. The certificate fingerprint is this build's own: a certificate a
//! TypeScript release stored reads as changed and is refused until certified again.
use crate::runner::resolve_runner;
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const FINGERPRINT_SCHEMA: &str = "native-control-rs-1";
const LAUNCH_MODE: &str = "headless";

/// How a runner's CLI version is learned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    /// Run `--version` (preview): the answer fills the in-process cache.
    Probe,
    /// Read the in-process cache only (explain): an unchecked CLI is `unverified`.
    CachedOnly,
}

/// A resolved strict-control target without its version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub runner: String,
    pub account: String,
    pub agent: String,
    pub binary: PathBuf,
    pub control_files: Vec<PathBuf>,
}

fn which(ctx: &Ctx, command: &str) -> Option<PathBuf> {
    ctx.env.get("PATH")?.split(':').find_map(|dir| {
        if dir.is_empty() || !Path::new(dir).is_absolute() {
            return None;
        }
        let file = Path::new(dir).join(command);
        let meta = std::fs::metadata(&file).ok()?;
        (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then_some(file)
    })
}

pub fn account_folder(ctx: &Ctx, account: &Value) -> Option<PathBuf> {
    let home = account["home"].as_str().filter(|h| !h.is_empty())?;
    let expanded = match home.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            format!("{}{rest}", ctx.home.to_string_lossy())
        }
        _ => home.to_owned(),
    };
    Some(PathBuf::from(expanded))
}

/// `controlFilesFor`: the native control files a probe of `runner` in `repo` depends on.
pub fn control_files(ctx: &Ctx, strategy: &Value, runner_id: &str, repo: &Path) -> Vec<PathBuf> {
    let runner = &strategy["runners"][runner_id];
    let agent = runner["agent"].as_str().unwrap_or("");
    let account = &strategy["accounts"][runner["account"].as_str().unwrap_or("")];
    let folder = account_folder(ctx, account).unwrap_or_else(|| {
        ctx.home.join(if agent == "claude-code" {
            ".claude".to_owned()
        } else {
            format!(".{agent}")
        })
    });
    match agent {
        "claude-code" => vec![
            folder.join("settings.json"),
            repo.join(".claude/settings.json"),
            repo.join(".claude/settings.local.json"),
        ],
        "codex" => vec![folder.join("hooks.json"), repo.join(".codex/hooks.json")],
        "cursor" => vec![folder.join("hooks.json"), repo.join(".cursor/hooks.json")],
        _ => {
            let dir = ctx
                .env
                .get("XDG_CONFIG_HOME")
                .filter(|d| !d.is_empty())
                .map_or_else(|| ctx.home.join(".config"), PathBuf::from)
                .join("opencode");
            let jsonc = dir.join("opencode.jsonc");
            vec![
                if jsonc.exists() {
                    jsonc
                } else {
                    dir.join("opencode.json")
                },
                repo.join("opencode.json"),
                repo.join("opencode.jsonc"),
            ]
        }
    }
}

/// `localTarget`: the target for `runner_id`, or the refusal text. Spawns nothing.
pub fn local_target(
    ctx: &Ctx,
    strategy: &Value,
    runner_id: &str,
    repo: &Path,
) -> Result<Target, String> {
    let runner = &strategy["runners"][runner_id];
    if runner.is_null()
        || strategy["providers"][runner_id].is_null()
        || crate::runner::truthy(&runner["host"])
    {
        return Err("Strict native control requires a local executor".into());
    }
    let agent = runner["agent"].as_str().unwrap_or("");
    let command = match agent {
        "claude-code" => "claude",
        "codex" => "codex",
        "cursor" => "cursor-agent",
        "opencode" => "opencode",
        _ => return Err(format!("No native control adapter for {agent}")),
    };
    let binary = which(ctx, command).ok_or_else(|| format!("Executor {agent} is not installed"))?;
    let account = runner["account"].as_str().unwrap_or("");
    if strategy["accounts"][account].is_null() {
        return Err("Executor account is unavailable".into());
    }
    Ok(Target {
        runner: runner_id.to_owned(),
        account: account.to_owned(),
        agent: agent.to_owned(),
        binary,
        control_files: control_files(ctx, strategy, runner_id, repo),
    })
}

fn checked_versions() -> &'static Mutex<HashMap<String, String>> {
    static CACHE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

fn version_key(binary: &Path) -> String {
    let mtime =
        std::fs::metadata(binary).map_or(0, |m| m.mtime_nsec() / 1_000_000 + m.mtime() * 1000);
    format!("{}:{mtime}", binary.display())
}

/// The first `\d+(\.\d+){1,3}(-[A-Za-z0-9]+)?` in `text`.
fn parse_version(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        if bytes[start].is_ascii_digit() {
            let mut end = start;
            let mut groups = 0;
            loop {
                let digits = bytes[end..]
                    .iter()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                end += digits;
                if bytes.get(end) == Some(&b'.')
                    && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)
                    && groups < 3
                {
                    groups += 1;
                    end += 1;
                } else {
                    break;
                }
            }
            if groups >= 1 {
                if bytes.get(end) == Some(&b'-')
                    && bytes.get(end + 1).is_some_and(u8::is_ascii_alphanumeric)
                {
                    end += 1;
                    end += bytes[end..]
                        .iter()
                        .take_while(|b| b.is_ascii_alphanumeric())
                        .count();
                }
                return Some(text[start..end].to_owned());
            }
            start = end.max(start + 1);
        } else {
            start += 1;
        }
    }
    None
}

fn run_version(ctx: &Ctx, binary: &Path) -> Option<String> {
    let mut child = Command::new(binary)
        .arg("--version")
        .env_clear()
        .envs(ctx.env.iter())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
                return status.success().then(|| parse_version(&out)).flatten();
            }
            Ok(None) if started.elapsed() > Duration::from_secs(5) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => return None,
        }
    }
}

enum Resolved {
    Version(String),
    Unverified(String),
    Refused(String),
}

fn resolve_version(ctx: &Ctx, target: &Target, how: Version) -> Resolved {
    let key = version_key(&target.binary);
    let cache = checked_versions();
    if how == Version::CachedOnly {
        let known = cache.lock().ok().and_then(|c| c.get(&key).cloned());
        return known.map_or_else(
            || Resolved::Unverified(target.agent.clone()),
            Resolved::Version,
        );
    }
    match run_version(ctx, &target.binary) {
        Some(version) => {
            if let Ok(mut cache) = cache.lock() {
                cache.insert(key, version.clone());
            }
            Resolved::Version(version)
        }
        None => Resolved::Refused(format!("Could not verify {} version", target.agent)),
    }
}

/// `resolveEnforcementTarget`'s version step: the CLI version, or the refusal text.
pub fn target_version(ctx: &Ctx, target: &Target, how: Version) -> Result<String, String> {
    match resolve_version(ctx, target, how) {
        Resolved::Version(version) => Ok(version),
        Resolved::Unverified(agent) => Err(format!(
            "{agent} version has not been checked in this process"
        )),
        Resolved::Refused(reason) => Err(reason),
    }
}

/// `probeSupportReason`: why no certificate can exist for this target in `repo`.
pub fn support_reason(target: &Target, repo: &Path) -> Option<String> {
    match target.agent.as_str() {
        "codex" => Some("Native subagent control: Codex tool-result observation is not implemented for this CLI version".into()),
        "cursor" => Some("Cursor has not proven that subagentStart denial prevents child startup".into()),
        "opencode" => Some("OpenCode permission denial needs a host-observed native canary".into()),
        _ if target.control_files.iter().any(|f| f.starts_with(repo) && f.exists()) => {
            Some("Project-level native control overrides need an exact-environment canary".into())
        }
        _ => None,
    }
}

fn file_identity(path: &Path) -> Value {
    match std::fs::metadata(path) {
        Ok(meta) => json!([
            std::fs::canonicalize(path)
                .map_or_else(|_| path.display().to_string(), |p| p.display().to_string()),
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime() as f64 * 1000.0 + (meta.mtime_nsec() / 1_000_000) as f64
        ]),
        Err(_) => json!([path.display().to_string(), "missing"]),
    }
}

/// The fingerprint a certificate must match: the CLI, its identity and the control files.
pub fn fingerprint(target: &Target, version: &str) -> String {
    let files: Vec<Value> = target
        .control_files
        .iter()
        .map(|f| file_identity(f))
        .collect();
    let text = json!([
        FINGERPRINT_SCHEMA,
        target.agent,
        version,
        LAUNCH_MODE,
        file_identity(&target.binary),
        files
    ])
    .to_string();
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The certificate key (`[runner, account, launchMode]` as JSON text).
pub fn certificate_key(target: &Target) -> String {
    json!([target.runner, target.account, LAUNCH_MODE]).to_string()
}

#[derive(Debug, Clone, PartialEq)]
pub enum Certificate {
    Certified,
    /// `uncertified` or `stale`, with the reason.
    Refused(&'static str),
}

/// The stored certificate for a target key as `(fingerprint, expires)`, read from
/// `enforcement_certificates` by the caller's read-only store; `None` when there is no table
/// or no row. A function, not the store itself: the store lives in `pacer-dispatch`, which
/// shares this crate's layer.
pub type StoredCertificate<'a> = &'a dyn Fn(&str) -> Option<(String, f64)>;

/// `certificateStatus`, read-only.
pub fn certificate(
    ctx: &Ctx,
    target: &Target,
    version: &str,
    stored: StoredCertificate<'_>,
) -> Certificate {
    const MISSING: &str = "Native subagent control has not been verified";
    let Some((stored, expires)) = stored(&certificate_key(target)) else {
        return Certificate::Refused(MISSING);
    };
    if expires <= ctx.now {
        return Certificate::Refused("Native subagent control verification expired");
    }
    if stored != fingerprint(target, version) {
        return Certificate::Refused("Executor or native control configuration changed");
    }
    Certificate::Certified
}

/// `enforcementExclusion` and `enforcementExclusionCached`: `(reason, unverified agent)`.
pub fn exclusion(
    ctx: &Ctx,
    strategy: &Value,
    runner_id: &str,
    repo: &Path,
    stored: StoredCertificate<'_>,
    how: Version,
) -> (Option<String>, Option<String>) {
    let id = resolve_runner(strategy, runner_id)
        .and_then(|r| r["id"].as_str())
        .unwrap_or(runner_id);
    let target = match local_target(ctx, strategy, id, repo) {
        Ok(target) => target,
        Err(reason) => return (Some(reason), None),
    };
    let version = match resolve_version(ctx, &target, how) {
        Resolved::Version(version) => version,
        Resolved::Unverified(agent) => return (None, Some(agent)),
        Resolved::Refused(reason) => return (Some(reason), None),
    };
    if let Some(reason) = support_reason(&target, repo) {
        return (Some(reason), None);
    }
    match certificate(ctx, &target, &version, stored) {
        Certificate::Certified => (None, None),
        Certificate::Refused(reason) => (Some(reason.to_owned()), None),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::collections::HashMap as Map;

    fn strategy() -> Value {
        json!({
            "accounts": {"claude": {"name": "claude", "kind": "claude"}, "codex": {"name": "codex", "kind": "codex"}},
            "providers": {"claude-code": {}, "codex": {}, "codex@box": {}},
            "runners": {
                "claude-code": {"id": "claude-code", "agent": "claude-code", "account": "claude"},
                "codex": {"id": "codex", "agent": "codex", "account": "codex"},
                "codex@box": {"id": "codex@box", "agent": "codex", "account": "codex", "host": "box"},
                "agy": {"id": "agy", "agent": "agy", "account": "codex"}},
            "runnerAliases": {},
        })
    }

    fn setup(dir: &Path, stub_version: &str) -> Ctx {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        for name in ["claude", "codex"] {
            let path = bin.join(name);
            std::fs::write(&path, format!("#!/bin/sh\necho {stub_version}\n")).expect("stub");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let env = Map::from([("PATH".to_owned(), bin.display().to_string())]);
        Ctx::with(dir.into(), dir.join(".pacer"), env, 100.0)
    }

    /// The certificate rows of the sandbox's task database, as a read-only store would give them.
    fn store(ctx: &Ctx) -> impl Fn(&str) -> Option<(String, f64)> {
        let path = ctx.pacer_home.join("state").join("tasks.db");
        move |key| {
            let db = rusqlite::Connection::open_with_flags(
                &path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .ok()?;
            db.query_row(
                "SELECT fingerprint, expires FROM enforcement_certificates WHERE target=?",
                [key],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?)),
            )
            .ok()
        }
    }

    #[test]
    fn versions_parse_like_the_regular_expression() {
        assert_eq!(
            parse_version("claude 2.1.281 (Claude Code)").as_deref(),
            Some("2.1.281")
        );
        assert_eq!(
            parse_version("v1.2-beta3 rest").as_deref(),
            Some("1.2-beta3")
        );
        assert_eq!(
            parse_version("build 7 then 3.4.5.6.7").as_deref(),
            Some("3.4.5.6")
        );
        assert_eq!(parse_version("no digits"), None);
        assert_eq!(parse_version("only 12"), None);
    }

    #[test]
    fn the_refusals_come_in_target_order() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = setup(dir.path(), "1.0.0");
        let repo = dir.path().join("repo");
        let s = strategy();
        let st = store(&ctx);
        let why = |id: &str, how| exclusion(&ctx, &s, id, &repo, &st, how).0;
        assert_eq!(
            why("codex@box", Version::Probe).as_deref(),
            Some("Strict native control requires a local executor")
        );
        assert_eq!(
            why("agy", Version::Probe).as_deref(),
            Some("Strict native control requires a local executor")
        );
        let mut no_provider = s.clone();
        no_provider["providers"] = json!({});
        assert_eq!(
            exclusion(&ctx, &no_provider, "codex", &repo, &st, Version::Probe)
                .0
                .as_deref(),
            Some("Strict native control requires a local executor")
        );
        let mut s2 = s.clone();
        s2["providers"]["agy"] = json!({});
        assert_eq!(
            exclusion(&ctx, &s2, "agy", &repo, &st, Version::Probe)
                .0
                .as_deref(),
            Some("No native control adapter for agy")
        );
        let empty = Ctx::with(dir.path().into(), ctx.pacer_home.clone(), Map::new(), 100.0);
        assert_eq!(
            exclusion(&empty, &s, "claude-code", &repo, &st, Version::Probe)
                .0
                .as_deref(),
            Some("Executor claude-code is not installed")
        );
    }

    #[test]
    fn codex_is_unsupported_and_claude_is_unverified_until_certified() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = setup(dir.path(), "2.0.1");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        let s = strategy();
        let st = store(&ctx);
        let (reason, unverified) = exclusion(&ctx, &s, "codex", &repo, &st, Version::Probe);
        assert!(reason.is_some_and(|r| r.contains("Codex tool-result observation")));
        assert_eq!(unverified, None);
        let (reason, _) = exclusion(&ctx, &s, "claude-code", &repo, &st, Version::Probe);
        assert_eq!(
            reason.as_deref(),
            Some("Native subagent control has not been verified")
        );
        // The probe filled the cache: the cached form now reads the same.
        let (reason, unverified) =
            exclusion(&ctx, &s, "claude-code", &repo, &st, Version::CachedOnly);
        assert_eq!(
            reason.as_deref(),
            Some("Native subagent control has not been verified")
        );
        assert_eq!(unverified, None);
    }

    #[test]
    fn an_unchecked_cli_is_unverified_in_the_cached_form() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = setup(dir.path(), "3.1.4");
        let repo = dir.path().join("repo");
        let st = store(&ctx);
        let (reason, unverified) = exclusion(
            &ctx,
            &strategy(),
            "claude-code",
            &repo,
            &st,
            Version::CachedOnly,
        );
        assert_eq!((reason, unverified.as_deref()), (None, Some("claude-code")));
        let broken = setup(dir.path(), "nothing");
        let (reason, _) = exclusion(
            &broken,
            &strategy(),
            "claude-code",
            &repo,
            &st,
            Version::Probe,
        );
        assert_eq!(
            reason.as_deref(),
            Some("Could not verify claude-code version")
        );
    }

    #[test]
    fn a_stored_certificate_counts_only_while_unexpired_and_unchanged() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = setup(dir.path(), "4.0.0");
        let repo = dir.path().join("repo");
        let s = strategy();
        let target = local_target(&ctx, &s, "claude-code", &repo).expect("target");
        let mut tasks = pacer_store::TaskStore::open(&ctx.pacer_home).expect("tasks");
        let conn = tasks.connection().expect("connection");
        conn.execute_batch("CREATE TABLE IF NOT EXISTS enforcement_certificates(target TEXT PRIMARY KEY, fingerprint TEXT, probed_at REAL, expires REAL, evidence TEXT)").expect("table");
        let put = |fp: &str, expires: f64| {
            conn.execute(
                "INSERT OR REPLACE INTO enforcement_certificates VALUES(?,?,?,?,?)",
                rusqlite::params![certificate_key(&target), fp, 1.0, expires, "{}"],
            )
            .expect("row");
        };
        let ask = || exclusion(&ctx, &s, "claude-code", &repo, &store(&ctx), Version::Probe).0;
        put(&fingerprint(&target, "4.0.0"), 200.0);
        assert_eq!(ask(), None);
        put(&fingerprint(&target, "4.0.0"), 50.0);
        assert_eq!(
            ask().as_deref(),
            Some("Native subagent control verification expired")
        );
        put("other", 200.0);
        assert_eq!(
            ask().as_deref(),
            Some("Executor or native control configuration changed")
        );
        std::fs::create_dir_all(repo.join(".claude")).expect("dir");
        std::fs::write(repo.join(".claude/settings.json"), "{}").expect("settings");
        assert_eq!(
            ask().as_deref(),
            Some("Project-level native control overrides need an exact-environment canary")
        );
    }
}
