#![allow(clippy::unwrap_used, clippy::expect_used)]

use pacer_admission::{Blocker, BlockerKind, WorkLease, begin_blocker};
use pacer_session_host::{
    pipe::pipe_streams,
    run_dir::{RunSpec, SessionMode, StopOptions, start_run, stop_run, stop_run_with, with_umask},
    socket::socket_path_in,
};
use pacer_sessions::run::read_run;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::tempdir;

struct NativeRunGuard(PathBuf);
impl Drop for NativeRunGuard {
    fn drop(&mut self) {
        if let Ok(token) = fs::read_to_string(self.0.join("host.stop.token")) {
            let _ = pacer_foundation::fsutil::write_private(
                &self.0.join("host.stop.request"),
                &serde_json::to_vec(&(token, 0_u64)).unwrap(),
            );
            let end = std::time::Instant::now() + Duration::from_secs(3);
            while !self.0.join("exit").exists() && std::time::Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, duplex},
    net::UnixListener,
};

#[test]
fn socket_path_keeps_short_direct_path_and_hashes_long_paths() {
    // A private base: never the shared `$TMPDIR/pacer-<uid>`.
    let base = tempdir().unwrap();
    let short = Path::new("/tmp/p1");
    assert_eq!(
        socket_path_in(short, base.path()).unwrap(),
        short.join("session.sock")
    );

    let long_seg = "a".repeat(110);
    let long = PathBuf::from(format!("/tmp/{long_seg}"));
    let resolved = socket_path_in(&long, base.path()).unwrap();
    let text = resolved.to_string_lossy();
    assert!(text.ends_with(".sock"), "{text}");
    assert_ne!(resolved, long.join("session.sock"));
    assert!(resolved.starts_with(base.path()), "{text}");
    assert_eq!(
        fs::metadata(resolved.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
}

#[tokio::test]
async fn pipe_streams_rejects_bad_paths_and_relays_unix_socket() {
    let (r, w) = duplex(64);
    assert!(
        pipe_streams(Path::new("relative.sock"), r, w)
            .await
            .is_err()
    );

    let dir = tempdir().unwrap();
    let sock = dir.path().join("s.sock");
    let listener = UnixListener::bind(&sock).unwrap();

    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 5];
        stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"hello");
        stream.write_all(b"world").await.unwrap();
        stream.shutdown().await.unwrap();
    });

    let (mut client_in_w, client_in_r) = duplex(64);
    let (client_out_w, mut client_out_r) = duplex(64);
    client_in_w.write_all(b"hello").await.unwrap();
    client_in_w.shutdown().await.unwrap();

    let code = pipe_streams(&sock, client_in_r, client_out_w)
        .await
        .unwrap();
    assert_eq!(code, 0);
    let mut out = Vec::new();
    client_out_r.read_to_end(&mut out).await.unwrap();
    assert_eq!(out, b"world");
    server.await.unwrap();
}

#[test]
fn with_umask_wraps_valid_octal_and_ignores_invalid() {
    let argv = vec!["/bin/echo".into(), "hi".into()];
    assert_eq!(with_umask(&argv, None), argv);
    assert_eq!(with_umask(&argv, Some("89")), argv);
    let wrapped = with_umask(&argv, Some("027"));
    assert_eq!(
        wrapped,
        vec![
            "/bin/sh",
            "-c",
            "umask \"$1\" && shift && exec \"$@\"",
            "pacer-umask",
            "027",
            "/bin/echo",
            "hi"
        ]
    );
}

#[tokio::test]
async fn start_run_pipe_executes_wrapper_clears_stale_and_finishes_lease() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("pacer-home");
    fs::create_dir_all(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();

    let dir = home.join("runs/t_1/1");
    let _guard_t_1 = NativeRunGuard(dir.clone());
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("exit"), "99\n").unwrap();
    fs::write(dir.join("session.log"), "stale").unwrap();

    let cwd = tmp.path().join("work");
    fs::create_dir_all(&cwd).unwrap();

    let mut env = BTreeMap::new();
    env.insert("PATH".into(), "/bin:/usr/bin".into());
    env.insert(
        "PACER_COMPLETION_NONCE".into(),
        "pipe-completion-fixture".into(),
    );
    env.insert("HOME".into(), tmp.path().to_string_lossy().into());
    env.insert(
        "PACER_FIXTURE_EXE".into(),
        std::env::current_exe().unwrap().display().to_string(),
    );

    let pid = start_run(&RunSpec {
        dir: dir.clone(),
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            "cat; echo err-line >&2; exit 0".into(),
        ],
        cwd,
        env,
        stdin: Some("from-stdin\n".into()),
        session: Some(SessionMode::Pipe),
        session_command: Some(native_command(tmp.path())),
        ..Default::default()
    })
    .unwrap();
    assert!(pid > 0);
    assert!(!dir.join("session.log").exists());
    assert_eq!(
        fs::metadata(dir.join("run.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(dir.join("stdin"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(dir.join("admission.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let state = read_run(&dir);
        // The wrapper records `exit` before it finishes the admission lease, so wait for both.
        if state.exit.is_some() && dir.join("admission.complete").exists() {
            assert_eq!(state.exit, Some(0));
            assert!(!state.alive);
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "run did not finish");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert_eq!(
        fs::read_to_string(dir.join("stdout")).unwrap(),
        "from-stdin\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("stderr")).unwrap(),
        "err-line\n"
    );
    let admission: Value =
        serde_json::from_slice(&fs::read(dir.join("admission.json")).unwrap()).unwrap();
    let complete = fs::read_to_string(dir.join("admission.complete")).unwrap();
    assert!(admission["lease"].as_str().is_some());
    assert_eq!(complete.trim(), "pipe-completion-fixture");
}

#[tokio::test]
async fn stop_run_terminates_live_wrapper_and_escalates_when_trapped() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("pacer-home");
    fs::create_dir_all(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let dir = home.join("runs/t_2/1");
    let _guard_t_2 = NativeRunGuard(dir.clone());

    let mut env = BTreeMap::new();
    env.insert("PATH".into(), "/bin:/usr/bin".into());
    env.insert("HOME".into(), tmp.path().to_string_lossy().into());
    env.insert(
        "PACER_FIXTURE_EXE".into(),
        std::env::current_exe().unwrap().display().to_string(),
    );

    start_run(&RunSpec {
        dir: dir.clone(),
        argv: vec!["/bin/sleep".into(), "30".into()],
        cwd: tmp.path().to_path_buf(),
        env: env.clone(),
        session: Some(SessionMode::Pipe),
        session_command: Some(native_command(tmp.path())),
        ..Default::default()
    })
    .unwrap();

    while !dir.join("child").exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let res = stop_run(&dir, 3000).await.unwrap();
    assert_eq!(res.code, 143);
    assert!(!res.killed);

    let dir2 = home.join("runs/t_3/1");
    let _guard_t_3 = NativeRunGuard(dir2.clone());
    start_run(&RunSpec {
        dir: dir2.clone(),
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            "trap '' TERM; while :; do :; done".into(),
        ],
        cwd: tmp.path().to_path_buf(),
        env,
        session: Some(SessionMode::Pipe),
        session_command: Some(native_command(tmp.path())),
        ..Default::default()
    })
    .unwrap();
    while !dir2.join("child").exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let res2 = stop_run_with(
        &dir2,
        StopOptions {
            grace_ms: 150,
            pipe_only: true,
            require_recorded_exit: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(res2.code, 143);
    assert!(!res2.killed);
    assert_eq!(read_run(&dir2).exit, Some(143));
}

#[test]
fn interactive_run_writes_private_metadata_and_failed_prespawn_releases_lease() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("pacer-home");
    fs::create_dir_all(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();

    let dir = home.join("runs/t_4/1");
    let mut env = BTreeMap::new();
    env.insert("PATH".into(), "/bin:/usr/bin".into());
    env.insert("HOME".into(), tmp.path().to_string_lossy().into());
    env.insert(
        "PACER_FIXTURE_EXE".into(),
        std::env::current_exe().unwrap().display().to_string(),
    );

    let pid = start_run(&RunSpec {
        dir: dir.clone(),
        argv: vec!["/bin/true".into()],
        cwd: tmp.path().to_path_buf(),
        env: env.clone(),
        session: Some(SessionMode::Interactive),
        interaction_mode: Some("guided".into()),
        task_id: Some("t_4".into()),
        session_command: Some(vec!["/bin/echo".into()]),
        ..Default::default()
    })
    .unwrap();
    assert!(pid > 0);
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(dir.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let interactive: Value =
        serde_json::from_slice(&fs::read(dir.join("interactive.json")).unwrap()).unwrap();
    let token = interactive["reportToken"].as_str().unwrap();
    assert_eq!(token.len(), 64);
    assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(interactive["interactionMode"], "guided");
    let session_json: Value =
        serde_json::from_slice(&fs::read(dir.join("session.json")).unwrap()).unwrap();
    assert_eq!(session_json["interactive"], true);
    assert_eq!(session_json["capBytes"], 8 * 1024 * 1024);

    // Clean up lease created for that dummy interactive echo command
    let admission: Value =
        serde_json::from_slice(&fs::read(dir.join("admission.json")).unwrap()).unwrap();
    WorkLease::resume(&home, admission["lease"].as_str().unwrap())
        .finish()
        .unwrap();

    // Missing cwd fails pre-spawn and finishes the lease it created.
    let bad_dir = home.join("runs/t_5/1");
    assert!(
        start_run(&RunSpec {
            dir: bad_dir,
            argv: vec!["/bin/true".into()],
            cwd: tmp.path().join("missing-cwd"),
            env,
            session: Some(SessionMode::Pipe),
            ..Default::default()
        })
        .is_err()
    );
    // An unrelated lease verifies no leaked blocker remains when we begin+finish one.
    let check = begin_blocker(
        &home,
        Blocker {
            kind: BlockerKind::Operation,
            id: "check".into(),
            label: "check".into(),
        },
    )
    .unwrap();
    check.finish().unwrap();
}

/// The provisional `session.version` names a real build version, never the crate's `0.0.0`.
#[test]
fn the_provisional_host_version_is_the_build_version() {
    let package = concat!(env!("CARGO_MANIFEST_DIR"), "/../../package.json");
    let package: Value = serde_json::from_str(&fs::read_to_string(package).unwrap()).unwrap();
    let expected = std::env::var("PACER_BUILD_VERSION")
        .ok()
        .or_else(|| package["version"].as_str().map(str::to_owned))
        .unwrap();
    assert_ne!(pacer_session_host::run_dir::HOST_VERSION, "0.0.0");
    assert_eq!(pacer_session_host::run_dir::HOST_VERSION, expected);
}

#[tokio::test]
async fn stale_child_evidence_never_signals_unrelated_sentinel() {
    use std::process::{Child, Command};
    struct Guard(Child);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("run");
    fs::create_dir(&dir).unwrap();
    // This test owns both processes; no discovered PID is ever cleaned up.
    let script = dir.join("run.sh");
    fs::write(
        &script,
        format!(
            "trap '' TERM; echo ready > '{}'; while :; do :; done\n",
            dir.join("ready").display()
        ),
    )
    .unwrap();
    let mut command = Command::new("/bin/sh");
    use std::os::unix::process::CommandExt;
    command.arg(&script).process_group(0);
    let host = Guard(command.spawn().unwrap());
    let mut sentinel = Guard(Command::new("/bin/sleep").arg("60").spawn().unwrap());
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !dir.join("ready").exists() {
        assert!(std::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    pacer_sessions::process_evidence::Evidence::read(host.0.id() as i32)
        .unwrap()
        .save(&dir.join("host.identity"))
        .unwrap();
    fs::write(dir.join("pid"), host.0.id().to_string()).unwrap();
    fs::write(dir.join("child"), sentinel.0.id().to_string()).unwrap();
    // Even a matching birth cannot authenticate a foreign parent.
    pacer_sessions::process_evidence::Evidence::read(sentinel.0.id() as i32)
        .unwrap()
        .save(&dir.join("child.identity"))
        .unwrap();
    let result = stop_run(&dir, 0).await;
    let survived = sentinel.0.try_wait().unwrap().is_none();
    assert!(survived, "stale child PID was signalled");
    assert!(
        result.is_ok(),
        "host stop must not depend on stale child files"
    );
}

#[tokio::test]
async fn contradictory_unauthenticated_hosts_refuse_instead_of_reporting_success() {
    use std::process::{Child, Command};
    struct Guard(Child);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let tmp = tempdir().unwrap();
    let mut file = Guard(Command::new("/bin/sleep").arg("60").spawn().unwrap());
    let mut recovered = Guard(Command::new("/bin/sleep").arg("60").spawn().unwrap());
    fs::write(tmp.path().join("pid"), file.0.id().to_string()).unwrap();
    let error =
        pacer_session_host::run_dir::stop_run_recovered(tmp.path(), recovered.0.id() as i64, 0)
            .await
            .unwrap_err();
    assert!(error.to_string().contains("neither authenticates"));
    assert!(file.0.try_wait().unwrap().is_none());
    assert!(recovered.0.try_wait().unwrap().is_none());
    fs::remove_file(tmp.path().join("pid")).unwrap();
    assert!(
        stop_run(tmp.path(), 0).await.is_err(),
        "absence of evidence is not a confirmed stop"
    );
}

// A child test process runs exactly the same host entry point as the CLI.
#[test]
fn native_host_entry() {
    let Ok(dir) = std::env::var("PACER_FIXTURE_RUN") else {
        return;
    };
    let code = pacer_session_host::host::run_blocking(&dir, std::env::vars().collect(), "0.22.0");
    std::process::exit(code);
}

fn native_command(root: &Path) -> Vec<String> {
    let script = root.join("host-entry.sh");
    fs::write(&script, "#!/bin/sh\nexport PACER_FIXTURE_RUN=\"$2\"\nexec \"$PACER_FIXTURE_EXE\" --exact native_host_entry --nocapture --skip \"_session $2\"\n").unwrap();
    vec!["/bin/sh".into(), script.display().to_string()]
}

#[tokio::test]
async fn pipe_term_cleanup_output_survives_requested_grace() {
    pipe_cleanup(1000, "0.3").await;
}

#[tokio::test]
async fn pipe_term_cleanup_can_take_more_than_five_seconds() {
    pipe_cleanup(6000, "5.2").await;
}

async fn pipe_cleanup(grace: u64, cleanup_seconds: &str) {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("pacer/runs/t_cleanup/1");
    let _guard_t_cleanup = NativeRunGuard(dir.clone());
    let mut env = BTreeMap::from([
        ("PATH".into(), "/bin:/usr/bin".into()),
        ("HOME".into(), tmp.path().display().to_string()),
        ("PACER_LOGIN_ENV".into(), "off".into()),
        ("PACER_FIXTURE_RUN".into(), dir.display().to_string()),
        (
            "PACER_FIXTURE_EXE".into(),
            std::env::current_exe().unwrap().display().to_string(),
        ),
    ]);
    env.insert(
        "PACER_HOME".into(),
        tmp.path().join("pacer").display().to_string(),
    );
    start_run(&RunSpec {
        dir: dir.clone(), cwd: tmp.path().to_owned(), env,
        argv: vec!["/bin/sh".into(), "-c".into(), format!("trap 'sleep {cleanup_seconds}; echo cleanup-complete; exit 0' TERM; echo ready; while :; do :; done")],
        session: Some(SessionMode::Pipe), session_command: Some(native_command(tmp.path())), ..Default::default()
    }).unwrap();
    let end = tokio::time::Instant::now() + Duration::from_secs(5);
    while !fs::read_to_string(dir.join("stdout"))
        .unwrap_or_default()
        .contains("ready")
    {
        assert!(tokio::time::Instant::now() < end);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let result = stop_run(&dir, grace).await;
    assert!(result.is_ok(), "{result:?}");
    assert!(
        fs::read_to_string(dir.join("stdout"))
            .unwrap()
            .contains("cleanup-complete")
    );
}

#[tokio::test]
async fn ts_created_hosts_use_legacy_evidence_and_refuse_missing_identity() {
    use std::process::Command;
    let root = tempdir().unwrap();
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/legacy-session/create.ts");
    for mode in [
        "verified",
        "unverifiable",
        "late-child",
        "sibling-original",
        "sibling-recorded",
    ] {
        let home = root.path().join(mode);
        fs::create_dir_all(&home).unwrap();
        let dir = home.join("pacer/runs/t_legacy/1");
        struct Release(PathBuf, PathBuf);
        impl Drop for Release {
            fn drop(&mut self) {
                let _ = fs::write(self.0.join("release"), "1");
                let end = std::time::Instant::now() + Duration::from_secs(5);
                while !self.1.join("exit").exists() && std::time::Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
        let _release = Release(home.clone(), dir.clone());
        let output = Command::new("bun")
            .arg(&source)
            .arg(&dir)
            .arg(mode)
            .env("HOME", &home)
            .env("PACER_HOME", home.join("pacer"))
            .env("PACER_LOGIN_ENV", "off")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let end = tokio::time::Instant::now() + Duration::from_secs(5);
        while !home.join("ready").exists() {
            assert!(tokio::time::Instant::now() < end);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!dir.join("host.identity").exists());
        assert!(!dir.join("host.stop.token").exists());
        if mode == "late-child" {
            let child = fs::read(dir.join("child")).unwrap();
            fs::remove_file(dir.join("child")).unwrap();
            let path = dir.join("child");
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(2)).await;
                fs::write(path, child).unwrap();
            });
        }
        let began = std::time::Instant::now();
        let result = stop_run(&dir, 1000).await;
        if mode == "late-child" {
            assert!(
                began.elapsed() >= Duration::from_millis(6800),
                "readiness consumed TERM grace"
            );
        }
        fs::write(home.join("release"), "1").unwrap();
        let end = tokio::time::Instant::now() + Duration::from_secs(5);
        while !dir.join("exit").exists() {
            assert!(tokio::time::Instant::now() < end);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if mode.starts_with("sibling") {
            assert!(result.is_err(), "ambiguous sibling accepted: {result:?}");
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("refusing escalation")
            );
        } else if mode != "unverifiable" {
            assert!(result.is_ok(), "verified TS host refused: {result:?}");
            assert!(result.unwrap().killed);
        } else {
            assert!(result.is_err(), "unverified TS host was signalled");
        }
    }
}

#[test]
fn host_regressions_keep_numeric_group_cleanup_inside_the_owner() {
    let source = include_str!("host.rs");
    assert!(
        !source.contains("killpg("),
        "integration tests must request host cleanup, not signal reaped numeric groups"
    );
}
