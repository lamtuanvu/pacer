//! The few JavaScript text rules the TypeScript planners relied on: `\s`, `trim`, multiline `^`
//! and `slice` by UTF-16 units.

/// A JavaScript line terminator.
pub fn is_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// A character `\s` and `String.prototype.trim` treat as white space.
pub fn is_space(c: char) -> bool {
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

pub fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// The byte offsets where a multiline `^` matches: the start and the offset after each line
/// terminator.
pub fn line_starts(text: &str) -> Vec<usize> {
    let mut out = vec![0];
    for (i, c) in text.char_indices() {
        if is_terminator(c) {
            out.push(i + c.len_utf8());
        }
    }
    out
}

/// `text.slice(0, units)` for a string made of whole characters.
pub fn slice_units(text: &str, units: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in text.chars() {
        used += c.len_utf16();
        if used > units {
            break;
        }
        out.push(c);
    }
    out
}

/// `/(?:pacer|cli\.(?:ts|js))/.test(command) && /\sstatusline$/.test(command)`.
pub fn is_pacer_statusline(command: &str) -> bool {
    (command.contains("pacer") || command.contains("cli.ts") || command.contains("cli.js"))
        && command
            .strip_suffix("statusline")
            .and_then(|rest| rest.chars().next_back())
            .is_some_and(is_space)
}
