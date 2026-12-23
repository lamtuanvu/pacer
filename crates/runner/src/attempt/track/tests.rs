#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;

#[test]
fn a_progress_write_only_stamps_its_own_running_attempt() {
    let running = json!({"state": "running", "run": {"attempt": 2}});
    assert!(is_this_attempt(&running, 2));
    // The next attempt, or a finished task: a late write changes nothing.
    assert!(!is_this_attempt(&running, 1));
    let done = json!({"state": "done", "run": {"attempt": 2}});
    assert!(!is_this_attempt(&done, 2));
    let queued = json!({"state": "queued"});
    assert!(!is_this_attempt(&queued, 1));
}

#[test]
fn a_confirmed_stop_closes_the_receipt_without_replacing_a_real_one() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let killed = tmp.path().join("killed");
    std::fs::create_dir(&killed).unwrap();
    close_receipt(&killed);
    assert_eq!(std::fs::read_to_string(killed.join("exit")).unwrap(), "137");
    let mode = std::fs::metadata(killed.join("exit"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    // Atomic: the temporary file the receipt was linked from is gone.
    let names: Vec<String> = std::fs::read_dir(&killed)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["exit".to_owned()]);
    let finished = tmp.path().join("finished");
    std::fs::create_dir(&finished).unwrap();
    std::fs::write(finished.join("exit"), "0").unwrap();
    close_receipt(&finished);
    assert_eq!(std::fs::read_to_string(finished.join("exit")).unwrap(), "0");
    // A run directory that is gone stays gone.
    close_receipt(&tmp.path().join("archived"));
    assert!(!tmp.path().join("archived").exists());
}
