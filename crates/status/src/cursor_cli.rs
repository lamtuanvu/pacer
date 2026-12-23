//! `resolveBuildCli` (`src/exec/cursor-cli.ts`): which executable the Cursor and Grok runners
//! use, and whether it really is that product (B2). A `cursor-agent` that exits 1 is not the
//! Cursor CLI, so the runner is not installed and is not ranked.
//!
//! Identities are cached for 60 s in `cache/cursor-identity-<key>.json`. A read-only or
//! cache-only status never starts a subprocess and never writes the cache.
//! Not ported: the Grok ACP sign-in probe (`src/exec/grok-auth.ts`); a Grok build whose help
//! advertises only `agent` reads as "authentication could not be verified" until S1.4.

use crate::login_path::on_path;
use pacer_foundation::Ctx;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const CACHE_S: f64 = 60.0;
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const SIGNED_OUT: &str = "Grok Build is signed out. Run grok login for this account.";
const AUTH: &str =
    "Grok Build authentication could not be verified. Run grok login for this account.";
const GROK_UNVERIFIED: &str = "Grok Build CLI identity could not be verified.";
const UNKNOWN: &str = "cursor-agent is not the Cursor CLI (found: unknown). Repoint it to Cursor.";
const UNVERIFIED: &str = "Could not verify the Cursor CLI with cursor-agent --version.";

pub fn is_cursor_family(agent: &str) -> bool {
    agent == "cursor" || agent == "grok"
}

/// What the probe learned about one executable.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Identity {
    pub path: Option<PathBuf>,
    /// `"cursor"` or `"grok"` when the banner said so.
    pub kind: Option<&'static str>,
    pub signed_in: Option<bool>,
    pub reason: Option<String>,
    pub observed_at: Option<f64>,
}

fn kind_name(kind: &str) -> Option<&'static str> {
    match kind {
        "cursor" => Some("cursor"),
        "grok" => Some("grok"),
        _ => None,
    }
}

fn missing(agent: &str) -> String {
    if agent == "cursor" {
        "cursor-agent was not found. Install the Cursor CLI.".into()
    } else {
        "Grok Build CLI was not found. Install grok.".into()
    }
}

fn candidates(ctx: &Ctx, login_path: Option<&str>, agent: &str) -> Vec<PathBuf> {
    let names: &[&str] = if agent == "grok" {
        &["grok", "cursor-agent", "agent"]
    } else {
        &["cursor-agent", "agent"]
    };
    let search = login_path
        .map(str::to_owned)
        .or_else(|| ctx.env.get("PATH").cloned())
        .unwrap_or_default();
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut out = Vec::new();
    for name in names {
        let Some(path) = on_path(&search, name) else {
            continue;
        };
        let Ok(canonical) = std::fs::canonicalize(&path) else {
            continue;
        };
        if !seen.contains(&canonical) {
            seen.push(canonical);
            out.push(path);
        }
    }
    out
}

/// Runs `path args` with a 3 s limit and a minimal environment; `None` on a non-zero exit,
/// a timeout or a spawn failure.
fn run(
    path: &Path,
    args: &[&str],
    cwd: &Path,
    env: &HashMap<String, String>,
    both: bool,
) -> Option<String> {
    let mut child = Command::new(path)
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let mut stderr = child.stderr.take()?;
    let readers = std::thread::spawn(move || {
        let (mut out, mut err) = (String::new(), String::new());
        let _ = (&mut stdout).take(65536).read_to_string(&mut out);
        let _ = (&mut stderr).take(4096).read_to_string(&mut err);
        (out, err)
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < PROBE_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let (out, err) = readers.join().ok()?;
    if !status.success() {
        return None;
    }
    // `--version` banners may land on either stream; the other probes read stdout only.
    Some(if both { format!("{out}\n{err}") } else { out })
}

fn banner_kind(banner: &str) -> Option<&'static str> {
    let banner = banner.trim();
    let cursor = Regex::new(r"(?i)^\d{4}\.\d{2}\.\d{2}-[0-9a-f]{7,40}$").ok()?;
    let grok = Regex::new(
        r"(?i)^grok ([12]\.\d{1,5}\.\d{1,5})(?: \([\w .,\-]{1,80}\))?(?: \[unified\])?$",
    )
    .ok()?;
    if cursor.is_match(banner) {
        Some("cursor")
    } else if grok.is_match(banner) {
        Some("grok")
    } else {
        None
    }
}

fn grok_identity(path: &Path, cwd: &Path, env: &HashMap<String, String>) -> Identity {
    let reason = |text: &str, signed_in: Option<bool>| Identity {
        kind: Some("grok"),
        signed_in,
        reason: Some(text.into()),
        ..Identity::default()
    };
    let Some(help) = run(path, &["--help"], cwd, env, false) else {
        return reason(AUTH, None);
    };
    let whoami = Regex::new(r"(?m)^\s+whoami(?:\s{2,}|$)").ok();
    if whoami.is_some_and(|re| re.is_match(&help)) {
        let status = run(path, &["whoami", "--format", "json"], cwd, env, false)
            .and_then(|text| serde_json::from_str::<Value>(text.trim()).ok());
        if let Some(status) = status {
            let authenticated = status.get("isAuthenticated").and_then(Value::as_bool);
            let word = status.get("status").and_then(Value::as_str);
            if authenticated == Some(true) && word == Some("authenticated") {
                return Identity {
                    kind: Some("grok"),
                    signed_in: Some(true),
                    ..Identity::default()
                };
            }
            if authenticated == Some(false) && word == Some("unauthenticated") {
                return reason(SIGNED_OUT, Some(false));
            }
        }
    } else if Regex::new(r"(?m)^\s+models\s{2,}")
        .ok()
        .is_some_and(|re| re.is_match(&help))
        && Regex::new(r"(?m)^\s+agent\s{2,}")
            .ok()
            .is_some_and(|re| re.is_match(&help))
        && run(path, &["models"], cwd, env, false)
            .is_some_and(|out| out.lines().any(|l| l == "You are not authenticated."))
    {
        return reason(SIGNED_OUT, Some(false));
    }
    reason(AUTH, None)
}

fn cached_identity(result: &Value, agent: &str, at: f64) -> Option<Identity> {
    let kind = result.get("kind").and_then(Value::as_str);
    let reason = result.get("reason").and_then(Value::as_str);
    match kind {
        Some("cursor") if agent == "cursor" && reason.is_none() => Some(Identity {
            kind: Some("cursor"),
            ..Identity::default()
        }),
        Some("grok") => {
            let signed_in = result.get("signedIn").and_then(Value::as_bool);
            Some(match signed_in {
                Some(true) if reason.is_none() => Identity {
                    kind: Some("grok"),
                    signed_in: Some(true),
                    observed_at: Some(at),
                    ..Identity::default()
                },
                Some(false) => Identity {
                    kind: Some("grok"),
                    signed_in: Some(false),
                    reason: Some(SIGNED_OUT.into()),
                    observed_at: Some(at),
                    ..Identity::default()
                },
                _ => Identity {
                    kind: Some("grok"),
                    reason: Some(AUTH.into()),
                    ..Identity::default()
                },
            })
        }
        _ => match reason {
            Some(r) if [UNKNOWN, UNVERIFIED, GROK_UNVERIFIED].contains(&r) => Some(Identity {
                reason: Some(r.into()),
                ..Identity::default()
            }),
            _ => None,
        },
    }
}

/// `cursorCliIdentity` for one executable. `probe` false: cache only, no subprocess, no write.
fn identity_of(
    ctx: &Ctx,
    path: &Path,
    env: &HashMap<String, String>,
    agent: &str,
    probe: bool,
) -> Identity {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(_) => {
            return Identity {
                reason: Some(missing(agent)),
                ..Identity::default()
            };
        }
    };
    let stamp = format!(
        "{}:{}:{}:{}:{}",
        meta.dev(),
        meta.ino(),
        meta.size(),
        meta.ctime_nsec() + meta.ctime() * 1_000_000_000,
        meta.mtime_nsec() + meta.mtime() * 1_000_000_000
    );
    let home = env
        .get("HOME")
        .cloned()
        .unwrap_or_else(|| ctx.home.to_string_lossy().into_owned());
    let mut probe_env: HashMap<String, String> = HashMap::from([
        ("HOME".into(), home.clone()),
        ("PATH".into(), env.get("PATH").cloned().unwrap_or_default()),
    ]);
    for name in [
        "XAI_API_KEY",
        "GROK_HOME",
        "CURSOR_CONFIG_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ] {
        if let Some(value) = env.get(name).filter(|v| !v.is_empty()) {
            probe_env.insert(name.into(), value.clone());
        }
    }
    let mut sorted: Vec<_> = probe_env.iter().collect();
    sorted.sort();
    let key = hex::encode(Sha256::digest(
        json!([path.to_string_lossy(), agent, sorted]).to_string(),
    ));
    let file = ctx
        .pacer_home
        .join("cache")
        .join(format!("cursor-identity-{key}.json"));
    let cached: Option<Value> = std::fs::read(&file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    if let Some(cached) = &cached
        && let (Some(at), Some(result)) = (cached["at"].as_f64(), cached.get("result"))
        && cached["identity"] == json!(stamp)
        && at <= ctx.now
        && ctx.now - at < CACHE_S
        && let Some(identity) = cached_identity(result, agent, at)
    {
        return identity;
    }
    if !probe {
        return Identity {
            reason: Some(if agent == "cursor" {
                "Cursor CLI identity has not been verified.".into()
            } else {
                "Grok Build CLI identity has not been verified.".into()
            }),
            ..Identity::default()
        };
    }
    let home_path = PathBuf::from(&home);
    let kind = run(
        path,
        &["--version"],
        &ctx.home,
        &HashMap::from([
            ("HOME".to_string(), ctx.home.to_string_lossy().into_owned()),
            (
                "PATH".to_string(),
                env.get("PATH").cloned().unwrap_or_default(),
            ),
        ]),
        true,
    )
    .map(|text| banner_kind(&text));
    let mut result = match kind {
        None => Identity {
            reason: Some(
                if agent == "cursor" {
                    UNVERIFIED
                } else {
                    GROK_UNVERIFIED
                }
                .into(),
            ),
            ..Identity::default()
        },
        Some(Some("grok")) => grok_identity(path, &home_path, &probe_env),
        Some(Some("cursor")) if agent == "cursor" => Identity {
            kind: Some("cursor"),
            ..Identity::default()
        },
        Some(_) => Identity {
            reason: Some(
                if agent == "cursor" {
                    UNKNOWN
                } else {
                    GROK_UNVERIFIED
                }
                .into(),
            ),
            ..Identity::default()
        },
    };
    {
        let doc = json!({"at": ctx.now, "identity": stamp, "result": {
            "kind": result.kind, "signedIn": result.signed_in, "reason": result.reason}});
        let _ = pacer_foundation::fsutil::write_json_atomic(&file, &doc);
    }
    if result.signed_in.is_some() {
        result.observed_at = Some(ctx.now);
    }
    result
}

/// `resolveBuildCli`: prefers a native installation, then a migrated alias; sign-in never
/// changes which product is selected.
pub fn resolve_build_cli(
    ctx: &Ctx,
    login_path: Option<&str>,
    env: &HashMap<String, String>,
    agent: &str,
    probe: bool,
) -> Identity {
    let mut migrated: Option<Identity> = None;
    let mut first_failure: Option<Identity> = None;
    for path in candidates(ctx, login_path, agent) {
        let mut identity = identity_of(ctx, &path, env, agent, probe);
        identity.path = Some(path);
        if identity.kind.and_then(kind_name) == kind_name(agent) {
            return identity;
        }
        if agent == "cursor" && identity.kind == Some("grok") && migrated.is_none() {
            migrated = Some(identity);
        } else if first_failure.is_none() {
            first_failure = Some(identity);
        }
    }
    migrated.or(first_failure).unwrap_or_else(|| Identity {
        reason: Some(missing(agent)),
        ..Identity::default()
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn stub(dir: &Path, name: &str, body: &str) {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn ctx(home: &Path, bin: &Path, now: f64) -> Ctx {
        Ctx::with(
            home.to_path_buf(),
            home.join(".pacer"),
            HashMap::from([(
                "PATH".to_string(),
                format!("{}:/usr/bin:/bin", bin.display()),
            )]),
            now,
        )
    }

    #[test]
    fn a_cursor_agent_that_exits_one_is_not_the_cursor_cli() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        stub(&bin, "cursor-agent", "exit 1");
        let ctx = ctx(dir.path(), &bin, 1000.0);
        let found = resolve_build_cli(&ctx, None, &ctx.env, "cursor", true);
        assert_eq!(found.kind, None);
        assert_eq!(found.reason.as_deref(), Some(UNVERIFIED));
        // Cached for 60 s: a read-only pass sees the same answer without probing.
        let again = resolve_build_cli(&ctx, None, &ctx.env, "cursor", false);
        assert_eq!(again.reason.as_deref(), Some(UNVERIFIED));
    }

    #[test]
    fn a_real_cursor_banner_is_accepted_and_read_only_never_probes() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        stub(&bin, "cursor-agent", "echo 2026.01.02-abcdef1");
        let ctx = ctx(dir.path(), &bin, 1000.0);
        let cold = resolve_build_cli(&ctx, None, &ctx.env, "cursor", false);
        assert!(cold.reason.unwrap().contains("not been verified"));
        assert!(!ctx.pacer_home.join("cache").exists(), "read-only wrote");
        let found = resolve_build_cli(&ctx, None, &ctx.env, "cursor", true);
        assert_eq!((found.kind, found.reason), (Some("cursor"), None));
        let later = Ctx::with(
            ctx.home.clone(),
            ctx.pacer_home.clone(),
            ctx.env.clone(),
            1030.0,
        );
        assert_eq!(
            resolve_build_cli(&later, None, &later.env, "cursor", false).kind,
            Some("cursor")
        );
        let expired = Ctx::with(
            ctx.home.clone(),
            ctx.pacer_home.clone(),
            ctx.env.clone(),
            1100.0,
        );
        assert_eq!(
            resolve_build_cli(&expired, None, &expired.env, "cursor", false).kind,
            None
        );
    }

    /// The sign-in check works from the CLI's own login, a home or a variable, and sees neither
    /// an endpoint account's key nor pacer's credentials.
    #[test]
    fn a_sign_in_probe_keeps_the_clis_own_login_and_gets_no_other_secret() {
        for login in ["variable", "home"] {
            let dir = tempfile::tempdir().unwrap();
            let bin = dir.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            stub(
                &bin,
                "grok",
                r#"case "$*" in
 --version) echo 'grok 1.0.0'; exit 0 ;;
esac
[ -z "$PACER_KEY_OTHER$PACER_AUTH_TOKEN$CLAUDECODE" ] || { echo leaked >> "$HOME/leaked"; exit 1; }
case "$*" in
 --help) printf 'Commands:\n  whoami   Show the account\n' ;;
 *) if [ "$XAI_API_KEY" = own-login ] || [ -f "$HOME/.grok/auth" ]
    then echo '{"isAuthenticated":true,"status":"authenticated"}'
    else echo '{"isAuthenticated":false,"status":"unauthenticated"}'; fi ;;
esac"#,
            );
            let ctx = ctx(dir.path(), &bin, 1000.0);
            let mut env = ctx.env.clone();
            for (name, value) in [
                ("HOME", dir.path().to_str().unwrap()),
                ("PACER_KEY_OTHER", "sk-other"),
                ("PACER_AUTH_TOKEN", "bearer"),
                ("CLAUDECODE", "1"),
            ] {
                env.insert(name.into(), value.into());
            }
            if login == "variable" {
                env.insert("XAI_API_KEY".into(), "own-login".into());
            } else {
                std::fs::create_dir(dir.path().join(".grok")).unwrap();
                std::fs::write(dir.path().join(".grok/auth"), "x").unwrap();
            }
            let found = resolve_build_cli(&ctx, None, &env, "grok", true);
            assert!(!dir.path().join("leaked").exists(), "a secret leaked");
            assert_eq!(found.signed_in, Some(true), "{login}: {:?}", found.reason);
        }
    }

    #[test]
    fn no_binary_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path(), dir.path(), 1.0);
        let found = resolve_build_cli(&ctx, None, &ctx.env, "grok", true);
        assert_eq!(found.path, None);
        assert!(found.reason.unwrap().contains("not found"));
    }
}
