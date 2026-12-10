//! Redaction of what a card shows (`src/assistant/redact.ts`, `createRedactor`): exact configured secrets, key-shaped
//! strings, PEM blocks, bearer and authorization headers, JWTs, high-entropy long tokens and the home path.
//! pacer's own identifiers and commit SHAs survive so the assistant can still quote them. Idempotent.
use regex::Regex;
use std::{collections::HashMap, sync::OnceLock};

const REDACTED: &str = "[redacted]";

struct Patterns {
    allow: Vec<Regex>,
    pem: Regex,
    auth_header: Regex,
    bearer: Regex,
    jwt: Regex,
    key_prefix: Regex,
    assignment: Regex,
    long_token: Regex,
}

/// Compiled once. The patterns are constants, so a failure to compile is a build defect and leaves nothing redacted
/// by pattern; exact secrets and the home path still apply.
fn patterns() -> Option<&'static Patterns> {
    static P: OnceLock<Option<Patterns>> = OnceLock::new();
    P.get_or_init(|| {
        // `(?-u:\b)` and `(?i-u:...)` keep JavaScript's ASCII word and case rules.
        let allow = [
            r"^t-\d{8}-\d{6}-[0-9a-f]{4}$",
            r"^[0-9a-f]{40}$",
            r"^[0-9a-f]{64}$",
            r"^(?:task|att|req|run|conv|turn|work)[-_][A-Za-z0-9_-]{4,}$",
            r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        ]
        .iter()
        .map(|p| Regex::new(p).ok())
        .collect::<Option<Vec<_>>>()?;
        Some(Patterns {
            allow,
            pem: Regex::new(r"-----BEGIN [A-Z0-9 ]*(?:PRIVATE KEY|CERTIFICATE|PUBLIC KEY)-----[\s\S]*?(?:-----END [A-Z0-9 ]*-----|$)").ok()?,
            auth_header: Regex::new(r"(?-u:\b)(?i-u:authorization)\s*[:=]\s*[^\r\n]*").ok()?,
            bearer: Regex::new(r"(?-u:\b)(?i-u:bearer)\s+[A-Za-z0-9._~+/=-]{8,}").ok()?,
            jwt: Regex::new(r"(?-u:\b)eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}(?-u:\b)").ok()?,
            key_prefix: Regex::new(r"(?-u:\b)(?:sk-[A-Za-z0-9_-]{16,}|sk_(?:live|test)_[A-Za-z0-9]{16,}|pk_(?:live|test)_[A-Za-z0-9]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[abprs]-[A-Za-z0-9-]{10,}|(?:AKIA|ASIA)[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{30,}|glpat-[A-Za-z0-9_-]{16,}|npm_[A-Za-z0-9]{30,})(?-u:\b)").ok()?,
            assignment: Regex::new(r#"((?i-u:api[_-]?key|access[_-]?token|secret|password|passwd|token)["']?\s*[=:]\s*["']?)[^\s"',;]{4,}"#).ok()?,
            long_token: Regex::new(r"[A-Za-z0-9_+/=-]{32,}").ok()?,
        })
    })
    .as_ref()
}

/// Shannon entropy per character; filters long but ordinary words and paths.
fn entropy(text: &str) -> f64 {
    let mut counts: HashMap<char, usize> = HashMap::new();
    for ch in text.chars() {
        *counts.entry(ch).or_insert(0) += 1;
    }
    let len = text.chars().count() as f64;
    counts
        .values()
        .map(|n| {
            let p = *n as f64 / len;
            -p * p.log2()
        })
        .sum()
}

pub(crate) struct Redactor {
    secrets: Vec<String>,
    home: String,
}

impl Redactor {
    /// Secrets shorter than four characters are not matched; the longest goes first.
    pub(crate) fn new(secrets: Vec<String>, home: String) -> Self {
        let mut secrets: Vec<String> = secrets
            .into_iter()
            .filter(|s| s.chars().count() >= 4)
            .collect();
        secrets.sort();
        secrets.dedup();
        secrets.sort_by_key(|s| std::cmp::Reverse(s.encode_utf16().count()));
        Self { secrets, home }
    }

    pub(crate) fn text(&self, input: &str) -> String {
        let mut out = input.to_owned();
        for secret in &self.secrets {
            out = out.replace(secret.as_str(), REDACTED);
        }
        if let Some(p) = patterns() {
            out = p.pem.replace_all(&out, REDACTED).into_owned();
            out = p
                .auth_header
                .replace_all(&out, "Authorization: [redacted]")
                .into_owned();
            out = p.bearer.replace_all(&out, "Bearer [redacted]").into_owned();
            out = p.jwt.replace_all(&out, REDACTED).into_owned();
            out = p.key_prefix.replace_all(&out, REDACTED).into_owned();
            out = p
                .assignment
                .replace_all(&out, "${1}[redacted]")
                .into_owned();
            out = p
                .long_token
                .replace_all(&out, |caps: &regex::Captures<'_>| {
                    let token = &caps[0];
                    let keep = p.allow.iter().any(|re| re.is_match(token))
                        || token.chars().all(|c| c.is_ascii_alphabetic())
                        || (token.contains('/') && !token.chars().any(|c| c.is_ascii_digit()))
                        || entropy(token) < 3.6;
                    if keep {
                        token.to_owned()
                    } else {
                        REDACTED.to_owned()
                    }
                })
                .into_owned();
        }
        if self.home.chars().count() > 1 {
            out = out.replace(&self.home, "~");
        }
        out
    }
}
