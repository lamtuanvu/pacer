#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The committed xterm oracle (`test/fixtures/sessions/replay-oracle.json`) against `pacer-screen`: the checks of the
//! replay gate that need no xterm and no browser. The full gate is `scripts/replay-gate/gate.ts`.
mod support;

use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use support::{Stream, restore, run, state, unb64};

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../test/fixtures/sessions")
        .join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

struct Case {
    stream: Stream,
    continuation: Option<Vec<u8>>,
}

fn corpus() -> Vec<(String, Case)> {
    let mut out = Vec::new();
    for (file, cols, rows) in [
        ("vt100-synthetic.json", 120, 40),
        ("replay-extended.json", 120, 40),
    ] {
        let document = fixture(file);
        for stream in document["streams"].as_array().expect("streams") {
            let sizes = stream["chunkSizes"]
                .as_array()
                .expect("chunkSizes")
                .iter()
                .map(|v| v.as_u64().expect("size") as usize)
                .collect();
            let resizes = stream["resizes"].as_array().map(|list| {
                list.iter()
                    .map(|r| {
                        (
                            r["at"].as_u64().expect("at") as usize,
                            r["cols"].as_u64().expect("cols") as usize,
                            r["rows"].as_u64().expect("rows") as usize,
                        )
                    })
                    .collect()
            });
            out.push((
                stream["id"].as_str().expect("id").to_string(),
                Case {
                    stream: Stream {
                        cols,
                        rows,
                        data: stream["data"].as_str().expect("data").as_bytes().to_vec(),
                        chunk_sizes: sizes,
                        resizes: resizes.unwrap_or_default(),
                    },
                    continuation: stream["continuation"]
                        .as_str()
                        .map(|text| text.as_bytes().to_vec()),
                },
            ));
        }
    }
    out
}

#[test]
fn every_corpus_stream_matches_the_xterm_oracle() {
    let oracle = fixture("replay-oracle.json");
    let entries: HashMap<&str, &Value> = oracle["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|e| (e["id"].as_str().expect("id"), e))
        .collect();
    let cases = corpus();
    assert_eq!(
        cases.len(),
        entries.len(),
        "the corpus and the oracle must cover the same streams"
    );
    for (id, case) in &cases {
        let entry = entries
            .get(id.as_str())
            .unwrap_or_else(|| panic!("{id} has no oracle entry"));
        let (screen, replies) = run(&case.stream);
        assert_eq!(state(&screen), entry["state"], "{id}: state");
        let expected: Vec<Vec<u8>> = entry["repliesBase64"]
            .as_array()
            .expect("replies")
            .iter()
            .map(|r| unb64(r.as_str().expect("reply")))
            .collect();
        let actual: Vec<Vec<u8>> = replies.iter().map(|r| r.as_bytes().to_vec()).collect();
        assert_eq!(actual, expected, "{id}: replies");
        assert_eq!(
            screen.plain(false),
            entry["plainCursor"].as_str().expect("plainCursor"),
            "{id}: plain text to the cursor"
        );
        assert_eq!(
            screen.plain(true),
            entry["plainViewport"].as_str().expect("plainViewport"),
            "{id}: plain text of the viewport"
        );
        let replay = screen.replay();
        assert_eq!(
            restore(screen.cols(), screen.rows(), replay.as_bytes(), None),
            entry["state"],
            "{id}: own replay round trip"
        );
        if let Some(continuation) = &case.continuation {
            assert_eq!(
                restore(
                    screen.cols(),
                    screen.rows(),
                    replay.as_bytes(),
                    Some(continuation)
                ),
                entry["continuationState"],
                "{id}: continuation after restore"
            );
        }
        let checkpoint = unb64(entry["replayBase64"].as_str().expect("replayBase64"));
        assert_eq!(
            restore(
                entry["state"]["cols"].as_u64().expect("cols") as usize,
                entry["state"]["rows"].as_u64().expect("rows") as usize,
                &checkpoint,
                None
            ),
            entry["restoredState"],
            "{id}: a TypeScript checkpoint restores as xterm restores it"
        );
    }
}

#[test]
fn width_table_is_the_xterm_unicode_v6_table() {
    let document = fixture("xterm-unicode-v6-widths.json");
    let mut expected = vec![1u8; 0x11_0000];
    for range in document["ranges"].as_array().expect("ranges") {
        let (start, end, width) = (
            range[0].as_u64().expect("start") as usize,
            range[1].as_u64().expect("end") as usize,
            range[2].as_u64().expect("width") as u8,
        );
        for width_slot in &mut expected[start..=end] {
            *width_slot = width;
        }
    }
    for code in (0..0x11_0000u32).filter(|code| !(0xD800..=0xDFFF).contains(code)) {
        assert_eq!(
            pacer_screen::wcwidth(code),
            expected[code as usize],
            "U+{code:04X}"
        );
    }
}
