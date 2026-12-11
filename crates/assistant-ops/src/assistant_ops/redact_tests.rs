#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use serde_json::json;

const KEY: &str = "zz-endpoint-key-1234";
const HOME: &str = "/home/person";

fn redactor() -> Redactor {
    Redactor::new(vec![KEY.into(), "ab".into()], HOME.into())
}

fn streamed(pieces: &[&str]) -> String {
    let mut stream = StreamRedactor::new(redactor());
    let mut out: String = pieces.iter().map(|p| stream.push(p)).collect();
    out.push_str(&stream.flush());
    out
}

#[test]
fn json_redacts_every_string_and_keeps_keys_and_other_values() {
    let r = redactor();
    let value =
        json!({"title": format!("use {KEY} in {HOME}/x"), "n": 3, "list": [KEY, true, null]});
    assert_eq!(
        r.json(&value),
        json!({"title": "use [redacted] in ~/x", "n": 3, "list": ["[redacted]", true, null]})
    );
}

#[test]
fn literals_are_the_configured_secrets_and_the_home_path_only() {
    // Secrets shorter than four characters are never matched.
    assert_eq!(redactor().literals(), vec![KEY.to_owned(), HOME.to_owned()]);
    assert_eq!(
        Redactor::new(vec![], "/".into()).literals(),
        Vec::<String>::new()
    );
}

#[test]
fn a_secret_split_at_every_point_is_never_shown() {
    let text = format!("the key {KEY} lives in {HOME}/.config now");
    let whole = redactor().text(&text);
    assert!(!whole.contains(KEY) && !whole.contains(HOME), "{whole}");
    for cut in 1..text.len() {
        let out = streamed(&[&text[..cut], &text[cut..]]);
        assert_eq!(out, whole, "cut at {cut}");
    }
    let chars: Vec<String> = text.chars().map(String::from).collect();
    let pieces: Vec<&str> = chars.iter().map(String::as_str).collect();
    assert_eq!(streamed(&pieces), whole);
}

#[test]
fn nothing_that_may_begin_a_secret_is_shown_before_it_completes() {
    let mut stream = StreamRedactor::new(redactor());
    let first = stream.push("prefix zz-endpoint-");
    assert!(!first.contains("zz-endpoint"), "{first}");
    let second = stream.push("key-1234 done ");
    let all = format!("{first}{second}{}", stream.flush());
    assert_eq!(all, "prefix [redacted] done ");
}

#[test]
fn an_open_pem_block_an_authorization_header_and_a_bearer_token_are_held() {
    let mut stream = StreamRedactor::new(redactor());
    let shown = stream.push("ok -----BEGIN PRIVATE KEY-----\nMIIEv ");
    assert!(!shown.contains("MIIE"), "{shown}");
    let shown2 = stream.push("QDAN\n-----END PRIVATE KEY-----\n");
    let all = format!("{shown}{shown2}{}", stream.flush());
    assert!(!all.contains("MIIE") && all.contains("[redacted]"), "{all}");

    let mut stream = StreamRedactor::new(redactor());
    let a = stream.push("Authorization: ");
    assert!(a.is_empty(), "{a}");
    let b = stream.push("Basic dXNlcjpwYXNz ");
    let all = format!("{a}{b}{}", stream.flush());
    assert!(!all.contains("dXNlcjpwYXNz"), "{all}");

    let mut stream = StreamRedactor::new(redactor());
    let a = stream.push("send Bearer ");
    assert!(!a.contains("Bearer"), "{a}");
    let b = stream.push("abc.def-ghi123XYZ more words");
    let all = format!("{a}{b}{}", stream.flush());
    assert!(!all.contains("abc.def-ghi123XYZ"), "{all}");
}

#[test]
fn a_sentence_naming_authorization_is_not_held_for_ever() {
    let mut stream = StreamRedactor::new(redactor());
    let shown = stream.push("the authorization step passed and then ");
    assert!(shown.contains("authorization step"), "{shown}");
}

#[test]
fn ordinary_text_streams_word_by_word() {
    let mut stream = StreamRedactor::new(redactor());
    assert_eq!(stream.push("hello wor"), "hello ");
    assert_eq!(stream.push("ld and"), "world ");
    assert_eq!(stream.flush(), "and");
}

#[test]
fn a_dotted_home_is_replaced_whole_before_any_pattern_runs() {
    for home in ["/Users/jane.doe", "/home/j.smith"] {
        let r = Redactor::new(vec![], home.into());
        for text in [
            format!("{home}/code/project-alpha-2024-backend-service/src"),
            format!("{home}/src/billing-service-v2-migration-tools"),
        ] {
            let out = r.text(&text);
            // The path below the home may still be redacted as a token; the home itself is never left in part.
            assert!(out.starts_with('~'), "{home}: {out}");
            let user = home.rsplit('/').next().unwrap();
            let first = user.split('.').next().unwrap();
            assert!(
                !out.contains(user) && !out.contains(&format!("/{first}.")),
                "{home}: {out}"
            );
        }
    }
}

#[test]
fn a_home_holding_a_key_shaped_segment_still_becomes_the_tilde() {
    let home = "/var/folders/vb/yyq3dgkj6tdgcy7dm6cv_gkr0000gn/T/.tmpV749HW/home";
    let r = Redactor::new(vec![], home.into());
    assert_eq!(r.text(&format!("open {home}/work now")), "open ~/work now");
    // Streamed, too.
    let mut stream = StreamRedactor::new(r);
    let text = format!("open {home}/work now");
    let (a, b) = text.split_at(20);
    let all = format!("{}{}{}", stream.push(a), stream.push(b), stream.flush());
    assert_eq!(all, "open ~/work now");
}
