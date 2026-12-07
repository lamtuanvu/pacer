//! Rust-side replay gate tests (H1, H4, H6, H8, H11) against the oracle.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use pacer_screen::Screen;
use serde_json::Value;

const CORPUS: &str = include_str!("../../../test/fixtures/sessions/vt100-synthetic.json");
const ORACLE: &str = include_str!("../../../test/fixtures/sessions/replay-oracle.json");
const WIDTHS: &str = include_str!("../../../test/fixtures/sessions/xterm-unicode-v6-widths.json");

fn feed(screen: &mut Screen, data: &[u8], chunks: &[usize]) {
    let mut at = 0;
    let mut i = 0;
    while at < data.len() {
        let n = chunks[i % chunks.len()].min(data.len() - at);
        screen.output(&data[at..at + n]);
        at += n;
        i += 1;
    }
}

#[test]
fn native_state_matches_the_xterm_oracle_for_every_stream() {
    let corpus: Value = serde_json::from_str(CORPUS).unwrap();
    let oracle: Value = serde_json::from_str(ORACLE).unwrap();

    let cols = corpus["cols"].as_u64().unwrap() as u16;
    let rows = corpus["rows"].as_u64().unwrap() as u16;
    let streams = corpus["streams"].as_array().unwrap();
    let entries = oracle["entries"].as_object().unwrap();

    for stream in streams {
        let id = stream["id"].as_str().unwrap();
        let data_str = stream["data"].as_str().unwrap();
        let data = data_str.as_bytes(); // JSON string is UTF-8, terminal data is UTF-8 encoded
        let chunks: Vec<usize> = stream["chunkSizes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_u64().unwrap() as usize)
            .collect();

        let entry = entries.get(id).unwrap_or_else(|| panic!("no oracle entry for {}", id));
        let source_state = &entry["state"]; // Oracle uses "state" not "sourceState"

        let mut screen = Screen::new(cols, rows);
        feed(&mut screen, data, &chunks);

        // H1: state matches
        let actual_state = screen.gate_state();
        if actual_state != *source_state {
            eprintln!("Mismatch for stream: {}", id);
            eprintln!("Actual: {}", serde_json::to_string_pretty(&actual_state).unwrap());
            eprintln!("Expected: {}", serde_json::to_string_pretty(source_state).unwrap());
        }
        assert_eq!(actual_state, *source_state, "{}", id);

        // H4: self roundtrip via our checkpoint
        let mut restored = Screen::new(screen.cols(), screen.rows());
        let cp = screen.checkpoint();
        restored.restore(cp.cols, cp.rows, cp.screen_ansi.as_bytes());
        assert_eq!(
            restored.gate_state(),
            *source_state,
            "self roundtrip {}",
            id
        );

        // H6: TS checkpoint roundtrip - use screenAnsi as tsCheckpoint
        let ts_cp = entry["screenAnsi"].as_str().unwrap();
        if !ts_cp.is_empty() {
            let mut legacy = Screen::new(screen.cols(), screen.rows());
            legacy.restore(cp.cols, cp.rows, B64.decode(ts_cp).unwrap().as_slice());
            assert_eq!(
                legacy.gate_state(),
                *source_state,
                "TS checkpoint {}",
                id
            );
        }

        // H11: plain text matches (cursor and viewport)
        assert_eq!(
            screen.plain(false),
            entry["plainCursor"].as_str().unwrap(),
            "{}",
            id
        );
        assert_eq!(
            screen.plain(true),
            entry["plainViewport"].as_str().unwrap(),
            "{}",
            id
        );
    }
}

#[test]
fn widths_match_xterm_unicode_v6() {
    let ranges: Vec<[u64; 3]> = serde_json::from_str(WIDTHS).unwrap();
    for range in &ranges {
        let start = range[0] as u32;
        let end = range[1] as u32;
        let expected_width = range[2] as u8;
        for cp in start..=end {
            assert_eq!(
                pacer_screen::width(cp),
                expected_width,
                "width mismatch for U+{:04X}: expected {}, got {}",
                cp,
                expected_width,
                pacer_screen::width(cp)
            );
        }
    }
    // Width 1 elsewhere (spot check)
    assert_eq!(pacer_screen::width(0x0041), 1); // 'A'
    assert_eq!(pacer_screen::width(0x0020), 1); // space
    // Emoji range check - not in xterm.js 6 UnicodeV6 width table, defaults to 1
    assert_eq!(pacer_screen::width(0x1F600), 1); // 😀
}

#[test]
fn chunking_does_not_change_state() {
    let corpus: Value = serde_json::from_str(CORPUS).unwrap();
    let oracle: Value = serde_json::from_str(ORACLE).unwrap();

    let cols = corpus["cols"].as_u64().unwrap() as u16;
    let rows = corpus["rows"].as_u64().unwrap() as u16;
    let streams = corpus["streams"].as_array().unwrap();
    let entries = oracle["entries"].as_object().unwrap();

    for stream in streams {
        let id = stream["id"].as_str().unwrap();
        let data_str = stream["data"].as_str().unwrap();
        let data = data_str.as_bytes();

        let entry = entries.get(id).unwrap_or_else(|| panic!("no oracle entry for {}", id));
        let source_state = &entry["state"];

        // Chunk size 1
        let mut screen1 = Screen::new(cols, rows);
        feed(&mut screen1, data, &[1]);

        // Chunk size = whole data
        let mut screen2 = Screen::new(cols, rows);
        feed(&mut screen2, data, &[data.len()]);

        // Chunk size = varied
        let mut screen3 = Screen::new(cols, rows);
        feed(&mut screen3, data, &[10, 50, 100, 7, 3]);

        assert_eq!(
            screen1.gate_state(),
            screen2.gate_state(),
            "chunking [1] vs whole {}",
            id
        );
        assert_eq!(
            screen1.gate_state(),
            screen3.gate_state(),
            "chunking [1] vs varied {}",
            id
        );
        assert_eq!(
            screen1.gate_state(),
            *source_state,
            "source state {}",
            id
        );
    }
}