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
    match TABLE.iter().find(|row| row.0 == name) {
        Some((_, category, verb, fallback)) => (
            (*category).to_owned(),
            (*verb).to_owned(),
            one_line(fallback),
        ),
        None => ("other".to_owned(), "Ran".to_owned(), one_line(name)),
    }
}
