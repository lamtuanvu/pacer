#![allow(clippy::unwrap_used)]
use super::*;
use crate::clock::sample;
use pacer_sessions::framing::{LogHeader, encode_header, encode_record};

#[test]
fn only_the_agents_own_error_line_is_a_limit() {
    let own = "work\nError: usage limit reached, resets in 2 hours\n$ ";
    let found = limit_excerpt("cursor", own).unwrap();
    assert!(found.starts_with("Error: usage limit reached"), "{found}");
    assert!(limit_excerpt("cursor", "+ // Error: x usage limit reached").is_none());
    assert!(limit_excerpt("claude-code", own).is_none());
    // The echoed prompt does not count.
    let dir = tempfile::tempdir().unwrap();
    let line = "Error: the usage limit reached text must be handled";
    std::fs::write(dir.path().join("prompt.md"), line).unwrap();
    std::fs::write(dir.path().join("stdout"), format!("{line}\nok\n")).unwrap();
    assert!(exit_limit("cursor", dir.path()).is_none());
}

fn record(dir: &Path, text: &str) {
    let mut log = encode_header(&LogHeader {
        cols: 100,
        rows: 30,
        started_at: 1.0,
        generation: 0,
        output_offset: Some(0),
    })
    .unwrap();
    log.extend(encode_record(1, 0.0, text.as_bytes()));
    std::fs::write(dir.join("session.log"), log).unwrap();
}

#[test]
fn a_retry_banner_is_a_limit_or_a_window_that_outlives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let state = sample(None);
    let look = |w: &mut Watch, progressed, now| {
        w.look("opencode", dir.path(), &state, progressed, 600.0, now)
    };
    record(
        dir.path(),
        "\x1b[2J\x1b[5;1H\u{26a0} Retrying in 9s \u{b7} attempt 4 \u{b7} HTTP 503 upstream",
    );
    assert_eq!(look(&mut Watch::default(), false, 100.0), None);
    // A new service life keeps the window that opened at 100.
    assert_eq!(look(&mut Watch::default(), false, 699.0), None);
    assert_eq!(
        look(&mut Watch::default(), false, 701.0),
        Some((End::Provider, "HTTP 503 upstream".into()))
    );
    // Progress closes it.
    assert_eq!(look(&mut Watch::default(), true, 702.0), None);
    record(
        dir.path(),
        "\u{26a0} Retrying in 9s \u{b7} attempt 4 \u{b7} Too many requests",
    );
    assert_eq!(
        look(&mut Watch::default(), false, 703.0),
        Some((End::Limit, "Too many requests".into()))
    );
}
