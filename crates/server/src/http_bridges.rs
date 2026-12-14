//! HTTP Core carriers for `task.send` and assistant turns. These posts stay in
//! the HTTP door so `pacer-server-ops` has no axum/hyper.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.
use pacer_assistant_ops::assistant_ops::turn::TurnBridge;
use pacer_foundation::api::{Code, CoreError, OpFuture};
use pacer_server_ops::native::task_send_ops::Bridge;
use serde_json::{Value, json};

pub struct TaskSendHttpBridge {
    pub target: Option<(u16, String)>,
    pub ctx: pacer_foundation::Ctx,
}

impl TaskSendHttpBridge {
    async fn post(&self, request: Value) -> Result<Value, CoreError> {
        use axum::body::Body;
        use http_body_util::BodyExt;
        use hyper_util::{
            client::legacy::{Client, connect::HttpConnector},
            rt::TokioExecutor,
        };
        let run = async {
            let (port, token) = self.target.clone().ok_or_else(|| {
                pacer_server_ops::native::task_send_sync::unavailable(
                    pacer_foundation::core_off::no_target(module_path!()),
                )
            })?;
            let body = json!({"request": request});
            let request = axum::http::Request::builder()
                .method("POST")
                .uri(format!("http://127.0.0.1:{port}/_internal/task-send"))
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .map_err(|_| {
                    pacer_server_ops::native::task_send_sync::unavailable(
                        "task send bridge unavailable",
                    )
                })?;
            let client: Client<HttpConnector, Body> =
                Client::builder(TokioExecutor::new()).build_http();
            let response = client.request(request).await.map_err(|_| {
                pacer_server_ops::native::task_send_sync::unavailable(
                    "task send bridge unavailable",
                )
            })?;
            let bytes = response
                .into_body()
                .collect()
                .await
                .map_err(|_| {
                    pacer_server_ops::native::task_send_sync::unavailable(
                        "task send bridge unavailable",
                    )
                })?
                .to_bytes();
            let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
                pacer_server_ops::native::task_send_sync::unavailable(
                    "invalid task send bridge response",
                )
            })?;
            pacer_server_ops::native::task_send_sync::map_reply(&value)
        };
        tokio::time::timeout(std::time::Duration::from_secs(120), run)
            .await
            .map_err(|_| {
                pacer_server_ops::native::task_send_sync::unavailable("task send bridge timed out")
            })?
    }
}

impl Bridge for TaskSendHttpBridge {
    fn call(&mut self, request: Value) -> OpFuture<'_> {
        Box::pin(async move {
            if self.target.is_none() {
                return pacer_server_ops::native::task_send_ops::NativeBridge {
                    ctx: self.ctx.clone(),
                }
                .call(request)
                .await;
            }
            self.post(request).await
        })
    }
}

pub struct AssistantTurnHttpBridge {
    pub target: Option<(u16, String)>,
}

impl AssistantTurnHttpBridge {
    async fn post(&self, request: Value) -> Result<Value, CoreError> {
        use axum::body::Body;
        use http_body_util::{BodyExt, Limited};
        use hyper_util::{
            client::legacy::{Client, connect::HttpConnector},
            rt::TokioExecutor,
        };
        let run = async {
            let (port, token) = self.target.clone().ok_or_else(|| {
                pacer_server_ops::native::assistant_turn_sync::unavailable(
                    pacer_foundation::core_off::no_target(module_path!()),
                )
            })?;
            let request = axum::http::Request::builder()
                .method("POST")
                .uri(format!("http://127.0.0.1:{port}/_internal/assistant-turn"))
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({"request": request}).to_string()))
                .map_err(|_| {
                    pacer_server_ops::native::assistant_turn_sync::unavailable(
                        "assistant turn bridge unavailable",
                    )
                })?;
            let client: Client<HttpConnector, Body> =
                Client::builder(TokioExecutor::new()).build_http();
            let response = client.request(request).await.map_err(|_| {
                pacer_server_ops::native::assistant_turn_sync::unavailable(
                    "assistant turn bridge unavailable",
                )
            })?;
            let bytes = Limited::new(
                response.into_body(),
                pacer_server_ops::native::assistant_turn_sync::MAX_REPLY,
            )
            .collect()
            .await
            .map_err(|_| {
                pacer_server_ops::native::assistant_turn_sync::unavailable(
                    "invalid assistant turn bridge response",
                )
            })?
            .to_bytes();
            let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
                pacer_server_ops::native::assistant_turn_sync::unavailable(
                    "invalid assistant turn bridge response",
                )
            })?;
            pacer_server_ops::native::assistant_turn_sync::map_reply(&value)
        };
        tokio::time::timeout(pacer_server_ops::native::assistant_turn_sync::DEADLINE, run)
            .await
            .map_err(|_| {
                pacer_server_ops::native::assistant_turn_sync::unavailable(
                    "assistant turn bridge timed out",
                )
            })?
    }
}

impl TurnBridge for AssistantTurnHttpBridge {
    fn call(&mut self, request: Value) -> OpFuture<'_> {
        Box::pin(self.post(request))
    }
}

// Keep Code unused-import quiet if a later edit drops a constructor.
#[allow(dead_code)]
fn _code() -> Code {
    Code::Unavailable
}
