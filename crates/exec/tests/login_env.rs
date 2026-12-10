#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The login environment: ported from the B12 `pacer-status` tests, which
//! now live with the code that owns the spawn. Fake login shells are scripts
//! in a temp dir; nothing here runs the user's real shell profile.

use pacer_exec::login_env::{Env, LoginEnv, TerminalEnv, login_shell};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

/// A fake login shell invoked as `fake -l -i -c COMMAND`: `$body` runs first
/// (profile noise, PATH edits, sleeps), then COMMAND through a real `sh`.
fn fake_shell(body: &str) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let script = format!(
        "#!/bin/sh\n{body}\nprev=\"\"\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"-c\" ]; then exec sh -c \"$a\"; fi\n  prev=\"$a\"\ndone\n"
    );
    let path = d.path().join("fake");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    d
}

fn env_of(pairs: &[(&str, &str)]) -> Env {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn with_shell(dir: &tempfile::TempDir) -> Env {
    env_of(&[
        ("SHELL", dir.path().join("fake").to_str().unwrap()),
        ("PATH", "/usr/bin:/bin"),
        ("PACER_LOGIN_ENV", "on"),
    ])
}

fn path_of(t: &TerminalEnv) -> String {
    match t {
        TerminalEnv::Login { env, .. } => env["PATH"].clone(),
        TerminalEnv::Service { reason } => panic!("login shell not used: {reason}"),
    }
}

#[test]
fn profile_noise_is_ignored_and_the_login_path_wins() {
    let dir = fake_shell("echo noisy-profile-output\nexport PATH=\"/opt/tool/bin:$PATH\"");
    let cwd = tempfile::tempdir().unwrap();
    let service = with_shell(&dir);
    let le = LoginEnv::new();
    let found = le.terminal_env(&service, cwd.path());
    assert!(path_of(&found).starts_with("/opt/tool/bin:"), "{found:?}");
    assert_eq!(
        le.cached_path(&service, cwd.path()).unwrap(),
        path_of(&found)
    );
    // The login shell printed its umask, which is carried.
    assert!(matches!(&found, TerminalEnv::Login { umask: Ok(m), .. } if m.len() >= 3));
}

#[test]
fn off_spawns_nothing_and_a_plain_shell_works() {
    let cwd = tempfile::tempdir().unwrap();
    let dir = fake_shell(&format!("echo spawned >> {}/marker", cwd.path().display()));
    let mut service = with_shell(&dir);
    service.insert("PACER_LOGIN_ENV".into(), "off".into());
    let le = LoginEnv::new();
    assert!(matches!(
        le.terminal_env(&service, cwd.path()),
        TerminalEnv::Service { .. }
    ));
    assert!(!cwd.path().join("marker").exists());
    assert_eq!(le.cached_path(&service, cwd.path()), None);
    // /bin/sh is always there.
    let sh = env_of(&[
        ("SHELL", "/bin/sh"),
        ("PATH", "/usr/bin:/bin:/zz/bin"),
        ("PACER_LOGIN_ENV", "on"),
    ]);
    assert!(path_of(&le.terminal_env(&sh, cwd.path())).contains("/zz/bin"));
}

#[test]
fn a_hanging_login_times_out_and_the_failure_is_cached() {
    let cwd = tempfile::tempdir().unwrap();
    let dir = fake_shell(&format!(
        "echo ran >> {}/spawn-count; exec sh -c 'sleep 10'",
        cwd.path().display()
    ));
    let service = with_shell(&dir);
    let le = LoginEnv::new();
    let started = Instant::now();
    let first = le.terminal_env(&service, cwd.path());
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "{:?}",
        started.elapsed()
    );
    assert!(
        matches!(first, TerminalEnv::Service { ref reason } if reason.contains("did not finish"))
    );
    assert_eq!(le.cached_path(&service, cwd.path()), None);
    let _ = le.terminal_env(&service, cwd.path());
    let count = std::fs::read_to_string(cwd.path().join("spawn-count")).unwrap();
    assert_eq!(
        count.matches("ran").count(),
        1,
        "the failure is cached for the TTL"
    );
}

#[test]
fn closed_stdout_then_sleep_is_bounded() {
    let cwd = tempfile::tempdir().unwrap();
    let dir = fake_shell("exec >&-; exec sleep 30");
    let service = with_shell(&dir);
    let started = Instant::now();
    let found = LoginEnv::new().terminal_env(&service, cwd.path());
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(matches!(found, TerminalEnv::Service { .. }));
}

fn pid_alive(pid: i32) -> bool {
    pacer_exec::procs::lookup(pid).is_some_and(|p| !p.is_dead())
}

#[test]
fn a_timeout_kills_the_whole_process_group() {
    let cwd = tempfile::tempdir().unwrap();
    let pidfile = cwd.path().join("bgpid");
    let dir = fake_shell(&format!(
        "sleep 40 &\necho $! > {}\nexec sleep 30",
        pidfile.display()
    ));
    let service = with_shell(&dir);
    let _ = LoginEnv::new().terminal_env(&service, cwd.path());
    let pid: i32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while pid_alive(pid) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        !pid_alive(pid),
        "background profile process {pid} survived the timeout"
    );
}

#[test]
fn the_shell_comes_from_the_passwd_entry_when_shell_is_unset() {
    let none = env_of(&[("PATH", "/usr/bin")]);
    let found = login_shell(&none);
    // Whatever the passwd entry says, it is absolute and exists.
    assert!(found.is_none_or(|p| p.is_absolute() && p.exists()));
    let bad = env_of(&[("SHELL", "relative/sh")]);
    assert_ne!(login_shell(&bad), Some("relative/sh".into()));
}

/// Child entry points, re-exec'd by the parent tests below.
#[test]
#[ignore]
fn child_warm_stderr() {
    let Ok(dir) = std::env::var("B12_CHILD_SHELL_DIR") else {
        return;
    };
    let cwd = tempfile::tempdir().unwrap();
    let service = env_of(&[
        ("SHELL", &format!("{dir}/fake")),
        ("PATH", "/usr/bin:/bin"),
        ("PACER_LOGIN_ENV", "on"),
    ]);
    let _ = LoginEnv::new().terminal_env(&service, cwd.path());
}

#[test]
fn login_shell_stderr_is_discarded() {
    let dir = fake_shell("echo SECRET_PROFILE_STDERR_MARKER >&2");
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["child_warm_stderr", "--exact", "--nocapture", "--ignored"])
        .env("B12_CHILD_SHELL_DIR", dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("SECRET_PROFILE_STDERR_MARKER"));
}

/// `zsh -f -i` stands in for the user's `-l -i` shell; it records `pid pgid tty`.
fn zsh_fake_shell(record: &Path) -> Option<tempfile::TempDir> {
    let zsh = std::env::var_os("PATH")?
        .to_string_lossy()
        .split(':')
        .map(|d| Path::new(d).join("zsh"))
        .find(|p| p.is_file())?;
    let d = tempfile::tempdir().unwrap();
    let script = format!(
        "#!/bin/sh\nps -o pid=,pgid=,tty= -p $$ > {rec}\nprev=\"\"\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"-c\" ]; then exec {zsh} -f -i -c \"$a\"; fi\n  prev=\"$a\"\ndone\n",
        rec = record.display(),
        zsh = zsh.display()
    );
    let path = d.path().join("fake");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    Some(d)
}

/// Run by the parent under `script(1)`, so it has a controlling terminal.
#[test]
#[ignore]
fn child_tty_warm() {
    let Ok(dir) = std::env::var("B12_CHILD_SHELL_DIR") else {
        return;
    };
    let record = std::path::PathBuf::from(std::env::var("B12_CHILD_RECORD").unwrap());
    assert!(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .is_ok(),
        "the test process must have a controlling terminal"
    );
    let cwd = tempfile::tempdir().unwrap();
    let marker = format!("{}/bin", cwd.path().display());
    let service = env_of(&[
        ("SHELL", &format!("{dir}/fake")),
        ("PATH", &format!("/usr/bin:/bin:{marker}")),
        ("PACER_LOGIN_ENV", "on"),
    ]);
    let started = Instant::now();
    let found = LoginEnv::new().terminal_env(&service, cwd.path());
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "an interactive shell must not stop on the terminal ({:?})",
        started.elapsed()
    );
    assert!(path_of(&found).contains(&marker), "{found:?}");
    let rec = std::fs::read_to_string(&record).unwrap();
    let f: Vec<&str> = rec.split_whitespace().collect();
    assert_eq!(f.len(), 3, "record: {rec:?}");
    assert_eq!(f[0], f[1], "the shell leads its own group and session");
    assert!(
        f[2].starts_with('?'),
        "the shell has no controlling terminal, got {:?}",
        f[2]
    );
    println!("TTY_CHILD_OK");
}

/// B12: the service may run in a terminal (`pacer serve`). The login shell must
/// be in its own session or `zsh -i` calls `tcsetpgrp` as a background group,
/// stops on SIGTTOU and is killed at 5 s with the failure cached.
#[test]
fn warm_succeeds_when_the_service_has_a_controlling_terminal() {
    let Some(script) = [
        "/usr/bin/script",
        "/bin/script",
        "/usr/bin/util-linux-script",
    ]
    .iter()
    .map(Path::new)
    .find(|p| p.is_file()) else {
        eprintln!("SKIPPED: script(1) not found");
        return;
    };
    let rec_dir = tempfile::tempdir().unwrap();
    let record = rec_dir.path().join("record");
    let Some(dir) = zsh_fake_shell(&record) else {
        eprintln!("SKIPPED: zsh not found");
        return;
    };
    let exe = std::env::current_exe().unwrap();
    let mut cmd = std::process::Command::new(script);
    if cfg!(target_os = "macos") {
        cmd.args(["-q", "/dev/null"]).arg(&exe);
        cmd.args(["child_tty_warm", "--exact", "--nocapture", "--ignored"]);
    } else {
        cmd.args(["-qec"])
            .arg(format!(
                "{} child_tty_warm --exact --nocapture --ignored",
                exe.display()
            ))
            .arg("/dev/null");
    }
    let out = cmd
        .env("B12_CHILD_SHELL_DIR", dir.path())
        .env("B12_CHILD_RECORD", &record)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("TTY_CHILD_OK"),
        "child failed: {:?}\nstdout: {text}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}
