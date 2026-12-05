#![allow(clippy::unwrap_used, clippy::expect_used)]

use pacer_session_host::attach::{
    AttachOptions, attach_session, replay_session, write_test_recording,
};
use pacer_sessions::{attach::AttachKeys, framing::encode_record, viewer::OUTPUT};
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

#[test]
fn replay_session_stops_on_exit_frame() {
    use pacer_sessions::framing::{LogHeader, encode_header};
    use pacer_sessions::viewer::EXIT;
    let dir = tempdir().unwrap();
    let header = encode_header(&LogHeader {
        cols: 80,
        rows: 24,
        started_at: 0.0,
        generation: 0,
        output_offset: None,
    })
    .unwrap();
    let out = encode_record(OUTPUT, 0.0, b"before");
    let exit = encode_record(EXIT, 1.0, br#"{"reason":"done"}"#);
    let tail = encode_record(OUTPUT, 2.0, b"after");
    std::fs::write(
        dir.path().join("session.log"),
        [header, out, exit, tail].concat(),
    )
    .unwrap();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    replay_session(dir.path(), &mut stdout, &mut stderr).unwrap();
    assert!(String::from_utf8_lossy(&stdout).contains("before"));
    assert!(!String::from_utf8_lossy(&stdout).contains("after"));
    let err = String::from_utf8(stderr).unwrap();
    assert!(err.contains("done"));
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
