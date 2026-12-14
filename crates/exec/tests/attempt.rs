#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The wrapper end to end: `pacer _attempt <dir>` with a fixture `launch.json`
//! and a scripted `/bin/sh` stub on the other side of the agent's pipes.

mod common;

use common::*;
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use pacer_exec::driver::{Dir, Drivers};
use pacer_exec::env::executor_env;
use pacer_exec::frames::FromWrapper;
use pacer_exec::journal;
use pacer_exec::login_env::{Env, TerminalEnv};
use pacer_exec::orphan::{Orphan, stop_orphaned_run, stop_orphaned_run_seen};
use serde_json::json;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

const SECRET: &str = "sk-test-0123456789abcdef";

fn mode(path: &std::path::Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// A stub that records its environment, writes `out.txt`, ends one turn and exits.
const OK: &str = r#"
echo started >> $OUT/starts
env > $OUT/env.txt
echo '{"type":"result","status":"completed","text":"done"}'
"#;

// E4: the key reaches the agent and nothing under the run dir.
#[test]
fn e4_the_key_reaches_the_agent_and_no_file() {
    let mut fx = Fx::new();
    let launch = fx.launch(OK);
    let secrets = BTreeMap::from([("PACER_KEY_K".to_string(), SECRET.to_string())]);
    fx.start_with(launch, env_base(), Some(secrets));
    assert_eq!(fx.wait_exit(), 0);
    assert!(
        fx.out_file("env.txt")
            .contains(&format!("PACER_KEY_K={SECRET}"))
    );
    for (path, bytes) in read_all(&fx.dir) {
        assert!(
            !bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()),
            "the key is in {path:?}"
        );
    }
    let names: Vec<_> = std::fs::read_dir(&fx.dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(names.iter().any(|n| n == "protocol.jsonl"));
}

// E4 (wrapper): the wrapper's own environment never holds the key; only the
// agent's does. Read through `ps -E` while both are running.
#[test]
fn e4_the_wrapper_process_does_not_hold_the_key() {
    let mut fx = Fx::new();
    let launch = fx.launch(
        "echo up > $OUT/up\nwhile [ ! -e $OUT/go ]; do sleep 0.1; done\n\
         echo '{\"type\":\"result\",\"status\":\"completed\"}'",
    );
    let secrets = BTreeMap::from([("PACER_KEY_K".to_string(), SECRET.to_string())]);
    let wrapper = fx.start_with(launch, env_base(), Some(secrets));
    wait_until("the agent runs", Duration::from_secs(20), || {
        fx.out.join("up").exists()
    });
    let env_of = |pid: i32| {
        let out = std::process::Command::new("ps")
            .args(["-wwE", "-o", "command=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    let wrapper_env = env_of(wrapper);
    // The wrapper's environment is readable only if `ps` shows it at all (a
    // protected system binary hides its own, so the check is made on the
    // wrapper, which is our own executable).
    if wrapper_env.contains("PATH=") {
        assert!(
            !wrapper_env.contains("PACER_KEY_K") && !wrapper_env.contains(SECRET),
            "the wrapper holds the key in its environment"
        );
    } else {
        eprintln!("SKIPPED: ps does not show environments here");
    }
    std::fs::write(fx.out.join("go"), "").unwrap();
    assert_eq!(fx.wait_exit(), 0);
}

// E5: the service's token never reaches the agent; the role and task do.
#[test]
fn e5_the_agent_gets_executor_role_and_not_the_service_token() {
    let mut fx = Fx::new();
    let launch = fx.launch(OK);
    let mut service: Env = env_base();
    service.insert("PACER_AUTH_TOKEN".into(), "service-token".into());
    service.insert("PACER_HOST_SOCKET".into(), "/x".into());
    let base = TerminalEnv::Service {
        reason: "test".into(),
    };
    let built = executor_env(&base, &service, &Env::new(), "t-42", &fx.cwd);
    fx.start_with(launch, built.env, None);
    assert_eq!(fx.wait_exit(), 0);
    let env = fx.out_file("env.txt");
    assert!(!env.contains("PACER_AUTH_TOKEN") && !env.contains("service-token"));
    assert!(!env.contains("PACER_HOST_SOCKET"));
    assert!(env.contains("PACER_ROLE=executor"));
    assert!(env.contains("PACER_TASK_ID=t-42"));
}

// E6: a goal with shell syntax is data. Argv is exec'd, the turn is journaled verbatim.
#[test]
fn e6_shell_syntax_in_a_turn_or_argv_runs_nothing() {
    let mut fx = Fx::new();
    let mut launch = fx.launch(
        r#"
printf '%s\n' "$1" > $OUT/arg.txt
read line
printf '%s\n' "$line" > $OUT/turn.txt
echo '{"type":"result","status":"completed"}'
"#,
    );
    launch.argv.push("$(touch pwned)".into());
    fx.start(launch);
    let mut client = fx.connect();
    client.hello(0).unwrap();
    Fx::until(&mut client, |f| matches!(f, FromWrapper::Live { .. }));
    let turn = json!({"type":"user","text":"$(touch pwned); `touch pwned2`"});
    client.send(turn.clone()).unwrap();
    assert_eq!(fx.wait_exit(), 0);
    assert!(!fx.cwd.join("pwned").exists() && !fx.cwd.join("pwned2").exists());
    assert_eq!(fx.out_file("arg.txt").trim(), "$(touch pwned)");
    let journal = journal::read_from(&fx.dir, 0).unwrap();
    let sent = journal.lines.iter().find(|l| l.dir == Dir::In).unwrap();
    assert_eq!(sent.msg, turn);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(fx.out_file("turn.txt").trim()).unwrap(),
        turn
    );
}

// E3 (kill part): a stop frame interrupts (journaled), then the whole group dies.
#[test]
fn e3_stop_interrupts_then_kills_the_whole_group() {
    let mut fx = Fx::new();
    let launch = fx.launch("sleep 120 & sleep 120");
    fx.start(launch);
    let mut client = fx.connect();
    client.hello(0).unwrap();
    Fx::until(&mut client, |f| matches!(f, FromWrapper::Live { .. }));
    fx.wait_file("started");
    let pgid = fx.child_pgid().unwrap();
    assert!(group_alive(pgid));
    client.stop(200).unwrap();
    let frames = Fx::until(&mut client, |f| matches!(f, FromWrapper::Exit { .. }));
    assert!(frames.iter().any(|f| matches!(f, FromWrapper::Line(l)
        if l.dir == Dir::In && l.msg["type"] == "interrupt")));
    wait_until("the group is gone", Duration::from_secs(10), || {
        !group_alive(pgid)
    });
    let journal = journal::read_from(&fx.dir, 0).unwrap();
    assert!(
        journal
            .lines
            .iter()
            .any(|l| l.dir == Dir::In && l.msg["type"] == "interrupt")
    );
    assert!(fx.wait_exit() > 128);
}

// A SIGTERM to the wrapper stops the agent group and writes exit 143.
#[test]
fn a_wrapper_signal_stops_the_group_and_records_143() {
    let mut fx = Fx::new();
    let launch = fx.launch("sleep 120");
    let wrapper = fx.start(launch);
    fx.wait_file("started");
    let pgid = fx.child_pgid().unwrap();
    kill(Pid::from_raw(wrapper), Signal::SIGTERM).unwrap();
    assert_eq!(fx.wait_exit(), 143);
    wait_until("the group is gone", Duration::from_secs(10), || {
        !group_alive(pgid)
    });
}

// V4 (orphan part): the wrapper is killed; the orphan scan stops the agent group,
// but only with the guards.
#[test]
fn v4_orphan_scan_kills_the_group_only_when_it_is_provably_the_runs() {
    let mut fx = Fx::new();
    let launch = fx.launch("sleep 120 & sleep 120");
    let wrapper = fx.start(launch);
    fx.wait_file("started");
    let pgid = fx.child_pgid().unwrap();
    let child = fx.child().unwrap();
    // A live wrapper is never treated as an orphan.
    assert_eq!(
        stop_orphaned_run(&fx.dir, Duration::from_millis(200), &|| true),
        Orphan::Refused
    );
    assert!(group_alive(pgid));
    killpg(Pid::from_raw(wrapper), Signal::SIGKILL).unwrap();
    wait_until("the wrapper is reaped", Duration::from_secs(5), || {
        !fx.reaper.poll().is_empty()
    });
    assert!(group_alive(pgid), "the agent group outlives its wrapper");
    // A recorded birth that does not fit the run window: refused, nothing killed.
    let real = child.clone();
    let mut forged = child.clone();
    forged["birth"] = json!(100);
    std::fs::write(fx.dir.join("child"), forged.to_string()).unwrap();
    assert_eq!(
        stop_orphaned_run(&fx.dir, Duration::from_millis(200), &|| true),
        Orphan::NotOurs
    );
    assert!(group_alive(pgid));
    // A record written before the process was born: outside the window.
    let mut early = child.clone();
    early["at"] = json!(child["birth"].as_i64().unwrap() - 100);
    std::fs::write(fx.dir.join("child"), early.to_string()).unwrap();
    assert_eq!(
        stop_orphaned_run(&fx.dir, Duration::from_millis(200), &|| true),
        Orphan::NotOurs
    );
    assert!(group_alive(pgid));
    // The guard can veto.
    std::fs::write(fx.dir.join("child"), real.to_string()).unwrap();
    assert_eq!(
        stop_orphaned_run(&fx.dir, Duration::from_millis(200), &|| false),
        Orphan::Refused
    );
    assert!(group_alive(pgid));
    // The real record: the group is stopped.
    assert_eq!(
        stop_orphaned_run(&fx.dir, Duration::from_secs(2), &|| true),
        Orphan::Settled
    );
    wait_until("the group is gone", Duration::from_secs(10), || {
        !group_alive(pgid)
    });
    // Nothing left: settled again, and no signal goes anywhere.
    assert_eq!(
        stop_orphaned_run(&fx.dir, Duration::from_millis(200), &|| true),
        Orphan::Settled
    );
}

// N14: the agent's leader died and a background tool kept the group alive. The group has no
// live process with pid == pgid, and every member was born inside the run: it is the run's.
// The reaper also knows how the wrapper ended (N16).
#[test]
fn n14_a_group_whose_leader_died_is_still_stopped() {
    let mut fx = Fx::new();
    let launch = fx.launch("sleep 120 & sleep 120");
    let wrapper = fx.start(launch);
    fx.wait_file("started");
    let pgid = fx.child_pgid().unwrap();
    let child = fx.child().unwrap();
    wait_until("the background tool runs", Duration::from_secs(10), || {
        pacer_exec::procs::table().is_some_and(|rows| {
            rows.iter()
                .filter(|p| p.pgid == pgid && !p.is_dead())
                .count()
                >= 2
        })
    });
    killpg(Pid::from_raw(wrapper), Signal::SIGKILL).unwrap();
    wait_until("the wrapper is reaped", Duration::from_secs(5), || {
        !fx.reaper.poll().is_empty()
    });
    assert!(fx.reaper.ended(wrapper).is_some(), "the reaper remembers");
    let leader = child["pid"].as_i64().unwrap() as i32;
    nix::sys::signal::kill(Pid::from_raw(leader), Signal::SIGKILL).unwrap();
    wait_until("the leader is gone", Duration::from_secs(5), || {
        !pid_alive(leader)
    });
    assert!(group_alive(pgid), "a background tool keeps the group");
    assert_eq!(
        stop_orphaned_run_seen(
            &fx.dir,
            Duration::from_secs(2),
            &|| true,
            true,
            Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs() as i64
            ),
        ),
        Orphan::Settled
    );
    wait_until("the group is gone", Duration::from_secs(10), || {
        !group_alive(pgid)
    });
}

// RR2-B2: recovery never saw the wrapper die, so a leaderless group born after the wrapper's own
// files were last written is not this run's and is left alone.
#[test]
fn n14_recovery_bound_leaves_a_group_born_after_the_wrapper_files() {
    let mut fx = Fx::new();
    let launch = fx.launch("sleep 120 & sleep 120");
    let wrapper = fx.start(launch);
    fx.wait_file("started");
    let pgid = fx.child_pgid().unwrap();
    let child = fx.child().unwrap();
    wait_until("the background tool runs", Duration::from_secs(10), || {
        pacer_exec::procs::table().is_some_and(|rows| {
            rows.iter()
                .filter(|p| p.pgid == pgid && !p.is_dead())
                .count()
                >= 2
        })
    });
    killpg(Pid::from_raw(wrapper), Signal::SIGKILL).unwrap();
    wait_until("the wrapper is reaped", Duration::from_secs(5), || {
        !fx.reaper.poll().is_empty()
    });
    let leader = child["pid"].as_i64().unwrap() as i32;
    nix::sys::signal::kill(Pid::from_raw(leader), Signal::SIGKILL).unwrap();
    wait_until("the leader is gone", Duration::from_secs(5), || {
        !pid_alive(leader)
    });
    assert!(group_alive(pgid), "a background tool keeps the group");
    // The wrapper's files are old: the run ended long before this group's members were born.
    let old = std::time::SystemTime::now() - Duration::from_secs(100);
    for entry in std::fs::read_dir(&fx.dir).unwrap().flatten() {
        if entry.path().is_file() {
            std::fs::File::options()
                .write(true)
                .open(entry.path())
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
    }
    assert_eq!(
        stop_orphaned_run_seen(&fx.dir, Duration::from_millis(300), &|| true, true, None),
        Orphan::NotOurs
    );
    assert!(group_alive(pgid), "a group outside the bound was signalled");
    // The tracker, which saw the death, may name now as the end.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert_eq!(
        stop_orphaned_run_seen(&fx.dir, Duration::from_secs(2), &|| true, true, Some(now)),
        Orphan::Settled
    );
    wait_until("the group is gone", Duration::from_secs(10), || {
        !group_alive(pgid)
    });
}

// V4: the wrapper died and its pid went to a bystander. The scan is not
// stopped by the bystander (N16): the recorded child still proves the group is
// this run's, so the group is stopped and the bystander is left alone.
#[test]
fn v4_a_reused_wrapper_pid_does_not_stop_the_scan() {
    let mut fx = Fx::new();
    let launch = fx.launch("sleep 120");
    let _ = fx.start(launch);
    fx.wait_file("started");
    let pgid = fx.child_pgid().unwrap();
    let wrapper = pacer_exec::launch::read_pid(&fx.dir).unwrap();
    let pid_file = fx.dir.join("pid");
    let mtime = std::fs::metadata(&pid_file).unwrap().modified().unwrap();
    nix::sys::signal::kill(Pid::from_raw(wrapper), Signal::SIGKILL).unwrap();
    wait_until("the wrapper is gone", Duration::from_secs(10), || {
        !pid_alive(wrapper)
    });
    // The `pid` file now names a live process that is not this run's wrapper.
    // It must be born clearly after the run's records (R1: a process born
    // within the slop of them counts as the wrapper).
    let at = fx.child().unwrap()["at"].as_i64().unwrap();
    wait_until("a later second", Duration::from_secs(20), || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            > at + 4
    });
    let mut bystander = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    std::fs::write(&pid_file, bystander.id().to_string()).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&pid_file)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    assert!(group_alive(pgid));
    assert_eq!(
        stop_orphaned_run(&fx.dir, Duration::from_millis(500), &|| true),
        Orphan::Settled
    );
    wait_until("the group is gone", Duration::from_secs(10), || {
        !group_alive(pgid)
    });
    assert!(
        pid_alive(bystander.id() as i32),
        "the bystander was not signalled"
    );
    let _ = bystander.kill();
    let _ = bystander.wait();
}

// R1: a live wrapper is recognised whatever spelling of the run dir the scan
// is given (trailing slash, symlinked path): the group is left alone.
#[test]
fn r1_a_live_wrapper_is_refused_under_any_spelling_of_the_dir() {
    let mut fx = Fx::new();
    let launch = fx.launch("sleep 120");
    let _ = fx.start(launch);
    fx.wait_file("started");
    let pgid = fx.child_pgid().unwrap();
    let link_root = tempfile::tempdir().unwrap();
    let link = link_root.path().join("alias");
    std::os::unix::fs::symlink(&fx.dir, &link).unwrap();
    let spellings = [
        std::path::PathBuf::from(format!("{}/", fx.dir.display())),
        std::path::PathBuf::from(format!("{}/./", fx.dir.display())),
        link,
        std::path::PathBuf::from(format!("/private{}", fx.dir.display())),
    ];
    for dir in spellings {
        if !dir.join("pid").exists() {
            continue;
        }
        assert_eq!(
            stop_orphaned_run(&dir, Duration::from_millis(100), &|| true),
            Orphan::Refused,
            "{dir:?}"
        );
        assert!(
            group_alive(pgid),
            "the live attempt was signalled via {dir:?}"
        );
    }
}

// X3: the wrapper dies after spawning `_attempt-exec` and before releasing the gate.
#[test]
fn x3_a_wrapper_killed_before_the_gate_means_no_agent_ran() {
    let mut fx = Fx::new();
    let launch = fx.launch(OK);
    let mut env = env_base();
    env.insert("PACER_TEST_BEFORE_GATE_MS".into(), "20000".into());
    let wrapper = fx.start_with(launch, env, None);
    fx.wait_file("child");
    let child = fx.child().unwrap();
    let pid = child["pid"].as_i64().unwrap() as i32;
    assert!(pid_alive(pid), "_attempt-exec waits at the gate");
    killpg(Pid::from_raw(wrapper), Signal::SIGKILL).unwrap();
    wait_until("_attempt-exec leaves", Duration::from_secs(10), || {
        !pid_alive(pid)
    });
    assert!(
        fx.out_file("starts").is_empty(),
        "the agent must never have run"
    );
    assert!(!fx.dir.join("started").exists() && !fx.dir.join("exit").exists());
}

// X6: a torn journal tail is skipped and counted; the cap fails the attempt.
#[test]
fn x6_torn_tail_is_skipped_and_counted() {
    let mut fx = Fx::new();
    let launch = fx.launch(OK);
    fx.start(launch);
    fx.wait_exit();
    let path = fx.dir.join(journal::FILE);
    let before = journal::read_from(&fx.dir, 0).unwrap();
    assert_eq!(before.torn, 0);
    let len = std::fs::metadata(&path).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(len - 7)
        .unwrap();
    let after = journal::read_from(&fx.dir, 0).unwrap();
    assert_eq!(after.torn, 1);
    assert_eq!(after.lines.len(), before.lines.len() - 1);
    let folded = journal::fold(&fx.dir, Drivers::builtin().get("fake").unwrap().as_ref()).unwrap();
    assert_eq!(folded.torn, 1);
}

#[test]
fn x6_a_journal_past_the_cap_fails_the_attempt() {
    let mut fx = Fx::new();
    let mut launch = fx.launch(
        r#"i=0; while [ $i -lt 400 ]; do echo '{"type":"text","n":'$i'}'; i=$((i+1)); done; sleep 60"#,
    );
    launch.journal_cap_bytes = Some(4096);
    fx.start(launch);
    let failure: serde_json::Value = serde_json::from_str(&fx.wait_file("failure")).unwrap();
    assert_eq!(failure["code"], "protocol_journal_full");
    assert_eq!(failure["message"], "protocol journal full (4096 bytes)");
    fx.wait_exit();
    assert!(std::fs::metadata(fx.dir.join(journal::FILE)).unwrap().len() <= 4096);
}

// P8: a 90-byte home keeps the socket path short; a stale socket is replaced.
#[test]
fn p8_long_homes_and_stale_sockets() {
    let base = tempfile::tempdir().unwrap();
    let mut long = base.path().to_path_buf();
    while long.as_os_str().len() < 90 {
        long.push("homedirsegment");
    }
    std::fs::create_dir_all(&long).unwrap();
    let root = tempfile::Builder::new().tempdir_in(&long).unwrap();
    let mut fx = Fx::under(root);
    assert!(fx.dir.as_os_str().len() > 90);
    let launch = fx.launch(OK);
    let prepared = pacer_exec::launch::prepare(&fx.dir, launch).unwrap();
    assert!(
        prepared.socket.as_os_str().len() <= 100,
        "{:?}",
        prepared.socket
    );
    // A stale socket file left by a killed wrapper.
    drop(std::os::unix::net::UnixListener::bind(&prepared.socket).unwrap());
    assert!(prepared.socket.exists());
    let started =
        pacer_exec::start::start_attempt(&exe(), &fx.dir, &env_base(), None, Some(&fx.reaper))
            .unwrap();
    fx.wrapper = Some(started.pid);
    assert_eq!(fx.wait_exit(), 0);
    assert!(fx.out_file("starts").contains("started"));
}

// The journal replays from `hello{from_seq}`, and one connection at a time.
#[test]
fn journal_replay_and_a_second_connection_is_refused() {
    let mut fx = Fx::new();
    let launch = fx.launch(
        r#"
echo '{"type":"text","n":1}'
echo '{"type":"text","n":2}'
echo '{"type":"text","n":3}'
read line
echo '{"type":"result","status":"completed"}'
"#,
    );
    fx.start(launch);
    let mut a = fx.connect();
    a.hello(0).unwrap();
    let frames = Fx::until(&mut a, |f| matches!(f, FromWrapper::Live { .. }));
    // A second client while the first is connected is refused.
    let mut b = fx.connect();
    let refused = Fx::until(&mut b, |f| matches!(f, FromWrapper::Error { .. }));
    assert!(matches!(refused.last(), Some(FromWrapper::Error { code, .. }) if code == "busy"));
    drop(b);
    let seqs = |frames: &[FromWrapper]| -> Vec<u64> {
        frames
            .iter()
            .filter_map(|f| {
                if let FromWrapper::Line(l) = f {
                    Some(l.seq)
                } else {
                    None
                }
            })
            .collect()
    };
    let all = if seqs(&frames).len() >= 3 {
        seqs(&frames)
    } else {
        // The stub's lines may land after `live`; read until three arrived.
        let mut seen = seqs(&frames);
        while seen.len() < 3 {
            if let Some(FromWrapper::Line(l)) = a.next(Duration::from_secs(5)).unwrap() {
                seen.push(l.seq);
            }
        }
        seen
    };
    assert_eq!(&all[..3], &[1, 2, 3]);
    drop(a);
    // Reattach from seq 3: replay starts there.
    let (mut c, frames) = fx.attach(3);
    assert_eq!(seqs(&frames).first(), Some(&3));
    assert!(!seqs(&frames).contains(&2));
    c.send(json!({"type":"user","text":"go"})).unwrap();
    let frames = Fx::until(&mut c, |f| matches!(f, FromWrapper::Exit { .. }));
    assert!(matches!(
        frames.last(),
        Some(FromWrapper::Exit { code: 0, .. })
    ));
}

// B3: ids are unique across reconnects, and the wrapper refuses a repeat.
#[test]
fn request_ids_are_unique_across_reconnects_and_repeats_are_refused() {
    use pacer_exec::driver::Channel;
    let mut fx = Fx::new();
    let launch = fx.launch("sleep 60");
    fx.start(launch);
    let mut a = fx.connect();
    a.hello(0).unwrap();
    Fx::until(&mut a, |f| matches!(f, FromWrapper::Live { .. }));
    let first = a.next_id();
    a.send(json!({"method":"m","id": first})).unwrap();
    Fx::until(
        &mut a,
        |f| matches!(f, FromWrapper::Line(l) if l.dir == Dir::In && l.msg["id"] == json!(first)),
    );
    drop(a);
    let (mut b, _) = fx.attach(0);
    let second = b.next_id();
    assert_ne!(first, second, "a new connection reuses no id");
    // Replaying an id already in the journal is refused, and not journaled twice.
    b.send(json!({"method":"m","id": first})).unwrap();
    let frames = Fx::until(&mut b, |f| matches!(f, FromWrapper::Error { .. }));
    assert!(
        matches!(frames.last(), Some(FromWrapper::Error { code, .. }) if code == "duplicate_id")
    );
    // A non-object message and a response impersonating a wrapper id are refused too.
    b.send(json!("text")).unwrap();
    let frames = Fx::until(&mut b, |f| matches!(f, FromWrapper::Error { .. }));
    assert!(
        matches!(frames.last(), Some(FromWrapper::Error { code, .. }) if code == "bad_message")
    );
    b.send(json!({"id":"w-1","result":{}})).unwrap();
    let frames = Fx::until(&mut b, |f| matches!(f, FromWrapper::Error { .. }));
    assert!(matches!(frames.last(), Some(FromWrapper::Error { code, .. }) if code == "bad_id"));
    let sent = journal::read_from(&fx.dir, 0)
        .unwrap()
        .lines
        .iter()
        .filter(|l| l.dir == Dir::In && l.msg["id"] == json!(first))
        .count();
    assert_eq!(sent, 1);
}

// N6: the agent and its directory are named by absolute path.
#[test]
fn a_relative_argv0_or_cwd_is_refused() {
    let mut fx = Fx::new();
    let mut launch = fx.launch("true");
    launch.argv[0] = "sh".into();
    assert!(launch.validate().is_err());
    let mut launch = fx.launch("true");
    launch.cwd = "relative/dir".into();
    assert!(launch.validate().is_err());
    assert!(fx.launch("true").validate().is_ok());
}

// N19: a second wrapper on a directory loses the `pid` race and writes no receipt.
#[test]
fn a_second_wrapper_on_a_live_directory_writes_nothing() {
    let mut fx = Fx::new();
    let launch = fx.launch("sleep 60");
    fx.start(launch);
    fx.wait_file("started");
    let pid_before = std::fs::read(fx.dir.join("pid")).unwrap();
    let code = std::process::Command::new(exe())
        .args(["_attempt", fx.dir.to_str().unwrap()])
        .env_clear()
        .status()
        .unwrap();
    assert_eq!(code.code(), Some(2));
    assert!(!fx.dir.join("exit").exists());
    assert_eq!(std::fs::read(fx.dir.join("pid")).unwrap(), pid_before);
}

// A frame before hello is refused; a service id without the s- prefix is refused.
#[test]
fn protocol_errors_are_reported() {
    let mut fx = Fx::new();
    let launch = fx.launch("sleep 60");
    fx.start(launch);
    let mut early = fx.connect();
    early.send(json!({"x": 1})).unwrap();
    let frames = Fx::until(&mut early, |f| matches!(f, FromWrapper::Error { .. }));
    assert!(
        matches!(frames.last(), Some(FromWrapper::Error { code, .. }) if code == "hello_required")
    );
    drop(early);
    let mut client = fx.connect();
    client.hello(0).unwrap();
    Fx::until(&mut client, |f| matches!(f, FromWrapper::Live { .. }));
    client
        .send(json!({"method":"turn/start","id":"w-1"}))
        .unwrap();
    let frames = Fx::until(&mut client, |f| matches!(f, FromWrapper::Error { .. }));
    assert!(matches!(frames.last(), Some(FromWrapper::Error { code, .. }) if code == "bad_id"));
    client
        .send(json!({"method":"turn/start","id":"s-1"}))
        .unwrap();
    // Accepted: it is journaled as an `in` line.
    wait_until("the send is journaled", Duration::from_secs(5), || {
        journal::read_from(&fx.dir, 0)
            .unwrap()
            .lines
            .iter()
            .any(|l| l.msg["id"] == "s-1")
    });
}

// Permission requests are answered inside the wrapper from the profile.
#[test]
fn permission_requests_are_answered_statically() {
    let mut fx = Fx::new();
    let launch = fx.launch(
        r#"
echo '{"type":"request","id":"p1","kind":"permission","tool":"Bash"}'
read reply
printf '%s\n' "$reply" > $OUT/reply.txt
echo '{"type":"result","status":"completed"}'
"#,
    );
    fx.start(launch);
    assert_eq!(fx.wait_exit(), 0);
    let reply: serde_json::Value = serde_json::from_str(fx.out_file("reply.txt").trim()).unwrap();
    assert_eq!(reply["allow"], true);
    let lines = journal::read_from(&fx.dir, 0).unwrap().lines;
    assert!(
        lines
            .iter()
            .any(|l| l.dir == Dir::In && l.msg["id"] == "p1")
    );
    // A question stays open: nothing answers it.
    let mut fx2 = Fx::new();
    let launch = fx2.launch(
        r#"echo '{"type":"request","id":"q1","kind":"question","text":"which?"}'; sleep 3"#,
    );
    fx2.start(launch);
    fx2.wait_file("started");
    std::thread::sleep(Duration::from_millis(800));
    assert!(
        journal::read_from(&fx2.dir, 0)
            .unwrap()
            .lines
            .iter()
            .all(|l| l.dir == Dir::Out)
    );
}

// File modes (SEC-7) and the agent's umask.
#[test]
fn modes_are_private_and_the_agent_keeps_its_umask() {
    let mut fx = Fx::new();
    let mut launch = fx.launch(&format!(
        "touch {}/made; echo '{{\"type\":\"result\",\"status\":\"completed\"}}'",
        fx.cwd.display()
    ));
    launch.umask = Some("0027".into());
    fx.start(launch);
    fx.wait_exit();
    assert_eq!(mode(&fx.dir), 0o700);
    for name in [
        "launch.json",
        "pid",
        "child",
        "started",
        "exit",
        "protocol.jsonl",
        "stderr",
        "harness-session",
    ] {
        assert_eq!(mode(&fx.dir.join(name)), 0o600, "{name}");
    }
    assert_eq!(
        mode(&fx.cwd.join("made")),
        0o640,
        "the agent runs under the requested umask"
    );
}

// B1: with no `umask` in launch.json the agent keeps the umask the wrapper was
// started with, not the wrapper's private 077.
#[test]
fn an_absent_umask_leaves_the_agent_the_starting_umask() {
    let mut fx = Fx::new();
    let launch = fx.launch(&format!(
        "touch {}/made; echo '{{\"type\":\"result\",\"status\":\"completed\"}}'",
        fx.cwd.display()
    ));
    assert!(launch.umask.is_none());
    // This process's umask, as a child shell reports it.
    let reported = std::process::Command::new("/bin/sh")
        .args(["-c", "umask"])
        .output()
        .unwrap();
    let mask = u32::from_str_radix(String::from_utf8_lossy(&reported.stdout).trim(), 8).unwrap();
    fx.start(launch);
    assert_eq!(fx.wait_exit(), 0);
    assert_eq!(
        mode(&fx.cwd.join("made")),
        0o666 & !mask,
        "the agent runs under the umask the wrapper started with (not 077)"
    );
    // The wrapper's own files stay private regardless.
    assert_eq!(mode(&fx.dir.join("pid")), 0o600);
}

// A missing agent binary: the wrapper still records a receipt (127) and stderr says why.
#[test]
fn a_missing_binary_exits_127_with_a_message() {
    let mut fx = Fx::new();
    let mut launch = fx.launch("true");
    launch.argv = vec!["/nonexistent/agent".into()];
    fx.start(launch);
    assert_eq!(fx.wait_exit(), 127);
    let stderr = std::fs::read_to_string(fx.dir.join("stderr")).unwrap();
    assert!(stderr.contains("cannot run /nonexistent/agent"), "{stderr}");
}

// A dir that is not fresh is refused and left alone.
#[test]
fn a_used_directory_is_never_restarted() {
    let mut fx = Fx::new();
    let launch = fx.launch(OK);
    fx.start(launch);
    fx.wait_exit();
    let exit_before = std::fs::read(fx.dir.join("exit")).unwrap();
    let code = std::process::Command::new(exe())
        .args(["_attempt", fx.dir.to_str().unwrap()])
        .env_clear()
        .status()
        .unwrap();
    assert_eq!(code.code(), Some(2));
    assert_eq!(std::fs::read(fx.dir.join("exit")).unwrap(), exit_before);
    assert_eq!(fx.out_file("starts").lines().count(), 1);
}

// The agent inherits stdio only (the gate is a byte on stdin, so no fd 3): not the
// control socket, the journal, the secrets pipe or the service's descriptors.
#[test]
fn the_agent_inherits_no_stray_descriptors() {
    let mut fx = Fx::new();
    let launch = fx.launch(
        "/usr/sbin/lsof -nP -p $$ > $OUT/lsof.txt 2>&1\necho '{\"type\":\"result\",\"status\":\"completed\"}'",
    );
    let secrets = BTreeMap::from([("PACER_KEY_K".to_string(), "k".to_string())]);
    let mut launch = launch;
    launch.secrets = true;
    fx.start_with(launch, env_base(), Some(secrets));
    assert_eq!(fx.wait_exit(), 0);
    let report = fx.out_file("lsof.txt");
    if !report.contains("COMMAND") {
        eprintln!("SKIPPED: lsof is not available: {report}");
        return;
    }
    // 255 is the shell's own script descriptor. The FD column: `0r`, `1w`, `2w`, `3r`, `cwd`, `txt`...
    let numeric: Vec<u32> = report
        .lines()
        .skip(1)
        .filter_map(|l| l.split_whitespace().nth(3))
        .filter_map(|fd| {
            fd.trim_end_matches(|c: char| c.is_alphabetic())
                .parse()
                .ok()
        })
        .collect();
    assert!(numeric.iter().all(|&fd| fd <= 2 || fd == 255), "{report}");
    assert!(
        numeric.contains(&0) && numeric.contains(&1) && numeric.contains(&2),
        "{report}"
    );
}
