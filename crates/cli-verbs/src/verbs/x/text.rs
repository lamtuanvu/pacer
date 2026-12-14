//! Exact two-pass CSI/control-string removal from `src/commands/x.ts`.
fn strip(text: &[char], strings: bool) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    let mut last = 0;
    let mut blocked = 0;
    while at < text.len() {
        let c = text[at];
        let starts = if strings {
            matches!(
                c,
                '\u{1b}' | '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}'
            )
        } else {
            matches!(c, '\u{1b}' | '\u{9b}')
        };
        if at < blocked || !starts {
            at += 1;
            continue;
        }
        let mut i = at + 1;
        let mut end = None;
        if strings {
            if c == '\u{1b}' {
                if !text.get(i).is_some_and(|c| "]PX^_".contains(*c)) {
                    at += 1;
                    continue;
                }
                i += 1;
            }
            while i < text.len() {
                if matches!(text[i], '\u{7}' | '\u{9c}') {
                    end = Some(i + 1);
                    break;
                }
                if text[i] == '\u{1b}' {
                    if text.get(i + 1) == Some(&'\\') {
                        end = Some(i + 2);
                    } else {
                        blocked = blocked.max(i);
                    }
                    break;
                }
                i += 1;
            }
            if i == text.len() {
                blocked = text.len();
            }
        } else {
            if c == '\u{1b}' {
                if text.get(i) != Some(&'[') {
                    at += 1;
                    continue;
                }
                i += 1;
            }
            while text.get(i).is_some_and(|c| ('0'..='?').contains(c)) {
                i += 1;
            }
            while text.get(i).is_some_and(|c| (' '..='/').contains(c)) {
                i += 1;
            }
            if text.get(i).is_some_and(|c| ('@'..='~').contains(c)) {
                end = Some(i + 1);
            }
        }
        if let Some(end) = end {
            out.extend_from_slice(&text[last..at]);
            last = end;
            at = end;
            blocked = 0;
        } else {
            at += 1;
        }
    }
    out.extend_from_slice(&text[last..]);
    out
}
fn safe(c: char) -> bool {
    c == '\n'
        || c == '\t'
        || !matches!(c,'\u{0}'..='\u{1f}'|'\u{7f}'..='\u{9f}'|'\u{200b}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{2064}'|'\u{2066}'..='\u{2069}'|'\u{feff}'|'\u{61c}'|'\u{2028}'|'\u{2029}'|'\u{e0000}'..='\u{e007f}')
}
pub fn plugin_text(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    strip(&strip(&chars, false), true)
        .into_iter()
        .filter(|c| safe(*c))
        .collect()
}
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
