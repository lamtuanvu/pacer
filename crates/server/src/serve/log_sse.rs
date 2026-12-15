//! The v3 task-log follow stream: the pages of `task.log` as SSE frames, then `event: done`.
#![allow(clippy::result_large_err)]
use super::native_error;
use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, StatusCode},
    response::Response,
};
use futures_util::stream;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use std::{collections::VecDeque, io, path::Path, time::Duration};

#[derive(Default, Clone, Copy)]
struct Offsets {
    stdout: u64,
    stderr: u64,
}
struct Chunk {
    /// The offsets moved: output may have been read even when it renders to no text.
    advanced: bool,
    stdout: String,
    stderr: String,
    done: bool,
}
fn log_frame(stdout: &str, stderr: &str) -> String {
    format!(
        "event: log\ndata: {{\"stdout\":{},\"stderr\":{}}}\n\n",
        serde_json::to_string(stdout).unwrap_or_default(),
        serde_json::to_string(stderr).unwrap_or_default()
    )
}

/// The next page of the task's log, read from the task store and the run directory. Byte offsets
/// advance as `task.log` advances them.
async fn read_chunk(home: &Path, id: &str, offsets: &mut Offsets) -> Result<Chunk, Response> {
    let (home, id, next) = (home.to_owned(), id.to_owned(), *offsets);
    let page = tokio::task::spawn_blocking(move || {
        let task = pacer_store::owner::read_task(&home, &id)
            .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?
            .ok_or_else(|| CoreError::new(Code::UnknownTask, format!("unknown task {id}")))?;
        pacer_task_ops::task_log::read_page(&task, next.stdout, next.stderr)
    })
    .await
    .map_err(|error| native_error(CoreError::new(Code::Internal, error.to_string())))?
    .map_err(native_error)?;
    let advanced = page.next_stdout > next.stdout || page.next_stderr > next.stderr;
    *offsets = Offsets {
        stdout: page.next_stdout,
        stderr: page.next_stderr,
    };
    Ok(Chunk {
        advanced,
        stdout: page.stdout,
        stderr: page.stderr,
        done: page.done,
    })
}

async fn drain(
    home: &Path,
    id: &str,
    offsets: &mut Offsets,
    frames: &mut VecDeque<String>,
    limit: usize,
) -> Result<bool, Response> {
    for _ in 0..limit {
        let chunk = read_chunk(home, id, offsets).await?;
        if !chunk.stdout.is_empty() || !chunk.stderr.is_empty() {
            frames.push_back(log_frame(&chunk.stdout, &chunk.stderr));
        }
        if !chunk.done {
            return Ok(false);
        }
        if !chunk.advanced {
            frames.push_back("event: done\ndata: {}\n\n".into());
            return Ok(true);
        }
    }
    Ok(false)
}

pub async fn follow(ctx: Ctx, id: String) -> Response {
    let home = ctx.pacer_home.clone();
    let mut offsets = Offsets::default();
    // Resolve errors before committing SSE headers.
    let first = match read_chunk(&home, &id, &mut offsets).await {
        Ok(chunk) => chunk,
        Err(response) => return response,
    };
    let mut frames = VecDeque::from([": connected\n\n".to_owned()]);
    if !first.stdout.is_empty() || !first.stderr.is_empty() {
        frames.push_back(log_frame(&first.stdout, &first.stderr));
    }
    let mut done = first.done && !first.advanced;
    if done {
        frames.push_back("event: done\ndata: {}\n\n".to_owned());
    } else if first.done {
        done = match drain(&home, &id, &mut offsets, &mut frames, 64).await {
            Ok(done) => done,
            Err(response) => return response,
        };
    }
    let source = stream::unfold(
        (home, id, offsets, frames, done, tokio::time::Instant::now()),
        |(home, id, mut offsets, mut frames, mut done, mut keepalive)| async move {
            loop {
                if let Some(frame) = frames.pop_front() {
                    return Some((
                        Ok::<Bytes, io::Error>(Bytes::from(frame)),
                        (home, id, offsets, frames, done, keepalive),
                    ));
                }
                if done {
                    return None;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
                match drain(&home, &id, &mut offsets, &mut frames, 16).await {
                    Ok(ended) => done = ended,
                    Err(response) => {
                        return Some((
                            Err(io::Error::other(format!(
                                "task log read failed: {}",
                                response.status()
                            ))),
                            (home, id, offsets, frames, true, keepalive),
                        ));
                    }
                }
                if !done && keepalive.elapsed() >= Duration::from_secs(15) {
                    frames.push_back(": keepalive\n\n".to_owned());
                    keepalive = tokio::time::Instant::now();
                }
            }
        },
    );
    let mut response = Response::new(Body::from_stream(source));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        "content-type",
        HeaderValue::from_static("text/event-stream"),
    );
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-cache"));
    response
}

#[cfg(test)]
#[path = "log_sse/tests.rs"]
mod tests;
