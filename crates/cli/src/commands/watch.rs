//! Native `pacer watch` (`src/commands/watch.ts:12-113`).

use super::{Env, connect};
use crate::{client::ConnectOpts, output::CmdResult};
use serde_json::{Value, json};
use std::{
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub const WATCH_USAGE: &str = "watch <task-id> [--timeout <seconds>] [--json]   stream output until settled (default 600, max 3000)";

/// Stream task state and output until settled. `stop` is the SIGINT flag.
pub fn watch(
    args: &[String],
    env: &Env,
    out: &mut dyn Write,
    poll: Duration,
    stop: &AtomicBool,
) -> CmdResult {
    let mut id: Option<String> = None;
    let mut json_mode = false;
    let mut timeout = 600u64;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_mode = true,
            "--timeout" => {
                i += 1;
                timeout = args.get(i).and_then(|raw| raw.parse().ok()).unwrap_or(0);
            }
            arg if arg.starts_with('-') || id.is_some() => {
                return CmdResult::fail(2, format!("usage: pacer {WATCH_USAGE}"))
            }
            arg => id = Some(arg.to_owned()),
        }
        i += 1;
    }
    if id.is_none() || timeout < 1 || timeout > 3000 {
        return CmdResult::fail(
            2,
            format!("usage: pacer {WATCH_USAGE}; timeout must be 1–3000 seconds"),
        );
    }
    let task_id = id.unwrap_or_default();
    let client = match connect(env, ConnectOpts::default()) {
        Ok(client) => client,
        Err(error) => return CmdResult::fail(2, super::explain(&error)),
    };
    let emit = |out: &mut dyn Write, event: &str, fields: Value, text: String| {
        let rendered = if json_mode {
            let mut value = json!({"type": event, "task_id": task_id});
            if let (Some(object), Some(fields)) = (value.as_object_mut(), fields.as_object()) {
                for (key, field) in fields {
                    object.insert(key.clone(), field.clone());
                }
            }
            format!("{value}\n")
        } else {
            format!("{text}\n")
        };
        let _ = out.write_all(rendered.as_bytes());
        let _ = out.flush();
    };
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let stop = Arc::new(stop);
    let mut state = String::new();
    let mut offsets = json!({"stdout": 0, "stderr": 0});
    while !stop.load(Ordering::SeqCst) && Instant::now() < deadline {
        let task: Value = match client.call("task.get", json!({"id": task_id})) {
            Ok(value) => value,
            Err(error) => return CmdResult::fail(2, super::explain(&error)),
        };
        let current = task.get("state").and_then(Value::as_str).unwrap_or_default().to_owned();
        if current != state {
            state = current.clone();
            emit(out, "state", json!({"state": state}), format!("\n{task_id} {state}\n"));
        }
        let mut advanced = true;
        while advanced && !stop.load(Ordering::SeqCst) {
            let mut params = json!({"id": task_id});
            if let (Some(object), Some(offsets)) = (params.as_object_mut(), offsets.as_object()) {
                for (key, value) in offsets {
                    object.insert(key.clone(), value.clone());
                }
            }
            let page: Value = match client.call("task.log", params) {
                Ok(value) => value,
                Err(error) => return CmdResult::fail(2, super::explain(&error)),
            };
            let next = page.get("next").cloned().unwrap_or(json!({}));
            for stream in ["stdout", "stderr"] {
                let text = page.get(stream).and_then(Value::as_str).unwrap_or_default();
                if !text.is_empty() {
                    emit(out, "output", json!({"stream": stream, "text": text}), text.to_owned());
                }
            }
            advanced = next.get("stdout") != offsets.get("stdout")
                || next.get("stderr") != offsets.get("stderr");
            offsets = next;
        }
        if !matches!(state.as_str(), "queued" | "running") {
            let summary = task.get("summary").and_then(Value::as_str).unwrap_or_default();
            emit(
                out,
                "settled",
                json!({"state": state, "summary": summary}),
                format!("\n{task_id} {state}{}\nNext: pacer tasks {task_id} --json\n",
                    if summary.is_empty() { String::new() } else { format!(": {summary}") }),
            );
            return CmdResult::ok("");
        }
        std::thread::sleep(poll);
    }
    if Instant::now() >= deadline {
        emit(
            out,
            "timeout",
            json!({}),
            format!("\n{task_id}: watch timed out; task continues independently.\n"),
        );
        return CmdResult::fail(2, "");
    }
    emit(
        out,
        "interrupted",
        json!({}),
        format!("\n{task_id}: stopped watching; task continues independently.\n"),
    );
    CmdResult {
        code: 130,
        ..CmdResult::default()
    }
}
