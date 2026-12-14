//! `/v3/assistant/turns/<turnId>/stream` (`src/assistant/stream.ts`): a live turn's ephemeral SSE stream, `data:`
//! frames of `{delta}`, `{status}`, `{item}`, `{snapshot}`, `{context}`, `{reset}` or `{done}`, held in memory only
//! so answer text never reaches the event outbox. Deltas are coalesced to at most ten frames a second; the stream
//! closes when the turn ends. A turn this process does not know answers one `done` error frame.
use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, StatusCode},
    response::Response,
};
use futures_util::stream;
use pacer_assistant_ops::assistant_ops::engine;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::mpsc;

const FLUSH_EVERY: Duration = Duration::from_millis(100);
const NOT_STREAMING: &str = "That answer is no longer streaming. Open the conversation to read it.";

fn frame(value: &Value) -> Bytes {
    Bytes::from(format!("data: {value}\n\n"))
}

/// Writes the turn's frames to `out` until the turn ends or the client goes away.
async fn pump(turn_id: String, out: mpsc::Sender<Bytes>) {
    let mut pending = String::new();
    // False once the client is gone.
    async fn send(out: &mpsc::Sender<Bytes>, value: &Value) -> bool {
        out.send(frame(value)).await.is_ok()
    }
    async fn flush(out: &mpsc::Sender<Bytes>, pending: &mut String) -> bool {
        if pending.is_empty() {
            return true;
        }
        let delta = std::mem::take(pending);
        send(out, &json!({ "delta": delta })).await
    }
    if !send(&out, &json!({"status": "connected"})).await {
        return;
    }
    let Some(subscription) = engine::subscribe(&turn_id) else {
        let _ = send(
            &out,
            &json!({"done": {"state": "error", "error": NOT_STREAMING}}),
        )
        .await;
        return;
    };
    // One frame as the client sees it; true when the stream is over.
    async fn on_frame(out: &mpsc::Sender<Bytes>, frame: Value, pending: &mut String) -> bool {
        if let Some(delta) = frame.get("delta").and_then(Value::as_str) {
            pending.push_str(delta);
            return false;
        }
        let done = frame.get("done").is_some();
        if !flush(out, pending).await || !send(out, &frame).await {
            return true;
        }
        done
    }
    for replayed in subscription.replay {
        if on_frame(&out, replayed, &mut pending).await {
            return;
        }
    }
    let Some(mut rest) = subscription.rest else {
        let _ = flush(&out, &mut pending).await;
        return;
    };
    let mut tick = tokio::time::interval(FLUSH_EVERY);
    loop {
        tokio::select! {
            next = rest.recv() => match next {
                Some(next) => {
                    if on_frame(&out, next, &mut pending).await {
                        return;
                    }
                }
                None => {
                    let _ = flush(&out, &mut pending).await;
                    return;
                }
            },
            _ = tick.tick() => {
                if !flush(&out, &mut pending).await {
                    return;
                }
            }
        }
    }
}

pub(super) fn response(turn_id: &str) -> Response {
    let (tx, rx) = mpsc::channel::<Bytes>(64);
    tokio::spawn(pump(turn_id.to_owned(), tx));
    let source = stream::unfold(rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|bytes| (Ok::<Bytes, std::io::Error>(bytes), rx))
    });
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
