#![allow(clippy::unwrap_used)]
use super::*;
use crate::clock::sample;

fn watcher() -> Watcher {
    Watcher::new(Limits::of(&Value::Null), false)
}

fn subject(kind: Kind, dir: &Path) -> Subject<'_> {
    Subject {
        kind,
        agent: "claude-code",
        dir,
        started_at: 0.0,
    }
}

#[test]
fn a_wait_is_told_once_and_its_end_once() {
    let dir = tempfile::tempdir().unwrap();
    let run = subject(Kind::Conversation, dir.path());
    let mut w = watcher();
    let waits = sample(Some(("needs-input", 5.0)));
    let first = w.look(&run, &waits, 6.0, || None);
    assert_eq!((first.phase, first.activity), ("needs-input", "waiting"));
    assert_eq!(first.waits, Some(true));
    assert_eq!(w.look(&run, &waits, 7.0, || None).waits, None);
    let works = sample(Some(("running", 8.0)));
    assert_eq!(w.look(&run, &works, 8.0, || None).waits, Some(false));
    // A service that starts while the run waits tells nobody twice.
    let mut next = Watcher::new(Limits::of(&Value::Null), true);
    assert_eq!(next.look(&run, &waits, 9.0, || None).waits, None);
}

#[test]
fn a_silent_reporting_run_goes_idle_then_ends_and_a_conversation_never_does() {
    let dir = tempfile::tempdir().unwrap();
    let quiet = sample(None);
    let run = subject(Kind::Reporting, dir.path());
    let mut w = watcher();
    let mut files = 0;
    let mut look = |now: f64, change: bool| {
        files += i32::from(change);
        w.look(&run, &quiet, now, || Some(files.to_string()))
    };
    assert_eq!(look(100.0, false).phase, "working");
    let idle = look(700.0, false);
    assert_eq!((idle.phase, idle.idle), ("idle", Some(12.0)));
    assert!(idle.ends.is_none());
    assert_eq!(look(710.0, false).idle, None);
    // A changed file is progress, also without a word on the terminal.
    assert_eq!(look(1000.0, true).phase, "working");
    assert!(look(2700.0, false).ends.is_none());
    assert_eq!(look(2801.0, false).ends, Some((End::Idle, String::new())));
    let talk = subject(Kind::Conversation, dir.path());
    let seen = watcher().look(&talk, &quiet, 90_000.0, || None);
    assert!(seen.ends.is_none() && seen.idle.is_none());
}

#[test]
fn a_turn_that_ended_without_a_report_waits_after_two_minutes_and_is_not_idle() {
    let dir = tempfile::tempdir().unwrap();
    let run = subject(Kind::Reporting, dir.path());
    let ended = sample(Some(("turn-ended", 100.0)));
    let mut w = watcher();
    assert_eq!(w.look(&run, &ended, 150.0, || None).phase, "working");
    let later = w.look(&run, &ended, 90_000.0, || None);
    assert_eq!((later.phase, later.waits), ("needs-input", Some(true)));
    assert!(later.ends.is_none());
}
