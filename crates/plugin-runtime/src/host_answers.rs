//! Host answers for Core-sealed capability methods on a native owner call.

use crate::capability::CoreForward;
use serde_json::Value;
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};
use tokio::sync::oneshot;

/// JSON-RPC-shaped capability failure the plugin session returns.
pub type SealedFailure = Value;
/// JSON-RPC-shaped capability success.
pub type SealedReply = Value;

pub type AnswerFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SealedReply, SealedFailure>> + Send + 'a>>;

/// Answers Core-sealed `coreMethods` for one native owner call.
pub trait HostAnswers: Send + Sync {
    fn answer<'a>(&'a self, method: &'a str, params: Value, deadline: Instant) -> AnswerFuture<'a>;
}

fn refuse(code: &str, message: impl Into<String>) -> SealedFailure {
    serde_json::json!({
        "code": -32000,
        "message": message.into(),
        "data": {"code": code}
    })
}

/// Relays sealed methods to the Core process on the reverse bridge.
pub struct ForwardAnswers(pub CoreForward);

impl HostAnswers for ForwardAnswers {
    fn answer<'a>(&'a self, method: &'a str, params: Value, deadline: Instant) -> AnswerFuture<'a> {
        let core = self.0.clone();
        let method = method.to_owned();
        Box::pin(async move {
            let (reply, wait) = oneshot::channel();
            if core
                .send((method.clone(), params, reply))
                .await
                .is_err()
            {
                return Err(refuse(
                    "plugin_unavailable",
                    "the calling Core hung up",
                ));
            }
            match tokio::time::timeout_at(deadline.into(), wait).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(refuse(
                    "plugin_unavailable",
                    "the calling Core did not answer",
                )),
                Err(_) => Err(refuse(
                    "plugin_timeout",
                    format!("{method} passed its capability deadline"),
                )),
            }
        })
    }
}

/// Test double that records requests and returns a fixed reply.
pub struct StubAnswers {
    pub reply: Result<Value, Value>,
    pub seen: Arc<AtomicUsize>,
    pub methods: Arc<std::sync::Mutex<Vec<String>>>,
}

impl StubAnswers {
    pub fn ok(value: Value) -> Arc<Self> {
        Arc::new(Self {
            reply: Ok(value),
            seen: Arc::new(AtomicUsize::new(0)),
            methods: Arc::new(std::sync::Mutex::new(Vec::new())),
        })
    }
}

impl HostAnswers for StubAnswers {
    fn answer<'a>(&'a self, method: &'a str, params: Value, _deadline: Instant) -> AnswerFuture<'a> {
        let _ = params;
        self.seen.fetch_add(1, Ordering::SeqCst);
        self.methods
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(method.to_owned());
        let ok = self.reply.as_ref().ok().cloned();
        let err = self.reply.as_ref().err().cloned();
        Box::pin(async move {
            match (ok, err) {
                (Some(value), _) => Ok(value),
                (_, Some(error)) => Err(error),
                _ => Err(refuse("internal", "stub has no reply")),
            }
        })
    }
}
