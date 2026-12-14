//! The serve door's carrier: generation-token HTTP to `/_internal/plugins`.
use crate::core_child::CoreChild;
use axum::{body::Body, http::Request};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use pacer_plugin_ops::ipc::{CoreIpc, Exchange, Failure};
use pacer_server_ops::PluginChannel;
use std::sync::Arc;

struct HttpIpc {
    port: u16,
    token: String,
}

impl CoreIpc for HttpIpc {
    fn exchange(&self, body: String) -> Exchange<'_> {
        Box::pin(async move {
            let client: Client<HttpConnector, Body> =
                Client::builder(TokioExecutor::new()).build_http();
            let req = Request::builder()
                .method("POST")
                .uri(format!("http://127.0.0.1:{}/_internal/plugins", self.port))
                .header("authorization", format!("Bearer {}", self.token))
                .header("content-type", "application/json")
                .body(Body::from(body))
                .map_err(|error| Failure::Body(error.to_string()))?;
            let response = client
                .request(req)
                .await
                .map_err(|_| Failure::Unavailable)?;
            if !response.status().is_success() {
                return Err(Failure::Refused);
            }
            axum::body::to_bytes(
                Body::new(response.into_body()),
                pacer_plugin_ops::ipc::MAX_REPLY_BYTES,
            )
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|error| Failure::Body(error.to_string()))
        })
    }
}

/// The serve door's link to its current Core child.
pub async fn http_link(core: &CoreChild) -> Option<PluginChannel> {
    let Some((port, token)) = core.target().await else {
        pacer_foundation::core_off::note_skipped("plugin core link");
        return None;
    };
    let ipc: Arc<dyn CoreIpc> = Arc::new(HttpIpc {
        port,
        token: token.clone(),
    });
    Some((ipc, token))
}
