//! Delegation pause file (`state/pause.json`), matching `src/core/pause.ts`.
use pacer_foundation::{
    Ctx,
    fsutil::{read_json, write_json_atomic},
};
use serde_json::{Value, json};
use std::fs;

const MAX_SECONDS: f64 = 7.0 * 86400.0;

fn path(ctx: &Ctx) -> std::path::PathBuf {
    ctx.pacer_home.join("state/pause.json")
}

/// Parse a whole-minute/hour/day duration up to seven days (`/^(\d+)(m|h|d)$/`).
pub fn parse_duration(text: &str) -> Result<f64, &'static str> {
    let err = "pause duration must be whole minutes, hours or days, up to 7 days";
    let bytes = text.as_bytes();
    if bytes.len() < 2 {
        return Err(err);
    }
    let (num, unit) = (&text[..text.len() - 1], bytes[bytes.len() - 1]);
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return Err(err);
    }
    let Ok(count) = num.parse::<f64>() else {
        return Err(err);
    };
    let factor = match unit {
        b'm' => 60.0,
        b'h' => 3600.0,
        b'd' => 86400.0,
        _ => return Err(err),
    };
    let seconds = count * factor;
    if !seconds.is_finite() || seconds <= 0.0 || seconds > MAX_SECONDS {
        return Err(err);
    }
    Ok(seconds)
}

/// Write a pause lasting `for_duration` (e.g. `1h`).
pub fn pause(
    ctx: &Ctx,
    for_duration: &str,
    reason: Option<&str>,
    by: Option<&str>,
) -> Result<Value, String> {
    let seconds = parse_duration(for_duration).map_err(str::to_owned)?;
    let state = json!({
        "until": ctx.now + seconds,
        "reason": reason,
        "by": by,
    });
    write_json_atomic(&path(ctx), &state).map_err(|e| e.to_string())?;
    Ok(state)
}

/// Clear the pause file.
pub fn resume(ctx: &Ctx) -> Result<Value, String> {
    let _ = fs::remove_file(path(ctx));
    Ok(json!({"resumed": true}))
}

/// What `state/pause.json` says.
#[derive(Debug, Clone, PartialEq)]
pub enum PauseFile {
    /// No file.
    Absent,
    /// A valid file whose `until` has passed (or a valid file that no longer pauses).
    Expired,
    /// A valid, running pause.
    Active(Value),
    /// A file that exists but does not parse or has the wrong shape. FIX12: this holds launches
    /// (TypeScript treated it as no pause, `src/core/pause.ts:21-23`).
    Corrupt(String),
}

/// The state shown for a corrupt file: held until someone resumes or repairs it.
pub fn corrupt_state() -> Value {
    json!({
        "until": null,
        "reason": "state/pause.json is unreadable; launches stay held until it is repaired or `pacer resume` removes it",
        "by": "pacer",
    })
}

/// Reads the pause file, telling a corrupt file apart from a missing or expired one.
pub fn read_file(ctx: &Ctx) -> PauseFile {
    let bytes = match fs::read(path(ctx)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return PauseFile::Absent,
        Err(error) => return PauseFile::Corrupt(format!("cannot read state/pause.json: {error}")),
    };
    let Ok(state) = serde_json::from_slice::<Value>(&bytes) else {
        return PauseFile::Corrupt("state/pause.json is not valid JSON".to_owned());
    };
    let text_ok = |key| matches!(state.get(key), Some(Value::Null) | Some(Value::String(_)));
    let shaped =
        state.is_object() && state.get("until").is_some() && text_ok("reason") && text_ok("by");
    let until_ok = match state.get("until") {
        Some(Value::Null) => true,
        Some(Value::Number(n)) => n.as_f64().is_some_and(f64::is_finite),
        _ => false,
    };
    if !shaped || !until_ok {
        return PauseFile::Corrupt("state/pause.json has an unexpected shape".to_owned());
    }
    match state.get("until").and_then(Value::as_f64) {
        Some(until) if until <= ctx.now => PauseFile::Expired,
        _ => PauseFile::Active(state),
    }
}

/// The pause that holds launches, or `None`. A corrupt file counts as a pause with
/// [`corrupt_state`] (FIX12); [`read_file`] says which it is.
pub fn read_pause(ctx: &Ctx) -> Option<Value> {
    match read_file(ctx) {
        PauseFile::Active(state) => Some(state),
        PauseFile::Corrupt(_) => Some(corrupt_state()),
        PauseFile::Absent | PauseFile::Expired => None,
    }
}

/// The status warning for a corrupt pause file, if there is one.
pub fn corrupt_warning(ctx: &Ctx) -> Option<String> {
    match read_file(ctx) {
        PauseFile::Corrupt(why) => Some(format!(
            "{why}: new work stays queued as paused until you repair the file or run pacer resume"
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use pacer_foundation::Ctx;
    use std::collections::HashMap;
    use tempfile::tempdir;

    fn ctx(now: f64) -> (tempfile::TempDir, Ctx) {
        let dir = tempdir().unwrap();
        let ctx = Ctx::with(
            dir.path().to_path_buf(),
            dir.path().join(".pacer"),
            HashMap::new(),
            now,
        );
        (dir, ctx)
    }

    #[test]
    fn duration_bounds_and_units() {
        assert_eq!(parse_duration("7d").unwrap(), 604800.0);
        assert_eq!(parse_duration("1h").unwrap(), 3600.0);
        assert_eq!(parse_duration("30m").unwrap(), 1800.0);
        for bad in ["8d", "0m", "-1h", "1.5h", "1s", "", "h", "1"] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn pause_resume_round_trip() {
        let (_dir, ctx) = ctx(1_000.0);
        let state = pause(&ctx, "1h", Some("break"), Some("planner")).unwrap();
        assert_eq!(state["until"], 4600.0);
        assert_eq!(read_pause(&ctx).unwrap()["reason"], "break");
        assert_eq!(resume(&ctx).unwrap(), json!({"resumed": true}));
        assert!(read_pause(&ctx).is_none());
    }

    #[test]
    fn a_corrupt_pause_file_holds_launches_and_warns() {
        let (_dir, ctx) = ctx(1_000.0);
        let file = ctx.pacer_home.join("state/pause.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        for bad in [
            "{not json",
            "[]",
            r#"{"until":"soon","reason":null,"by":null}"#,
            r#"{"until":5000}"#,
        ] {
            std::fs::write(&file, bad).unwrap();
            assert!(matches!(read_file(&ctx), PauseFile::Corrupt(_)), "{bad}");
            let held = read_pause(&ctx).expect(bad);
            assert_eq!(held["until"], Value::Null);
            assert!(corrupt_warning(&ctx).is_some(), "{bad}");
        }
        // Valid but expired is not a pause, and not corrupt.
        std::fs::write(&file, r#"{"until":5,"reason":null,"by":null}"#).unwrap();
        assert_eq!(read_file(&ctx), PauseFile::Expired);
        assert!(read_pause(&ctx).is_none() && corrupt_warning(&ctx).is_none());
        // Resume removes a corrupt file.
        std::fs::write(&file, "{").unwrap();
        resume(&ctx).unwrap();
        assert_eq!(read_file(&ctx), PauseFile::Absent);
    }
}
