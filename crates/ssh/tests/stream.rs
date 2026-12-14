#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The session stream and its control-path cleanup, with a stub `ssh`.

mod common;

use common::Stub;
use pacer_ssh::{HostTarget, SshError};
use std::time::Duration;

const DIR: &str = "/home/u/.pacer-remote/runs/t-20261211-010203-abcd/1";

fn target() -> HostTarget {
    HostTarget::new("box", "dev@box.example").unwrap()
}

fn control_exits(stub: &Stub) -> usize {
    stub.calls()
        .iter()
        .filter(|c| c.first().is_some_and(|a| a == "-O"))
        .count()
}

fn read_all(stream: &mut pacer_ssh::stream::SessionStream) -> (Vec<u8>, bool) {
    let mut bytes = vec![];
    for _ in 0..100 {
        let frame = stream.read(Duration::from_millis(200)).unwrap();
        bytes.extend(frame.bytes);
        if frame.eof {
            return (bytes, true);
        }
    }
    (bytes, false)
}

// Scenario 5: the stream child dies; the session reads EOF and the control path is cleaned.
#[test]
fn a_dead_stream_child_reads_as_eof_and_releases_the_control_path() {
    let stub = Stub::new("stream-die");
    let mut stream = stub.host.open_stream(&target(), DIR, 10_000).unwrap();
    let (bytes, eof) = read_all(&mut stream);
    assert!(eof);
    assert_eq!(bytes, b"hello");
    assert!(stream.framed());
    assert_eq!(control_exits(&stub), 1, "ssh -O stop ran once");
    let exit = stub.calls().into_iter().find(|c| c[0] == "-O").unwrap();
    assert_eq!(
        exit[1], "stop",
        "never `exit`: that would kill the other sessions to the host"
    );
    assert!(
        exit.iter()
            .any(|a| a.starts_with("ControlPath=") && a.ends_with("/cm-%C"))
    );
    assert_eq!(exit.last().unwrap(), "dev@box.example");
    // Reading again keeps saying EOF; closing reports the signal, not a clean exit.
    assert!(stream.read(Duration::from_millis(10)).unwrap().eof);
    let receipt = stream.close(true).unwrap();
    assert_eq!(receipt.signal, Some(9));
    assert!(!receipt.terminated);
    assert_eq!(control_exits(&stub), 1, "released once only");
    assert!(stream.close(true).is_err(), "a stream closes once");
}

#[test]
fn dying_before_the_marker_is_eof_without_payload() {
    let stub = Stub::new("stream-early");
    let mut stream = stub.host.open_stream(&target(), DIR, 10_000).unwrap();
    let (bytes, eof) = read_all(&mut stream);
    assert!(eof && bytes.is_empty() && !stream.framed());
    let err = stream.pump(|_, _| Ok(())).unwrap_err();
    assert!(matches!(err, SshError::NoPayload), "{err}");
}

#[test]
fn pumping_a_clean_session_delivers_the_payload_and_checks_the_exit() {
    let stub = Stub::new("stream-ok");
    let mut stream = stub.host.open_stream(&target(), DIR, 10_000).unwrap();
    stream.write(b"ping\n").unwrap();
    let mut got = vec![];
    let total = stream
        .pump(|_, chunk| {
            got.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
    assert_eq!(String::from_utf8(got).unwrap(), "hello\necho:ping\n");
    assert_eq!(total, 16);
    assert_eq!(control_exits(&stub), 1);
}

#[test]
fn a_dying_session_is_not_a_clean_exit() {
    let stub = Stub::new("stream-die");
    let stream = stub.host.open_stream(&target(), DIR, 10_000).unwrap();
    let err = stream.pump(|_, _| Ok(())).unwrap_err();
    assert!(err.to_string().contains("clean remote exit"), "{err}");
}

#[test]
fn the_deadline_ends_a_silent_session() {
    let stub = Stub::new("hang");
    let mut stream = stub.host.open_stream(&target(), DIR, 2000).unwrap();
    let started = std::time::Instant::now();
    let err = loop {
        match stream.read(Duration::from_millis(300)) {
            Ok(frame) => assert!(!frame.eof),
            Err(e) => break e,
        }
        assert!(started.elapsed() < Duration::from_secs(20));
    };
    assert!(matches!(err, SshError::Timeout));
}

#[test]
fn dropping_a_live_stream_kills_the_child_and_releases_the_control_path() {
    let stub = Stub::new("hang");
    let stream = stub.host.open_stream(&target(), DIR, 10_000).unwrap();
    drop(stream);
    assert_eq!(control_exits(&stub), 1);
}

#[test]
fn bad_inputs_start_nothing() {
    let stub = Stub::new("stream-ok");
    for dir in [
        "/tmp/x",
        "/home/u/.pacer-remote/runs/t-1/1",
        "rel/.pacer-remote/runs/t-20261211-010203-abcd/1",
    ] {
        assert!(
            stub.host.open_stream(&target(), dir, 10_000).is_err(),
            "{dir}"
        );
    }
    assert!(stub.host.open_stream(&target(), DIR, 1999).is_err());
    assert!(stub.host.open_stream(&target(), DIR, 60_001).is_err());
    let mut stream = stub.host.open_stream(&target(), DIR, 10_000).unwrap();
    assert!(stream.write(b"").is_err());
    assert!(stream.write(&vec![0u8; 65_537]).is_err());
}
