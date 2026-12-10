//! `createRedactor` (`src/assistant/redact.ts`): replaces exact secret values, key-shaped
//! strings, PEM blocks, assignments and high-entropy tokens, and shortens the home path to `~`.
//! Idempotent; multi-line text keeps its lines.
use regex::Regex;
use std::{collections::HashMap, sync::OnceLock};

const REDACTED: &str = "[redacted]";

struct Patterns {
    pem: Regex,
    auth_header: Regex,
    bearer: Regex,
    jwt: Regex,
    key_prefix: Regex,
    assignment: Regex,
    long_token: Regex,
    allow: Vec<Regex>,
    only_letters: Regex,
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| {
        // The patterns are literals checked by the tests below.
        #[allow(clippy::expect_used)]
        let re = |s: &str| Regex::new(s).expect("redaction pattern");
        Patterns {
            pem: re(r"(?s)-----BEGIN [A-Z0-9 ]*(?:PRIVATE KEY|CERTIFICATE|PUBLIC KEY)-----.*?(?:-----END [A-Z0-9 ]*-----|\z)"),
            auth_header: re(r"(?i)(?-u:\b)authorization\s*[:=]\s*[^\r\n]*"),
            bearer: re(r"(?i)(?-u:\b)Bearer\s+[A-Za-z0-9._~+/=-]{8,}"),
            jwt: re(r"(?-u:\b)eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}(?-u:\b)"),
            key_prefix: re(r"(?-u:\b)(?:sk-[A-Za-z0-9_-]{16,}|sk_(?:live|test)_[A-Za-z0-9]{16,}|pk_(?:live|test)_[A-Za-z0-9]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[abprs]-[A-Za-z0-9-]{10,}|(?:AKIA|ASIA)[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{30,}|glpat-[A-Za-z0-9_-]{16,}|npm_[A-Za-z0-9]{30,})(?-u:\b)"),
            assignment: re(r#"(?i)((?:api[_-]?key|access[_-]?token|secret|password|passwd|token)["']?\s*[=:]\s*["']?)[^\s"',;]{4,}"#),
            long_token: re(r"[A-Za-z0-9_+/=-]{32,}"),
            allow: [
                r"^t-\d{8}-\d{6}-[0-9a-f]{4}$",
                r"^[0-9a-f]{40}$",
                r"^[0-9a-f]{64}$",
                r"^(?:task|att|req|run|conv|turn|work)[-_][A-Za-z0-9_-]{4,}$",
                r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
            ]
            .into_iter()
            .map(re)
            .collect(),
            only_letters: re(r"^[A-Za-z]+$"),
        }
    })
}

/// Shannon entropy per character; filters long but ordinary words and paths.
fn entropy(text: &str) -> f64 {
    let mut counts: HashMap<char, usize> = HashMap::new();
    let mut total = 0usize;
    for ch in text.chars() {
        *counts.entry(ch).or_default() += 1;
        total += 1;
    }
    counts
        .values()
        .map(|&n| {
            let p = n as f64 / total as f64;
            -p * p.log2()
        })
        .sum()
}

pub struct Redactor {
    exact: Vec<String>,
    home: String,
}

/// `createRedactor(secrets, home)`.
pub fn redactor(secrets: &[String], home: &str) -> Redactor {
    let mut exact: Vec<String> = secrets
        .iter()
        .filter(|s| s.chars().count() >= 4)
        .cloned()
        .collect();
    exact.sort();
    exact.dedup();
    exact.sort_by_key(|s| std::cmp::Reverse(s.encode_utf16().count()));
    Redactor {
        exact,
        home: home.to_owned(),
    }
}

impl Redactor {
    pub fn text(&self, input: &str) -> String {
        let p = patterns();
        let mut out = input.to_owned();
        for secret in &self.exact {
            out = out.replace(secret.as_str(), REDACTED);
        }
        let step = |out: String, re: &Regex, with: &str| re.replace_all(&out, with).into_owned();
        out = step(out, &p.pem, REDACTED);
        out = step(out, &p.auth_header, &format!("Authorization: {REDACTED}"));
        out = step(out, &p.bearer, &format!("Bearer {REDACTED}"));
        out = step(out, &p.jwt, REDACTED);
        out = step(out, &p.key_prefix, REDACTED);
        out = step(out, &p.assignment, &format!("${{1}}{REDACTED}"));
        out = p
            .long_token
            .replace_all(&out, |caps: &regex::Captures<'_>| {
                let token = &caps[0];
                let keep = p.allow.iter().any(|a| a.is_match(token))
                    || p.only_letters.is_match(token)
                    || (token.contains('/') && !token.bytes().any(|b| b.is_ascii_digit()))
                    || entropy(token) < 3.6;
                if keep {
                    token.to_owned()
                } else {
                    REDACTED.to_owned()
                }
            })
            .into_owned();
        if self.home.chars().count() > 1 {
            out = out.replace(&self.home, "~");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn r() -> Redactor {
        redactor(&["hunter2-secret".into()], "/home/me")
    }

    #[test]
    fn each_shape_is_redacted() {
        let cases = [
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "sk-abcdefghijklmnop1234",
            "AKIAABCDEFGHIJKLMNOP",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dBjftJeZ4CVPmB92K27uhbUJU1p1r",
            "Authorization: Basic dXNlcjpwYXNz",
            "Bearer abcdefgh12345678",
            "client_secret=abcd1234efgh",
            "passwd: 'sup3rs3cret'",
            "hunter2-secret",
            "q8Zx3Lm9Tr2Vb7Kp4Wn6Yc1Hd5Jf0GsA",
        ];
        for case in cases {
            let out = r().text(&format!("failed: {case} end"));
            assert!(out.contains(REDACTED), "{case} -> {out}");
        }
        let pem = r().text("a\n-----BEGIN PRIVATE KEY-----\nMIIabc\n-----END PRIVATE KEY-----\nb");
        assert_eq!(pem, "a\n[redacted]\nb");
    }

    #[test]
    fn ordinary_text_lines_and_pacer_ids_survive() {
        let text = "line one\nline two /home/me/project\nt-20261210-120000-ab12 /usr/local/bin/some-long-tool-name";
        let out = r().text(text);
        assert_eq!(
            out,
            "line one\nline two ~/project\nt-20261210-120000-ab12 /usr/local/bin/some-long-tool-name"
        );
        assert_eq!(r().text(&out), out);
    }
}
