//! Output helpers: where text goes, what is stripped, what is redacted.
use serde_json::Value;
use std::io::{IsTerminal, Write};

/// Buffered standard streams. Output is written when the command finishes, so a hook command
/// that fails can discard what it had printed and still stay silent.
#[derive(Default)]
pub struct Io {
    pub out: Vec<u8>,
    pub err: Vec<u8>,
}

impl Io {
    /// A line on stdout; the output always ends with exactly one newline.
    pub fn line(&mut self, text: &str) {
        self.out
            .extend_from_slice(text.trim_end_matches('\n').as_bytes());
        self.out.push(b'\n');
    }
    pub fn error_line(&mut self, text: &str) {
        self.err
            .extend_from_slice(text.trim_end_matches('\n').as_bytes());
        self.err.push(b'\n');
    }
    /// Writes both streams. A write failure on either is exit code 1.
    pub fn flush(&mut self) -> i32 {
        let mut code = 0;
        let mut stdout = std::io::stdout().lock();
        if stdout
            .write_all(&self.out)
            .and_then(|()| stdout.flush())
            .is_err()
        {
            code = 1;
        }
        let mut stderr = std::io::stderr().lock();
        if stderr
            .write_all(&self.err)
            .and_then(|()| stderr.flush())
            .is_err()
        {
            code = 1;
        }
        self.out.clear();
        self.err.clear();
        code
    }
    pub fn discard(&mut self) {
        self.out.clear();
        self.err.clear();
    }
}

/// Terminal control sequences and other control characters removed from text that came from
/// somewhere untrusted. Newline and tab stay.
pub fn strip_controls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' || (n == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else if c == '\n' || c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// Values of parameters whose key ends in `key`, `token`, `secret`, `password` or `credential`.
pub fn secrets(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items.iter().flat_map(secrets).collect(),
        Value::Object(map) => map
            .iter()
            .flat_map(|(name, item)| {
                let lower = name.to_ascii_lowercase();
                let sensitive = ["key", "token", "secret", "password", "credential"]
                    .iter()
                    .any(|suffix| lower == *suffix || lower.ends_with(&format!("_{suffix}")));
                match item {
                    Value::String(text) if sensitive && !text.is_empty() => vec![text.clone()],
                    _ => secrets(item),
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

pub fn redact(text: &str, secrets: &[String]) -> String {
    secrets.iter().fold(text.to_owned(), |safe, secret| {
        safe.replace(secret.as_str(), "[redacted]")
    })
}

/// Colour only on a terminal with `NO_COLOR` unset; width from `COLUMNS`, else 80.
pub fn use_color(no_color: bool) -> bool {
    !no_color && std::io::stdout().is_terminal()
}
pub fn width(columns: Option<usize>) -> usize {
    columns.filter(|c| *c > 0).unwrap_or(80)
}
