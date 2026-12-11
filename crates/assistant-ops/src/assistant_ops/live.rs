//! The live turns of this process (`live` in `service.ts`): each turn's ephemeral stream frames (`{delta}`,
//! `{status}`, `{item}`, `{snapshot}`, `{context}`, `{reset}`, `{done}`), its journal items, and its listeners.
//! Nothing here is persisted or published; the journal is stored once, with the turn's final state.
//!
//! Text reaches a frame only after the turn's redactor exists, and answer deltas pass one stream redactor, so a
//! secret cut across two deltas is still found.
use super::redact::{Redactor, StreamRedactor};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio_util::sync::CancellationToken;

/// How long a finished turn's frames stay to be replayed.
const KEEP_AFTER_DONE: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Inner {
    frames: Vec<Value>,
    items: Vec<Value>,
    listeners: Vec<UnboundedSender<Value>>,
    closed: bool,
    /// The backend streamed answer text itself, so the final answer is not replayed as one more delta.
    streamed: bool,
    redactor: Option<Redactor>,
    stream: Option<StreamRedactor>,
    tool_count: u32,
}

/// One live turn.
pub struct Live {
    pub turn_id: String,
    pub cancel: CancellationToken,
    cancelled: AtomicBool,
    inner: Mutex<Inner>,
}

static LIVE: LazyLock<Mutex<HashMap<String, Arc<Live>>>> = LazyLock::new(Mutex::default);

fn turns() -> MutexGuard<'static, HashMap<String, Arc<Live>>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Register a new live turn.
pub fn start(turn_id: &str) -> Arc<Live> {
    let live = Arc::new(Live {
        turn_id: turn_id.to_owned(),
        cancel: CancellationToken::new(),
        cancelled: AtomicBool::new(false),
        inner: Mutex::default(),
    });
    turns().insert(turn_id.to_owned(), Arc::clone(&live));
    live
}

/// The live (or just finished) turn `turn_id`.
pub fn get(turn_id: &str) -> Option<Arc<Live>> {
    turns().get(turn_id).cloned()
}

/// Every turn still running, for shutdown.
pub fn running() -> Vec<Arc<Live>> {
    turns().values().filter(|l| !l.closed()).cloned().collect()
}

/// What a subscriber gets: the frames so far (a snapshot of the items first), and the rest while the turn runs.
pub struct Subscription {
    pub replay: Vec<Value>,
    pub rest: Option<UnboundedReceiver<Value>>,
}

impl Live {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn closed(&self) -> bool {
        self.lock().closed
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Mark the turn cancelled and stop its backend call.
    pub fn stop(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.cancel.cancel();
    }

    pub fn set_redactor(&self, redactor: Redactor) {
        self.lock().redactor = Some(redactor);
    }

    /// Redact `secret` from everything the turn streams from now on.
    pub fn add_secret(&self, secret: &str) {
        let mut inner = self.lock();
        if let Some(redactor) = inner.redactor.as_ref().map(|r| r.with_secret(secret)) {
            // Text already held back by the stream redactor is redacted again by the new one.
            if let Some(stream) = inner.stream.as_mut() {
                let held = stream.flush();
                let mut fresh = StreamRedactor::new(redactor.clone());
                let clean = fresh.push(&held);
                inner.stream = Some(fresh);
                if !clean.is_empty() {
                    self.emit_locked(&mut inner, json!({ "delta": clean }));
                }
            }
            inner.redactor = Some(redactor);
        }
    }

    pub fn streamed(&self) -> bool {
        self.lock().streamed
    }

    /// The next tool item's number.
    pub fn next_tool(&self) -> u32 {
        let mut inner = self.lock();
        inner.tool_count += 1;
        inner.tool_count
    }

    fn emit_locked(&self, inner: &mut Inner, frame: Value) {
        if inner.closed {
            return;
        }
        let done = frame.get("done").is_some();
        // Item frames are not buffered: a snapshot holds their current state.
        if frame.get("item").is_none() {
            inner.frames.push(frame.clone());
        }
        inner.listeners.retain(|l| l.send(frame.clone()).is_ok());
        if done {
            inner.closed = true;
            inner.listeners.clear();
            let id = self.turn_id.clone();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    tokio::time::sleep(KEEP_AFTER_DONE).await;
                    let mut live = turns();
                    if live.get(&id).is_some_and(|l| l.closed()) {
                        live.remove(&id);
                    }
                });
            }
        }
    }

    pub fn emit(&self, frame: Value) {
        let mut inner = self.lock();
        self.emit_locked(&mut inner, frame);
    }

    /// Create or replace an item: `seq` is fixed at first upsert, `rev` rises by one each time.
    pub fn upsert(&self, mut draft: Map<String, Value>) {
        let mut inner = self.lock();
        if inner.closed {
            return;
        }
        let id = draft.get("id").cloned().unwrap_or(Value::Null);
        let at = inner.items.iter().position(|i| i["id"] == id);
        let (seq, rev) = match at {
            Some(at) => (
                inner.items[at]["seq"].clone(),
                inner.items[at]["rev"].as_i64().unwrap_or(0) + 1,
            ),
            None => (json!(inner.items.len() + 1), 1),
        };
        draft.insert("seq".into(), seq);
        draft.insert("rev".into(), json!(rev));
        let item = Value::Object(draft);
        match at {
            Some(at) => inner.items[at] = item.clone(),
            None => inner.items.push(item.clone()),
        }
        self.emit_locked(&mut inner, json!({ "item": item }));
    }

    /// A line pacer adds to the turn's journal; `text` is the host's own.
    pub fn notice(&self, text: &str) {
        let n = self.lock().items.len() + 1;
        self.upsert(item(
            &self.turn_id,
            &format!("n{n}"),
            "notice",
            [("text", json!(text))],
        ));
    }

    /// The turn's items in order.
    pub fn items(&self) -> Vec<Value> {
        let mut items = self.lock().items.clone();
        items.sort_by_key(|i| i["seq"].as_i64().unwrap_or(0));
        items
    }

    /// The item `id`, as it stands.
    pub fn item(&self, id: &str) -> Option<Value> {
        self.lock().items.iter().find(|i| i["id"] == id).cloned()
    }

    /// A status line (redacted), answer text (one stream redactor over all of it), or a reset of streamed text.
    pub fn text(&self, kind: super::backend::Delta, text: &str) {
        use super::backend::Delta;
        let mut inner = self.lock();
        if inner.closed {
            return;
        }
        let Some(redactor) = inner.redactor.clone() else {
            return;
        };
        match kind {
            Delta::Reset => {
                if inner.stream.take().is_some() {
                    self.emit_locked(&mut inner, json!({"reset": true}));
                }
            }
            Delta::Activity => {
                let clean = redactor.text(text);
                self.emit_locked(&mut inner, json!({ "status": clean }));
            }
            Delta::Text => {
                inner.streamed = true;
                let clean = inner
                    .stream
                    .get_or_insert_with(|| StreamRedactor::new(redactor))
                    .push(text);
                if !clean.is_empty() {
                    self.emit_locked(&mut inner, json!({ "delta": clean }));
                }
            }
        }
    }

    /// The streamed text's last words, held until the text ended.
    pub fn flush_stream(&self) -> String {
        self.lock()
            .stream
            .as_mut()
            .map(StreamRedactor::flush)
            .unwrap_or_default()
    }

    pub fn subscribe(&self) -> Subscription {
        let mut inner = self.lock();
        let mut items = inner.items.clone();
        items.sort_by_key(|i| i["seq"].as_i64().unwrap_or(0));
        let mut replay = vec![json!({ "snapshot": items })];
        replay.extend(inner.frames.iter().cloned());
        if inner.closed {
            return Subscription { replay, rest: None };
        }
        let (tx, rx) = unbounded_channel();
        inner.listeners.push(tx);
        Subscription {
            replay,
            rest: Some(rx),
        }
    }
}

/// A journal item of `turn_id` with the id suffix `suffix`, in the order the TypeScript literal lists its keys.
pub fn item<const N: usize>(
    turn_id: &str,
    suffix: &str,
    kind: &str,
    fields: [(&str, Value); N],
) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("id".into(), json!(format!("{turn_id}:{suffix}")));
    out.insert("turnId".into(), json!(turn_id));
    out.insert("kind".into(), json!(kind));
    for (key, value) in fields {
        out.insert(key.into(), value);
    }
    out
}

/// The most tool output the app is sent for one call (`APP_OUTPUT_CAP_BYTES`).
pub const APP_OUTPUT_CAP_BYTES: usize = 2048;

/// `clipForApp`: the output clipped to the cap in bytes, never inside a character, and whether it was.
pub fn clip_for_app(content: &str) -> (String, bool) {
    if content.len() <= APP_OUTPUT_CAP_BYTES {
        return (content.to_owned(), false);
    }
    let mut end = APP_OUTPUT_CAP_BYTES;
    while !content.is_char_boundary(end) {
        end -= 1;
    }
    (content[..end].to_owned(), true)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::backend::Delta;
    use super::*;

    #[tokio::test]
    async fn items_keep_their_first_seq_and_count_revisions_and_frames_replay_with_a_snapshot() {
        let live = start("turn-live-1");
        live.set_redactor(Redactor::new(
            vec!["sk-secret-value-1".into()],
            "/home/me".into(),
        ));
        live.upsert(item(
            "turn-live-1",
            "q",
            "question",
            [("text", json!("hi"))],
        ));
        live.notice("note");
        live.upsert(item(
            "turn-live-1",
            "q",
            "question",
            [("text", json!("hi again"))],
        ));
        let first = live.subscribe();
        let mut rest = first.rest.unwrap();
        assert_eq!(first.replay.len(), 1);
        let snapshot = &first.replay[0]["snapshot"];
        assert_eq!(snapshot[0]["text"], "hi again");
        assert_eq!(
            (snapshot[0]["seq"].clone(), snapshot[0]["rev"].clone()),
            (json!(1), json!(2))
        );
        assert_eq!(snapshot[1]["id"], "turn-live-1:n2");
        // A secret split across two deltas is still redacted.
        live.text(Delta::Text, "key sk-secret-");
        live.text(Delta::Text, "value-1 end");
        let tail = live.flush_stream();
        let mut streamed = String::new();
        while let Ok(frame) = rest.try_recv() {
            streamed.push_str(frame["delta"].as_str().unwrap_or_default());
        }
        streamed.push_str(&tail);
        assert!(!streamed.contains("sk-secret-value-1"), "{streamed}");
        live.emit(json!({"done": {"state": "done"}}));
        live.emit(json!({"delta": "after"}));
        let late = live.subscribe();
        assert!(late.rest.is_none());
        assert_eq!(late.replay.last().unwrap()["done"]["state"], "done");
    }

    #[test]
    fn no_text_streams_before_the_redactor_exists() {
        let live = start("turn-live-2");
        let sub = live.subscribe();
        live.text(Delta::Text, "early");
        live.text(Delta::Activity, "early");
        let mut rest = sub.rest.unwrap();
        assert!(rest.try_recv().is_err());
    }

    #[test]
    fn output_is_clipped_on_a_character_boundary() {
        let text = "é".repeat(2000);
        let (clipped, truncated) = clip_for_app(&text);
        assert!(truncated && clipped.len() <= APP_OUTPUT_CAP_BYTES);
        assert_eq!(clip_for_app("short"), ("short".into(), false));
    }
}
