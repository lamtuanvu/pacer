//! Limit detection from error text (`src/exec/limits.ts`, R40).
//!
//! Protocol events come first (a driver sees `rate_limit` or a failed turn);
//! these rules then run on the error text and the stderr tail. Only the last
//! 8000 characters are read. PTY screen scraping is gone (DROP13).

use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan, civil};
use regex::Regex;
use std::sync::OnceLock;

const TAIL: usize = 8000;

fn compile(patterns: &[&str]) -> Vec<Regex> {
    patterns
        .iter()
        .filter_map(|p| Regex::new(&format!("(?i){p}")).ok())
        .collect()
}

fn generic() -> &'static [Regex] {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        compile(&[
            r"rate[ _-]?limit",
            r"usage limit",
            r"quota (?:exceeded|exhausted|reached)",
            r"too many requests",
            r"\b429\b",
            r"limit (?:reached|exceeded)",
            r"out of (?:credits|quota)",
            r"insufficient (?:quota|credits|balance)",
        ])
    })
}

fn transient() -> &'static [Regex] {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        compile(&[
            r"selected model is at capacity",
            r"(?:model|provider|server) (?:is )?(?:at capacity|overloaded|busy|temporarily unavailable)",
            r"overloaded_error",
            r"service unavailable",
        ])
    })
}

fn specific(agent: &str) -> Vec<Regex> {
    match agent {
        "codex" => compile(&[r"rate_limit_reached", r"hit your usage limit"]),
        "claude-code" => compile(&[r"you[’']ve hit your [\w-]+ limit"]),
        "cursor" => {
            let mut re = compile(&[r"\busage limit reached\b"]);
            re.extend(compile(&[r"^\s*Error: .*\busage limit reached\b"]));
            re
        }
        _ => vec![],
    }
}

fn tail(text: &str) -> &str {
    let mut start = text.len().saturating_sub(TAIL);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Provider overload is transient; never mark the subscription exhausted.
pub fn detect_transient(text: &str) -> bool {
    let text = tail(text);
    transient().iter().any(|re| re.is_match(text))
}

/// True when a FAILED run's text says the provider's plan limit was hit.
/// Timeouts and a zero exit never count. `agent` is the executor's agent id
/// (`codex`, `claude-code`, `cursor`, ...).
pub fn detect_limit(
    agent: &str,
    exit_code: i32,
    timed_out: bool,
    stderr: &str,
    output: &str,
) -> bool {
    if exit_code == 0 || timed_out {
        return false;
    }
    let text = format!("{stderr}\n{output}");
    let text = tail(&text);
    generic()
        .iter()
        .chain(specific(agent).iter())
        .any(|re| re.is_match(text))
}

/// A usage window of a provider, as the status layer reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub resets_at: Option<i64>,
    pub used_pct: Option<f64>,
}

fn unit_seconds(unit: &str) -> i64 {
    match unit.to_ascii_lowercase().as_str() {
        "minute" => 60,
        "hour" => 3600,
        _ => 86_400,
    }
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// The reset time a CLI reported ("resets in 2 hours", "resets Dec 11 at 3pm
/// (Europe/Paris)", "resets 9:30am"), as unix seconds after `now`.
pub fn reported_reset(text: &str, now: i64) -> Option<i64> {
    static REL: OnceLock<Option<Regex>> = OnceLock::new();
    static ABS: OnceLock<Option<Regex>> = OnceLock::new();
    let rel = REL
        .get_or_init(|| Regex::new(r"(?i)\bresets\s+in\s+(\d{1,3})\s+(minute|hour|day)s?\b").ok())
        .as_ref()?;
    if let Some(m) = rel.captures(text)
        && let n @ 1.. = m[1].parse::<i64>().ok()?
    {
        return Some(now + n * unit_seconds(&m[2]));
    }
    let abs = ABS
        .get_or_init(|| {
            Regex::new(
                r"(?i)\bresets\s+(?:([a-z]{3})\s+(\d{1,2})\s+at\s+)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)\b(?:\s*\(([^)]+)\))?",
            )
            .ok()
        })
        .as_ref()?;
    let m = abs.captures(text)?;
    let month: Option<i8> = match m.get(1) {
        Some(g) => {
            let name = g.as_str().to_ascii_lowercase();
            Some(MONTHS.iter().position(|x| *x == name)? as i8 + 1)
        }
        None => None,
    };
    let day: Option<i8> = m.get(2).and_then(|g| g.as_str().parse().ok());
    let hour: i8 = m[3].parse().ok()?;
    let minute: i8 = m.get(4).map_or(Some(0), |g| g.as_str().parse().ok())?;
    if !(1..=12).contains(&hour) || minute > 59 || day.is_some_and(|d| !(1..=31).contains(&d)) {
        return None;
    }
    let pm = m[5].eq_ignore_ascii_case("pm");
    let hour24 = hour % 12 + if pm { 12 } else { 0 };
    // An invalid IANA zone keeps the cooldown/window fallback.
    let tz = match m.get(6) {
        Some(zone) => TimeZone::get(zone.as_str()).ok()?,
        None => TimeZone::system(),
    };
    let current = Timestamp::from_second(now).ok()?.to_zoned(tz.clone());
    let build = |year: i16, day_shift: i64| -> Option<i64> {
        // `Date::new` rejects impossible calendar dates instead of rolling them.
        let date = civil::Date::new(
            year,
            month.unwrap_or(current.month()),
            day.unwrap_or(current.day()),
        )
        .ok()?;
        let zoned = date.at(hour24, minute, 0, 0).to_zoned(tz.clone()).ok()?;
        let zoned = zoned.checked_add(day_shift.days()).ok()?;
        Some(zoned.timestamp().as_second())
    };
    let mut reset = build(current.year(), 0)?;
    if reset <= now {
        reset = if month.is_some() {
            build(current.year() + 1, 0)?
        } else {
            build(current.year(), 1)?
        };
    }
    (reset > now).then_some(reset)
}

/// Until when to treat a provider as exhausted after a limit hit: the reported
/// reset, else the earliest window at 90 % or more that resets later, else the
/// cooldown.
pub fn exhaust_until(windows: &[Window], cooldown_s: i64, now: i64, output: &str) -> i64 {
    if let Some(reset) = reported_reset(tail(output), now) {
        return reset;
    }
    windows
        .iter()
        .filter_map(|w| {
            let at = w.resets_at.filter(|&r| r > now)?;
            (w.used_pct.unwrap_or(0.0) >= 90.0).then_some(at)
        })
        .min()
        .unwrap_or(now + cooldown_s)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn generic_and_specific_limits() {
        assert!(detect_limit(
            "codex",
            1,
            false,
            "",
            "Error: usage limit reached"
        ));
        assert!(detect_limit(
            "claude-code",
            1,
            false,
            "You’ve hit your weekly limit",
            ""
        ));
        assert!(detect_limit("opencode", 1, false, "HTTP 429", ""));
        assert!(!detect_limit("codex", 0, false, "rate limit", ""));
        assert!(!detect_limit("codex", 1, true, "rate limit", ""));
        assert!(!detect_limit("codex", 1, false, "all good", "done"));
    }

    #[test]
    fn only_the_tail_is_read() {
        let text = format!("rate limit {}", "x".repeat(9000));
        assert!(!detect_limit("codex", 1, false, &text, ""));
    }

    #[test]
    fn transient_overload_is_not_a_limit_signal() {
        assert!(detect_transient("selected model is at capacity"));
        assert!(detect_transient("overloaded_error"));
        assert!(!detect_transient("rate limit"));
    }

    #[test]
    fn relative_reset() {
        assert_eq!(
            reported_reset("usage limit; resets in 2 hours", 1000),
            Some(1000 + 7200)
        );
        assert_eq!(reported_reset("resets in 0 minutes", 1000), None);
    }

    #[test]
    fn absolute_reset_in_a_named_zone() {
        // 2026-12-10 12:00:00 UTC.
        let now = 1_796_904_000;
        let t = reported_reset("resets 3pm (UTC)", now).unwrap();
        assert_eq!(t - now, 3 * 3600);
        // Already past today: tomorrow.
        let t = reported_reset("resets 9am (UTC)", now).unwrap();
        assert_eq!(t - now, 21 * 3600);
        // A dated reset in the past rolls to next year; an impossible date is refused.
        assert!(reported_reset("resets Feb 30 at 3pm (UTC)", now).is_none());
        assert!(reported_reset("resets 3pm (Not/AZone)", now).is_none());
        assert!(reported_reset("resets 13pm (UTC)", now).is_none());
    }

    #[test]
    fn exhaust_until_prefers_report_then_windows_then_cooldown() {
        let now = 1000;
        let w = [
            Window {
                resets_at: Some(5000),
                used_pct: Some(95.0),
            },
            Window {
                resets_at: Some(3000),
                used_pct: Some(91.0),
            },
            Window {
                resets_at: Some(2000),
                used_pct: Some(10.0),
            },
        ];
        assert_eq!(exhaust_until(&w, 600, now, "resets in 1 hour"), 1000 + 3600);
        assert_eq!(exhaust_until(&w, 600, now, ""), 3000);
        assert_eq!(exhaust_until(&[], 600, now, ""), 1600);
    }
}
