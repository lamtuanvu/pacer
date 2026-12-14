#![allow(clippy::unwrap_used, clippy::expect_used)]
//! S2.10 scenarios against a stub `ssh` on PATH.

mod common;

use common::Stub;
use pacer_ssh::{HostTarget, Op, SshError};
use std::time::Duration;

fn target() -> HostTarget {
    HostTarget::new("box", "dev@box.example").unwrap()
}

// Scenario 1: argv has BatchMode and ConnectTimeout, the target is checked, and nothing from
// the repo path reaches a shell unquoted.
#[test]
fn check_runs_the_fixed_argv_and_reads_facts() {
    let stub = Stub::new("probe");
    let report = stub.host.check(&target(), None, None).unwrap();
    assert!(report.ok, "{report:?}");
    assert_eq!(report.checks[0].name, "ssh");
    assert_eq!(report.facts["os"], "Linux");
    assert_eq!(report.facts["git"], "git version 2.43.0");
    assert!(
        !report.facts.contains_key("secret"),
        "only the known facts pass"
    );
    let calls = stub.calls();
    assert_eq!(calls.len(), 1);
    let argv = &calls[0];
    assert!(argv.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
    assert!(argv.windows(2).any(|w| w == ["-o", "ConnectTimeout=10"]));
    let n = argv.len();
    assert_eq!(argv[n - 2], "dev@box.example");
    assert_eq!(argv[n - 3], "--");
    assert!(argv[n - 1].starts_with("bash -lc "));
}

#[test]
fn a_hostile_repo_path_stays_one_argument() {
    let stub = Stub::new("parse");
    let marker = stub.tmp.path().join("injected");
    let path = format!(
        "/srv/it's $(touch {m}) `touch {m}`; touch {m} # \"quoted\" back",
        m = marker.display()
    );
    let report = stub.host.check(&target(), Some(&path), None).unwrap();
    assert!(report.ok, "{report:?}");
    assert!(
        stub.host.check(&target(), Some("/a\nb"), None).is_err(),
        "control characters are refused"
    );
    assert!(
        stub.host.check(&target(), Some("/a\\b"), None).is_err(),
        "backslash refused"
    );
    assert!(
        stub.host.check(&target(), Some("/a!b"), None).is_err(),
        "! refused"
    );
    assert!(!marker.exists(), "the path was interpreted by a shell");
    let parsed = common::nul_split(&stub.files("parsed-")[0]);
    assert_eq!(parsed[1], "pacer");
    assert_eq!(&parsed[2..], [path.as_str(), "check"]);
    assert!(parsed[0].starts_with("printf '__PACER_BEGIN__"));
}

// Scenario 2: an alias like -oProxyCommand=x is refused before any process starts.
#[test]
fn an_option_shaped_target_is_refused_without_a_call() {
    let stub = Stub::new("probe");
    for bad in ["-oProxyCommand=x", "-J evil", "a b", "x;y", "$(id)"] {
        assert!(HostTarget::new("box", bad).is_err(), "{bad}");
    }
    assert!(HostTarget::new("-box", "ok").is_err());
    let hostile_url = Op::Clone {
        path: "/x".into(),
        url: "ext::sh -c touch% /tmp/x".into(),
    };
    assert!(stub.host.run(&target(), &hostile_url, 5000, 4096).is_err());
    assert!(stub.calls().is_empty());
}

// Scenario 3: exit 255 is "connection failed", not a crash.
#[test]
fn exit_255_is_a_connection_failure() {
    let stub = Stub::new("255");
    let report = stub.host.check(&target(), None, None).unwrap();
    assert!(!report.ok);
    assert_eq!(report.checks[0].detail, "connection failed");
    let err = stub
        .host
        .run(&target(), &Op::Probe, 5000, 4096)
        .unwrap_err();
    assert!(matches!(err, SshError::ConnectionFailed));
    assert_eq!(err.to_string(), "connection failed");
    assert!(!stub.host.reachable(&target()));
}

#[test]
fn output_without_the_marker_is_refused() {
    let stub = Stub::new("nomarker");
    let err = stub
        .host
        .run(&target(), &Op::Probe, 5000, 4096)
        .unwrap_err();
    assert!(matches!(err, SshError::NoPayload));
}

#[test]
fn a_deadline_is_a_timed_out_result_and_kills_the_child() {
    let stub = Stub::new("hang");
    let started = std::time::Instant::now();
    let result = stub.host.run(&target(), &Op::Probe, 400, 4096).unwrap();
    assert!(result.timed_out && !result.ok());
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(stub.host.run(&target(), &Op::Probe, 0, 4096).is_err());
    assert!(stub.host.run(&target(), &Op::Probe, 120_001, 4096).is_err());
}

// Mutating scripts end with a completion marker the caller can trust.
#[test]
fn a_mutating_call_needs_its_completion_marker() {
    let stub = Stub::new("done");
    stub.host
        .set_identity(&target(), "/srv/repo", "A Name", "a@example.com")
        .unwrap();
    let argv = &stub.calls()[0];
    assert!(argv.last().unwrap().contains("__PACER_DONE__="));
    stub.mode("nodone");
    let err = stub
        .host
        .set_identity(&target(), "/srv/repo", "A Name", "a@example.com")
        .unwrap_err();
    assert!(matches!(err, SshError::Incomplete));
}

#[test]
fn the_runtime_binary_travels_on_stdin_never_in_argv() {
    let stub = Stub::new("done");
    let bytes = b"\x7fELF fake runtime bytes".to_vec();
    let hash = {
        use sha2::{Digest, Sha256};
        Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    std::fs::write(
        stub.bin.join("upload.path"),
        format!("/home/u/.pacer-remote/bin/{hash}/pacer\n"),
    )
    .unwrap();
    let path = stub.host.binary_upload(&target(), &bytes).unwrap();
    assert!(path.ends_with(&format!("/{hash}/pacer")));
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let sent = String::from_utf8(stub.files("stdin-").remove(0)).unwrap();
    assert_eq!(sent, encoded);
    for arg in &stub.calls()[0] {
        assert!(!arg.contains(&encoded));
    }
    assert!(stub.host.binary_upload(&target(), b"").is_err());
}

#[test]
fn the_child_environment_carries_no_token_or_key() {
    let stub = Stub::new("probe");
    stub.host.check(&target(), None, None).unwrap();
    let seen = String::from_utf8(stub.files("env-").remove(0)).unwrap();
    assert!(seen.contains("HOME="), "{seen}");
    for leaked in ["PACER_", "secret-token", "ANTHROPIC_API_KEY", "sk-secret"] {
        assert!(!seen.contains(leaked), "{leaked} reached the child");
    }
    assert!(
        stub.host
            .env()
            .iter()
            .all(|(k, _)| k == "PATH" || k == "HOME")
    );
}
