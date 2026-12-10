#![allow(clippy::unwrap_used)]
use pacer_cli::output::{redact, secrets, strip_controls};
use serde_json::json;

#[test]
fn secrets_are_found_by_key_suffix_at_any_depth() {
    let params = json!({"api_key": "k1", "nested": {"token": "t1", "list": [{"password": "p1"}], "name": "n"}, "monkey": "m", "empty_secret": ""});
    let mut found = secrets(&params);
    found.sort();
    assert_eq!(found, ["k1", "p1", "t1"]);
    assert_eq!(redact("a k1 b t1", &found), "a [redacted] b [redacted]");
}

#[test]
fn terminal_controls_are_stripped_from_untrusted_text() {
    assert_eq!(
        strip_controls("a\u{1b}[31mred\u{1b}[0m b\u{7}\tc\n"),
        "ared b\tc\n"
    );
    assert_eq!(strip_controls("x\u{1b}]0;title\u{7}y"), "xy");
    assert_eq!(strip_controls("x\u{1b}]0;title\u{1b}\\y"), "xy");
}
