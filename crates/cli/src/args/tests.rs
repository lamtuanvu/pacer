#![allow(clippy::unwrap_used)]
use super::*;
fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}
#[test]
fn parse_flags_consumes_next_word_even_if_it_is_a_flag() {
    let p = parse_flags(&s(&["--repo", "--json", "x"]), &["json"]);
    assert!(matches!(p.opts.get("repo"), Some(Flag::Value(v)) if v == "--json"));
    assert_eq!(p.pos, s(&["x"]));
}
#[test]
fn parse_flags_trailing_value_flag_is_true() {
    let p = parse_flags(&s(&["a", "--timeout"]), &[]);
    assert!(matches!(p.opts.get("timeout"), Some(Flag::True)));
}
#[test]
fn parse_flags_booleans_take_no_value() {
    let p = parse_flags(&s(&["--json", "t-1"]), &["json"]);
    assert!(matches!(p.opts.get("json"), Some(Flag::True)));
    assert_eq!(p.pos, s(&["t-1"]));
}
#[test]
fn command_args_rejects_duplicates_and_flag_values() {
    assert_eq!(
        command_args(&s(&["--repo", "a", "--repo", "b"]), &["repo"], &[])
            .err()
            .unwrap(),
        "duplicate option: --repo"
    );
    assert_eq!(
        command_args(&s(&["--repo", "--json"]), &["repo"], &["json"])
            .err()
            .unwrap(),
        "unknown option or missing value: --repo"
    );
    assert_eq!(
        command_args(&s(&["--nope"]), &[], &[]).err().unwrap(),
        "unknown option or missing value: --nope"
    );
}
