//! The secrets a turn's redactor replaces exactly (`configuredSecrets` in `src/endpoints/keys.ts`): every endpoint
//! key pacer can read, wherever it is kept (the Keychain, `secrets/<name>.key` or an environment variable), plus the
//! service token. Only for redaction: the values are never logged or returned.
//!
//! A Keychain key is read with the macOS `security` tool found on the caller's own `PATH` (`ctx.env`), with a
//! cleared environment and a 10 s deadline, as `readKey` does. An unreadable key cannot leak, so a failure skips it.
//! The keys of a strategy are read side by side, and all of them within that one deadline, so a slow Keychain
//! delays a turn's start by at most 10 s however many accounts it holds.
use super::redact::Redactor;
use super::strategy::{self, entries};
use pacer_foundation::Ctx;
use serde_json::Value;
use std::{path::PathBuf, process::Stdio, time::Duration};

/// `validate`: an endpoint name pacer manages.
fn valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// `validate`: `keychain`, `file`, `none` or `env:<NAME>`.
fn valid_source(source: &str) -> bool {
    match source.strip_prefix("env:") {
        Some(var) => {
            var.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        None => matches!(source, "keychain" | "file" | "none"),
    }
}

/// The first executable `name` on the caller's `PATH`; none when the caller has no `PATH`.
fn on_path(ctx: &Ctx, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    ctx.env
        .get("PATH")?
        .split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join(name))
        .find(|path| {
            std::fs::metadata(path)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// `readKey(…, "keychain")`: the stored key, or none when it is missing (exit 44), unreadable or too slow.
async fn keychain_key(ctx: &Ctx, name: &str) -> Option<String> {
    let program = on_path(ctx, "security")?;
    let mut command = tokio::process::Command::new(program);
    command
        .args(["find-generic-password", "-s", "pacer", "-a"])
        .arg(format!("endpoint/{name}"))
        .arg("-w")
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for var in ["PATH", "HOME", "USER", "LOGNAME", "TMPDIR"] {
        if let Some(value) = ctx.env.get(var) {
            command.env(var, value);
        }
    }
    let output = tokio::time::timeout(Duration::from_secs(10), command.output())
        .await
        .ok()?
        .ok()?;
    if output.status.code() != Some(0) {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text);
    (!text.is_empty()).then(|| text.to_owned())
}

/// How long reading every key of a strategy may take, all together.
const KEYS_DEADLINE: Duration = Duration::from_secs(10);

/// `readKey`: the key under `source`, or none.
pub(crate) async fn read_key(ctx: &Ctx, name: &str, source: &str) -> Option<String> {
    if !valid_name(name) || !valid_source(source) || source == "none" {
        return None;
    }
    let key = if let Some(var) = source.strip_prefix("env:") {
        ctx.env.get(var).cloned()
    } else if source == "keychain" {
        keychain_key(ctx, name).await
    } else {
        std::fs::read_to_string(ctx.pacer_home.join("secrets").join(format!("{name}.key"))).ok()
    };
    key.filter(|k| !k.is_empty())
}

/// Every configured endpoint key pacer can read, plus the service token. Never log the result.
///
/// A key file written with a trailing newline or spaces also gives its trimmed value, so the key matches exactly as
/// it is sent (RUST-7: TypeScript matches only the raw file text).
pub async fn configured_secrets(ctx: &Ctx, strategy: &Value) -> Vec<String> {
    let mut reads = tokio::task::JoinSet::new();
    for (index, (name, account)) in entries(strategy.get("accounts")).into_iter().enumerate() {
        if account.get("kind").and_then(Value::as_str) != Some("endpoint")
            || !account
                .get("connection")
                .is_some_and(pacer_read_model::js::truth)
        {
            continue;
        }
        let source = account["connection"]["key"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let (ctx, name) = (ctx.clone(), name.clone());
        reads.spawn(async move {
            let key = read_key(&ctx, &name, &source).await;
            (index, source, key)
        });
    }
    let mut found = Vec::new();
    // Past the deadline the reads still running are dropped, and their `security` children killed with them.
    let _ = tokio::time::timeout(KEYS_DEADLINE, async {
        while let Some(read) = reads.join_next().await {
            if let Ok((index, source, Some(key))) = read {
                found.push((index, source, key));
            }
        }
    })
    .await;
    reads.abort_all();
    found.sort_by_key(|(index, ..)| *index);
    let mut out = Vec::new();
    for (_, source, key) in found {
        if source == "file" {
            let trimmed = key.trim_end();
            if !trimmed.is_empty() && trimmed.len() != key.len() {
                out.push(trimmed.to_owned());
            }
        }
        out.push(key);
    }
    if let Ok(token) = std::fs::read_to_string(ctx.pacer_home.join("token")) {
        let token = token.trim().to_owned();
        if !token.is_empty() {
            out.push(token);
        }
    }
    out
}

/// `redactorFor`: the redactor of everything a turn keeps or shows, over the configured keys and the home path.
/// A strategy that cannot be read still redacts by pattern, the service token and the home path.
pub async fn redactor_for(ctx: &Ctx) -> Redactor {
    let strategy = strategy::load(ctx).unwrap_or(Value::Null);
    Redactor::new(
        configured_secrets(ctx, &strategy).await,
        ctx.home.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;
    use std::{collections::HashMap, os::unix::fs::PermissionsExt};

    fn ctx(dir: &std::path::Path, env: &[(&str, &str)]) -> Ctx {
        let mut vars: HashMap<String, String> = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        vars.entry("PATH".into())
            .or_insert_with(|| dir.join("bin").display().to_string());
        Ctx::with(dir.join("home"), dir.join("pacer"), vars, 1.0)
    }

    /// A `security` stub on the test's own PATH: it records its argv and prints a fake key. No real Keychain.
    fn stub_security(dir: &std::path::Path, script: &str) {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = bin.join("security");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn strategy() -> Value {
        json!({"accounts": {
            "kc": {"kind": "endpoint", "connection": {"key": "keychain"}},
            "file-ep": {"kind": "endpoint", "connection": {"key": "file"}},
            "env-ep": {"kind": "endpoint", "connection": {"key": "env:EP_KEY"}},
            "none-ep": {"kind": "endpoint", "connection": {"key": "none"}},
            "Bad_Name": {"kind": "endpoint", "connection": {"key": "env:EP_KEY"}},
            "bad-source": {"kind": "endpoint", "connection": {"key": "env:1X"}},
            "claude": {"kind": "claude"}
        }})
    }

    #[tokio::test]
    async fn keys_from_the_keychain_a_file_and_the_environment_and_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls.log");
        stub_security(
            dir.path(),
            &format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\nif [ \"$5\" = endpoint/kc ]; then echo kc-secret-value; exit 0; fi\nexit 44\n",
                log.display()
            ),
        );
        let ctx = ctx(dir.path(), &[("EP_KEY", "env-secret-value")]);
        std::fs::create_dir_all(ctx.pacer_home.join("secrets")).unwrap();
        std::fs::write(ctx.pacer_home.join("secrets/file-ep.key"), "file-secret\n").unwrap();
        std::fs::write(ctx.pacer_home.join("token"), "service-token\n").unwrap();
        let mut keys = configured_secrets(&ctx, &strategy()).await;
        keys.sort();
        assert_eq!(
            keys,
            [
                "env-secret-value",
                "file-secret",
                "file-secret\n",
                "kc-secret-value",
                "service-token"
            ]
        );
        // Only the one Keychain account was asked for, by the exact item pacer stores.
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "find-generic-password -s pacer -a endpoint/kc -w\n"
        );
    }

    #[tokio::test]
    async fn a_missing_failing_or_absent_security_tool_skips_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path(), &[]);
        // No `security` on the caller's PATH at all.
        assert!(configured_secrets(&ctx, &strategy()).await.is_empty());
        stub_security(dir.path(), "#!/bin/sh\necho partial; exit 1\n");
        assert!(configured_secrets(&ctx, &strategy()).await.is_empty());
        stub_security(dir.path(), "#!/bin/sh\nexit 44\n");
        assert!(configured_secrets(&ctx, &strategy()).await.is_empty());
    }

    #[tokio::test]
    async fn the_redactor_replaces_a_keychain_key_exactly() {
        let dir = tempfile::tempdir().unwrap();
        stub_security(dir.path(), "#!/bin/sh\necho 'plain words key'\n");
        let mut ctx = ctx(dir.path(), &[]);
        // A plain home keeps the expected text short; a temp home is covered in redact_tests.
        ctx.home = "/home/person".into();
        std::fs::create_dir_all(&ctx.pacer_home).unwrap();
        std::fs::write(
            ctx.pacer_home.join("strategy.yaml"),
            "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\n  kc: {kind: endpoint, usage: unmetered, connection: {api: openai-compatible, base_url: \"http://127.0.0.1:1/v1\", key: keychain, models: [{id: m1, context: 1000, output: 100, tools: true}]}}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n",
        )
        .unwrap();
        assert!(
            strategy::load(&ctx).is_ok(),
            "{:?}",
            strategy::load(&ctx).err()
        );
        let redactor = redactor_for(&ctx).await;
        let home = ctx.home.display().to_string();
        assert_eq!(
            redactor.text(&format!("use plain words key in {home}/x")),
            "use [redacted] in ~/x"
        );
    }

    #[tokio::test]
    async fn a_key_file_with_a_trailing_newline_is_matched_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = ctx(dir.path(), &[]);
        ctx.home = "/home/person".into();
        std::fs::create_dir_all(ctx.pacer_home.join("secrets")).unwrap();
        std::fs::write(
            ctx.pacer_home.join("secrets/file-ep.key"),
            "zq-file-key-value \n",
        )
        .unwrap();
        let strategy =
            json!({"accounts": {"file-ep": {"kind": "endpoint", "connection": {"key": "file"}}}});
        let keys = configured_secrets(&ctx, &strategy).await;
        assert!(keys.contains(&"zq-file-key-value".to_owned()), "{keys:?}");
        let redactor = Redactor::new(keys, "/home/person".into());
        assert_eq!(
            redactor.text("use zq-file-key-value here"),
            "use [redacted] here"
        );
    }

    #[tokio::test]
    async fn slow_keychain_reads_run_side_by_side() {
        let dir = tempfile::tempdir().unwrap();
        stub_security(dir.path(), "#!/bin/sh\nsleep 1\necho \"key-for-$5\"\n");
        let ctx = ctx(dir.path(), &[]);
        let accounts: serde_json::Map<String, Value> = (0..6)
            .map(|i| {
                (
                    format!("kc{i}"),
                    json!({"kind": "endpoint", "connection": {"key": "keychain"}}),
                )
            })
            .collect();
        let started = std::time::Instant::now();
        let keys = configured_secrets(&ctx, &json!({"accounts": accounts})).await;
        assert_eq!(keys.len(), 6, "{keys:?}");
        assert_eq!(keys[0], "key-for-endpoint/kc0");
        // Six one-second reads one after another would take six seconds.
        assert!(
            started.elapsed() < std::time::Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
    }
}
