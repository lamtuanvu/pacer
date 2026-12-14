use super::plugin_text;
#[test]
fn csi_strings_c1_and_unicode_match_typescript() {
    assert_eq!(
        plugin_text(
            "\x1b[31mred\x1b[0m\u{9b}2J\x1b]title\x07ok\x1bPprivate\x1b\\\u{9d}hidden\u{9c}\u{202e}\u{e0001}\t\n"
        ),
        "redok\t\n"
    );
    assert_eq!(plugin_text("\x1b[12"), "[12");
    assert_eq!(plugin_text("\x1b]unfinished"), "]unfinished");
    assert_eq!(
        plugin_text("\x1b]broken\x1b]title\x07visible"),
        "]brokenvisible"
    );
    assert_eq!(plugin_text("\x1bZtext\r\x00"), "Ztext");
}
#[test]
fn hostile_unterminated_strings_are_linear() {
    let text = "\u{9d}".repeat(100000);
    assert_eq!(plugin_text(&text), "");
}
