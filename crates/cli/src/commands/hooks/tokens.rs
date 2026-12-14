//! Historical log extractors from `src/tokens/extract.ts`. Logs are untrusted data.
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};
const MAX: u64 = 32 * 1024 * 1024;
fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn count(v: &Value) -> Result<Option<f64>, ()> {
    if v.is_null() {
        return Ok(None);
    }
    v.as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0 && *n <= 1_000_000_000.0 && n.fract() == 0.0)
        .map(Some)
        .ok_or(())
}
fn base(ctx: &Ctx, extractor: &str, source: &str) -> Value {
    json!({"input":null,"cacheRead":null,"cacheWrite":null,"output":null,"reasoning":null,"total":null,"turns":null,"selfReported":false,"extractor":extractor,"capturedAt":ctx.now,"coverage":"unknown","source":source})
}
fn unknown(mut record: Value, note: &str) -> Value {
    record["note"] = json!(note);
    record
}
fn regular(path: &Path) -> Option<std::fs::File> {
    if !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits())
        .open(path)
        .ok()?;
    f.metadata().ok()?.is_file().then_some(f)
}
fn read(path: &Path) -> Option<(String, bool)> {
    let mut f = regular(path)?;
    let size = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(size.saturating_sub(MAX))).ok()?;
    let mut bytes = Vec::new();
    f.take(MAX).read_to_end(&mut bytes).ok()?;
    Some((String::from_utf8_lossy(&bytes).into_owned(), size > MAX))
}
fn log(ctx: &Ctx, task: &Value, a: &Value, index: usize, agent: &str) -> Option<(String, bool)> {
    let root = super::status::resolve(&ctx.pacer_home);
    if agent == "claude-code" {
        return read(
            &root
                .join("runs")
                .join(s(&task["id"]))
                .join(index.to_string())
                .join("usage.jsonl"),
        );
    }
    let path = super::status::resolve(a["log"].as_str()?);
    if !path.starts_with(&root) || path == root {
        return None;
    }
    if path.exists() {
        return read(&path);
    }
    if task["archived"] == true {
        let archive = super::status::resolve(task["archivePath"].as_str()?);
        if !archive.starts_with(&root) || archive == root {
            return None;
        }
        let file = archive.join(format!("{}.gz", path.file_name()?.to_str()?));
        let f = regular(&file)?;
        if f.metadata().ok()?.len() > MAX {
            return None;
        }
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(f)
            .take(MAX + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX {
            return None;
        }
        return Some((String::from_utf8_lossy(&bytes).into_owned(), false));
    }
    None
}
fn usage(raw: &Value) -> Result<Option<[Option<f64>; 4]>, ()> {
    if !raw.is_object() {
        return Ok(None);
    }
    let keys = [
        "input_tokens",
        "output_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ];
    let mut out = [None; 4];
    for (i, k) in keys.iter().enumerate() {
        out[i] = count(&raw[k])?;
    }
    Ok(out.iter().any(Option::is_some).then_some(out))
}
fn parts(record: &mut Value, values: [Option<f64>; 4]) {
    for (k, v) in ["input", "output", "cacheRead", "cacheWrite"]
        .into_iter()
        .zip(values)
    {
        record[k] = v.map_or(Value::Null, |n| json!(n as u64));
    }
    record["total"] = values[0]
        .zip(values[1])
        .map_or(Value::Null, |(i, o)| json!((i + o) as u64));
}
fn claude(ctx: &Ctx, text: &str, truncated: bool, timed_out: bool) -> Value {
    let record = base(ctx, "claude-stream-json@1", "executor-json");
    let mut result = None;
    let mut messages = BTreeMap::<String, [Option<f64>; 4]>::new();
    let mut bad = false;
    let mut overlong = false;
    let mut events = 0;
    for line in text.lines().filter(|line| line.starts_with('{')) {
        if line.encode_utf16().count() > 1024 * 1024 {
            overlong = true;
            continue;
        }
        events += 1;
        if events > 200_000 {
            break;
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if event["type"] == "result" {
            match usage(&event["usage"]) {
                Err(()) => bad = true,
                Ok(Some(u)) => {
                    result = Some((u, count(&event["num_turns"]).ok().flatten()));
                    bad = false;
                }
                _ => {}
            }
        } else if event["type"] == "assistant" {
            match usage(&event["message"]["usage"]) {
                Err(()) => bad = true,
                Ok(Some(u)) => {
                    let id = s(&event["message"]["id"]);
                    if !id.is_empty()
                        && id.len() <= 128
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    {
                        messages
                            .entry(id.into())
                            .and_modify(|old| {
                                for i in 0..4 {
                                    old[i] = match (old[i], u[i]) {
                                        (Some(a), Some(b)) => Some(a.max(b)),
                                        (a, b) => a.or(b),
                                    };
                                }
                            })
                            .or_insert(u);
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = record.clone();
    let (values, turns, final_result) = if let Some((u, t)) = result {
        (u, t, true)
    } else if !messages.is_empty() {
        let mut values = [None; 4];
        for u in messages.values() {
            for i in 0..4 {
                if let Some(n) = u[i] {
                    values[i] = Some(values[i].unwrap_or(0.0) + n);
                }
            }
        }
        (values, Some(messages.len() as f64), false)
    } else {
        return unknown(
            record,
            if bad {
                "usage fields were negative, non-integer or out of range"
            } else if overlong {
                "usage events were over the line limit"
            } else {
                "no usable usage event (missing or out of range)"
            },
        );
    };
    if values[0]
        .zip(values[1])
        .is_some_and(|(i, o)| i + o > 1_000_000_000.0)
    {
        return unknown(record, "usage total is out of range");
    }
    parts(&mut out, values);
    out["turns"] = turns.map_or(Value::Null, |n| json!(n as u64));
    let complete = final_result && values[0].is_some() && values[1].is_some() && !truncated;
    out["coverage"] = json!(if complete { "measured" } else { "partial" });
    if !complete {
        out["note"] = json!(if !final_result {
            format!(
                "attempt {} before a final result event; sum of messages seen, a lower bound",
                if timed_out { "timed out" } else { "ended" }
            )
        } else if truncated {
            "log was larger than the read limit".into()
        } else {
            "usage lacked input or output tokens".into()
        });
    }
    out
}
fn codex(ctx: &Ctx, text: &str) -> Value {
    let record = base(ctx, "codex-text@1", "executor-text");
    let tail: String = text
        .chars()
        .rev()
        .take(16 * 1024)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let lines: Vec<_> = tail.split('\n').collect();
    let Some(exit) = lines
        .iter()
        .rposition(|l| *l == "--- exit" || l.starts_with("--- exit "))
    else {
        return unknown(record, "no final token total in the log");
    };
    let after = lines[exit + 1..].join("\n");
    let after = after.trim_start();
    if !after.is_empty() && !after.starts_with("--- routing\n") && after != "--- routing" {
        return unknown(record, "no final token total in the log");
    }
    let mut i = exit;
    while i > 0 && lines[i - 1].trim().is_empty() {
        i -= 1;
    }
    if i < 2
        || lines[i - 2] != "tokens used"
        || lines[i - 1].len() > 16
        || !lines[i - 1].starts_with(|c: char| c.is_ascii_digit())
        || !lines[i - 1]
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b',')
    {
        return unknown(record, "no final token total in the log");
    }
    let total = lines[i - 1].replace(',', "").parse::<u64>().ok();
    let Some(total) = total.filter(|t| *t <= 1_000_000_000) else {
        return unknown(record, "token total is out of range");
    };
    let mut out = record;
    out["coverage"] = json!("partial");
    out["selfReported"] = json!(true);
    out["total"] = json!(total);
    unknown(out, "total only; no input/output split")
}
pub(super) fn extract(ctx: &Ctx, task: &Value, a: &Value, index: usize) -> Value {
    let executor = s(&a["executor"]);
    let agent = executor.split(['#', '@']).next().unwrap_or(executor);
    let Some((text, truncated)) = log(ctx, task, a, index, agent) else {
        return unknown(
            base(ctx, "backfill@1", "executor-text"),
            if task["archived"] == true {
                "archived log is not readable"
            } else {
                "no readable usage record for this attempt"
            },
        );
    };
    if !["claude-code", "codex"].contains(&agent) {
        return unknown(
            base(ctx, "none@1", "executor-text"),
            &format!("no usage extractor for {agent}"),
        );
    }
    if text.trim().is_empty() {
        return unknown(
            base(
                ctx,
                if agent == "codex" {
                    "codex-text@1"
                } else {
                    "claude-stream-json@1"
                },
                if agent == "codex" {
                    "executor-text"
                } else {
                    "executor-json"
                },
            ),
            "attempt log is empty or unreadable",
        );
    }
    if agent == "claude-code" {
        claude(ctx, &text, truncated, a["timedOut"] == true)
    } else {
        codex(ctx, &text)
    }
}
