//! Host-drawn tool lines for turns stored before journal items existed.
//!
//! Mirrors `toolLine(name, {})` in `src/assistant/tool-lines.ts`: a fixed table keyed by tool
//! name, and for any other name `other` / "Ran" / the name as one clean line. The parity
//! fixture in `test/native-assistant-parity.test.ts` covers every name in `TOOL_LINE_NAMES`.

/// `(name, category, verb, fallback target)`, in the TypeScript table's order.
pub const TABLE: [(&str, &str, &str, &str); 10] = [
    ("snapshot", "read", "Read", "status"),
    ("tasks_list", "read", "Listed", "tasks"),
    ("task_get", "read", "Read", "task"),
    ("task_events", "read", "Read", "task timeline"),
    ("budget", "usage", "Checked", "usage"),
    ("analytics", "usage", "Read", "outcomes"),
    ("activity", "activity", "Read", "activity"),
    ("route_explain", "route", "Explained", "routing"),
    ("strategies", "read", "Listed", "strategies"),
    ("propose_action", "proposal", "Proposed", "an action"),
];

const TARGET_MAX: usize = 80;

/// JavaScript's `\s`: what `String.prototype.trim` and `/\s/` treat as white space.
fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// Control characters and white space runs collapse to one space, then the line is trimmed and clipped by code point.
fn one_line(text: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in text.chars() {
        if c <= '\u{1f}' || c == '\u{7f}' || js_space(c) {
            gap = true;
        } else {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        }
    }
    out.chars().take(TARGET_MAX).collect()
}

/// `toolLine(name, {})`: `(category, verb, target)`.
pub fn tool_line(name: &str) -> (String, String, String) {
    tool_line_with(name, &serde_json::Map::new(), &|text| text.to_owned())
}

/// Which parsed parameters a tool's line may show (`SHOWN`). Any other tool shows only its fixed fallback.
fn shown(name: &str) -> &'static [&'static str] {
    match name {
        "task_get" | "task_events" => &["id"],
        "tasks_list" | "analytics" => &["repo"],
        "route_explain" => &["repo", "executor"],
        _ => &[],
    }
}

/// `ID_SHAPE`: task ids and the like, short, no spaces or prose.
fn id_shape(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && text.chars().count() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
}

/// `scalar`: a non-empty string, or a finite number as JavaScript prints it.
fn scalar(value: Option<&serde_json::Value>) -> Option<String> {
    match value? {
        serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
        serde_json::Value::Number(n) => n.as_f64().filter(|f| f.is_finite()).map(|f| {
            if f.fract() == 0.0 && f.abs() < 1e21 {
                format!("{f:.0}")
            } else {
                f.to_string()
            }
        }),
        _ => None,
    }
}

/// `toolLine(name, args, redact)`: the host-drawn line of a tool call. `args` must already have passed the tool's
/// own validation (callers pass `{}` when it failed). `redact` runs on the name and on the whole target before the
/// clip, so a secret is never cut below the redactor's match.
pub fn tool_line_with(
    name: &str,
    args: &serde_json::Map<String, serde_json::Value>,
    redact: &dyn Fn(&str) -> String,
) -> (String, String, String) {
    let Some((_, category, verb, fallback)) = TABLE.iter().find(|row| row.0 == name) else {
        return (
            "other".to_owned(),
            "Ran".to_owned(),
            one_line(&redact(name)),
        );
    };
    let mut parts = Vec::new();
    for key in shown(name) {
        let Some(value) = scalar(args.get(*key)) else {
            continue;
        };
        if *key == "id" {
            if id_shape(&value) {
                parts.push(format!("task {value}"));
            }
        } else {
            parts.push(format!("{key} {value}"));
        }
    }
    let target = if parts.is_empty() {
        (*fallback).to_owned()
    } else {
        parts.join(", ")
    };
    (
        (*category).to_owned(),
        (*verb).to_owned(),
        one_line(&redact(&target)),
    )
}
