//! Schema-2 replay-gate driver for `pacer-screen`.
//!
//! Reads one `DriverInput` JSON document on stdin and writes one `DriverOutput`
//! on stdout. Invoked by `scripts/replay-gate/run.ts` via `PACER_SCREEN_DRIVER`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{self, Read, Write};

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use pacer_screen::width::RANGES;
use pacer_screen::Screen;
use serde_json::{json, Value};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let request: Value = serde_json::from_str(&input)?;

    let corpus_sha = request["corpusSha256"].as_str().unwrap_or("").to_string();
    let widths_requested = request["widths"].as_bool().unwrap_or(false);
    let streams = request["streams"].as_array().cloned().unwrap_or_default();
    let checkpoints = request["checkpoints"].as_array().cloned().unwrap_or_default();

    let mut entries = Vec::with_capacity(streams.len());
    for stream in &streams {
        entries.push(run_stream(stream)?);
    }

    let mut checkpoint_states = Vec::with_capacity(checkpoints.len());
    for cp in &checkpoints {
        let id = cp["id"].as_str().unwrap().to_string();
        let cols = cp["cols"].as_u64().unwrap() as u16;
        let rows = cp["rows"].as_u64().unwrap() as u16;
        let ansi = B64.decode(cp["ansiBase64"].as_str().unwrap())?;
        let mut screen = Screen::new(cols, rows);
        screen.restore(cols, rows, &ansi);
        checkpoint_states.push(json!({ "id": id, "state": screen.gate_state() }));
    }

    let widths = if widths_requested {
        Value::Array(
            RANGES
                .iter()
                .filter(|(_, _, w)| *w != 1)
                .map(|(a, b, w)| json!([a, b, w]))
                .collect(),
        )
    } else {
        Value::Null
    };

    let response = json!({
        "schema": 2,
        "engine": "pacer-screen",
        "version": env!("CARGO_PKG_VERSION"),
        "corpusSha256": corpus_sha,
        "entries": entries,
        "checkpoints": checkpoint_states,
        "widths": widths,
    });
    io::stdout().write_all(serde_json::to_string(&response)?.as_bytes())?;
    Ok(())
}

fn run_stream(stream: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    let id = stream["id"].as_str().unwrap().to_string();
    let cols = stream["cols"].as_u64().unwrap() as u16;
    let rows = stream["rows"].as_u64().unwrap() as u16;
    let data = B64.decode(stream["dataBase64"].as_str().unwrap())?;
    let chunk_sizes: Vec<usize> = stream["chunkSizes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as usize)
        .collect();
    let queries = stream["queries"].as_bool().unwrap_or(false);
    let resizes = stream["resizes"].as_array().cloned().unwrap_or_default();
    let continuation = stream["continuationBase64"].as_str().filter(|s| !s.is_empty());

    let mut screen = Screen::new(cols, rows);
    let replies = feed_with_resizes(&mut screen, &data, &chunk_sizes, &resizes, queries);

    let state = screen.gate_state();
    let plain_cursor = screen.plain(false);
    let plain_viewport = screen.plain(true);
    let checkpoint = screen.checkpoint();
    let replay_b64 = B64.encode(checkpoint.screen_ansi.as_bytes());

    let mut restored = Screen::new(cols, rows);
    restored.restore(checkpoint.cols, checkpoint.rows, checkpoint.screen_ansi.as_bytes());
    let self_roundtrip_state = restored.gate_state();

    let continuation_state = if let Some(cont_b64) = continuation {
        let cont = B64.decode(cont_b64)?;
        // Continuation is more output after the recorded stream on the same screen.
        let mut continued = Screen::new(cols, rows);
        let _ = feed_with_resizes(&mut continued, &data, &chunk_sizes, &resizes, false);
        continued.output(&cont);
        Some(continued.gate_state())
    } else {
        None
    };

    let replies_b64: Vec<String> = replies.iter().map(|r| B64.encode(&r.bytes)).collect();

    Ok(json!({
        "id": id,
        "state": state,
        "replayBase64": replay_b64,
        "repliesBase64": replies_b64,
        "plainCursor": plain_cursor,
        "plainViewport": plain_viewport,
        "selfRoundtripState": self_roundtrip_state,
        "continuationState": continuation_state,
    }))
}

fn feed_with_resizes(
    screen: &mut Screen,
    data: &[u8],
    chunks: &[usize],
    resizes: &[Value],
    collect_replies: bool,
) -> Vec<pacer_screen::Reply> {
    let mut replies = Vec::new();
    let mut at = 0usize;
    let mut chunk_i = 0usize;
    let mut resize_i = 0usize;
    while at < data.len() {
        while resize_i < resizes.len() {
            let r = &resizes[resize_i];
            let offset = r["at"].as_u64().unwrap() as usize;
            if offset > at {
                break;
            }
            screen.resize(r["cols"].as_u64().unwrap() as u16, r["rows"].as_u64().unwrap() as u16);
            resize_i += 1;
        }
        let mut n = chunks[chunk_i % chunks.len()].max(1).min(data.len() - at);
        if resize_i < resizes.len() {
            let next = resizes[resize_i]["at"].as_u64().unwrap() as usize;
            n = n.min(next.saturating_sub(at).max(1));
        }
        let chunk_replies = screen.output(&data[at..at + n]);
        if collect_replies {
            replies.extend(chunk_replies);
        }
        at += n;
        chunk_i += 1;
    }
    while resize_i < resizes.len() {
        let r = &resizes[resize_i];
        screen.resize(r["cols"].as_u64().unwrap() as u16, r["rows"].as_u64().unwrap() as u16);
        resize_i += 1;
    }
    replies
}
