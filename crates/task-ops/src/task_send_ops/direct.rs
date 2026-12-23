//! Direct input is a client of the existing session host, never a second PTY owner.
use super::*;
use pacer_sessions::{dirs::session_socket, framing, run::read_run, version};
use std::{path::Path, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

pub fn direct_input_available(t: &Value) -> bool {
    if t["state"] != "running"
        || pacer_js_json::js_semantics::truthy(&t["run"]["host"])
        || pacer_js_json::js_semantics::truthy(&t["run"]["takeover"])
    {
        return false;
    }
    let Some(dir) = t["run"]["dir"].as_str() else {
        return false;
    };
    let state = read_run(Path::new(dir));
    state.alive && state.exit.is_none() && state.interactive == Some(true)
}
fn unavailable(e: impl ToString) -> CoreError {
    CoreError::new(Code::Unavailable, e.to_string())
}
/// `clean`: the label without control characters.
fn clean(label: &str) -> String {
    label
        .chars()
        .filter(|c| !matches!(*c, '\u{0}'..='\u{1f}' | '\u{7f}'))
        .collect()
}
/// `viewerName`: the label without its `app:` or `cli:` prefix.
fn viewer_name(label: &str) -> String {
    let name = label
        .strip_prefix("app:")
        .or_else(|| label.strip_prefix("cli:"))
        .unwrap_or(label);
    if name.is_empty() {
        "another viewer"
    } else {
        name
    }
    .to_owned()
}
/// A delivery refused before anything was typed (`typeIntoSession`'s `pending`).
fn not_delivered(reason: &str) -> CoreError {
    conflict(format!(
        "Not delivered: {}. Nothing was typed; try again",
        clean(reason)
    ))
}
/// A failure while talking to the session (`sendDirectInput`'s catch).
fn input_failed(error: CoreError) -> CoreError {
    if error.code == Code::Unavailable && error.message != NO_RUN {
        unavailable(format!("Interactive input failed: {}", error.message))
    } else {
        error
    }
}
const NO_RUN: &str = "No interactive run";
fn conflict(e: impl ToString) -> CoreError {
    CoreError::new(Code::Conflict, e.to_string())
}
async fn send(s: &mut UnixStream, kind: u8, data: &[u8]) -> Result<(), CoreError> {
    s.write_all(&framing::wire(kind, data).map_err(unavailable)?)
        .await
        .map_err(unavailable)
}
async fn next(s: &mut UnixStream, wait: u64) -> Result<(u8, Value), CoreError> {
    tokio::time::timeout(Duration::from_millis(wait), async {
        loop {
            let kind = s.read_u8().await.map_err(unavailable)?;
            let n = s.read_u32().await.map_err(unavailable)? as usize;
            if n > framing::MAX_FRAME {
                return Err(unavailable("session frame too large"));
            }
            let mut data = vec![0; n];
            s.read_exact(&mut data).await.map_err(unavailable)?;
            if [5, 14, 15].contains(&kind) {
                return Ok((kind, serde_json::from_slice(&data).map_err(unavailable)?));
            }
        }
    })
    .await
    .map_err(|_| unavailable("the session did not answer in time"))?
}
fn ready(ctx: &Ctx, id: &str, dir: &str) -> bool {
    TaskStore::open(&ctx.pacer_home)
        .ok()
        .and_then(|mut s| s.read(id).ok().flatten())
        .is_some_and(|t| t["run"]["dir"] == dir && direct_input_available(&t))
}
async fn type_input(ctx: &Ctx, task: &Value, text: &str) -> Result<(), CoreError> {
    let dir = task["run"]["dir"]
        .as_str()
        .ok_or_else(|| unavailable(NO_RUN))?;
    let mut socket = UnixStream::connect(session_socket(Path::new(dir)))
        .await
        .map_err(unavailable)?;
    send(
        &mut socket,
        1,
        br#"{"v":1,"client":"cli","label":"pacer","versions":[1,2]}"#,
    )
    .await?;
    let (_, hello) = next(&mut socket, 3000).await?;
    let minor = version::negotiate(
        Some(version::SESSION_PROTOCOL),
        version::parse_versions(&hello["versions"]).unwrap_or([1, 1]),
    )
    .unwrap_or(1);
    if minor >= 2 {
        send(&mut socket, 13, b"{}").await?;
        loop {
            let (kind, v) = next(&mut socket, 13000).await?;
            if kind == 14 {
                break;
            }
            if kind == 15 && v["ok"] != true {
                return Err(not_delivered(
                    v["reason"]
                        .as_str()
                        .unwrap_or("the session refused the delivery"),
                ));
            }
        }
    } else {
        send(&mut socket, 8, b"{}").await?;
        loop {
            let (_, v) = next(&mut socket, 3000).await?;
            if v["you"] == true {
                break;
            }
            if v["reason"] == "refused" || v["controller"].is_string() {
                return Err(conflict(format!(
                    "The terminal is controlled from {}; nothing was typed",
                    clean(&viewer_name(
                        v["controller"].as_str().unwrap_or("another viewer")
                    ))
                )));
            }
        }
    }
    if !ready(ctx, task["id"].as_str().unwrap_or_default(), dir) {
        send(
            &mut socket,
            if minor >= 2 { 13 } else { 9 },
            if minor >= 2 {
                br#"{"cancel":true}"#
            } else {
                b"{}"
            },
        )
        .await?;
        return Err(conflict(
            "The task's run or question changed before delivery; nothing was typed",
        ));
    }
    let clean: String = text
        .chars()
        .filter(|c| !matches!(*c,'\u{0}'..='\u{8}'|'\u{b}'..='\u{1f}'|'\u{7f}'..='\u{9f}'))
        .collect();
    send(
        &mut socket,
        10,
        format!("\x1b[200~{clean}\x1b[201~").as_bytes(),
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    send(&mut socket, 10, b"\r").await?;
    send(
        &mut socket,
        if minor >= 2 { 13 } else { 9 },
        if minor >= 2 {
            br#"{"done":true}"#
        } else {
            b"{}"
        },
    )
    .await?;
    loop {
        let (kind, v) = next(&mut socket, 3000).await?;
        if minor >= 2 && kind == 15 {
            if v["ok"] == true {
                break;
            }
            // Only an unused window guarantees that the host dropped all input.
            // Other failures after typing are uncertain, as in typeIntoSession.
            return Err(if v["cause"] == "expired-unused" {
                not_delivered(
                    v["reason"]
                        .as_str()
                        .unwrap_or("the delivery window expired"),
                )
            } else {
                unavailable(format!(
                    "the delivery window ended before the input was submitted: {}",
                    v["reason"].as_str().unwrap_or("undefined")
                ))
            });
        }
        if minor < 2 && kind == 5 && v["you"] != true {
            break;
        }
    }
    pacer_sessions::reports::clear_held_report(Path::new(dir));
    Ok(())
}
pub struct NativeBridge {
    pub ctx: Ctx,
}
impl Bridge for NativeBridge {
    fn call(&mut self, request: Value) -> OpFuture<'_> {
        Box::pin(async move {
            let ctx = &self.ctx;
            let id = request["id"]
                .as_str()
                .ok_or_else(|| invalid("missing task id"))?;
            let p = SendParams {
                id: id.into(),
                text: request["text"].as_str().unwrap_or_default().into(),
                force: request["force"] == true,
                expect_rev: request["expectRev"].as_f64(),
            };
            let by = request["by"]
                .as_str()
                .map(JsTrim::js_trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| caller_identity(ctx, None, None));
            let by = by.as_str();
            let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
            let claim = store.with_task_lock(id, |locked| -> Result<_, Refusal> {
                let t = locked.read()?;
                check_record(&t, &p)?;
                if !t["live"].is_null() {
                    // A backend-owned worker: only the TypeScript backends deliver to it.
                    return Err(Refusal::Core(unavailable(format!(
                        "the {} backend cannot deliver live input",
                        t["live"]["backend"].as_str().unwrap_or_default()
                    ))));
                }
                if !direct_input_available(&t) {
                    return Err(Refusal::Core(
                        unavailable("this task has no live terminal to send into").hint(
                            "only an interactive lane (delegate --interactive) on a backend that keeps its worker live accepts messages",
                        ),
                    ));
                }
                let previous = t["driving"].clone();
                let contended = previous.is_object()
                    && previous["by"] != by
                    && ctx.now - previous["at"].as_f64().unwrap_or(0.0) < 60.0;
                if contended && !p.force {
                    return Err(Refusal::Core(conflict(format!(
                        "{} sent a message {}s ago; use --force to send anyway",
                        previous["by"].as_str().unwrap_or_default(),
                        (ctx.now - previous["at"].as_f64().unwrap_or(0.0) + 0.5).floor()
                    ))));
                }
                let claimed = locked.update(t["rev"].as_i64().unwrap_or(0), ctx.now, |t| {
                    t["driving"] = json!({"by":by,"at":ctx.now})
                })?;
                Ok((claimed, previous, contended))
            });
            let (task, previous, contended) = match claim {
                Ok(c) => c,
                Err(Refusal::Core(e)) => return Err(e),
                Err(Refusal::StaleRev(t)) => return Err(stale_rev(ctx, &mut store, &t)),
                Err(Refusal::Store(e)) => return Err(internal(e)),
            };
            // Run to completion even if the requesting future is cancelled: rollback cannot be skipped.
            let ctx = ctx.clone();
            let by = by.to_owned();
            let id = id.to_owned();
            let delivery = async move {
                let result = type_input(&ctx, &task, &p.text).await.map_err(input_failed);
                let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
                if let Err(e) = result {
                    store
                        .with_task_lock(&id, |locked| -> Result<(), StoreError> {
                            let t = locked.read()?;
                            if t["driving"]["by"] == by && t["driving"]["at"] == ctx.now {
                                locked.update(t["rev"].as_i64().unwrap_or(0), ctx.now, |t| {
                                    if previous.is_null() {
                                        t.as_object_mut().map(|m| m.remove("driving"));
                                    } else {
                                        t["driving"] = previous;
                                    }
                                })?;
                            }
                            Ok(())
                        })
                        .map_err(internal)?;
                    return Err(e);
                }
                let updated = store.read(&id).map_err(internal)?.unwrap_or(task);
                let prefix = if contended {
                    format!(
                        " (took over from {})",
                        previous["by"].as_str().unwrap_or_default()
                    )
                } else {
                    String::new()
                };
                let mut units = 0;
                let preview: String = p
                    .text
                    .chars()
                    .take_while(|c| {
                        units += c.len_utf16();
                        units <= 200
                    })
                    .collect();
                let repo = updated["repo"]["key"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        pacer_repos::repo_key_for(
                            &ctx.pacer_home,
                            updated["brief"]["repo"].as_str().unwrap_or_default(),
                        )
                    });
                let mut entry = json!({"kind":"message","level":"info","taskId":id,"repo":repo,"text":format!("Sent{prefix}: {}",preview)});
                if let Some(executor) = updated["result"]["executor"]
                    .as_str()
                    .or(updated["executor"].as_str())
                    .or_else(|| {
                        updated["attempts"]
                            .as_array()
                            .and_then(|a| a.last())
                            .and_then(|a| a["executor"].as_str())
                    })
                    .or(updated["requestedExecutor"].as_str())
                {
                    entry["executor"] = executor.into();
                }
                let _ = pacer_store::append_activity(&ctx, entry);
                Ok(updated)
            };
            pacer_foundation::blocking::spawn(delivery)
                .await
                .map_err(internal)?
        })
    }
}

#[cfg(test)]
mod tests;
