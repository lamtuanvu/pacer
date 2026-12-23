#![allow(clippy::unwrap_used)]
use super::*;
use crate::clock::sample;

const NOW: f64 = 1000.0;

fn go(kind: Kind, state: &RunState, look: Look) -> Option<End> {
    decide(kind, state, look, NOW)
}

#[test]
fn a_conversation_ends_only_by_its_exit_a_stop_or_a_lost_host() {
    let everything = Look {
        deadline_expired: true,
        watched: Some(End::Limit),
        ..Look::default()
    };
    for status in ["done", "failed", "turn-ended", "needs-input", "running"] {
        let s = sample(Some((status, 1.0)));
        assert_eq!(go(Kind::Conversation, &s, everything), None, "{status}");
    }
    let mut s = sample(None);
    s.exit = Some(0);
    s.alive = false;
    assert_eq!(
        go(Kind::Conversation, &s, Look::default()),
        Some(End::Exited(0))
    );
    // A stop that raced the exit is the person's stop.
    let stop = Look {
        stop_requested: true,
        ..Look::default()
    };
    assert_eq!(go(Kind::Conversation, &s, stop), Some(End::Stopped));
    assert_eq!(
        go(Kind::Conversation, &sample(None), stop),
        Some(End::Stopped)
    );
    s.exit = None;
    assert_eq!(go(Kind::Conversation, &s, Look::default()), None);
    let again = Look {
        missing_before: true,
        ..Look::default()
    };
    assert_eq!(go(Kind::Conversation, &s, again), Some(End::Lost));
}

#[test]
fn a_reporting_run_ends_with_its_report_and_never_by_silence_alone() {
    let r = Kind::Reporting;
    let done = sample(Some(("done", 1.0)));
    assert_eq!(go(r, &done, Look::default()), Some(End::Reported(true)));
    let failed = sample(Some(("failed", 1.0)));
    assert_eq!(go(r, &failed, Look::default()), Some(End::Reported(false)));
    let mut exited = sample(None);
    exited.exit = Some(0);
    assert_eq!(go(r, &exited, Look::default()), Some(End::Exited(1)));
    let late = Look {
        deadline_expired: true,
        ..Look::default()
    };
    assert_eq!(go(r, &sample(None), late), Some(End::Timeout));
    let idle = Look {
        watched: Some(End::Idle),
        ..Look::default()
    };
    assert_eq!(go(r, &sample(None), idle), Some(End::Idle));
    // At its prompt it waits for an answer: idleness does not end it, a limit does.
    let waits = sample(Some(("needs-input", 1.0)));
    assert_eq!(go(r, &waits, idle), None);
    let limit = Look {
        watched: Some(End::Limit),
        ..Look::default()
    };
    assert_eq!(go(r, &waits, limit), Some(End::Limit));
    let held = Look {
        held: true,
        deadline_expired: true,
        watched: Some(End::Limit),
        ..Look::default()
    };
    assert_eq!(go(r, &done, held), None);
}

#[test]
fn the_report_is_the_agents_own_words() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    assert_eq!(
        report(Kind::Conversation, d, End::Exited(0), ""),
        "Agent session ended"
    );
    assert_eq!(
        report(Kind::Conversation, d, End::Stopped, ""),
        "Session stopped"
    );
    assert_eq!(
        report(Kind::Reporting, d, End::Exited(1), ""),
        "Interactive session exited without an explicit completion report"
    );
    std::fs::write(
        d.join("report.json"),
        r#"{"status":"done","summary":"built it","at":1}"#,
    )
    .unwrap();
    std::fs::write(d.join("transcript-report.md"), " long story \n").unwrap();
    assert_eq!(
        report(Kind::Reporting, d, End::Reported(true), ""),
        "built it\n\nlong story"
    );
    assert_eq!(
        report(Kind::Conversation, d, End::Exited(0), ""),
        "long story"
    );
}
