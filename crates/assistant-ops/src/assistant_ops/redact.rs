//! Redaction of what a card shows (`src/assistant/redact.ts`, `createRedactor`): exact configured secrets, key-shaped
//! strings, PEM blocks, bearer and authorization headers, JWTs, high-entropy long tokens and the home path.
//! pacer's own identifiers and commit SHAs survive so the assistant can still quote them. Idempotent.
//! [`StreamRedactor`] redacts text that arrives in pieces (`createStreamRedactor`).
use regex::Regex;
use serde_json::Value;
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

#[derive(Clone, Debug, Default)]
pub struct Redactor {
    secrets: Vec<String>,
    home: String,
}

impl Redactor {
    /// Secrets shorter than four characters are not matched; the longest goes first.
    pub fn new(secrets: Vec<String>, home: String) -> Self {
        let mut secrets: Vec<String> = secrets
            .into_iter()
            .filter(|s| s.chars().count() >= 4)
            .collect();
        secrets.sort();
        secrets.dedup();
        secrets.sort_by_key(|s| std::cmp::Reverse(s.encode_utf16().count()));
        Self { secrets, home }
    }

    /// This redactor with one more secret.
    pub fn with_secret(&self, secret: &str) -> Self {
        let mut secrets = self.secrets.clone();
        secrets.push(secret.to_owned());
        Self::new(secrets, self.home.clone())
    }

    /// Every string in `value`, redacted; keys and every other value unchanged.
    pub fn json(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(text)),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.json(v)).collect()),
            Value::Object(map) => {
                Value::Object(map.iter().map(|(k, v)| (k.clone(), self.json(v))).collect())
            }
            other => other.clone(),
        }
    }

    /// The exact strings it replaces (configured secrets and the home path): a stream holds back any text that
    /// may begin one.
    pub fn literals(&self) -> Vec<String> {
        let mut out = self.secrets.clone();
        if self.home.chars().count() > 1 {
            out.push(self.home.clone());
        }
        out
    }

    pub fn text(&self, input: &str) -> String {
        let mut out = input.to_owned();
        for secret in &self.secrets {
            out = out.replace(secret.as_str(), REDACTED);
        }
        // The home path goes before the patterns: a pattern that swallows part of it (a dotted user name breaks the
        // token class) would otherwise leave the rest of the home in clear (RUST-7: TypeScript runs it last).
        if self.home.chars().count() > 1 {
            out = out.replace(&self.home, "~");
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
        out
    }
}

fn stream_patterns() -> Option<&'static (Regex, Regex, Regex, Regex)> {
    static P: OnceLock<Option<(Regex, Regex, Regex, Regex)>> = OnceLock::new();
    P.get_or_init(|| {
        Some((
            Regex::new(r"-----END [A-Z0-9 ]*-----").ok()?,
            Regex::new(r"(?-u:\b)(?i-u:authorization)").ok()?,
            Regex::new(r"^(?i-u:authorization)(?:\s*|\s*[:=]\s*[^\r\n]*)$").ok()?,
            Regex::new(r"(?-u:\b)(?i-u:bearer)\s*\S*$").ok()?,
        ))
    })
    .as_ref()
}

/// Redacts text that arrives in pieces, as an answer streams: what it returns, joined, is the redacted whole
/// (`createStreamRedactor`).
///
/// A secret can be cut across two deltas, so a piece is never redacted alone. The text received so far is
/// redacted up to a safe cut and only what that adds to what was shown goes out. The cut is the last whitespace,
/// moved back to hold any tail that may still become one of the redactor's exact strings, an open PEM block, an
/// Authorization header until the end of its line and `Bearer` until its token arrives. Should a redaction still
/// disagree with what was shown, nothing more is shown until it agrees again or the text ends.
pub struct StreamRedactor {
    redactor: Redactor,
    literals: Vec<String>,
    raw: String,
    shown: String,
}

impl StreamRedactor {
    pub fn new(redactor: Redactor) -> Self {
        let literals = redactor
            .literals()
            .into_iter()
            .filter(|l| l.chars().count() > 1)
            .collect();
        Self {
            redactor,
            literals,
            raw: String::new(),
            shown: String::new(),
        }
    }

    fn show(&mut self, upto: usize) -> String {
        let clean = self.redactor.text(&self.raw[..upto]);
        if clean.len() <= self.shown.len() || !clean.starts_with(self.shown.as_str()) {
            return String::new();
        }
        let next = clean[self.shown.len()..].to_owned();
        self.shown = clean;
        next
    }

    /// Where the text that may still be redacted, from an earlier word on, starts.
    fn open(&self) -> usize {
        let raw = self.raw.as_str();
        let mut at = raw.len();
        for literal in &self.literals {
            let from = (raw.len() + 1).saturating_sub(literal.len());
            for i in from..at {
                if raw.is_char_boundary(i) && literal.starts_with(&raw[i..]) {
                    at = i;
                    break;
                }
            }
        }
        // The patterns are constants; without them every held-back rule falls back to holding the whole text.
        let Some((pem_end, auth, header, bearer)) = stream_patterns() else {
            return 0;
        };
        if let Some(pem) = raw.rfind("-----BEGIN")
            && !pem_end.is_match(&raw[pem..])
        {
            at = at.min(pem);
        }
        // A header name that has, or may still get, a value on its line; the word in a sentence is not held.
        if let Some(m) = auth
            .find_iter(raw)
            .find(|m| header.is_match(&raw[m.start()..]))
        {
            at = at.min(m.start());
        }
        if let Some(m) = bearer.find(raw) {
            at = at.min(m.start());
        }
        at
    }

    /// Add the next piece; returns what may be shown now (possibly "").
    pub fn push(&mut self, text: &str) -> String {
        self.raw.push_str(text);
        let space = ['\u{20}', '\n', '\t']
            .iter()
            .filter_map(|c| self.raw.rfind(*c))
            .max()
            .map_or(0, |i| i + 1);
        let mut cut = space.min(self.open());
        // A cut inside a whole exact string (one with a space in it) moves to its start.
        let mut moved = true;
        while moved && cut > 0 {
            moved = false;
            'literals: for literal in &self.literals {
                // Every occurrence, overlapping ones included (`indexOf(literal, j + 1)`).
                let mut from = 0;
                while let Some(offset) = self.raw[from..].find(literal.as_str()) {
                    let j = from + offset;
                    if j >= cut {
                        break;
                    }
                    if j + literal.len() > cut {
                        cut = j;
                        moved = true;
                        break 'literals;
                    }
                    from = j + self.raw[j..].chars().next().map_or(1, char::len_utf8);
                }
            }
        }
        if cut > 0 {
            self.show(cut)
        } else {
            String::new()
        }
    }

    /// The text is complete: returns the rest.
    pub fn flush(&mut self) -> String {
        let all = self.raw.len();
        self.show(all)
    }
}

#[cfg(test)]
#[path = "redact_tests.rs"]
mod tests;
