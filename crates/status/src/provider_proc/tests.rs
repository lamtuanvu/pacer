#![allow(clippy::unwrap_used)]
use super::testkit::stub;
use super::*;

fn ctx(dir: &std::path::Path) -> Ctx {
    Ctx {
        home: dir.to_path_buf(),
        pacer_home: dir.join("pacer"),
        env: HashMap::from([("PATH".into(), format!("{}:/usr/bin:/bin", dir.display()))]),
        now: 0.0,
    }
}

#[test]
fn a_quiet_stub_returns_its_output_and_code() {
    let dir = tempfile::tempdir().unwrap();
    stub(dir.path(), "tool", "echo out; echo err >&2; exit 3");
    let c = ctx(dir.path());
    let out = run(
        &c,
        Call {
            argv: &["tool"],
            env: minimal_environment(&c.env, "tool"),
            timeout: Duration::from_secs(5),
            exchange: None,
        },
    )
    .unwrap();
    assert_eq!(
        (out.code, out.stdout.trim(), out.stderr.trim()),
        (3, "out", "err")
    );
    assert!(!out.timed_out);
}

#[test]
fn a_missing_executable_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(dir.path());
    assert!(
        run(
            &c,
            Call {
                argv: &["no-such-tool"],
                env: HashMap::new(),
                timeout: Duration::from_secs(1),
                exchange: None,
            },
        )
        .is_none()
    );
}

#[test]
fn a_timeout_stops_the_child_and_its_descendants() {
    let dir = tempfile::tempdir().unwrap();
    let pids = dir.path().join("pids");
    stub(
        dir.path(),
        "tool",
        &format!("sleep 30 &\necho $$ $! > {}\nwait", pids.display()),
    );
    let c = ctx(dir.path());
    let mut wait = 300;
    let out = loop {
        let out = run(
            &c,
            Call {
                argv: &["tool"],
                env: minimal_environment(&c.env, "tool"),
                timeout: Duration::from_millis(wait),
                exchange: None,
            },
        )
        .unwrap();
        // A loaded host may stop the stub before it wrote its pids: wait longer.
        if pids.exists() || wait > 10_000 {
            break out;
        }
        wait *= 3;
    };
    assert!(out.timed_out);
    let text = std::fs::read_to_string(&pids).unwrap();
    for pid in text.split_whitespace() {
        let pid: i32 = pid.parse().unwrap();
        assert!(
            nix::sys::signal::kill(Pid::from_raw(pid), None).is_err(),
            "pid {pid} is still alive"
        );
    }
}

#[test]
fn a_descendant_outside_the_group_that_holds_the_pipes_does_not_hang_the_read() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("detached.pid");
    // `perl` puts the helper in its own session, out of reach of the group kill.
    stub(
        dir.path(),
        "tool",
        &format!(
            "perl -e 'use POSIX; POSIX::setsid(); open(F, \">{p}.tmp\"); print F $$; close F; rename \"{p}.tmp\", \"{p}\"; exec \"sleep\", \"30\"' &\nn=0\nwhile [ ! -f {p} ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done\necho done",
            p = pid_file.display()
        ),
    );
    let _guard = KillRecorded(pid_file.clone());
    let c = ctx(dir.path());
    let started = Instant::now();
    let out = run(
        &c,
        Call {
            argv: &["tool"],
            env: minimal_environment(&c.env, "tool"),
            timeout: Duration::from_secs(20),
            exchange: None,
        },
    )
    .unwrap();
    let took = started.elapsed();
    let helper = std::fs::read_to_string(&pid_file).ok();
    assert!(helper.is_some(), "the helper never started");
    assert!(out.retained, "{out:?}");
    assert_eq!(out.stdout.trim(), "done");
    assert!(took < Duration::from_secs(10), "{took:?}");
}

/// Kills the process whose pid a stub recorded, however the test ends.
struct KillRecorded(std::path::PathBuf);
impl Drop for KillRecorded {
    fn drop(&mut self) {
        if let Some(pid) = std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|t| t.trim().parse::<i32>().ok())
        {
            let _ = nix::sys::signal::kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
}

#[test]
fn a_descendant_that_traps_term_is_killed_when_the_leader_dies_on_term() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("trapper.pid");
    // The helper ignores TERM; the leader (a plain `sh wait`) dies on it.
    stub(
        dir.path(),
        "tool",
        &format!(
            "(trap '' TERM; exec sleep 30) &\necho $! > {p}.tmp && mv {p}.tmp {p}\nwait",
            p = pid_file.display()
        ),
    );
    let _guard = KillRecorded(pid_file.clone());
    let c = ctx(dir.path());
    let mut wait = 400;
    let out = loop {
        let out = run(
            &c,
            Call {
                argv: &["tool"],
                env: minimal_environment(&c.env, "tool"),
                timeout: Duration::from_millis(wait),
                exchange: None,
            },
        )
        .unwrap();
        if pid_file.exists() || wait > 10_000 {
            break out;
        }
        wait *= 3;
    };
    assert!(out.timed_out);
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        nix::sys::signal::kill(Pid::from_raw(pid), None).is_err(),
        "the TERM-ignoring descendant {pid} survived"
    );
}

/// Kills every helper a stub recorded as `helper-<pid>` in a directory.
struct KillHelpers(std::path::PathBuf);
impl Drop for KillHelpers {
    fn drop(&mut self) {
        for entry in std::fs::read_dir(&self.0).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(pid) = name
                .strip_prefix("helper-")
                .and_then(|p| p.parse::<i32>().ok())
            {
                let _ = nix::sys::signal::kill(Pid::from_raw(pid), Signal::SIGKILL);
            }
        }
    }
}

#[test]
fn helpers_that_hold_only_stdout_count_against_the_reader_cap() {
    let dir = tempfile::tempdir().unwrap();
    let marks = dir.path().join("marks");
    std::fs::create_dir_all(&marks).unwrap();
    let _guard = KillHelpers(marks.clone());
    // The helper leaves the group and the session and keeps stdout; stderr goes away.
    stub(
        dir.path(),
        "tool",
        &format!(
            "before=$(ls {m} | wc -l)\nperl -e 'use POSIX; POSIX::setsid(); open(F, \">{m}/helper-$$\"); close F; exec \"sleep\", \"30\"' 2>/dev/null &\nn=0\nwhile [ $(ls {m} | wc -l) -le $before ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done",
            m = marks.display()
        ),
    );
    let c = ctx(dir.path());
    let live = Arc::new(AtomicUsize::new(0));
    let go = || {
        run_counted(
            &c,
            Call {
                argv: &["tool"],
                env: minimal_environment(&c.env, "tool"),
                timeout: Duration::from_secs(20),
                exchange: None,
            },
            &live,
            3,
        )
        .unwrap()
    };
    // Each run leaves one counted stdout reader behind; the cap (3; a run needs two
    // free) refuses the third.
    for held in 1..=2 {
        let out = go();
        assert!(out.retained && !out.refused, "{out:?}");
        assert_eq!(live.load(Ordering::SeqCst), held);
    }
    let refused = go();
    assert!(refused.refused, "{refused:?}");
    assert_eq!(
        std::fs::read_dir(&marks).unwrap().count(),
        2,
        "a refused run spawns nothing"
    );
}

#[test]
fn the_secret_environment_is_not_passed() {
    let mut env = HashMap::new();
    env.insert("PATH".to_string(), "/usr/bin".to_string());
    env.insert("PACER_TOKEN".to_string(), "x".to_string());
    env.insert("ARK_API_KEY".to_string(), "k".to_string());
    assert!(!minimal_environment(&env, "opencode").contains_key("PACER_TOKEN"));
    assert!(minimal_environment(&env, "arkcli").contains_key("ARK_API_KEY"));
    assert!(!minimal_environment(&env, "opencode").contains_key("ARK_API_KEY"));
}
