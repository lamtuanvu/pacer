use super::*;
fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::with(
        dir.path().into(),
        dir.path().into(),
        Default::default(),
        0.0,
    )
}
#[test]
fn child_verification_requires_exact_recorded_owner_and_start_identity() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let pid = std::process::id();
    with_lock(&c, "verified", quick(), || {
        assert!(!is_registered_child(&c, "verified", pid).unwrap());
        record_child(&c, "verified", pid).unwrap();
        assert!(is_registered_child(&c, "verified", pid).unwrap());
        assert!(!is_registered_child(&c, "verified", 1).unwrap());
        lock_file(
            &c,
            "verified",
            &format!("{}child\t{pid}\twrong-start\n", own_record()),
        );
        assert!(!is_registered_child(&c, "verified", pid).unwrap());
    })
    .unwrap();
    assert!(is_registered_child(&c, "absent", pid).is_err());
}

#[test]
fn dead_owner_retains_live_child_and_reclaims_after_child_exits() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let mut owner = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    let pid = owner.id();
    owner.wait().unwrap();
    let Probe::Alive(Some(start)) = probe(std::process::id()) else {
        panic!("identity unavailable")
    };
    let f = lock_file(
        &c,
        "child",
        &format!("{pid}\tdead\nchild\t{}\t{start}\n", std::process::id()),
    );
    assert!(matches!(
        with_lock(&c, "child", quick(), || ()),
        Err(LockError::Timeout(_))
    ));
    assert!(f.exists());
    // PID reuse is positive proof that the recorded child has exited.
    lock_file(
        &c,
        "child",
        &format!(
            "{pid}\tdead\nchild\t{}\tdifferent-start\n",
            std::process::id()
        ),
    );
    with_lock(&c, "child", quick(), || ()).unwrap();
    assert!(!f.exists());
}

#[test]
fn child_registration_is_atomic_and_guard_retains_unfinished_children() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let path = c.pacer_home.join("orca/registered.lock");
    with_lock(&c, "registered", quick(), || {
        record_child(&c, "registered", std::process::id()).unwrap();
        let record = fs::read_to_string(&path).unwrap();
        assert!(record.starts_with(own_record()));
        assert!(record.contains(&format!("\nchild\t{}\t", std::process::id())));
    })
    .unwrap();
    assert!(
        path.exists(),
        "returning must not release a child that may still write"
    );
}

#[test]
fn child_probe_uncertainty_never_allows_takeover() {
    let record = "1\towner\nchild\t2\tstart\n";
    assert!(!children_gone(record, &|_| Probe::Alive(None)));
    assert!(!children_gone(record, &|_| Probe::Alive(Some(
        "start".into()
    ))));
    assert!(children_gone(record, &|_| Probe::Alive(Some(
        "new start".into()
    ))));
    assert!(children_gone(record, &|_| Probe::Gone));
    assert!(!children_gone("1\towner\nchild\tunknown\n", &|_| {
        Probe::Gone
    }));
}

#[test]
fn refuses_path_names() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["../x", "a/b", "a\\b", "a..b"] {
        assert!(matches!(
            with_lock(&ctx(&dir), name, LockOptions::default(), || ()),
            Err(LockError::InvalidName)
        ));
    }
}
#[test]
fn takes_over_stale_locks() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    std::fs::create_dir_all(c.pacer_home.join("orca")).unwrap();
    let f = c.pacer_home.join("orca/strategy.lock");
    std::fs::write(&f, "").unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(121);
    std::fs::File::options()
        .write(true)
        .open(&f)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert_eq!(
        with_lock(&c, "strategy", LockOptions::default(), || 7).unwrap(),
        7
    );
    assert!(!f.exists());
}
fn lock_file(c: &Ctx, name: &str, content: &str) -> PathBuf {
    std::fs::create_dir_all(c.pacer_home.join("orca")).unwrap();
    let f = c.pacer_home.join(format!("orca/{name}.lock"));
    std::fs::write(&f, content).unwrap();
    f
}

fn quick() -> LockOptions {
    LockOptions {
        timeout: Duration::from_millis(300),
        ..Default::default()
    }
}

#[test]
fn a_lock_whose_owner_died_is_taken_over_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    // A child that has exited and been reaped: its pid is free.
    let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    let f = lock_file(&c, "dead", &format!("{pid}\tThu Jan  1 00:00:00 1970\n"));
    let started = Instant::now();
    assert_eq!(with_lock(&c, "dead", quick(), || 1).unwrap(), 1);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!f.exists());
}

#[test]
fn a_lock_whose_owner_is_alive_is_not_taken() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    lock_file(&c, "live", own_record());
    assert!(matches!(
        with_lock(&c, "live", quick(), || ()),
        Err(LockError::Timeout(_))
    ));
    // Even an old file: the owner is alive, so the age rule does not apply to it.
    let f = c.pacer_home.join("orca/live.lock");
    let old = std::time::SystemTime::now() - Duration::from_secs(600);
    std::fs::File::options()
        .write(true)
        .open(&f)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert!(f.exists());
}

#[test]
fn a_reused_pid_is_not_the_owner() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    // This process's pid with another start time: the original owner died, the pid was reused.
    lock_file(
        &c,
        "reused",
        &format!("{}\tMon Jan  1 00:00:00 2001\n", std::process::id()),
    );
    assert_eq!(with_lock(&c, "reused", quick(), || 2).unwrap(), 2);
}

#[test]
fn a_fresh_lock_without_an_owner_record_waits_for_the_age_rule() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let f = lock_file(&c, "plain", "");
    assert!(matches!(
        with_lock(&c, "plain", quick(), || ()),
        Err(LockError::Timeout(_))
    ));
    assert!(f.exists());
}

#[test]
fn contending_takeovers_of_a_dead_lock_never_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    lock_file(&c, "race", &format!("{pid}\tThu Jan  1 00:00:00 1970\n"));
    let inside = std::sync::atomic::AtomicUsize::new(0);
    let overlap = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                with_lock(&c, "race", LockOptions::default(), || {
                    use std::sync::atomic::Ordering::SeqCst;
                    if inside.fetch_add(1, SeqCst) != 0 {
                        overlap.store(true, SeqCst);
                    }
                    std::thread::sleep(Duration::from_millis(30));
                    inside.fetch_sub(1, SeqCst);
                })
                .unwrap();
            });
        }
    });
    assert!(!overlap.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn a_probe_that_fails_counts_as_alive() {
    let record = "4242\tSome start\n";
    assert!(!owner_is_gone(record, &|_| Probe::Alive(None)));
    assert!(owner_is_gone(record, &|_| Probe::Gone));
    // A different start time is proof of reuse only when both times are known.
    assert!(owner_is_gone(record, &|_| Probe::Alive(Some(
        "Other".into()
    ))));
    assert!(!owner_is_gone("4242\n", &|_| Probe::Alive(Some(
        "Other".into()
    ))));
    assert!(owner_is_gone("4242\n", &|_| Probe::Gone));
    assert!(!owner_is_gone("not-a-pid\n", &|_| Probe::Gone));
}

/// Child half of the TZ/locale test: probes the pid it is given and writes what it saw.
#[test]
fn probe_child_probes_the_parent() {
    if let (Ok(path), Ok(pid)) = (
        std::env::var("PACER_LOCK_TEST_OUT"),
        std::env::var("PACER_LOCK_TEST_PID"),
    ) {
        std::fs::write(path, format!("{:?}", probe(pid.parse().unwrap()))).unwrap();
    }
}

#[test]
fn a_record_written_under_one_tz_and_locale_is_alive_under_another() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("seen");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "lock::tests::probe_child_probes_the_parent"])
        .env("PACER_LOCK_TEST_OUT", &out)
        .env("PACER_LOCK_TEST_PID", std::process::id().to_string())
        .env("TZ", "Asia/Tokyo")
        .env("LC_ALL", "de_DE.UTF-8")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let theirs = std::fs::read_to_string(&out).unwrap();
    let mine = format!("{:?}", probe(std::process::id()));
    assert!(mine.starts_with("Alive(Some("), "{mine}");
    assert_eq!(
        theirs, mine,
        "the start time depends on the prober's TZ or locale"
    );
    // So a record this process wrote is alive when a waiter in that environment reads it.
    assert!(!owner_is_gone(own_record(), &|_| probe(std::process::id())));
}

#[test]
fn an_old_empty_lock_is_freed_by_the_age_rule() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let f = lock_file(&c, "empty", "");
    let old = std::time::SystemTime::now() - Duration::from_secs(121);
    std::fs::File::options()
        .write(true)
        .open(&f)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert_eq!(with_lock(&c, "empty", quick(), || 3).unwrap(), 3);
}

#[test]
fn a_guard_never_removes_a_lock_another_holder_now_owns() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let f = c.pacer_home.join("orca/swap.lock");
    let result = with_lock(&c, "swap", quick(), || {
        // A takeover replaced our lock while we ran.
        std::fs::write(&f, "999999\tother\n").unwrap();
    });
    assert!(result.is_ok());
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "999999\tother\n");
}

#[test]
fn a_held_lock_file_always_holds_its_record() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let f = c.pacer_home.join("orca/rec.lock");
    with_lock(&c, "rec", quick(), || {
        assert_eq!(std::fs::read_to_string(&f).unwrap(), own_record());
    })
    .unwrap();
    // No temp file is left beside it.
    let left: Vec<_> = std::fs::read_dir(c.pacer_home.join("orca"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn stale_temp_files_of_the_naming_pattern_are_swept_and_others_stay() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let orca = c.pacer_home.join("orca");
    std::fs::create_dir_all(&orca).unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(7200);
    for (name, aged) in [
        ("a.lock.tmp12-0", true),
        ("b.lock.tmp13-1", false),
        ("c.lock.tmpx", true),
        ("d.txt", true),
    ] {
        let f = std::fs::File::create(orca.join(name)).unwrap();
        if aged {
            f.set_modified(old).unwrap();
        }
    }
    with_lock(&c, "sw", quick(), || {}).unwrap();
    let mut left: Vec<_> = std::fs::read_dir(&orca)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["b.lock.tmp13-1", "c.lock.tmpx", "d.txt"]);
}

#[test]
fn a_filesystem_without_hard_links_falls_back_to_creating_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("x.lock");
    create_in_place(&f, b"1\tx\n").unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "1\tx\n");
    assert_eq!(
        create_in_place(&f, b"2\ty\n").unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert!(no_hard_links(&io::Error::from_raw_os_error(1)));
    assert!(!no_hard_links(&io::Error::from(
        io::ErrorKind::AlreadyExists
    )));
}

#[test]
fn times_out_on_a_held_lock() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    std::fs::create_dir_all(c.pacer_home.join("orca")).unwrap();
    std::fs::write(c.pacer_home.join("orca/x.lock"), "").unwrap();
    let o = LockOptions {
        timeout: Duration::from_millis(120),
        ..Default::default()
    };
    assert!(matches!(
        with_lock(&c, "x", o, || ()),
        Err(LockError::Timeout(_))
    ));
}
#[test]
fn releases_on_panic() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let _ =
        std::panic::catch_unwind(|| with_lock(&c, "x", LockOptions::default(), || panic!("test")));
    assert!(!c.pacer_home.join("orca/x.lock").exists());
}

#[test]
fn an_ambiguous_ps_answer_is_alive_and_only_a_clean_no_such_process_is_gone() {
    // exit 1, nothing printed, nothing on stderr: the one clean "no such process".
    assert_eq!(classify_ps(Some(1), "", true), Probe::Gone);
    // Anything else that prints nothing is ambiguous and fails safe.
    assert_eq!(classify_ps(Some(1), "", false), Probe::Alive(None));
    assert_eq!(classify_ps(Some(0), "", true), Probe::Alive(None));
    assert_eq!(classify_ps(Some(2), "", true), Probe::Alive(None));
    assert_eq!(classify_ps(None, "  \n", true), Probe::Alive(None));
    // A zombie is gone; a stopped process is alive with its start time.
    assert_eq!(
        classify_ps(Some(0), "Z  Mon Dec 16 10:00:00 2026\n", true),
        Probe::Gone
    );
    assert_eq!(
        classify_ps(Some(0), "TN   Mon Dec  16 10:00:00 2026\n", true),
        Probe::Alive(Some("Mon Dec 16 10:00:00 2026".into()))
    );
}

/// A `ps` line whose start time does not have the `lstart` shape (truncated, interleaved or
/// localised output) is alive with no start time: it is never compared with the recorded one, so
/// it can never read as pid reuse.
#[test]
fn a_garbled_ps_line_is_alive_and_never_pid_reuse() {
    let record = "4242\tMon Dec 16 10:00:00 2026\n";
    for line in [
        "S  Mon Dec 16 10:00",
        "S  Mon Dec 16 10:00:00",
        "S  garbage",
        "S  Mon Dec 16 10:00:00 2026 extra",
        "S  lun. déc. 16 10:00:00 2026",
        "S  Mon Dec 16 1o:00:00 2026",
    ] {
        let probed = classify_ps(Some(0), &format!("{line}\n"), true);
        assert_eq!(probed, Probe::Alive(None), "{line}");
        assert!(!owner_is_gone(record, &|_| probed.clone()), "{line}");
    }
    assert_eq!(
        classify_ps(Some(0), "S  Tue Dec  1 09:05:07 2026\n", true),
        Probe::Alive(Some("Tue Dec 1 09:05:07 2026".into()))
    );
}

#[test]
fn a_gone_probe_is_confirmed_by_a_second_one_on_every_platform() {
    // The live probe of a pid that existed and was reaped is gone (and takes the confirming
    // answer too); this process is alive.
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    assert_eq!(probe(pid), Probe::Gone);
    assert!(matches!(probe(std::process::id()), Probe::Alive(_)));
}

#[test]
fn gone_needs_two_agreeing_probes_and_never_rests_on_one() {
    // A first alive answer is final; the second probe is never taken.
    assert_eq!(
        confirm_gone(Probe::Alive(None), || panic!("no second probe")),
        Probe::Alive(None)
    );
    assert_eq!(
        confirm_gone(Probe::Alive(Some("s".into())), || panic!("no second probe")),
        Probe::Alive(Some("s".into()))
    );
    // Gone then alive (a transient ambiguous first answer) reads as alive.
    assert_eq!(
        confirm_gone(Probe::Gone, || Probe::Alive(None)),
        Probe::Alive(None)
    );
    assert_eq!(
        confirm_gone(Probe::Gone, || Probe::Alive(Some("s".into()))),
        Probe::Alive(Some("s".into()))
    );
    // Gone twice is gone.
    assert_eq!(confirm_gone(Probe::Gone, || Probe::Gone), Probe::Gone);
    // An ambiguous probe never permits takeover of a recorded owner or child.
    let record = "4242\tMon Dec 16 10:00:00 2026\n";
    let ambiguous = confirm_gone(Probe::Gone, || Probe::Alive(None));
    assert!(!owner_is_gone(record, &|_| ambiguous.clone()));
}

#[test]
fn a_start_time_mismatch_means_the_pid_was_reused_and_the_owner_is_gone() {
    let record = "4242\tMon Dec 16 10:00:00 2026\n";
    assert!(owner_is_gone(record, &|_| Probe::Alive(Some(
        "Tue Dec 17 11:11:11 2026".into()
    ))));
    assert!(!owner_is_gone(record, &|_| Probe::Alive(Some(
        "Mon Dec 16 10:00:00 2026".into()
    ))));
    let with_child = format!("{record}child\t4243\tMon Dec 16 10:00:01 2026\n");
    assert!(!children_gone(&with_child, &|_| Probe::Alive(None)));
    assert!(children_gone(&with_child, &|_| Probe::Alive(Some(
        "other".into()
    ))));
}
