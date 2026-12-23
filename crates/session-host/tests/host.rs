#![allow(clippy::unwrap_used, clippy::expect_used)]

use pacer_admission::WorkLease;
use pacer_session_host::{
    hook::{session_hook, session_hook_with_reader},
    host::{held_open_for_human, launch_task_id, session_host},
    hub::frame_type,
};
use pacer_sessions::{
    files::SessionLaunch,
    framing::{MAX_FRAME, WireDecoder, wire},
    recording::read_recording,
    reports::{read_held_report, read_report, write_held_report, write_report},
    run::read_run,
    version::read_session_version,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tempfile::tempdir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};

fn base_env(home: &Path, pacer_home: &Path) -> HashMap<String, String> {
    let mut env = HashMap::new();
    if let Ok(path) = std::env::var("PATH") {
        env.insert("PATH".into(), path);
    }
    env.insert("HOME".into(), home.to_string_lossy().into_owned());
    env.insert(
        "PACER_HOME".into(),
        pacer_home.to_string_lossy().into_owned(),
    );
    env
}

#[tokio::test]
async fn conversation_children_receive_no_host_or_delegation_authority() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let pacer_home = root.path().join("pacer");
    let work = root.path().join("work");
    let dir = pacer_home.join("runs/t-20261211-010203-abcd/1");
    for path in [&home, &work] {
        fs::create_dir_all(path).unwrap();
    }
    write_launch(
        &dir,
        &json!({"interactive":true,"interactionMode":"conversation",
        "argv":["/usr/bin/env"],"cwd":work,"pacerHome":pacer_home}),
    );
    let mut env = base_env(&home, &pacer_home);
    for key in [
        "PACER_WORK_GRANT",
        "PACER_AUTH_TOKEN",
        "PACER_REPORT_TOKEN",
        "PACER_UNRECOGNIZED_AUTHORITY",
    ] {
        env.insert(key.into(), "withheld".into());
    }
    let code = session_host(dir.to_str().unwrap(), env, "0.2.3").await;
    assert_eq!(code, 0);
    let output = fs::read_to_string(dir.join("stdout")).unwrap();
    for line in output.lines().filter(|line| line.starts_with("PACER_")) {
        assert!(
            ["PACER_HOME=", "PACER_RUN_DIR=", "PACER_ROLE=executor"]
                .iter()
                .any(|prefix| line.starts_with(prefix)),
            "{line}"
        );
    }
    assert!(output.contains("HOME="));
    assert!(output.contains("PACER_ROLE=executor"));
}

#[tokio::test]
async fn a_delegated_conversation_keeps_its_tasks_credentials_and_no_host_ones() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let pacer_home = root.path().join("pacer");
    let work = root.path().join("work");
    let dir = pacer_home.join("runs/t-20261211-010203-abcd/1");
    for path in [&home, &work] {
        fs::create_dir_all(path).unwrap();
    }
    write_launch(
        &dir,
        &json!({"interactive":true,"interactionMode":"conversation","delegated":true,
        "argv":["/usr/bin/env"],"cwd":work,"pacerHome":pacer_home}),
    );
    let mut env = base_env(&home, &pacer_home);
    env.insert("PACER_TASK_ID".into(), "t-20261211-010203-abcd".into());
    env.insert("PACER_HOST_LAUNCH_MARK".into(), "x".into());
    let code = session_host(dir.to_str().unwrap(), env, "0.2.3").await;
    assert_eq!(code, 0);
    let output = fs::read_to_string(dir.join("stdout")).unwrap();
    assert!(
        output.contains("PACER_TASK_ID=t-20261211-010203-abcd"),
        "{output}"
    );
    assert!(!output.contains("PACER_ADMISSION"), "{output}");
}

fn write_launch(dir: &Path, launch: &Value) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("session.json"),
        serde_json::to_vec(launch).unwrap(),
    )
    .unwrap();
}

fn write_task_file(pacer_home: &Path, id: &str, task: &Value) {
    let dir = pacer_home.join("tasks");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{id}.json")),
        serde_json::to_vec(task).unwrap(),
    )
    .unwrap();
}

async fn wait_for<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn connect_sock_path(dir: &Path) -> Option<PathBuf> {
    let alias = dir.join("session.sock.path");
    if let Ok(raw) = fs::read_to_string(&alias) {
        let p = PathBuf::from(raw.trim());
        if p.exists() {
            return Some(p);
        }
    }
    let direct = dir.join("session.sock");
    direct.exists().then_some(direct)
}

#[tokio::test]
async fn non_interactive_pty_run_writes_artifacts_routes_stdin_and_sets_private_modes() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let pacer_home = root.path().join("pacer");
    let work = root.path().join("work");
    let dir = pacer_home.join("runs/t-20261203-010203-aaaa/1");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("stdin"), "alice\n").unwrap();
    write_launch(
        &dir,
        &json!({
            "interactive": false,
            "argv": ["/bin/sh", "-c", "printf 'prompt> '; IFS= read -r line; printf 'got:%s\\n' \"$line\"; exit 0"],
            "cwd": work,
            "pacerHome": pacer_home,
            "taskId": "t-20261203-010203-aaaa",
            "completionNonce": "nonce-1"
        }),
    );

    let code = session_host(dir.to_str().unwrap(), base_env(&home, &pacer_home), "0.2.3").await;
    assert_eq!(code, 0);
    assert_eq!(read_run(&dir).exit, Some(0));
    assert_eq!(fs::read_to_string(dir.join("exit")).unwrap(), "0");
    assert_eq!(
        fs::read_to_string(dir.join("stdout")).unwrap(),
        "prompt> got:alice\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("session.host")).unwrap(),
        "builtin"
    );
    assert_eq!(
        fs::read_to_string(dir.join("admission.complete")).unwrap(),
        "nonce-1\n"
    );
    assert!(dir.join("pid").is_file());
    assert!(dir.join("child").is_file());
    assert!(dir.join("started").is_file());
    assert!(dir.join("session.ended").is_file());
    assert!(dir.join("session.ckpt").is_file());
    assert!(dir.join("session.log").is_file());

    let ver = read_session_version(&dir).unwrap();
    assert_eq!(ver.pacer, "0.2.3");
    assert_eq!(ver.versions, [2, 2]);
    assert!(ver.identity.is_some());

    let state: Value =
        serde_json::from_str(&fs::read_to_string(dir.join("session.state")).unwrap()).unwrap();
    assert_eq!(
        state,
        json!({ "viewers": 0, "controller": null, "active": null, "cols": 120, "rows": 40 })
    );

    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for file in [
        "pid",
        "child",
        "started",
        "session.version",
        "stdout",
        "stderr",
        "session.state",
        "session.host",
        "exit",
        "session.ended",
        "admission.complete",
    ] {
        assert_eq!(
            fs::metadata(dir.join(file)).unwrap().permissions().mode() & 0o777,
            0o600,
            "{file} mode"
        );
    }
}

#[tokio::test]
async fn interactive_host_answers_terminal_queries_and_masks_secrets() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let pacer_home = root.path().join("pacer");
    let work = root.path().join("work");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();

    // 1. Host answers CPR (\x1b[6n) and OSC 11 (\x1b]11;?\x07) queries.
    let dir_q = pacer_home.join("runs/t-20261203-010203-bbbb/1");
    write_launch(
        &dir_q,
        &json!({
            "interactive": true,
            "argv": [
                "/bin/sh",
                "-c",
                "stty raw -echo min 6 time 20; printf 'XY\\033[6n'; cpr=$(dd bs=6 count=1 2>/dev/null | od -An -tx1 | tr -d ' \\n'); stty raw -echo min 25 time 20; printf '\\033]11;?\\007'; osc=$(dd bs=25 count=1 2>/dev/null | od -An -tx1 | tr -d ' \\n'); stty sane; printf ':%s|%s\\n' \"$cpr\" \"$osc\""
            ],
            "cwd": work,
            "pacerHome": pacer_home
        }),
    );
    let code_q = session_host(
        dir_q.to_str().unwrap(),
        base_env(&home, &pacer_home),
        "0.2.3",
    )
    .await;
    assert_eq!(code_q, 0);
    let stdout_q = fs::read_to_string(dir_q.join("stdout")).unwrap();
    assert!(
        stdout_q.contains("XY:1b5b313b3352|1b5d31313b7267623a303030302f303030302f303030301b5c"),
        "stdout: {stdout_q}"
    );

    // 2. Host masks both PACER_KEY_* env secrets and <pacerHome>/secrets/*.key secrets.
    let dir_s = pacer_home.join("runs/t-20261203-010203-bbbc/1");
    fs::create_dir_all(pacer_home.join("secrets")).unwrap();
    fs::write(pacer_home.join("secrets/stored.key"), "stored-secret-value").unwrap();
    write_launch(
        &dir_s,
        &json!({
            "interactive": true,
            "argv": [
                "/bin/sh",
                "-c",
                "printf 'env=super-secret-token file=stored-secret-value\\n'"
            ],
            "cwd": work,
            "pacerHome": pacer_home
        }),
    );
    let mut env = base_env(&home, &pacer_home);
    env.insert("PACER_KEY_API".into(), "super-secret-token".into());

    let code_s = session_host(dir_s.to_str().unwrap(), env, "0.2.3").await;
    assert_eq!(code_s, 0);
    let stdout_s = fs::read_to_string(dir_s.join("stdout")).unwrap();
    assert!(
        stdout_s.contains("env=**** file=****"),
        "stdout: {stdout_s}"
    );
    assert!(!stdout_s.contains("super-secret-token"));
    assert!(!stdout_s.contains("stored-secret-value"));
}

#[tokio::test]
/// Session 1.2: a viewer types and sizes the shared PTY without taking control. (A 1.1 viewer's
/// take/release hand back is gone with the controller protocol; `task.hand_back` hands back.)
async fn shared_viewer_input_and_resize_reach_the_takeover_pty() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let pacer_home = root.path().join("pacer");
    let work = root.path().join("work");
    let dir = pacer_home.join("runs/t-20261203-010203-cccc/1");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();
    let done_file = root.path().join("done");
    let seen_file = root.path().join("seen");
    write_launch(
        &dir,
        &json!({
            "interactive": true,
            "takeover": true,
            "argv": [
                "/bin/sh",
                "-c",
                format!(
                    "printf 'READY\\n'; IFS= read -r line; printf '%s\\n' \"$line\" > '{}'; stty size >> '{}'; while [ ! -f '{}' ]; do sleep 0.02; done",
                    seen_file.display(),
                    seen_file.display(),
                    done_file.display()
                )
            ],
            "cwd": work,
            "pacerHome": pacer_home
        }),
    );
    write_held_report(&dir, "done", "old turn", 1).unwrap();
    assert!(read_held_report(&dir, Some(1)).is_some());

    let dir_arg = dir.to_string_lossy().into_owned();
    let env = base_env(&home, &pacer_home);
    let host_handle = tokio::spawn(async move { session_host(&dir_arg, env, "0.2.3").await });

    let sock = wait_for(|| connect_sock_path(&dir)).await;
    let mut stream = UnixStream::connect(&sock).await.unwrap();
    let mut decoder = WireDecoder::with_max_frame(MAX_FRAME);
    stream
        .write_all(
            &wire(
                frame_type::HELLO,
                serde_json::to_vec(
                    &json!({ "v": 1, "versions": [2, 2], "client": "cli", "label": "tester" }),
                )
                .unwrap()
                .as_slice(),
            )
            .unwrap(),
        )
        .await
        .unwrap();

    let mut frames = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = stream.read(&mut buf).await.unwrap();
        assert!(n > 0);
        frames.extend(decoder.push(&buf[..n]).unwrap());
        let saw_ready = frames.iter().any(|f| {
            (f.kind == frame_type::SNAPSHOT || f.kind == frame_type::OUTPUT)
                && String::from_utf8_lossy(&f.data).contains("READY")
        });
        if frames.iter().any(|f| f.kind == frame_type::SNAPSHOT) && saw_ready {
            break;
        }
    }

    stream
        .write_all(
            &wire(
                frame_type::SIZE,
                serde_json::to_vec(&json!({ "cols": 90, "rows": 30 }))
                    .unwrap()
                    .as_slice(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    stream
        .write_all(&wire(frame_type::INPUT, b"hello\r").unwrap())
        .await
        .unwrap();

    wait_for(|| {
        fs::read_to_string(&seen_file)
            .ok()
            .filter(|s| s.contains("30 90"))
    })
    .await;
    assert!(dir.join("session.input").is_file());
    assert!(dir.join("session.human-input").is_file());
    assert!(read_held_report(&dir, Some(1)).is_none());

    fs::write(&done_file, "go").unwrap();

    let mut saw_exit = false;
    while !saw_exit {
        let n = stream.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        for f in decoder.push(&buf[..n]).unwrap() {
            if f.kind == frame_type::EXIT {
                saw_exit = true;
            }
        }
    }
    assert!(saw_exit);
    let code = host_handle.await.unwrap();
    assert_eq!(code, 0);
    assert!(!sock.exists());

    let rec = read_recording(&dir, None).unwrap();
    assert!(rec.frames.iter().any(|f| f.kind == 2));
    assert!(rec.frames.iter().any(|f| f.kind == 3));
}

#[tokio::test]
async fn report_poll_stops_regular_interactive_but_respects_conversation_and_held_open() {
    // 1. Non-conversation, non-held interactive stops on report done -> exit 143.
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let pacer_home = root.path().join("pacer");
    let work = root.path().join("work");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();
    let dir1 = pacer_home.join("runs/t-20261203-010203-dddd/1");
    write_launch(
        &dir1,
        &json!({
            "interactive": true,
            "argv": ["/bin/sh", "-c", "printf 'ready\\n'; sleep 20"],
            "cwd": work,
            "pacerHome": pacer_home
        }),
    );
    let d1 = dir1.clone();
    let h1 = tokio::spawn({
        let env = base_env(&home, &pacer_home);
        let arg = d1.to_string_lossy().into_owned();
        async move { session_host(&arg, env, "0.2.3").await }
    });
    wait_for(|| dir1.join("child").is_file().then_some(())).await;
    write_report(&dir1, "done", "finished", None).unwrap();
    assert_eq!(h1.await.unwrap(), 143);

    // 2. Conversation / held-open for human does NOT auto-stop on done report.
    let task_id = "t-20261203-010203-eeee";
    write_task_file(
        &pacer_home,
        task_id,
        &json!({
            "id": task_id,
            "rev": 1,
            "kind": "small",
            "state": "running",
            "interactive": true,
            "createdAt": 100.0,
            "attempts": [],
            "brief": {"goal": "g", "repo": work}
        }),
    );
    let dir2 = pacer_home.join(format!("runs/{task_id}/1"));
    let go2 = root.path().join("go2");
    write_launch(
        &dir2,
        &json!({
            "interactive": true,
            "taskId": task_id,
            "argv": ["/bin/sh", "-c", format!("while [ ! -f '{}' ]; do sleep 0.02; done", go2.display())],
            "cwd": work,
            "pacerHome": pacer_home
        }),
    );
    let launch2: SessionLaunch =
        serde_json::from_slice(&fs::read(dir2.join("session.json")).unwrap()).unwrap();
    assert_eq!(launch_task_id(&dir2, &launch2).as_deref(), Some(task_id));
    assert!(held_open_for_human(&pacer_home, task_id));

    let h2 = tokio::spawn({
        let env = base_env(&home, &pacer_home);
        let arg = dir2.to_string_lossy().into_owned();
        async move { session_host(&arg, env, "0.2.3").await }
    });
    wait_for(|| dir2.join("child").is_file().then_some(())).await;
    write_report(&dir2, "done", "keep open", None).unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!h2.is_finished());
    fs::write(&go2, "exit").unwrap();
    assert_eq!(h2.await.unwrap(), 0);
}

#[tokio::test]
async fn rotation_and_recording_failure_never_kill_running_session() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let pacer_home = root.path().join("pacer");
    let work = root.path().join("work");
    let dir = pacer_home.join("runs/t-20261203-010203-ffff/1");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();
    let ready = root.path().join("ready");
    let finish = root.path().join("finish");
    write_launch(
        &dir,
        &json!({
            "interactive": false,
            "capBytes": 120,
            "argv": [
                "/bin/sh",
                "-c",
                format!(
                    "printf '1234567890abcdefghij1234567890abcdefghij\\n'; touch '{}'; while [ ! -f '{}' ]; do sleep 0.02; done; printf 'tail\\n'",
                    ready.display(),
                    finish.display()
                )
            ],
            "cwd": work,
            "pacerHome": pacer_home
        }),
    );
    let arg = dir.to_string_lossy().into_owned();
    let env = base_env(&home, &pacer_home);
    let handle = tokio::spawn(async move { session_host(&arg, env, "0.2.3").await });
    wait_for(|| ready.exists().then_some(())).await;
    // Break recording writes by turning stdout into a directory so further appends fail.
    fs::remove_file(dir.join("stdout")).unwrap();
    fs::create_dir(dir.join("stdout")).unwrap();
    let sock = wait_for(|| connect_sock_path(&dir)).await;
    let mut stream = UnixStream::connect(&sock).await.unwrap();
    let mut decoder = WireDecoder::with_max_frame(MAX_FRAME);
    stream
        .write_all(
            &wire(
                frame_type::HELLO,
                b"{\"v\":1,\"versions\":[2,2],\"client\":\"cli\",\"label\":\"resilient\"}",
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let mut frames = Vec::new();
    let mut buf = [0u8; 4096];
    while !frames
        .iter()
        .any(|f: &pacer_sessions::framing::Frame| f.kind == frame_type::CONTROL)
    {
        let n = stream.read(&mut buf).await.unwrap();
        assert!(n > 0);
        frames.extend(decoder.push(&buf[..n]).unwrap());
    }
    fs::write(&finish, "go").unwrap();
    let mut live_out = String::new();
    loop {
        let n = stream.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        for f in decoder.push(&buf[..n]).unwrap() {
            if f.kind == frame_type::OUTPUT {
                live_out.push_str(&String::from_utf8_lossy(&f.data));
            }
        }
    }
    let code = handle.await.unwrap();
    assert_eq!(code, 0);
    assert_eq!(fs::read_to_string(dir.join("exit")).unwrap(), "0");
    assert!(
        live_out.contains("tail"),
        "live viewer output dropped after recording failure: {live_out}"
    );
}

#[tokio::test]
async fn delivery_window_skips_human_input_and_long_dir_uses_short_socket_alias() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let pacer_home = root
        .path()
        .join("pacer-long-home-segment-for-unix-sun-path-exceeding-limit-1234567890");
    let work = root.path().join("work");
    let dir = pacer_home.join("runs/t-20261203-010203-9090-extra-long-dir-name-to-exceed-104/1");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();
    let seen = root.path().join("seen");
    let done = root.path().join("done");
    write_launch(
        &dir,
        &json!({
            "interactive": true,
            "argv": [
                "/bin/sh",
                "-c",
                format!(
                    "printf 'READY\\n'; IFS= read -r line; printf '%s\\n' \"$line\" > '{}'; while [ ! -f '{}' ]; do sleep 0.02; done",
                    seen.display(),
                    done.display()
                )
            ],
            "cwd": work,
            "pacerHome": pacer_home
        }),
    );

    let arg = dir.to_string_lossy().into_owned();
    // The short socket goes under a private TMPDIR, never the shared $TMPDIR/pacer-<uid>.
    let tmp = root.path().join("t");
    fs::create_dir_all(&tmp).unwrap();
    let mut env = base_env(&home, &pacer_home);
    env.insert("TMPDIR".into(), tmp.to_string_lossy().into_owned());
    let host = tokio::spawn(async move { session_host(&arg, env, "0.2.3").await });

    let alias = wait_for(|| {
        fs::read_to_string(dir.join("session.sock.path"))
            .ok()
            .map(|s| PathBuf::from(s.trim().to_owned()))
            .filter(|p| p.exists())
    })
    .await;
    assert!(alias.starts_with(tmp.join(format!("pacer-{}", nix::unistd::Uid::current()))));
    assert!(alias.to_string_lossy().contains("pacer-"));
    assert!(alias.to_string_lossy().len() < 104);

    let mut stream = UnixStream::connect(&alias).await.unwrap();
    let mut decoder = WireDecoder::with_max_frame(MAX_FRAME);
    stream
        .write_all(
            &wire(
                frame_type::HELLO,
                b"{\"v\":1,\"versions\":[1,2],\"client\":\"cli\",\"label\":\"deliver-test\"}",
            )
            .unwrap(),
        )
        .await
        .unwrap();

    let mut buf = [0u8; 4096];
    let mut saw_ready = false;
    while !saw_ready {
        let n = stream.read(&mut buf).await.unwrap();
        assert!(n > 0);
        for f in decoder.push(&buf[..n]).unwrap() {
            if (f.kind == frame_type::SNAPSHOT || f.kind == frame_type::OUTPUT)
                && String::from_utf8_lossy(&f.data).contains("READY")
            {
                saw_ready = true;
            }
        }
    }

    stream
        .write_all(&wire(frame_type::DELIVER, b"{}").unwrap())
        .await
        .unwrap();
    let mut granted = false;
    while !granted {
        let n = stream.read(&mut buf).await.unwrap();
        assert!(n > 0);
        for f in decoder.push(&buf[..n]).unwrap() {
            if f.kind == frame_type::GRANTED {
                granted = true;
            }
        }
    }
    stream
        .write_all(&wire(frame_type::INPUT, b"delivered-msg\r").unwrap())
        .await
        .unwrap();
    stream
        .write_all(&wire(frame_type::DELIVER, b"{\"done\":true}").unwrap())
        .await
        .unwrap();

    wait_for(|| {
        fs::read_to_string(&seen)
            .ok()
            .filter(|s| s.contains("delivered-msg"))
    })
    .await;
    assert!(dir.join("session.input").is_file());
    assert!(!dir.join("session.human-input").exists());

    fs::write(&done, "go").unwrap();
    assert_eq!(host.await.unwrap(), 0);
    assert!(!alias.exists());
    assert!(!dir.join("session.sock.path").exists());
}

#[tokio::test]
async fn admission_lease_inherited_forged_and_stripped_from_child_env() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let pacer_home = root.path().join("pacer");
    let work = root.path().join("work");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&pacer_home).unwrap();
    fs::set_permissions(&pacer_home, fs::Permissions::from_mode(0o700)).unwrap();

    let dir = pacer_home.join("runs/t-20261203-010203-1111/1");
    let env_out = root.path().join("child.env");
    write_launch(
        &dir,
        &json!({
            "interactive": true,
            "argv": ["/bin/sh", "-c", format!("env > '{}'", env_out.display())],
            "cwd": work,
            "pacerHome": pacer_home,
            "completionNonce": "nonce-abc"
        }),
    );

    // Forged admission lease fails before writing pid/started/exit.
    let mut forged_env = base_env(&home, &pacer_home);
    forged_env.insert(
        "PACER_ADMISSION_DIR".into(),
        dir.to_string_lossy().into_owned(),
    );
    forged_env.insert("PACER_ADMISSION_SESSION".into(), "made-up-lease".into());
    let forged_code = session_host(dir.to_str().unwrap(), forged_env, "0.2.3").await;
    assert_eq!(forged_code, 2);
    assert!(!dir.join("pid").exists());
    assert!(!dir.join("started").exists());
    assert!(!dir.join("exit").exists());

    // Valid pending lease is claimed, stripped from child env, and finished on exit.
    let lease = WorkLease::begin(&pacer_home, "blocker-1", "Executor session").unwrap();
    let mut valid_env = base_env(&home, &pacer_home);
    valid_env.insert(
        "PACER_ADMISSION_DIR".into(),
        dir.to_string_lossy().into_owned(),
    );
    valid_env.insert("PACER_ADMISSION_SESSION".into(), lease.id().to_owned());
    valid_env.insert("PACER_COMPLETION_NONCE".into(), "nonce-abc".into());
    valid_env.insert("PACER_REPORT_TOKEN".into(), "tok-keep".into());

    let ok_code = session_host(dir.to_str().unwrap(), valid_env, "0.2.3").await;
    assert_eq!(ok_code, 0);
    assert_eq!(
        fs::read_to_string(dir.join("admission.complete")).unwrap(),
        "nonce-abc\n"
    );
    let dumped = fs::read_to_string(&env_out).unwrap();
    assert!(dumped.contains("PACER_REPORT_TOKEN=tok-keep"));
    assert!(!dumped.contains("PACER_ADMISSION_SESSION="));
    assert!(!dumped.contains("PACER_ADMISSION_DIR="));
    assert!(!dumped.contains("PACER_COMPLETION_NONCE="));
    // Lease was finished cleanly; resuming and claiming again fails because it's gone.
    assert!(WorkLease::resume(&pacer_home, lease.id()).claim().is_err());
}

#[tokio::test]
async fn pty_spawn_failure_handles_interactive_127() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let pacer_home = root.path().join("pacer");
    let missing_cwd = root.path().join("does-not-exist");
    fs::create_dir_all(&home).unwrap();

    // Interactive failure writes stderr + exit 127 + session.ended.
    let dir_i = pacer_home.join("runs/t-20261203-010203-2222/1");
    write_launch(
        &dir_i,
        &json!({
            "interactive": true,
            "argv": ["/bin/sh", "-c", "exit 0"],
            "cwd": missing_cwd,
            "pacerHome": pacer_home
        }),
    );
    let code_i = session_host(
        dir_i.to_str().unwrap(),
        base_env(&home, &pacer_home),
        "0.2.3",
    )
    .await;
    assert_eq!(code_i, 127);
    assert_eq!(fs::read_to_string(dir_i.join("exit")).unwrap(), "127");
    assert!(dir_i.join("session.ended").is_file());
    assert!(
        fs::read_to_string(dir_i.join("stderr"))
            .unwrap()
            .contains("interactive mode requires PTY support")
    );
}

#[tokio::test]
async fn socket_prefix_routes_to_pipe_session() {
    let root = tempdir().unwrap();
    let bad = session_host("socket:relative.sock", HashMap::new(), "0.2.3").await;
    assert_ne!(bad, 0);

    let sock = root.path().join("live.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let server = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        s.write_all(b"ok").await.unwrap();
        s.shutdown().await.unwrap();
    });
    let missing = format!("socket:{}", root.path().join("missing.sock").display());
    assert_ne!(session_host(&missing, HashMap::new(), "0.2.3").await, 0);

    let mut out = Vec::new();
    let code = pacer_session_host::pipe::pipe_streams(&sock, tokio::io::empty(), &mut out)
        .await
        .unwrap();
    assert_eq!(code, 0);
    assert_eq!(&out, b"ok");
    server.await.unwrap();
}

#[test]
fn session_hook_enforces_token_layout_and_updates_status_files() {
    let root = tempdir().unwrap();
    let pacer_home = root.path().join("pacer");
    let task_id = "t-20261203-010203-4444";
    let dir = pacer_home.join(format!("runs/{task_id}/1"));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("interactive.json"),
        json!({ "reportToken": "tok-123" }).to_string(),
    )
    .unwrap();
    write_task_file(
        &pacer_home,
        task_id,
        &json!({
            "id": task_id,
            "rev": 1,
            "kind": "small",
            "state": "running",
            "createdAt": 100.0,
            "attempts": [],
            "brief": {"goal": "g", "repo": root.path()},
            "run": {
                "dir": dir,
                "attempt": 1,
                "executor": "claude-code",
                "startedAt": 100.0,
                "mode": "current",
                "workdir": root.path(),
                "logFile": dir.join("stdout")
            }
        }),
    );

    // Rejects mismatched token BEFORE reading stdin.
    let mut bad_env = HashMap::new();
    bad_env.insert("PACER_RUN_DIR".into(), dir.to_string_lossy().into_owned());
    bad_env.insert("PACER_REPORT_TOKEN".into(), "wrong".into());
    let reader_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&reader_called);
    let err = session_hook_with_reader(&dir, &bad_env, || {
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(b"{not-json".to_vec())
    })
    .unwrap_err();
    assert!(err.contains("PACER_REPORT_TOKEN mismatch"), "{err}");
    assert!(!reader_called.load(std::sync::atomic::Ordering::SeqCst));

    // Rejects wrong destination dir.
    let mut ok_env = HashMap::new();
    ok_env.insert("PACER_RUN_DIR".into(), dir.to_string_lossy().into_owned());
    ok_env.insert("PACER_REPORT_TOKEN".into(), "tok-123".into());
    let other = root.path().join("other");
    fs::create_dir_all(&other).unwrap();
    assert!(
        session_hook(&other, b"{}", &ok_env)
            .unwrap_err()
            .contains("invalid hook destination")
    );

    // Rejects symlinked run component inside runs/ tree.
    let symlink_runs = pacer_home.join("runs/t-20261203-010203-9999");
    fs::create_dir_all(&symlink_runs).unwrap();
    symlink(&dir, symlink_runs.join("1")).unwrap();
    let mut esc_env = HashMap::new();
    esc_env.insert(
        "PACER_RUN_DIR".into(),
        symlink_runs.join("1").to_string_lossy().into_owned(),
    );
    esc_env.insert("PACER_REPORT_TOKEN".into(), "tok-123".into());
    assert!(session_hook(&dir, b"{}", &esc_env).is_err());

    // Accepts whole-dir alias outside runs/.
    let alias = root.path().join("alias");
    symlink(&dir, &alias).unwrap();
    let mut alias_env = HashMap::new();
    alias_env.insert("PACER_RUN_DIR".into(), alias.to_string_lossy().into_owned());
    alias_env.insert("PACER_REPORT_TOKEN".into(), "tok-123".into());

    let transcript = root.path().join("transcript.jsonl");
    fs::write(
        &transcript,
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"from transcript\"}]}}\n",
    )
    .unwrap();
    let stop_payload = json!({
        "session_id": "sess_123",
        "transcript_path": transcript,
        "hook_event_name": "Stop"
    });
    session_hook(
        &dir,
        &serde_json::to_vec(&stop_payload).unwrap(),
        &alias_env,
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(dir.join("agent-session-id")).unwrap(),
        "sess_123"
    );
    assert_eq!(
        fs::read_to_string(dir.join("transcript-report.md")).unwrap(),
        "from transcript"
    );
    assert_eq!(read_report(&dir).unwrap().status, "turn-ended");

    // idle_prompt right after turn-ended stays turn-ended (doesn't overwrite with needs-input).
    let idle = json!({ "hook_event_name": "Notification", "notification_type": "idle_prompt" });
    session_hook(&dir, &serde_json::to_vec(&idle).unwrap(), &ok_env).unwrap();
    assert_eq!(read_report(&dir).unwrap().status, "turn-ended");

    // PermissionRequest switches to needs-input with message.
    let perm = json!({ "hook_event_name": "PermissionRequest", "message": "Allow tool?" });
    session_hook(&dir, &serde_json::to_vec(&perm).unwrap(), &ok_env).unwrap();
    let rep = read_report(&dir).unwrap();
    assert_eq!(rep.status, "needs-input");
    assert_eq!(rep.summary, "Allow tool?");

    // UserPromptSubmit clears held-report.json and marks running.
    write_held_report(&dir, "done", "old", 1).unwrap();
    let prompt = json!({ "hook_event_name": "UserPromptSubmit" });
    session_hook(&dir, &serde_json::to_vec(&prompt).unwrap(), &ok_env).unwrap();
    assert!(read_held_report(&dir, Some(1)).is_none());
    assert_eq!(read_report(&dir).unwrap().status, "running");
    assert!(dir.join("events.jsonl").is_file());
    assert_eq!(
        fs::metadata(dir.join("events.jsonl"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn conversation_hooks_write_only_status_and_remain_bound_to_the_attempt() {
    let root = tempdir().unwrap();
    let home = root.path().join("pacer");
    let id = "t-20261211-010203-4444";
    let dir = home.join("runs").join(id).join("1");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("interactive.json"),
        json!({"interactionMode":"conversation"}).to_string(),
    )
    .unwrap();
    let mut store = pacer_store::TaskStore::open(&home).unwrap();
    store.insert(&json!({"id":id,"rev":1,"state":"running","createdAt":100.0,"attempts":[],
        "brief":{"repo":root.path()},"interactionMode":"conversation","run":{"dir":dir,"attempt":1}}),100.0).unwrap();
    let env = [("PACER_RUN_DIR".into(), dir.display().to_string())].into();
    session_hook(
        &dir,
        br#"{"hook_event_name":"Stop","session_id":"native-session"}"#,
        &env,
    )
    .unwrap();
    assert!(dir.join("session-status.json").is_file());
    assert!(!dir.join("report.json").exists());
    assert_eq!(read_report(&dir).unwrap().status, "turn-ended");
    assert_eq!(
        fs::read_to_string(dir.join("agent-session-id")).unwrap(),
        "native-session"
    );
    let other = home.join("runs").join(id).join("2");
    fs::create_dir_all(&other).unwrap();
    assert!(session_hook(&other, b"{}", &env).is_err());
}

#[test]
fn sqlite_only_home_supports_held_open_and_session_hook() {
    let root = tempdir().unwrap();
    let pacer_home = root.path().join("pacer");
    let task_id = "t-20261203-010203-5555";
    let dir = pacer_home.join(format!("runs/{task_id}/1"));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("interactive.json"),
        json!({ "reportToken": "tok-sql" }).to_string(),
    )
    .unwrap();

    let mut store = pacer_store::TaskStore::open(&pacer_home).unwrap();
    store
        .insert(
            &json!({
                "id": task_id,
                "rev": 1,
                "kind": "small",
                "state": "running",
                "interactive": true,
                "createdAt": 100.0,
                "attempts": [],
                "brief": {"goal": "g", "repo": root.path()},
                "run": {
                    "dir": dir,
                    "attempt": 1,
                    "executor": "claude-code",
                    "startedAt": 100.0,
                    "mode": "current",
                    "workdir": root.path(),
                    "logFile": dir.join("stdout")
                }
            }),
            100.0,
        )
        .unwrap();
    drop(store);
    // The store writes no task JSON (A5): only state/tasks.db exists.
    assert!(!pacer_home.join("tasks").exists());
    assert!(pacer_home.join("state/tasks.db").is_file());

    assert!(held_open_for_human(&pacer_home, task_id));
    let fallback_launch: SessionLaunch =
        serde_json::from_value(json!({ "argv": [], "cwd": root.path() })).unwrap();
    assert_eq!(
        launch_task_id(&dir, &fallback_launch).as_deref(),
        Some(task_id)
    );
    assert_eq!(
        launch_task_id(&root.path().join("other"), &fallback_launch),
        None
    );

    let mut env = HashMap::new();
    env.insert("PACER_RUN_DIR".into(), dir.to_string_lossy().into_owned());
    env.insert("PACER_REPORT_TOKEN".into(), "tok-sql".into());
    session_hook(
        &dir,
        &serde_json::to_vec(&json!({ "hook_event_name": "Stop" })).unwrap(),
        &env,
    )
    .unwrap();
    assert_eq!(read_report(&dir).unwrap().status, "turn-ended");
}

#[tokio::test]
async fn long_dir_replaces_stale_hashed_socket_before_listening() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let pacer_home = root
        .path()
        .join("pacer-long-home-for-stale-hashed-socket-cleanup-1234567890abcdef");
    let work = root.path().join("work");
    let dir =
        pacer_home.join("runs/t-20261203-010203-6666-extra-long-run-dir-name-exceeds-sun-path/1");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&dir).unwrap();

    // The short socket goes under a private TMPDIR, never the shared $TMPDIR/pacer-<uid>.
    let tmp = root.path().join("t");
    fs::create_dir_all(&tmp).unwrap();
    let sock_path = pacer_session_host::socket::socket_path_in(&dir, &tmp).unwrap();
    assert_ne!(sock_path, dir.join("session.sock"));
    assert!(sock_path.starts_with(&tmp));
    let _ = fs::remove_file(&sock_path);
    {
        let _stale = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
    }
    assert!(sock_path.exists());

    let done = root.path().join("done");
    write_launch(
        &dir,
        &json!({
            "interactive": true,
            "argv": [
                "/bin/sh",
                "-c",
                format!("printf 'READY\\n'; while [ ! -f '{}' ]; do sleep 0.02; done", done.display())
            ],
            "cwd": work,
            "pacerHome": pacer_home
        }),
    );

    let arg = dir.to_string_lossy().into_owned();
    let mut env = base_env(&home, &pacer_home);
    env.insert("TMPDIR".into(), tmp.to_string_lossy().into_owned());
    let host = tokio::spawn(async move { session_host(&arg, env, "0.2.3").await });

    let alias = wait_for(|| {
        fs::read_to_string(dir.join("session.sock.path"))
            .ok()
            .map(|s| PathBuf::from(s.trim().to_owned()))
            .filter(|p| p.exists())
    })
    .await;
    assert_eq!(alias, sock_path);

    let mut stream = UnixStream::connect(&alias).await.unwrap();
    stream
        .write_all(
            &wire(
                frame_type::HELLO,
                b"{\"v\":1,\"versions\":[2,2],\"label\":\"rebind\"}",
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let mut decoder = WireDecoder::with_max_frame(MAX_FRAME);
    let mut buf = [0u8; 4096];
    let mut saw_snap = false;
    while !saw_snap {
        let n = stream.read(&mut buf).await.unwrap();
        assert!(n > 0);
        if decoder
            .push(&buf[..n])
            .unwrap()
            .iter()
            .any(|f| f.kind == frame_type::SNAPSHOT)
        {
            saw_snap = true;
        }
    }

    fs::write(&done, "go").unwrap();
    assert_eq!(host.await.unwrap(), 0);
    assert!(!sock_path.exists());
}

#[tokio::test]
async fn authenticated_stop_owns_child_group_despite_stale_child_files() {
    use std::process::{Child, Command};
    struct Sentinel(Child);
    impl Drop for Sentinel {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let pacer_home = root.path().join("pacer");
    let dir = pacer_home.join("runs/t-20261213-010203-abcd/1");
    fs::create_dir_all(&home).unwrap();
    // Both the PTY leader and its descendant ignore TERM: only group KILL settles them.
    write_launch(
        &dir,
        &json!({"interactive":true,"interactionMode":"conversation",
        "argv":["/bin/sh","-c","trap '' TERM; /bin/sh -c 'trap \"\" TERM; while :; do :; done' & echo $! > descendant; echo ready > ready; while :; do :; done"],
        "cwd":home,"pacerHome":pacer_home}),
    );
    let mut sentinel = Sentinel(Command::new("/bin/sleep").arg("60").spawn().unwrap());
    let env = base_env(&home, &pacer_home);
    let host_dir = dir.clone();
    let host =
        tokio::spawn(async move { session_host(host_dir.to_str().unwrap(), env, "0.2.3").await });
    wait_for(|| {
        (home.join("ready").exists() && dir.join("host.stop.token").exists()).then_some(())
    })
    .await;
    let descendant: i32 = fs::read_to_string(home.join("descendant"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    fs::write(dir.join("child"), sentinel.0.id().to_string()).unwrap();
    pacer_sessions::process_evidence::Evidence::read(sentinel.0.id() as i32)
        .unwrap()
        .save(&dir.join("child.identity"))
        .unwrap();
    // Wrong capability cannot initiate a stop.
    fs::write(
        dir.join("host.stop.request"),
        serde_json::to_vec(&("wrong", 0)).unwrap(),
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!host.is_finished());
    let token = fs::read_to_string(dir.join("host.stop.token")).unwrap();
    assert_eq!(
        fs::metadata(dir.join("host.stop.token"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    pacer_foundation::fsutil::write_private(
        &dir.join("host.stop.request"),
        &serde_json::to_vec(&(token, 50)).unwrap(),
    )
    .unwrap();
    assert_ne!(
        tokio::time::timeout(Duration::from_secs(5), host)
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert!(
        sentinel.0.try_wait().unwrap().is_none(),
        "stale child PID was signalled"
    );
    let output = Command::new("/bin/ps")
        .args(["-p", &descendant.to_string(), "-o", "stat="])
        .output()
        .unwrap();
    let state = String::from_utf8_lossy(&output.stdout);
    assert!(
        state.trim().is_empty() || state.trim().starts_with('Z'),
        "descendant survived: {state}"
    );
}

/// The leader ends on TERM and its child does not: the host keeps the leader unreaped until the
/// grace is over, so the group is still its own when what is left of it gets KILL.
#[tokio::test]
async fn a_stop_ends_what_the_agent_left_in_its_group() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let pacer_home = root.path().join("pacer");
    let dir = pacer_home.join("runs/t-20261213-010203-abce/1");
    fs::create_dir_all(&home).unwrap();
    write_launch(
        &dir,
        &json!({"interactive":true,"interactionMode":"conversation",
        "argv":["/bin/sh","-c","/bin/sh -c 'trap \"\" TERM HUP; echo $$ > descendant.new; mv descendant.new descendant; while :; do /bin/sleep 0.1; done' & wait"],
        "cwd":home,"pacerHome":pacer_home}),
    );
    let env = base_env(&home, &pacer_home);
    let host_dir = dir.clone();
    let host =
        tokio::spawn(async move { session_host(host_dir.to_str().unwrap(), env, "0.2.3").await });
    wait_for(|| {
        (home.join("descendant").exists() && dir.join("host.stop.token").exists()).then_some(())
    })
    .await;
    let descendant = fs::read_to_string(home.join("descendant")).unwrap();
    let token = fs::read_to_string(dir.join("host.stop.token")).unwrap();
    pacer_foundation::fsutil::write_private(
        &dir.join("host.stop.request"),
        &serde_json::to_vec(&(token, 300)).unwrap(),
    )
    .unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(10), host).await;
    assert_eq!(ended.unwrap().unwrap(), 143);
    let output = std::process::Command::new("/bin/ps")
        .args(["-p", descendant.trim(), "-o", "stat="])
        .output()
        .unwrap();
    let state = String::from_utf8_lossy(&output.stdout);
    assert!(
        state.trim().is_empty() || state.trim().starts_with('Z'),
        "a child outlived the stop: {state}"
    );
}
