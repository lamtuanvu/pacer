#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Journal folds, liveness, the reaper and group kill.

mod common;

use common::*;
use nix::sys::signal::Signal;
use pacer_exec::driver::{AgentEvent, Dir, DriverState, Drivers, TurnStatus};
use pacer_exec::journal::{self, Journal};
use pacer_exec::procs::{self, Ended, LivenessCache, Reaper};
use serde_json::json;
use std::process::{Command, Stdio};
use std::time::Duration;

#[test]
fn fold_checkpoints_every_10000_lines_and_a_reattach_replays_at_most_that() {
    let drivers = Drivers::builtin();
    let driver = drivers.get("fake").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut j = Journal::create(dir.path(), u64::MAX).unwrap();
    j.append(Dir::In, json!({"type":"user","id":"s-1","text":"go"}))
        .unwrap();
    for n in 0..24_998 {
        j.append(Dir::Out, json!({"type":"text","n":n})).unwrap();
    }
    j.append(
        Dir::Out,
        json!({"type":"result","status":"completed","text":"fin"}),
    )
    .unwrap();
    j.sync();
    let first = journal::fold(dir.path(), driver.as_ref()).unwrap();
    assert_eq!(first.last_seq, 25_000);
    assert_eq!(first.replayed, 25_000);
    assert!(dir.path().join(journal::CKPT).exists());
    // The second fold resumes from the checkpoint at line 20,000.
    let again = journal::fold(dir.path(), driver.as_ref()).unwrap();
    assert!(again.replayed <= 10_000, "{}", again.replayed);
    assert_eq!(again.last_seq, 25_000);
    assert_eq!(again.state, first.state);
    assert!(matches!(
        again.events.last(),
        Some(AgentEvent::TurnEnded {
            status: TurnStatus::Completed,
            ..
        })
    ));
    // The state is the same as a fold without a checkpoint.
    std::fs::remove_file(dir.path().join(journal::CKPT)).unwrap();
    let full = journal::fold(dir.path(), driver.as_ref()).unwrap();
    assert_eq!(full.state, first.state);
    // A checkpoint from another journal is ignored, not trusted.
    let other = tempfile::tempdir().unwrap();
    let mut j2 = Journal::create(other.path(), u64::MAX).unwrap();
    j2.append(Dir::In, json!({"type":"user","id":"s-9","text":"x"}))
        .unwrap();
    std::fs::copy(
        dir.path().join(journal::CKPT),
        other.path().join(journal::CKPT),
    )
    .unwrap();
    let f = journal::fold(other.path(), driver.as_ref()).unwrap();
    assert_eq!(f.last_seq, 1);
    assert_eq!(f.state, DriverState(json!({"turn":"s-9"})));
}

#[test]
fn the_reaper_collects_what_it_started_and_liveness_sees_the_wrapper() {
    let mut fx = Fx::new();
    let launch = fx.launch("sleep 30");
    let wrapper = fx.start(launch);
    fx.wait_file("started");
    let cache = LivenessCache::default();
    assert!(procs::wrapper_alive(wrapper, &fx.dir));
    assert!(cache.alive(wrapper, &fx.dir));
    // Another run's directory does not match this wrapper's command line.
    assert!(!procs::wrapper_alive(wrapper, &fx.dir.join("other")));
    let sleeper = Command::new("sleep")
        .arg("30")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    assert!(
        !procs::wrapper_alive(sleeper.id() as i32, &fx.dir),
        "a reused pid is not our wrapper"
    );
    let mut sleeper = sleeper;
    let _ = sleeper.kill();
    let _ = sleeper.wait();
    procs::kill_tree(wrapper, Signal::SIGKILL);
    wait_until("the wrapper is reaped", Duration::from_secs(5), || {
        fx.reaper
            .poll()
            .iter()
            .any(|(p, e)| *p == wrapper && *e == Ended::Signal(9))
    });
    // The cached answer holds for 5 s; forgetting it shows the truth.
    cache.forget(wrapper, &fx.dir);
    assert!(!cache.alive(wrapper, &fx.dir));
}

#[test]
fn a_zombie_wrapper_is_dead() {
    // A child that has exited but is not reaped is a zombie (state Z).
    let child = Command::new("true").spawn().unwrap();
    let pid = child.id() as i32;
    wait_until(
        "the child shows as a zombie",
        Duration::from_secs(5),
        || procs::lookup(pid).is_some_and(|p| p.is_dead()),
    );
    assert!(!procs::wrapper_alive(pid, std::path::Path::new("/nowhere")));
    let mut child = child;
    let _ = child.wait();
    let r = Reaper::default();
    assert!(r.poll().is_empty());
}

#[test]
fn kill_tree_falls_back_to_the_child_and_never_signals_init() {
    assert!(!procs::kill_tree(1, Signal::SIGKILL));
    assert!(!procs::kill_tree(0, Signal::SIGKILL));
    assert!(!procs::kill_tree(-5, Signal::SIGKILL));
    // A child that is not a group leader: killpg fails, kill succeeds.
    let mut child = Command::new("sleep").arg("30").spawn().unwrap();
    assert!(procs::kill_tree(child.id() as i32, Signal::SIGKILL));
    let _ = child.wait();
}
