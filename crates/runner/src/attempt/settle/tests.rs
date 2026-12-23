#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use pacer_lifecycle::AdmissionState;

#[test]
fn the_acceptance_limit_is_the_one_of_the_stored_brief() {
    let raw = json!({"goal": "g", "repo": "/r", "acceptance_timeout_min": 45, "acceptance_pipefail": true});
    let parsed = pacer_lifecycle::parse_delegate_brief(&raw, "/r").unwrap();
    assert_eq!(
        acceptance_limit(&parsed["brief"]),
        Duration::from_secs(45 * 60)
    );
    assert_eq!(parsed["brief"]["pipefail"], true);
    assert_eq!(acceptance_limit(&json!({})), Duration::from_secs(600));
}

#[test]
fn only_a_protocol_journal_failure_is_reported_as_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("failure"),
        json!({"code": "protocol_journal_full", "message": "protocol journal full (256 MiB)"})
            .to_string(),
    )
    .unwrap();
    let expected = Some((
        "protocol_journal_full".to_owned(),
        "protocol journal full (256 MiB)".to_owned(),
    ));
    // The exit frame carries the code alone; the file may be all that is left.
    assert_eq!(
        journal_failure(Some("protocol_journal_full"), dir.path()),
        expected
    );
    assert_eq!(journal_failure(None, dir.path()), expected);
    assert_eq!(journal_failure(Some("handshake_failed"), dir.path()), None);
    let other = tempfile::tempdir().unwrap();
    assert_eq!(journal_failure(None, other.path()), None);
}

#[test]
fn the_failure_file_is_bounded_and_never_read_through_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let long = "x".repeat(900);
    std::fs::write(
        dir.path().join("failure"),
        json!({"code": "protocol_journal_error", "message": long}).to_string(),
    )
    .unwrap();
    let (_, message) = journal_failure(None, dir.path()).unwrap();
    assert_eq!(message.chars().count(), 500);
    // Past 4 KiB the file no longer parses: nothing is taken from it.
    std::fs::write(
        dir.path().join("failure"),
        json!({"code": "protocol_journal_error", "message": "y".repeat(5000)}).to_string(),
    )
    .unwrap();
    assert_eq!(
        journal_failure(Some("protocol_journal_error"), dir.path())
            .unwrap()
            .1,
        ""
    );
    let other = tempfile::tempdir().unwrap();
    std::fs::write(
        other.path().join("real"),
        json!({"code": "protocol_journal_full", "message": "m"}).to_string(),
    )
    .unwrap();
    std::os::unix::fs::symlink(other.path().join("real"), other.path().join("failure")).unwrap();
    assert_eq!(journal_failure(None, other.path()), None);
}

#[test]
fn a_stop_that_lands_mid_settle_is_seen_on_the_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AdmissionState::open(dir.path()).unwrap();
    let task = json!({"id": "t-20261211-000000-aaaa", "rev": 1, "brief": {"repo": "/repo", "goal": "g"},
        "state": "queued", "createdAt": 1.0, "attempts": [], "timeoutS": 60,
        "requestedExecutor": null,
        "queue": {"reason": "no_slot", "since": 1.0, "position": 1}});
    state.create(&task, None, None, 1.0).unwrap();
    state
        .tasks
        .transition(
            "t-20261211-000000-aaaa",
            1,
            1.2,
            pacer_store::Transition::Reserve,
            |t| {
                t["state"] = json!("running");
                t["run"] = json!({"attempt": 1, "dir": "/x", "state": "spawned"});
            },
        )
        .unwrap();
    let home = dir.path().to_path_buf();
    let seen = RefCell::new(Vec::new());
    let result = store::settle_write(
        &home,
        "t-20261211-000000-aaaa",
        2.0,
        |t| {
            let stopped = t.get("stopPending").is_some_and(|v| !v.is_null());
            seen.borrow_mut().push(stopped);
            t["state"] = json!(if stopped { "stopped" } else { "done" });
        },
        |_, _| Ok(()),
        &|n| {
            if n == 0 {
                store::try_update(&home, "t-20261211-000000-aaaa", 1.5, |t| {
                    t["stopPending"] = json!({"requestedAt": 1.5});
                })
                .unwrap();
            }
        },
    )
    .unwrap();
    assert_eq!(result["state"], "stopped");
    assert_eq!(*seen.borrow(), vec![true]);
}
