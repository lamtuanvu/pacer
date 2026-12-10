//! Redaction for stored or displayed endpoint text (`src/endpoints/state.ts`
//! `redactEndpointError`, `redactEndpointMessage`) and the list of secrets to
//! redact from logs (`keys.ts` `configuredSecrets`). Never log the list.

use crate::keys::KeyStore;
use crate::secret::Secret;
use pacer_foundation::Ctx;
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

struct Patterns {
    authorization: Regex,
    bearer: Regex,
    token: Regex,
    assignment: Regex,
    ansi: Regex,
}

#[allow(clippy::expect_used)]
fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| {
        let make = |p: &str| Regex::new(p).expect("a constant pattern");
        Patterns {
            authorization: make(r"(?i)authorization\s*[:=]\s*[^\r\n]*"),
            bearer: make(r"(?i)\bBearer\s+\S+"),
            token: make(r"(?i)\b(?:sk|pk|api[_-]?key|token)[_-][A-Za-z0-9_-]+"),
            assignment: make(r"(?i)((?:api[_-]?key|access[_-]?token|password)\s*[=:]\s*)[^\s,;]+"),
            ansi: make(r"\x1b\[[0-9;?]*[ -/]*[@-~]"),
        }
    })
}

fn redact_secrets(text: &str, secrets: &[Secret]) -> String {
    let p = patterns();
    let mut ordered: Vec<&str> = secrets
        .iter()
        .map(Secret::expose)
        .filter(|s| !s.is_empty())
        .collect();
    ordered.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut out = text.to_owned();
    for secret in ordered {
        out = out.replace(secret, "[redacted]");
    }
    let out = p
        .authorization
        .replace_all(&out, "Authorization: [redacted]");
    let out = p.bearer.replace_all(&out, "Bearer [redacted]");
    let out = p.token.replace_all(&out, "[redacted]");
    p.assignment
        .replace_all(&out, "${1}[redacted]")
        .into_owned()
}

/// Clip to `max` UTF-16 units, keeping scalars whole (`sliceText`).
fn slice_text(text: &str, max: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in text.chars() {
        units += c.len_utf16();
        if units > max {
            break;
        }
        out.push(c);
    }
    out
}

/// One line for stored or displayed details. Redacts before choosing the
/// line, so a multiline credential cannot leak a fragment.
pub fn redact_endpoint_error(text: &str, secrets: &[Secret]) -> String {
    let redacted = redact_secrets(text, secrets);
    let plain = patterns().ansi.replace_all(&redacted, "");
    let line = plain
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    slice_text(line, 500)
}

/// Full form for an error returned to the person who made the request.
pub fn redact_endpoint_message(text: &str, secrets: &[Secret]) -> String {
    slice_text(&redact_secrets(text, secrets), 4000)
}

/// Every configured endpoint key that can be read, plus the service token.
/// For redaction only.
pub fn configured_secrets(ctx: &Ctx, keys: &KeyStore, accounts: &Value) -> Vec<Secret> {
    let mut out = Vec::new();
    if let Some(map) = accounts.as_object() {
        for (name, account) in map {
            if account["kind"] != "endpoint" {
                continue;
            }
            let Some(source) = account["connection"]["key"].as_str() else {
                continue;
            };
            // An unreadable key cannot leak.
            if let Ok(Some(key)) = keys.read(name, source) {
                out.push(key);
            }
        }
    }
    if let Ok(token) = std::fs::read_to_string(ctx.pacer_home.join("token")) {
        let token = token.trim();
        if !token.is_empty() {
            out.push(Secret::new(token));
        }
    }
    out
}
