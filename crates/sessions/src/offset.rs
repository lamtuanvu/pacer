//! `Number(raw)` plus safe-integer validation from the TS WebSocket route.
use crate::targets::js_space;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid from offset")]
pub struct InvalidOffset;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid session attempt")]
pub struct InvalidAttempt;

/// The maximum safe integer shared by `Number.isSafeInteger` and the recording bounds.
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

/// ECMAScript `Number(raw)` for query parameters. Returns a finite, integral
/// value (the coercion result) or rejects when `Number` would be `NaN`, `Infinity`
/// or a non-integral float. Negative and zero values are allowed here; callers
/// apply their own lower bounds.
fn number(raw: &str) -> Result<f64, ()> {
    if raw.is_empty() {
        return Err(());
    }
    let s = raw.trim_matches(js_space);
    let n = if s.is_empty() {
        0.0
    } else if s.starts_with("0x")
        || s.starts_with("0X")
        || s.starts_with("0b")
        || s.starts_with("0B")
        || s.starts_with("0o")
        || s.starts_with("0O")
    {
        let radix = match s.as_bytes()[1] {
            b'x' | b'X' => 16,
            b'b' | b'B' => 2,
            _ => 8,
        };
        let digits = &s[2..];
        if digits.is_empty() {
            return Err(());
        }
        let mut n = 0.0;
        for c in digits.chars() {
            let digit = c.to_digit(radix).ok_or(())?;
            n = n * f64::from(radix) + f64::from(digit);
            if !n.is_finite() || n > MAX_SAFE {
                return Err(());
            }
        }
        n
    } else {
        // Rust also accepts `inf`; JS Number does not. Safe validation rejects
        // Infinity/NaN regardless, and only JS decimal syntax can reach here.
        if !s
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E'))
        {
            return Err(());
        }
        let n = s.parse::<f64>().map_err(|_| ())?;
        if !n.is_finite() {
            return Err(());
        }
        n
    };
    if n.fract() != 0.0 || n.abs() > MAX_SAFE {
        return Err(());
    }
    Ok(n)
}

/// `?attempt=` on an agent-session route: `Number(raw)` handed straight to
/// `agentSessionDirectory`, which rejects anything but a safe integer in range
/// with a 404. A coercion that is not a safe integer becomes `NaN` here, which
/// that check rejects the same way.
pub fn agent_attempt(raw: Option<&str>) -> Option<f64> {
    raw.map(|raw| number(raw).unwrap_or(f64::NAN))
}

/// `?from=` semantics (`src/serve/session-ws.ts:119`): a missing query is `None`; a
/// present value must coerce to a safe integer `>= 0`.
pub fn parse_from(raw: Option<&str>) -> Result<Option<u64>, InvalidOffset> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let n = number(raw).map_err(|_| InvalidOffset)?;
    if n < 0.0 {
        return Err(InvalidOffset);
    }
    Ok(Some(n as u64))
}

/// `?attempt=` semantics (`src/serve/session-ws.ts:94`): a missing query is `None`;
/// a present value must coerce to a safe integer `>= 1`.
pub fn parse_attempt(raw: Option<&str>) -> Result<Option<u64>, InvalidAttempt> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let n = number(raw).map_err(|_| InvalidAttempt)?;
    if n < 1.0 {
        return Err(InvalidAttempt);
    }
    Ok(Some(n as u64))
}
