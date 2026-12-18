//! `parseTs` reads a date-time without a zone as local time, as `Date.parse` does. The zone is the
//! process's, so the check runs in a child process started with `TZ` set.
#![allow(clippy::unwrap_used)]

use pacer_usage_ledger::parse_ts;
use serde_json::json;

#[test]
fn a_zone_less_time_is_local_like_date_parse() {
    if std::env::var_os("PARSE_TS_ZONE_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_zone_less_time_is_local_like_date_parse",
                "--nocapture",
            ])
            .env("PARSE_TS_ZONE_CHILD", "1")
            .env("TZ", "America/New_York")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let at = |s: &str| parse_ts(Some(&json!(s)));
    // Values from `Date.parse` with TZ=America/New_York.
    assert_eq!(at("2026-01-15T12:00:00"), Some(1_768_496_400.0));
    assert_eq!(at("2026-01-15T12:00:00Z"), Some(1_768_478_400.0));
    assert_eq!(at("2026-01-15"), Some(1_768_435_200.0));
}
