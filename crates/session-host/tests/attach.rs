#![allow(clippy::unwrap_used, clippy::expect_used)]

use pacer_session_host::attach::{
    AttachOptions, attach_session, replay_session, write_test_recording,
};
use pacer_sessions::{attach::AttachKeys, framing::encode_record};
use tempfile::tempdir;

#[test]
fn replay_session_writes_output_frames() {
    let dir = tempdir().unwrap();
    write_test_recording(dir.path(), b"hello-attach").unwrap();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    replay_session(dir.path(), &mut stdout, &mut stderr).unwrap();
    assert!(
        String::from_utf8_lossy(&stdout).contains("hello-attach"),
        "stdout={stdout:?}"
    );
}

/// A recording stores output as record type 1, a resize as 2 and a marker as 3 (the
/// recording writer's types, not the wire frame types). Replay draws only the output.
#[test]
fn replay_session_draws_output_records_only() {
    use pacer_sessions::framing::{LogHeader, encode_header};
    let dir = tempdir().unwrap();
    let header = encode_header(&LogHeader {
        cols: 80,
        rows: 24,
        started_at: 0.0,
        generation: 0,
        output_offset: None,
    })
    .unwrap();
    let before = encode_record(1, 0.0, b"before");
    let resize = encode_record(2, 1.0, &[0, 100, 0, 30]);
    let marker = encode_record(3, 2.0, br#"{"event":"take","label":"marker-label"}"#);
    let after = encode_record(1, 3.0, b"after");
    std::fs::write(
        dir.path().join("session.log"),
        [header, before, resize, marker, after].concat(),
    )
    .unwrap();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    replay_session(dir.path(), &mut stdout, &mut stderr).unwrap();
    let out = String::from_utf8_lossy(&stdout);
    assert!(out.contains("before") && out.contains("after"), "{out:?}");
    assert!(!out.contains("marker-label"), "{out:?}");
    assert!(stderr.is_empty());
}

#[test]
fn attach_keys_ctrl_right_bracket_d_detaches() {
    let mut keys = AttachKeys::new(false);
    keys.control_state(true, None, None, &mut Vec::new());
    let mut actions = Vec::new();
    assert!(keys.push(&[29, b'd'][..], &mut actions));
}

#[tokio::test]
async fn attach_replay_option_skips_socket() {
    let dir = tempdir().unwrap();
    write_test_recording(dir.path(), b"x").unwrap();
    let code = attach_session(
        dir.path(),
        AttachOptions {
            replay: true,
            ..AttachOptions::default()
        },
        "test",
    )
    .await
    .unwrap();
    assert_eq!(code, 0);
}
