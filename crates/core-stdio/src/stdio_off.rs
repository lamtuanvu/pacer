//! Core-off stdio: the channel the door would write to the TypeScript core is
//! an in-process sink that answers instead. A forwarded request line gets the
//! typed `unavailable` error naming its slice; a bridge request (`_internal.*`)
//! gets an error reply on the sync channel, so its native caller fails fast
//! instead of waiting for a core that does not exist.
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::{Mutex, mpsc},
    task::JoinHandle,
};

const MAX_REMEMBERED: usize = 1024;

static METHODS: std::sync::Mutex<Option<HashMap<String, String>>> = std::sync::Mutex::new(None);

fn key(id: &Value) -> String {
    id.to_string()
}

/// Core-off: remembers which method a request id asked for, so a native answer that fails
/// because a bridge found no core can still name the slice.
pub(crate) fn remember(id: &Value, method: &str) {
    if !pacer_foundation::core_off::is_off() {
        return;
    }
    let mut methods = METHODS.lock().unwrap_or_else(|e| e.into_inner());
    let methods = methods.get_or_insert_with(HashMap::new);
    // Entries leave when their answer is enriched; requests answered natively never do, so the
    // map is bounded: past the cap the oldest knowledge is dropped wholesale.
    if methods.len() >= MAX_REMEMBERED {
        methods.clear();
    }
    methods.insert(key(id), method.to_owned());
}

/// Core-off: an `unavailable` answer with no data gets `data.slice` of the op it answers,
/// as the HTTP door does; every other answer passes unchanged.
pub(crate) fn enrich(id: &Value, error: CoreError) -> CoreError {
    if !pacer_foundation::core_off::is_off() {
        return error;
    }
    let method = METHODS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|methods| methods.remove(&key(id)));
    match method {
        Some(method)
            if error.code == Code::Unavailable
                && error.data.as_ref().is_none_or(|d| !d.contains_key("slice")) =>
        {
            // The sink already noted the bridge request this answer stands for.
            let mut enriched = error;
            if let Some(slice) = pacer_server_ops::native::op_slice::slice_of(&method) {
                // Beside whatever data the handler gave; never in place of it.
                let mut data = enriched.data.take().unwrap_or_default();
                data.insert("slice".into(), Value::String(slice.into()));
                enriched = enriched.data(data);
            }
            enriched
        }
        _ => error,
    }
}

/// The write half the stdio door sees in place of the core child's stdin.
pub(crate) struct OffCore {
    pending: Vec<u8>,
    lines: mpsc::UnboundedSender<Vec<u8>>,
}

impl OffCore {
    pub fn new(lines: mpsc::UnboundedSender<Vec<u8>>) -> Self {
        Self {
            pending: Vec::new(),
            lines,
        }
    }
}

impl AsyncWrite for OffCore {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.pending.extend_from_slice(buf);
        while let Some(end) = self.pending.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            // A closed receiver means the connection is ending; the line has nowhere to go.
            let _ = self.lines.send(line);
        }
        Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// How a line written toward the (absent) core is answered.
enum Reply {
    /// A client request: the answer goes to stdout.
    Client(Value),
    /// A bridge request: the answer goes to the door's sync channel.
    Bridge(Value),
    /// A notification or a plugin-link frame: nothing is waiting for it.
    None,
}

fn reply_for(line: &[u8], sync_id: &str) -> Reply {
    let Ok(request) = serde_json::from_slice::<Value>(line) else {
        return Reply::None;
    };
    let (Some(id), Some(method)) = (
        request.get("id"),
        request.get("method").and_then(Value::as_str),
    ) else {
        return Reply::None;
    };
    pacer_foundation::core_off::note_skipped(method);
    if method.starts_with("_internal.") {
        let bridge = id
            .as_str()
            .and_then(|id| id.strip_prefix(sync_id))
            .and_then(|rest| rest.strip_prefix(':'));
        // Plugin-link frames carry a `p` id; they have their own timeout.
        return match bridge {
            Some(rest) if !rest.starts_with('p') => Reply::Bridge(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": pacer_server_ops::native::op_slice::unavailable_rpc(method),
            })),
            _ => Reply::None,
        };
    }
    Reply::Client(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": pacer_server_ops::native::op_slice::unavailable_rpc(method),
    }))
}

/// Answers every line the door writes toward the core until the sink is dropped.
pub(crate) fn spawn_replies(
    mut lines: mpsc::UnboundedReceiver<Vec<u8>>,
    out: Arc<Mutex<tokio::io::Stdout>>,
    sync_id: String,
    sync: mpsc::UnboundedSender<Value>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(line) = lines.recv().await {
            match reply_for(&line, &sync_id) {
                Reply::None => {}
                Reply::Bridge(value) => {
                    let _ = sync.send(value);
                }
                Reply::Client(value) => {
                    let Ok(mut bytes) = serde_json::to_vec(&value) else {
                        continue;
                    };
                    bytes.push(b'\n');
                    let mut out = out.lock().await;
                    if out.write_all(&bytes).await.is_err() || out.flush().await.is_err() {
                        return;
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forwarded_request_gets_the_slice() {
        let line = br#"{"jsonrpc":"2.0","id":7,"method":"host.list","params":{}}"#;
        let Reply::Client(value) = reply_for(line, "abc") else {
            panic!("expected a client reply");
        };
        assert_eq!(value["id"], 7);
        assert_eq!(value["error"]["data"]["slice"], "S5");
        assert_eq!(value["error"]["data"]["code"], "unavailable");
    }

    #[test]
    fn bridge_requests_reply_on_the_sync_channel_and_plugin_frames_are_dropped() {
        let bridge =
            br#"{"jsonrpc":"2.0","id":"abc:0123","method":"_internal.account-list.parts"}"#;
        assert!(matches!(reply_for(bridge, "abc"), Reply::Bridge(_)));
        let plugin = br#"{"jsonrpc":"2.0","id":"abc:p0123","method":"_internal.plugins"}"#;
        assert!(matches!(reply_for(plugin, "abc"), Reply::None));
        let notification = br#"{"jsonrpc":"2.0","method":"hello","params":{}}"#;
        assert!(matches!(reply_for(notification, "abc"), Reply::None));
    }
}
