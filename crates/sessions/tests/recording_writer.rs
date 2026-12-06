#![allow(clippy::unwrap_used, clippy::expect_used)]

use pacer_sessions::{
    files::Checkpoint,
    framing::{self, LogHeader, decode_log},
    recording,
    recording_writer::Recording,
};
use serde_json::{Value, json};
use std::fs;

fn golden() -> Value {
    serde_json::from_str(include_str!(
        "../../../test/fixtures/sessions/host-parity.json"
    ))
    .unwrap()
}

fn corpus() -> Value {
    serde_json::from_str(include_str!(
        "../../../test/fixtures/sessions/host-corpus.json"
    ))
    .unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn live_recording_matches_typescript_host_parity_and_sec7_modes() {
    let g = golden();
    let dir = tempfile::tempdir().unwrap();
    let mut rec = Recording::create(dir.path(), Some(400), 0.0);
    assert!(rec.enabled());
    assert_eq!(rec.generation, 0);
    assert_eq!(rec.output_offset, 0);

    assert!(rec.output(b"one\r\ntwo\n", 0.012).is_empty());
    rec.resize(80, 24, 0.013);
    rec.marker("take", "owner", 0.014);
    rec.close();

    assert_eq!(
        fs::read_to_string(dir.path().join("stdout")).unwrap(),
        g["live"]["stdout"].as_str().unwrap()
    );
    let ckpt: Value =
        serde_json::from_slice(&fs::read(dir.path().join("session.ckpt")).unwrap()).unwrap();
    assert_eq!(ckpt, g["live"]["checkpoint"]);

    let log = decode_log(&fs::read(dir.path().join("session.log")).unwrap()).unwrap();
    let frame_views: Vec<Value> = log
        .frames
        .iter()
        .map(|f| json!({ "type": f.kind, "data": hex(&f.data) }))
        .collect();
    assert_eq!(json!(frame_views), g["live"]["frames"]);
    assert_eq!(
        log.frames.iter().map(|f| f.ms).collect::<Vec<_>>(),
        vec![Some(12), Some(13), Some(14)]
    );

    let read = recording::read_recording(dir.path(), None).unwrap();
    let read_views: Vec<Value> = read
        .frames
        .iter()
        .map(|f| json!({ "type": f.kind, "data": hex(&f.data) }))
        .collect();
    assert_eq!(json!(read_views), g["live"]["readFrames"]);

    #[cfg(unix)]
    {
        assert_eq!(mode(dir.path()), 0o700);
        for name in ["session.log", "session.ckpt", "stdout"] {
            assert_eq!(mode(&dir.path().join(name)), 0o600, "{name}");
        }
    }
}

#[test]
fn screen_checkpoint_matches_typescript_serialize_bytes() {
    let g = golden();
    let dir = tempfile::tempdir().unwrap();
    let mut rec = Recording::create(dir.path(), None, 1.0);
    assert!(rec.output(b"hi\r\n", 1.0).is_empty());
    assert_eq!(
        serde_json::to_value(rec.snapshot()).unwrap(),
        g["screenCheckpoint"]
    );
}

#[test]
fn rotation_matches_host_parity_and_64_byte_cap_contract() {
    let g = golden();
    let dir = tempfile::tempdir().unwrap();
    // Same epoch magnitude as TS `Date.now()/1000` so header length matches 110-byte cap rotation.
    let mut rec = Recording::create(dir.path(), Some(110), 1_700_000_000.0);
    for part in [b"abc".as_slice(), b"def", b"ghi"] {
        rec.output(part, 1_700_000_000.0);
    }
    rec.close();

    let mut artifacts: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    artifacts.sort();
    assert_eq!(json!(artifacts), g["rotation"]["artifacts"]);

    let ckpt: Value =
        serde_json::from_slice(&fs::read(dir.path().join("session.ckpt")).unwrap()).unwrap();
    assert_eq!(ckpt, g["rotation"]["checkpoint"]);

    let old = decode_log(&fs::read(dir.path().join("session.log.1")).unwrap()).unwrap();
    let current = decode_log(&fs::read(dir.path().join("session.log")).unwrap()).unwrap();
    let shape = |log: framing::DecodedLog| {
        json!({
            "generation": log.header["generation"],
            "outputOffset": log.header["outputOffset"],
            "frames": log.frames.iter().map(|f| json!({"type": f.kind, "data": hex(&f.data)})).collect::<Vec<_>>(),
        })
    };
    assert_eq!(shape(old), g["rotation"]["old"]);
    assert_eq!(shape(current), g["rotation"]["current"]);
    assert_eq!(
        rec.since(2)
            .unwrap()
            .iter()
            .map(|b| hex(b))
            .collect::<Vec<_>>(),
        g["rotation"]["since2"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect::<Vec<_>>()
    );
    let read = recording::read_recording(dir.path(), None).unwrap();
    assert_eq!(
        read.frames
            .iter()
            .map(|f| json!({ "type": f.kind, "data": hex(&f.data) }))
            .collect::<Vec<_>>(),
        g["rotation"]["readFrames"].as_array().unwrap().clone()
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("stdout")).unwrap(),
        g["rotation"]["stdout"].as_str().unwrap()
    );

    // Explicit 64-byte cap + transcript boundary gating.
    let small = tempfile::tempdir().unwrap();
    let mut rec = Recording::create(small.path(), Some(64), 1.0);
    rec.output(b"\x1b[", 1.0);
    assert!(!small.path().join("session.log.1").exists());
    assert_eq!(rec.generation, 0);

    rec.output(b"0mabc\n", 1.0);
    assert!(small.path().join("session.log.1").exists());
    assert_eq!(rec.generation, 1);
    assert_eq!(rec.output_offset, 8);
    let rotated = decode_log(&fs::read(small.path().join("session.log")).unwrap()).unwrap();
    let hdr: LogHeader = serde_json::from_value(rotated.header).unwrap();
    assert_eq!(hdr.generation, 1);
    assert_eq!(hdr.output_offset, Some(8));
    assert_eq!(rec.since(0).unwrap().concat(), b"\x1b[0mabc\n");

    rec.output(b"xyz\n", 1.0);
    assert_eq!(rec.generation, 2);
    assert_eq!(rec.output_offset, 12);
    assert!(rec.since(0).is_none());
    assert_eq!(rec.since(8).unwrap().concat(), b"xyz\n");
    rec.close();

    #[cfg(unix)]
    for name in ["session.log", "session.log.1", "session.ckpt", "stdout"] {
        assert_eq!(mode(&small.path().join(name)), 0o600, "{name}");
    }
}

#[test]
fn host_corpus_logs_recording_numbers_replies_and_error_disabling() {
    let c = corpus();

    // `logs` corpus "complete" exact byte-for-byte match at fixed now.
    let complete = c["logs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "complete")
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut rec = Recording::create(dir.path(), None, 1.0);
    assert!(rec.output(b"abc", 1.002).is_empty());
    rec.close();
    assert_eq!(
        hex(&fs::read(dir.path().join("session.log")).unwrap()),
        complete["hex"].as_str().unwrap()
    );

    // `recordingNumbers` corpus replayed through Recording + read_recording + since.
    for row in c["recordingNumbers"].as_array().unwrap() {
        let dir = tempfile::tempdir().unwrap();
        let hdr_json: Value = serde_json::from_str(row["header"].as_str().unwrap()).unwrap();
        let offset = hdr_json["outputOffset"]
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.0 && v.fract() == 0.0)
            .map(|v| v as u64)
            .unwrap_or(0);
        let generation = hdr_json["generation"]
            .as_f64()
            .filter(|v| v.is_finite() && *v >= 0.0 && v.fract() == 0.0)
            .map(|v| v as u64)
            .unwrap_or(0);
        let mut rec = Recording::create(dir.path(), Some(1024), 1.0);
        if offset > 0 {
            let pad = vec![b'x'; offset as usize];
            rec.output(&pad, 1.0);
        }
        assert_eq!(rec.output_offset, offset);
        let header = row["header"].as_str().unwrap().as_bytes();
        let mut log = b"PACERTTY".to_vec();
        log.push(1);
        log.extend((header.len() as u32).to_be_bytes());
        log.extend(header);
        log.extend(framing::encode_record(1, 0.0, b"abc"));
        fs::write(dir.path().join("session.log"), log).unwrap();
        if let Some(ckpt) = row["checkpoint"].as_str() {
            fs::write(dir.path().join("session.ckpt"), ckpt).unwrap();
        } else {
            let _ = fs::remove_file(dir.path().join("session.ckpt"));
        }
        let from = row["from"].as_u64().unwrap();
        let end = row["end"].as_u64().unwrap();
        let suffix: Vec<String> = recording::since(dir.path(), from, end)
            .unwrap()
            .iter()
            .map(|b| hex(b))
            .collect();
        assert_eq!(json!(suffix), row["suffix"], "{}", row["name"]);
        if row["checkpoint"].is_null() {
            let dir2 = tempfile::tempdir().unwrap();
            let mut rec2 = Recording::create(dir2.path(), Some(1024), 1.0);
            if offset > 0 {
                let pad = vec![b'x'; offset as usize];
                rec2.output(&pad, 1.0);
            }
            rec2.output(b"abc", 1.0);
            let expected_tail: Vec<String> = rec2
                .since(end - 3)
                .unwrap()
                .iter()
                .map(|b| hex(b))
                .collect();
            assert_eq!(expected_tail, vec!["616263"]);
        }
        let read = recording::read_recording(dir.path(), None).unwrap();
        let read_frames: Vec<String> = read.frames.iter().map(|f| hex(&f.data)).collect();
        assert_eq!(json!(read_frames), row["readFrames"], "{}", row["name"]);
        assert!(generation < u64::MAX);
    }

    // Terminal query replies & empty chunk no-op.
    let replies_dir = tempfile::tempdir().unwrap();
    let mut rec = Recording::create(replies_dir.path(), None, 1.0);
    assert!(rec.output(b"", 1.0).is_empty());
    assert_eq!(rec.output_offset, 0);
    let replies = rec.output(b"\x1b[6n\x1b]11;?\x07", 1.0);
    assert_eq!(
        replies,
        vec!["\x1b[1;1R", "\x1b]11;rgb:0000/0000/0000\x1b\\"]
    );
    let ckpt: Checkpoint = rec.snapshot();
    assert_eq!(ckpt.cols, 120);
    assert_eq!(ckpt.rows, 40);
    assert_eq!(rec.screen().cols(), 120);

    // Unwritable directory disables recording cleanly without panicking.
    let missing = replies_dir.path().join("missing-subdir");
    let mut disabled = Recording::create(&missing, None, 1.0);
    assert!(!disabled.enabled());
    disabled.output(b"still ok in memory", 2.0);
    assert_eq!(disabled.output_offset, 18);
    disabled.disable();
    disabled.close();
}
