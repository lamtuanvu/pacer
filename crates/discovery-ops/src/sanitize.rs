//! SEC-16: discovered (and advertised) text is cleaned and bounded by UTF-8 bytes
//! (`src/discovery/sanitize.ts`).
use pacer_foundation::js_semantics::js_trim;
use regex::Regex;
use std::sync::LazyLock;

/// Controls, format characters (zero-width, bidi, soft hyphen, invisible operators, the BOM),
/// line and paragraph separators and the whole tag block. The zero-width joiner stays so joined
/// emoji keep their meaning.
// A pattern that fails to compile must stop the process, never fall back to weaker cleaning.
#[allow(clippy::expect_used)]
static STRIP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\x{E0000}-\x{E007F}]--\x{200D}]")
        .expect("the strip class is a valid pattern")
});

/// The text cleaned of everything [`STRIP`] names, trimmed, and cut at a character boundary to at
/// most `max` bytes; None when nothing is left.
pub fn sanitize_text(raw: &str, max: usize) -> Option<String> {
    let cleaned = STRIP.replace_all(raw, "").into_owned();
    let mut text = js_trim(&cleaned).to_owned();
    while text.len() > max {
        text.pop();
    }
    let text = js_trim(&text);
    (!text.is_empty()).then(|| text.to_owned())
}

/// `sanitizeText` over an untrusted JSON value: anything but a string is nothing.
pub fn sanitize_value(raw: &serde_json::Value, max: usize) -> Option<String> {
    sanitize_text(raw.as_str()?, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_formats_and_tags_go_but_the_joiner_stays() {
        assert_eq!(
            sanitize_text("a\u{0}b\u{202e}c\u{200b}d\u{feff}", 64).as_deref(),
            Some("abcd")
        );
        assert_eq!(sanitize_text("\u{e0041}x", 64).as_deref(), Some("x"));
        assert_eq!(
            sanitize_text("a\u{2028}b\u{2029}c\nd", 64).as_deref(),
            Some("abcd")
        );
        assert_eq!(
            sanitize_text("\u{1f468}\u{200d}\u{1f469}", 64).as_deref(),
            Some("\u{1f468}\u{200d}\u{1f469}")
        );
    }

    #[test]
    fn the_cut_is_by_bytes_at_a_character_boundary() {
        assert_eq!(sanitize_text("ééé", 5).as_deref(), Some("éé"));
        assert_eq!(
            sanitize_text(&"x".repeat(10_000), 64).map(|s| s.len()),
            Some(64)
        );
        assert_eq!(sanitize_text("  \u{200b} ", 64), None);
        assert_eq!(sanitize_text("", 64), None);
    }
}
