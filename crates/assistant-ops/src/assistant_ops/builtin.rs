//! The `pacer` backend: the Rig agent loop of `pacer-assistant-backend`, run in this process (decision B11). It
//! needs no `pag_` grant (its tools are called in process, through [`TurnIo::tool`]) and reports no context figure.
//! The account key is read here, for this call only, and never stored, logged or shown.
use super::backend::{Backend, BoxFuture, Call, Delta, Fact, Outcome, Secret, TurnIo};
use super::strategy::{self, Place};
use pacer_assistant_backend::{
    Api, DeltaKind, Endpoint, Failure, Host, Limits, Request, ToolDef, ToolFuture,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::Value;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub struct PacerBackend;

struct Bridge(Arc<dyn TurnIo>);

impl Host for Bridge {
    fn delta(&self, kind: DeltaKind, text: &str) {
        let kind = match kind {
            DeltaKind::Text => Delta::Text,
            DeltaKind::Activity => Delta::Activity,
        };
        self.0.delta(kind, text);
    }

    fn tool<'a>(&'a self, name: &'a str, args: Value) -> ToolFuture<'a> {
        self.0.tool(name, args)
    }
}

fn not_allowed(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::NotAllowed, message)
}

/// A failed backend call as the turn shows it: fixed words, never the provider's own text.
fn failure(failure: &Failure) -> CoreError {
    let code = match failure {
        Failure::Cancelled => Code::Conflict,
        Failure::TimedOut => Code::PluginTimeout,
        Failure::Provider(_) => Code::PluginRefused,
        Failure::Invalid(_) => Code::InvalidInput,
    };
    CoreError::new(code, failure.to_string())
}

/// The tool definitions as the backend offers them to the model.
fn tool_defs() -> Vec<ToolDef> {
    super::tools::tool_definitions()
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|t| ToolDef {
            name: t["name"].as_str().unwrap_or_default().to_owned(),
            description: t["description"].as_str().unwrap_or_default().to_owned(),
            parameters: t["parameters"].clone(),
        })
        .collect()
}

/// The account's connection for this call, with its key read now.
async fn endpoint(ctx: &Ctx, call: &Call) -> Result<(String, Endpoint), CoreError> {
    let gone = || not_allowed("The account chosen for the assistant is no longer available.");
    let strategy = strategy::load(ctx)?;
    let target = strategy::pacer_endpoint(
        &strategy,
        &Place {
            account: Some(call.account.clone()),
            backend: "pacer".into(),
            runner: call.runner.clone(),
            model: call.model.clone(),
        },
    )
    .ok_or_else(gone)?;
    let api = Api::parse(&target.api).ok_or_else(gone)?;
    // The provider's own URL is Rig's default; any other base URL is the account's.
    let base_url = target.base_url.filter(|url| {
        api.default_base_url()
            .is_none_or(|own| url.trim_end_matches('/') != own.trim_end_matches('/'))
    });
    let key = if target.key == "none" {
        None
    } else {
        Some(
            super::secrets::read_key(ctx, &target.name, &target.key)
                .await
                .ok_or_else(|| {
                    not_allowed(format!("The key of {} could not be read.", target.name))
                })?,
        )
    };
    Ok((target.model, Endpoint { api, base_url, key }))
}

impl Backend for PacerBackend {
    fn needs_grant(&self) -> bool {
        false
    }

    fn reports_context(&self) -> bool {
        false
    }

    fn reply<'a>(
        &'a self,
        ctx: &'a Ctx,
        call: Call,
        io: Arc<dyn TurnIo>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Outcome, CoreError>> {
        Box::pin(async move {
            let (model, endpoint) = endpoint(ctx, &call).await?;
            // The turn redacts the key it sends, even one its redactor could not read in time.
            if let Some(key) = &endpoint.key {
                io.fact(Fact::Secret(Secret(key.clone())));
            }
            let request = Request {
                turn_id: call.turn_id,
                model,
                endpoint,
                system: call.system,
                digest: call.digest,
                tools: if call.tools { tool_defs() } else { Vec::new() },
                history: call.history,
                message: call.message,
                limits: Limits {
                    max_input_tokens: call.limits.max_input_tokens,
                    max_output_tokens: call.limits.max_output_tokens,
                    max_tool_rounds: call.limits.max_tool_rounds as usize,
                    deadline: call.limits.deadline,
                },
            };
            let reply = pacer_assistant_backend::reply(request, Arc::new(Bridge(io)), cancel)
                .await
                .map_err(|f| failure(&f))?;
            Ok(Outcome {
                message: reply.message,
                input: reply.usage.input,
                output: reply.usage.output,
                cache_read: None,
                cache_write: None,
                coverage: reply.usage.coverage.as_str().to_owned(),
                session: None,
            })
        })
    }
}
