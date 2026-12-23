#![allow(clippy::unwrap_used)]
//! S2.4: the OS notifier runs fake `osascript` and `notify-send` scripts found through its own
//! search path. No test posts a real notification or touches the process `PATH`.
use pacer_events::{Notifier, notifier::Message, notifier_os::Platform};
use pacer_events::{OsNotifier, notifier_os::argv};
use pacer_foundation::Ctx;
use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn ctx(dir: &Path) -> Ctx {
    Ctx::with(dir.to_path_buf(), dir.to_path_buf(), HashMap::new(), 1000.0)
}

fn message(title: &str, body: &str) -> Message {
    Message {
        key: "k".into(),
        title: title.into(),
        body: body.into(),
        url: "/app/#/".into(),
    }
}

/// A fake command named `name` that records one argument per line to `log` and exits `code`.
fn fake(dir: &Path, name: &str, log: &Path, code: i32, extra: &str) -> PathBuf {
    let path = dir.join(name);
    let script = format!(
        "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{}'; done\n{extra}\nexit {code}\n",
        log.display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn macos_passes_a_quote_laden_title_as_an_argument_never_in_script_text() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, log) = (dir.path().join("bin"), dir.path().join("argv.log"));
    std::fs::create_dir(&bin).unwrap();
    fake(&bin, "osascript", &log, 0, "");
    let notifier = OsNotifier::with_platform(Platform::MacOs).with_search_path(bin.as_os_str());
    let title = r#"say "hi" & 'bye' \ `x` $(y)"#;
    let sent = notifier
        .deliver(&ctx(dir.path()), &message(title, "line\nbody"))
        .unwrap();
    assert!(sent);
    let lines: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(
        lines[..7],
        [
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            title
        ]
    );
    // The script lines are fixed text; the title appears only as the argument after them.
    assert_eq!(lines.iter().filter(|l| l.contains("hi")).count(), 1);
    assert_eq!(lines[7], "line");
}

#[test]
fn linux_runs_notify_send_with_a_double_dash_before_title_and_body() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, log) = (dir.path().join("bin"), dir.path().join("argv.log"));
    std::fs::create_dir(&bin).unwrap();
    fake(&bin, "notify-send", &log, 0, "");
    let notifier = OsNotifier::with_platform(Platform::Linux).with_search_path(bin.as_os_str());
    assert!(
        notifier
            .deliver(&ctx(dir.path()), &message("-rf", "body"))
            .unwrap()
    );
    let text = std::fs::read_to_string(&log).unwrap();
    assert_eq!(text, "--\n-rf\nbody\n");
}

#[test]
fn a_nonzero_exit_is_reported_not_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, log) = (dir.path().join("bin"), dir.path().join("argv.log"));
    std::fs::create_dir(&bin).unwrap();
    fake(&bin, "osascript", &log, 1, "");
    let notifier = OsNotifier::with_platform(Platform::MacOs).with_search_path(bin.as_os_str());
    assert_eq!(
        notifier.deliver(&ctx(dir.path()), &message("t", "b")),
        Ok(false)
    );
}

#[test]
fn a_missing_command_is_an_error_the_pump_treats_as_not_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let notifier =
        OsNotifier::with_platform(Platform::MacOs).with_search_path(dir.path().as_os_str());
    assert!(
        notifier
            .deliver(&ctx(dir.path()), &message("t", "b"))
            .is_err()
    );
}

#[test]
fn availability_needs_the_command_on_the_search_path() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("l");
    let with = OsNotifier::with_platform(Platform::Linux).with_search_path(dir.path().as_os_str());
    assert!(!with.available(&ctx(dir.path())));
    fake(dir.path(), "notify-send", &log, 0, "");
    assert!(with.available(&ctx(dir.path())));
}

#[test]
fn the_child_gets_a_cleared_environment() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, log) = (dir.path().join("bin"), dir.path().join("argv.log"));
    std::fs::create_dir(&bin).unwrap();
    let env_out = dir.path().join("env");
    fake(
        &bin,
        "notify-send",
        &log,
        0,
        &format!("env > '{}'", env_out.display()),
    );
    // SAFETY-free check: the test process env holds PATH/HOME at least; secrets are not forwarded.
    let notifier = OsNotifier::with_platform(Platform::Linux).with_search_path(bin.as_os_str());
    assert!(
        notifier
            .deliver(&ctx(dir.path()), &message("t", "b"))
            .unwrap()
    );
    let text = std::fs::read_to_string(&env_out).unwrap();
    for line in text.lines() {
        let name = line.split('=').next().unwrap();
        assert!(
            [
                "PATH",
                "HOME",
                "LANG",
                "PWD",
                "SHLVL",
                "_",
                "DISPLAY",
                "WAYLAND_DISPLAY",
                "DBUS_SESSION_BUS_ADDRESS",
                "XDG_RUNTIME_DIR",
                "OLDPWD"
            ]
            .contains(&name)
                || name.starts_with("LC_"),
            "leaked {name}"
        );
    }
}

#[test]
fn an_unknown_platform_spawns_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, log) = (dir.path().join("bin"), dir.path().join("argv.log"));
    std::fs::create_dir(&bin).unwrap();
    let marker = dir.path().join("ran");
    for name in ["osascript", "notify-send", "terminal-notifier"] {
        fake(
            &bin,
            name,
            &log,
            0,
            &format!("touch '{}'", marker.display()),
        );
    }
    let notifier = OsNotifier::with_platform(Platform::Other).with_search_path(bin.as_os_str());
    assert!(!notifier.available(&ctx(dir.path())));
    assert_eq!(
        notifier.deliver(&ctx(dir.path()), &message("t", "b")),
        Ok(false)
    );
    assert!(!marker.exists() && !log.exists());
    assert_eq!(argv(Platform::Other, "t", "b"), None);
}

#[test]
fn a_command_that_hangs_is_killed_at_the_bound() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, log) = (dir.path().join("bin"), dir.path().join("argv.log"));
    std::fs::create_dir(&bin).unwrap();
    let pid = dir.path().join("pid");
    fake(
        &bin,
        "notify-send",
        &log,
        0,
        &format!("echo $$ > '{}'\nexec /bin/sleep 30", pid.display()),
    );
    let notifier = OsNotifier::with_platform(Platform::Linux)
        .with_search_path(bin.as_os_str())
        .with_timeout(Duration::from_millis(2500));
    let start = Instant::now();
    assert_eq!(
        notifier.deliver(&ctx(dir.path()), &message("t", "b")),
        Ok(false)
    );
    let took = start.elapsed();
    eprintln!("hang test took {took:?}");
    // It really ran into the bound (not an early exit 127) and was cut off there.
    assert!(took >= Duration::from_millis(2400), "{took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
    let pid: i32 = std::fs::read_to_string(&pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Reaped, not left as a zombie: a zombie would still accept signal 0.
    let gone = rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap());
    assert!(gone.is_err(), "child {pid} still alive");
}

#[test]
fn text_beyond_the_bounds_is_clipped_and_nul_is_replaced() {
    let long = "x".repeat(5000);
    let argv = argv(Platform::Linux, &long, &format!("a\0b{long}")).unwrap();
    assert_eq!(argv[2].encode_utf16().count(), 256);
    assert_eq!(argv[3].encode_utf16().count(), 2048);
    assert!(argv[3].starts_with("a b"));
    let mac = pacer_events::notifier_os::argv(Platform::MacOs, "-v", "b").unwrap();
    assert_eq!(mac[7], " -v");
    assert_eq!(
        pacer_events::notifier_os::argv(Platform::MacOs, "t", "-edo").unwrap()[8],
        " -edo"
    );
}

#[test]
fn a_disabled_pacer_notify_delivers_nothing_and_runs_no_command() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, log) = (dir.path().join("bin"), dir.path().join("argv.log"));
    std::fs::create_dir(&bin).unwrap();
    fake(&bin, "notify-send", &log, 0, "");
    let notifier = OsNotifier::with_platform(Platform::Linux).with_search_path(bin.as_os_str());
    let ctx = ctx(dir.path());
    assert!(notifier.deliver(&ctx, &message("t", "b")).unwrap());
    std::fs::remove_file(&log).unwrap();
    std::fs::write(
        dir.path().join("strategy.yaml"),
        "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\nplugins:\n  disabled: [pacer-notify]\n",
    )
    .unwrap();
    assert!(!notifier.deliver(&ctx, &message("t", "b")).unwrap());
    assert!(!log.exists(), "the notifier command ran");
}
