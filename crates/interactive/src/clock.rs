//! Time in an interactive run (`src/supervisor/active-time.ts`): waiting for a person is not
//! execution time, and a person at the keyboard is never interrupted.
use pacer_foundation::fsutil::write_private;
use pacer_sessions::run::RunState;
use serde_json::{Value, json};
use std::path::Path;

/// How long after a person's last key a 1.2 terminal counts as driven by them (ADR 0023).
const RECENT_INPUT_S: f64 = 120.0;

fn report<'a>(state: &'a RunState, key: &str) -> Option<&'a Value> {
    state
        .report
        .as_ref()
        .filter(|r| r.is_object())
        .map(|r| &r[key])
}

/// The status the agent last reported.
pub fn status(state: &RunState) -> Option<&str> {
    report(state, "status").and_then(Value::as_str)
}

pub fn reported_at(state: &RunState) -> f64 {
    report(state, "at").and_then(Value::as_f64).unwrap_or(0.0)
}

pub fn summary(state: &RunState) -> &str {
    report(state, "summary")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// `humanDriving`. Pacer's own delivered input, or a pane left open, does not count; a 1.1
/// session has only its controller to tell.
pub fn human_driving(state: &RunState, now: f64) -> bool {
    if state.interactive != Some(true) {
        return false;
    }
    if state.session_minor.unwrap_or(1) >= 2 {
        return state
            .last_human_input_at
            .is_some_and(|at| at > 0.0 && now - at < RECENT_INPUT_S);
    }
    state.controller.is_some()
}

/// `inputWaitStartedAt`: since when the run waits for input, or `None`. Any input after the
/// report ends the wait.
pub fn waiting_since(state: &RunState, now: f64) -> Option<f64> {
    if state.interactive != Some(true) {
        return None;
    }
    let at = reported_at(state);
    if matches!(status(state), Some("needs-input" | "turn-ended"))
        && state.last_input_at.is_none_or(|input| input <= at)
    {
        return Some(now.min(at));
    }
    human_driving(state, now).then_some(now)
}

/// `activeDeadlineExpired`: the deadline moves by the time the run waited. The account is kept in
/// the run directory, so a restarted service does not charge the wait as work.
pub fn deadline_expired(dir: &Path, base: f64, state: &RunState, now: f64) -> bool {
    let file = dir.join("active-time.json");
    let saved = std::fs::read(&file)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .filter(|v| v["base"].as_f64() == Some(base));
    let mut deadline = saved
        .as_ref()
        .and_then(|v| v["deadline"].as_f64())
        .unwrap_or(base);
    let mut since = saved.as_ref().and_then(|v| v["waitingSince"].as_f64());
    let before = (deadline, since);
    let waiting = waiting_since(state, now);
    if let Some(at) = waiting {
        since = since.or(Some(at));
    } else if let Some(started) = since.take() {
        let resumed = [
            (status(state) == Some("running")).then(|| reported_at(state)),
            state.last_input_at,
        ]
        .into_iter()
        .flatten()
        .filter(|at| (started..=now).contains(at))
        .reduce(f64::min)
        .unwrap_or(now);
        deadline += (resumed - started).max(0.0);
    }
    if saved.is_none() || before != (deadline, since) {
        let _ = write_private(
            &file,
            json!({"base": base, "deadline": deadline, "waitingSince": since})
                .to_string()
                .as_bytes(),
        );
    }
    waiting.is_none() && now >= deadline
}

#[cfg(test)]
pub(crate) fn sample(status: Option<(&str, f64)>) -> RunState {
    RunState {
        controller: None,
        session_minor: Some(2),
        interactive: Some(true),
        report: Some(status.map_or(
            Value::Null,
            |(s, at)| json!({"status": s, "at": at, "summary": "s"}),
        )),
        last_input_at: None,
        last_human_input_at: None,
        pid: Some(1),
        started_at: Some(0.0),
        exit: None,
        stdout_bytes: 10,
        stderr_bytes: 0,
        last_output_at: Some(1.0),
        alive: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_for_a_person_is_not_charged_even_across_a_restart() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let running = sample(Some(("running", 5.0)));
        assert!(!deadline_expired(dir.path(), 100.0, &running, 50.0));
        // Waits from 60; at 500 it is far past the base deadline and still allowed.
        let waiting = sample(Some(("needs-input", 60.0)));
        assert!(!deadline_expired(dir.path(), 100.0, &waiting, 500.0));
        // Work resumed at 510: 450 s were waited, so the deadline is 550.
        let resumed = sample(Some(("running", 510.0)));
        assert!(!deadline_expired(dir.path(), 100.0, &resumed, 520.0));
        assert!(!deadline_expired(dir.path(), 100.0, &resumed, 549.0));
        assert!(deadline_expired(dir.path(), 100.0, &resumed, 551.0));
    }

    #[test]
    fn input_after_the_report_ends_the_wait() {
        let mut s = sample(Some(("turn-ended", 60.0)));
        assert_eq!(waiting_since(&s, 90.0), Some(60.0));
        s.last_input_at = Some(70.0);
        assert_eq!(waiting_since(&s, 90.0), None);
        // Someone types: the run waits for them, but no longer than now.
        s.last_human_input_at = Some(85.0);
        assert_eq!(waiting_since(&s, 90.0), Some(90.0));
        assert!(!human_driving(&s, 300.0));
        // A 1.1 host only has its controller.
        s.session_minor = Some(1);
        assert!(!human_driving(&s, 90.0));
        s.controller = Some("app:x".into());
        assert!(human_driving(&s, 9000.0));
    }
}
