#![allow(clippy::unwrap_used)]
use super::*;

#[test]
fn posts_are_taken_once_and_reported() {
    let dir = tempfile::tempdir().unwrap();
    let key = post(dir.path(), 1.0).unwrap();
    let _ = post(dir.path(), 1.0).unwrap();
    let taken = take_pending(dir.path());
    assert_eq!(taken.len(), 2);
    assert!(take_pending(dir.path()).is_empty());
    for p in taken {
        p.report(Ok(json!({"sent": 1})));
    }
    let got = wait_result(dir.path(), &key, Duration::from_millis(100)).unwrap();
    assert_eq!(got.unwrap()["sent"], 1);
    // Results are cleared once read.
    assert!(!file(dir.path(), &key, "result").exists());
}

#[test]
fn a_post_nobody_takes_is_withdrawn() {
    let dir = tempfile::tempdir().unwrap();
    let key = post(dir.path(), 1.0).unwrap();
    assert!(wait_result(dir.path(), &key, Duration::from_millis(60)).is_none());
    std::fs::remove_file(file(dir.path(), &key, "json")).unwrap();
    assert!(take_pending(dir.path()).is_empty());
}

#[test]
fn foreign_names_are_ignored() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("steer.../x.json"), "{}").ok();
    std::fs::write(dir.path().join("steer.zz.json"), "{}").unwrap();
    assert!(take_pending(dir.path()).is_empty());
}

#[test]
fn no_driver_steers_until_its_protocol_is_verified() {
    for driver in ["claude", "codex", "acp", "fake"] {
        assert!(!enabled(driver), "{driver}");
    }
    assert!(!any_enabled());
    let state = DriverState(json!({}));
    assert!(acknowledged("codex", &state, &state).is_none());
}

#[test]
fn a_steer_claims_its_messages_only_when_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    let id = "t-20261211-000000-abcd";
    let mut store = TaskStore::open(dir.path()).unwrap();
    store
        .insert(
            &json!({"id": id, "rev": 1, "state": "running", "createdAt": 1.0,
                "brief": {"goal": "g", "repo": "/r"}, "attempts": []}),
            1.0,
        )
        .unwrap();
    let to = format!("task:{id}");
    let m = messages::NewMessage {
        task_id: Some(id),
        root_id: &to,
        from: "human",
        to: &to,
        kind: "message",
        body: "also this",
        reply_to: None,
        request_id: None,
        held: false,
    };
    messages::insert(&mut store, &m, 2.0).unwrap();
    let steer = prepare(dir.path(), id, 1).unwrap().unwrap();
    assert_eq!(steer.turn, format!("{id}#1.1s"));
    assert!(steer.prompt.contains("also this"));
    // Sent but not acknowledged: still pending for the run's end.
    assert_eq!(messages::pending_for(&mut store, &to).unwrap().len(), 1);
    let report = confirm(dir.path(), id, &steer, 3.0).unwrap();
    assert_eq!(report["sent"], 1);
    assert!(messages::pending_for(&mut store, &to).unwrap().is_empty());
    assert!(prepare(dir.path(), id, 1).unwrap().is_none());
}

fn steer() -> Steer {
    Steer {
        ids: vec!["m1".into()],
        turn: "t#1.1s".into(),
        prompt: "p".into(),
    }
}

fn requested(dir: &Path) -> (String, Pending) {
    let key = post(dir, 1.0).unwrap();
    (key, take_pending(dir).pop().unwrap())
}

#[test]
fn a_single_steered_turn_whose_end_never_comes_closes_after_quiet() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::default();
    let t0 = Instant::now();
    let (_, pending) = requested(dir.path());
    book.sent(pending, steer(), DriverState::default(), t0);
    let (_, _, ack) = book.poll_ack(t0, |_| Some(Ok(()))).unwrap();
    assert!(ack.is_ok());
    // The attempt's own turn ends: held for the steered one.
    assert!(!book.turn_ended(t0));
    assert!(!book.quiet_close(t0 + QUIET_CLOSE / 2, t0));
    assert!(book.quiet_close(t0 + QUIET_CLOSE, t0));
    // Output since keeps it open.
    assert!(!book.quiet_close(t0 + QUIET_CLOSE, t0 + QUIET_CLOSE / 2));
    // The steered turn's end closes as usual.
    assert!(book.turn_ended(t0 + QUIET_CLOSE / 2));
    assert!(!book.quiet_close(t0 + QUIET_CLOSE * 2, t0));
}

#[test]
fn closing_input_refuses_a_steer_awaiting_its_acknowledgement() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::default();
    let (key, pending) = requested(dir.path());
    book.sent(pending, steer(), DriverState::default(), Instant::now());
    assert!(book.turn_ended(Instant::now()), "no steer was acknowledged");
    let refused = book.closed().unwrap();
    refused.report(Err("attempt is ending".into()));
    assert!(!book.busy());
    let got = wait_result(dir.path(), &key, Duration::from_millis(200)).unwrap();
    assert_eq!(got.unwrap_err(), "attempt is ending");
    // Nothing is left to acknowledge.
    assert!(book.poll_ack(Instant::now(), |_| Some(Ok(()))).is_none());
}

#[test]
fn a_late_acknowledgement_claims_instead_of_sending_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::default();
    let t0 = Instant::now();
    let (key, pending) = requested(dir.path());
    book.sent(pending, steer(), DriverState::default(), t0);
    assert!(book.poll_ack(t0 + ACK_WAIT / 2, |_| None).is_none());
    // Past the wait the requester hears "refused" ...
    assert!(book.poll_ack(t0 + ACK_WAIT, |_| None).is_none());
    let got = wait_result(dir.path(), &key, Duration::from_millis(200)).unwrap();
    assert!(got.is_err());
    // ... and the steer is still watched: a late acknowledgement settles it, to be claimed
    // by the caller, with nobody left to answer.
    assert!(book.busy());
    let (requester, late, ack) = book.poll_ack(t0 + ACK_WAIT * 2, |_| Some(Ok(()))).unwrap();
    assert!(requester.is_none() && ack.is_ok());
    assert_eq!(late.turn, "t#1.1s");
    assert!(!book.turn_ended(t0), "the late steer's turn end is awaited");
    // A late steer still unacknowledged when input closes is dropped: at least once.
    let (_, pending) = requested(dir.path());
    book.sent(pending, steer(), DriverState::default(), t0);
    let _ = book.poll_ack(t0 + ACK_WAIT, |_| None);
    assert!(book.closed().is_none());
    assert!(!book.busy());
}
