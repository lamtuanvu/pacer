//! Read-only task observation, ported from `commands/watch.ts`.
use crate::{
    error::CliError,
    invocation::Invocation,
    output::strip_controls,
    table::{Arg, Flag, Kind},
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
pub const ARGS: &[Arg] = &[Arg::required("task", "task id")];
pub const FLAGS: &[Flag] = &[
    Flag::boolean("json", "print events as JSON lines"),
    Flag {
        kind: Kind::Int { min: 1, max: 3000 },
        ..Flag::valued("timeout", "<seconds>", "observation timeout")
    },
];

pub(super) fn terminal_json(value: &Value, pretty: bool) -> String {
    let text = if pretty {
        serde_json::to_string_pretty(value).unwrap_or_default()
    } else {
        value.to_string()
    };
    text.chars()
        .map(|c| {
            if ('\u{7f}'..='\u{9f}').contains(&c) {
                format!("\\u{:04x}", c as u32)
            } else {
                c.to_string()
            }
        })
        .collect()
}
fn emit(inv: &mut Invocation<'_>, kind: &str, mut fields: Value, text: &str, id: &str) {
    if inv.args.has("json") {
        fields["type"] = json!(kind);
        fields["task_id"] = json!(id);
        inv.io.line(&terminal_json(&fields, false));
    } else {
        inv.io.out.extend_from_slice(text.as_bytes());
    }
    inv.io.flush();
}
// Observation futures own their request cancellation: dropping one shuts down its
// HTTP socket. Keep blocking filesystem/client work away from the signal/deadline loop.
async fn call(
    inv: &mut Invocation<'_>,
    op: &'static str,
    params: Value,
    deadline: Instant,
) -> Result<Value, CliError> {
    let client = inv.client_for(op)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    client.call_cancellable(op, params, remaining).await
}

enum Observation {
    Result(Result<Option<(Value, String)>, CliError>),
    Timeout,
    Interrupted,
}

pub fn watch(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let id = inv.args.pos(0).unwrap_or("").to_owned();
    let timeout = inv
        .args
        .flag("timeout")
        .unwrap_or("600")
        .parse::<u64>()
        .unwrap_or(600);
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| CliError::invalid(e.to_string()))?;
    let mut interrupt = {
        let _enter = runtime.enter();
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
            .map_err(|e| CliError::invalid(e.to_string()))?
    };
    let result = runtime.block_on(async {
    let mut state = String::new();
    let mut source: Option<Value> = None;
    let mut offsets = json!({"stdout":0,"stderr":0});
    loop {
        if Instant::now() >= deadline {
            emit(
                inv,
                "timeout",
                json!({}),
                &format!("\n{id}: watch timed out; task continues independently.\n"),
                &id,
            );
            return Ok(2);
        }
        let observed = tokio::select! {
            biased;
            _ = interrupt.recv() => Observation::Interrupted,
            _ = tokio::time::sleep_until(deadline.into()) => Observation::Timeout,
            result = async {
            let task = call(inv, "task.get", json!({"id":id}), deadline).await?;
            let next_state = task["state"].as_str().unwrap_or("");
            if next_state != state {
                state = next_state.into();
                emit(
                    inv,
                    "state",
                    json!({"state":state}),
                    &format!("\n{id} {state}\n"),
                    &id,
                );
            }
            loop {
                let page = call(inv,
                    "task.log",
                    json!({"id":id,"stdout":offsets["stdout"],"stderr":offsets["stderr"]}), deadline
                ).await?;
                if let Some(next_source) = page.get("source")
                    && source.as_ref() != Some(next_source)
                {
                    let changed = source.is_some();
                    source = Some(next_source.clone());
                    if changed {
                        offsets = json!({"stdout":0,"stderr":0});
                        continue;
                    }
                }
                let advanced = ["stdout", "stderr"].iter().any(|stream| {
                    page["next"][stream].as_u64().unwrap_or(0)
                        > offsets[stream].as_u64().unwrap_or(0)
                });
                for stream in ["stdout", "stderr"] {
                    if let Some(text) = page[stream].as_str().filter(|s| !s.is_empty()) {
                        let mut fields = json!({"stream":stream,"offset":offsets[stream],"next":page["next"][stream],"text":text});
                        if let Some(source) = &source {
                            fields["source"] = source.clone();
                        }
                        emit(inv, "output", fields, text, &id);
                    }
                }
                offsets = page["next"].clone();
                if !advanced || Instant::now() >= deadline {
                    break;
                }
            }
            if ["queued", "running"].contains(&state.as_str()) {
                return Ok(None);
            }
            let reviewable = ["done", "partial"].contains(&state.as_str())
                && task["review"].is_null()
                && task["resolved"].is_null();
            let next = if state == "needs_input" {
                format!("pacer answer {id} \"<answer>\"")
            } else if reviewable {
                format!("pacer review {id} --accept --json")
            } else {
                format!("pacer tasks {id} --json")
            };
            let summary = task["summary"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| format!(": {}", strip_controls(s)))
                .unwrap_or_default();
            let question = task["question"]["text"]
                .as_str()
                .map(|s| format!("{}\n", strip_controls(s)))
                .unwrap_or_default();
            let text = format!(
                "\n{id} {state}{summary}\n{question}Next: {}{next}{}\n",
                if reviewable {
                    "Review the diff and run acceptance, then "
                } else {
                    ""
                },
                if reviewable { " (or use --reject)" } else { "" }
            );
            let mut fields = json!({"state":state,"question":task["question"],"next":next});
            if let Some(summary) = task.get("summary") {
                fields["summary"] = summary.clone();
            }
            Ok(Some((fields, text)))
        } => Observation::Result(result),
        };
        match observed {
            Observation::Timeout => continue,
            Observation::Interrupted => {
                emit(inv, "interrupted", json!({}), &format!("\n{id}: stopped watching; task continues independently.\n"), &id);
                return Ok(130);
            }
            Observation::Result(Ok(Some((fields, text)))) => {
                // Cancellation wins even when the last log page settled the task.
                let cancelled = tokio::select! {
                    biased;
                    _ = interrupt.recv() => Some(130),
                    _ = tokio::time::sleep_until(deadline.into()) => Some(2),
                    _ = tokio::task::yield_now() => None,
                };
                if let Some(code) = cancelled {
                    let kind = if code == 2 { "timeout" } else { "interrupted" };
                    emit(inv, kind, json!({}), &format!("\n{id}: {kind}; task continues independently.\n"), &id);
                    return Ok(code);
                }
                emit(inv, "settled", fields, &text, &id);
                return Ok(0);
            }
            Observation::Result(Err(error)) => {
                if inv.args.has("json") {
                    emit(inv, "error", json!({"message":error.message}), "", &id);
                }
                return Err(error);
            }
            _ => {}
        }
        let stopped = tokio::select! {_ = interrupt.recv() => true, _ = tokio::time::sleep(Duration::from_millis(500).min(deadline.saturating_duration_since(Instant::now())) ) => false};
        if stopped {
            emit(
                inv,
                "interrupted",
                json!({}),
                &format!("\n{id}: stopped watching; task continues independently.\n"),
                &id,
            );
            return Ok(130);
        }
    }
    });
    runtime.shutdown_background();
    result
}
