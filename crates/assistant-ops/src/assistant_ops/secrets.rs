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
#[path = "secrets/tests.rs"]
mod tests;
