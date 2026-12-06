//! Replay-gate driver (schema 2) for `pacer-screen`: `scripts/replay-gate/gate.ts --driver '["<this binary>"]'`.
#[path = "../tests/support/mod.rs"]
mod support;

use pacer_screen::wcwidth;
use serde_json::{Value, json};
use std::io::{Read, Write};
use support::{Stream, b64, restore, run, state, unb64};

fn main() {
    let mut text = String::new();
    if std::io::stdin().read_to_string(&mut text).is_err() {
        std::process::exit(2);
    }
    let Ok(input) = serde_json::from_str::<Value>(&text) else {
        std::process::exit(2)
    };
    let empty = Vec::new();
    let mut entries = Vec::new();
    for stream in input["streams"].as_array().unwrap_or(&empty) {
        let cols = stream["cols"].as_u64().unwrap_or(80) as usize;
        let rows = stream["rows"].as_u64().unwrap_or(24) as usize;
        let data = unb64(stream["dataBase64"].as_str().unwrap_or(""));
        let chunk_sizes: Vec<usize> = stream["chunkSizes"]
            .as_array()
            .unwrap_or(&empty)
            .iter()
            .map(|v| v.as_u64().unwrap_or(1).max(1) as usize)
            .collect();
        let resizes: Vec<(usize, usize, usize)> = stream["resizes"]
            .as_array()
            .unwrap_or(&empty)
            .iter()
            .map(|r| {
                (
                    r["at"].as_u64().unwrap_or(0) as usize,
                    r["cols"].as_u64().unwrap_or(80) as usize,
                    r["rows"].as_u64().unwrap_or(24) as usize,
                )
            })
            .collect();
        let (screen, replies) = run(&Stream {
            cols,
            rows,
            data,
            chunk_sizes,
            resizes,
        });
        let final_state = state(&screen);
        let replay = screen.replay();
        let plain_cursor = screen.plain(false);
        let plain_viewport = screen.plain(true);
        let (final_cols, final_rows) = (screen.cols(), screen.rows());
        let continuation = stream["continuationBase64"].as_str().map(unb64);
        let continuation_state = continuation
            .as_deref()
            .map(|bytes| restore(final_cols, final_rows, replay.as_bytes(), Some(bytes)));
        entries.push(json!({
            "id": stream["id"], "state": final_state, "replayBase64": b64(replay.as_bytes()),
            "repliesBase64": replies.iter().map(|r| b64(r.as_bytes())).collect::<Vec<_>>(),
            "plainCursor": plain_cursor, "plainViewport": plain_viewport,
            "selfRoundtripState": restore(final_cols, final_rows, replay.as_bytes(), None),
            "continuationState": continuation_state.unwrap_or(Value::Null),
        }));
    }
    let mut checkpoints = Vec::new();
    for checkpoint in input["checkpoints"].as_array().unwrap_or(&empty) {
        let bytes = unb64(checkpoint["ansiBase64"].as_str().unwrap_or(""));
        let cols = checkpoint["cols"].as_u64().unwrap_or(80) as usize;
        let rows = checkpoint["rows"].as_u64().unwrap_or(24) as usize;
        checkpoints
            .push(json!({ "id": checkpoint["id"], "state": restore(cols, rows, &bytes, None) }));
    }
    let widths = if input["widths"].as_bool().unwrap_or(false) {
        let mut ranges: Vec<[u32; 3]> = Vec::new();
        for code in 0..=0x10FFFFu32 {
            if (0xD800..=0xDFFF).contains(&code) {
                continue;
            }
            let width = u32::from(wcwidth(code));
            if width == 1 {
                continue;
            }
            match ranges.last_mut() {
                Some(last) if last[2] == width && last[1] + 1 == code => last[1] = code,
                _ => ranges.push([code, code, width]),
            }
        }
        json!(ranges)
    } else {
        Value::Null
    };
    let output = json!({
        "schema": 2, "engine": "pacer-screen", "version": env!("CARGO_PKG_VERSION"),
        "corpusSha256": input["corpusSha256"], "entries": entries, "checkpoints": checkpoints, "widths": widths,
    });
    let mut stdout = std::io::stdout().lock();
    if stdout.write_all(output.to_string().as_bytes()).is_err() {
        std::process::exit(1);
    }
}
