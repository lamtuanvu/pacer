//! Native assistant turn entry points. The former Core bridge is retained for comparison tests;
//! every production turn is now answered by the native engine (S6.A4).
use super::params::{Params, parse};
use super::unavailable;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use serde_json::{Value, json};

/// Core's side of a turn operation: `{"op","params"}` with validated params.
pub trait TurnBridge: Send {
    fn call(&mut self, request: Value) -> OpFuture<'_>;
}

pub fn needs_turn_bridge(op: &str) -> bool {
    matches!(
        op,
        "assistant.ask" | "assistant.cancel" | "assistant.summarise"
    )
}

/// No assistant turn operation needs Core now.
pub fn bridges(_ctx: &Ctx, _op: &str, _params: &Value) -> bool {
    // Both built-in and executor turns now belong to the native engine (S6.A4).
    false
}

/// The refusals TypeScript makes ahead of the handler. A summary can take minutes, so the stdio door
/// checks it here and forwards the caller's own request, which Core answers beside its others.
pub fn check(ctx: &Ctx, op: &str, params: Value) -> Result<(), CoreError> {
    request(ctx, op, params).map(|_| ())
}

/// The bridge request for `op`, after the params are parsed.
fn request(_ctx: &Ctx, op: &str, params: Value) -> Result<Value, CoreError> {
    let params = match parse(op, params)? {
        Params::Ask(ask) => ask,
        Params::Id(id) if op == "assistant.summarise" => json!({"id": id}),
        Params::Id(turn) => json!({"turnId": turn}),
        _ => return Err(unavailable("assistant turn bridge unavailable")),
    };
    Ok(json!({"op": op, "params": params}))
}

/// The answer for a bridged ask or summary while a question already runs in this home (this process's slot, or a
/// live turn in the store): the core checks only its own slot, so two questions could otherwise run at once.
pub fn busy_reply(ctx: &Ctx, op: &str) -> Option<Result<Value, CoreError>> {
    if !matches!(op, "assistant.ask" | "assistant.summarise") {
        return None;
    }
    let reason = super::engine::busy(ctx)?;
    Some(if op == "assistant.ask" {
        Err(CoreError::new(Code::Conflict, reason))
    } else {
        Ok(json!({"summarised": false, "reason": reason}))
    })
}

/// Run `op` through the door's Core bridge.
pub fn call<'a>(
    ctx: &'a Ctx,
    op: &'a str,
    params: Value,
    bridge: &'a mut dyn TurnBridge,
) -> OpFuture<'a> {
    Box::pin(async move {
        let request = request(ctx, op, params)?;
        if let Some(reply) = busy_reply(ctx, op) {
            return reply;
        }
        bridge.call(request).await
    })
}

pub fn assistant_ask(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    super::engine::assistant_ask(ctx, params)
}

pub fn assistant_cancel(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    super::engine::assistant_cancel(ctx, params)
}

pub fn assistant_summarise(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    super::summarise::assistant_summarise(ctx, params)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use pacer_foundation::api::Code;

    #[derive(Default)]
    struct Recording(Vec<Value>);
    impl TurnBridge for Recording {
        fn call(&mut self, request: Value) -> OpFuture<'_> {
            self.0.push(request);
            Box::pin(async { Ok(json!({"conversationId": "c", "turnId": "t"})) })
        }
    }

    fn ctx(dir: &std::path::Path, env: &[(&str, &str)]) -> Ctx {
        let env = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Ctx::with(dir.to_path_buf(), dir.to_path_buf(), env, 0.0)
    }

    #[tokio::test]
    async fn valid_params_cross_the_bridge_in_their_parsed_form() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path(), &[]);
        let mut bridge = Recording::default();
        let params = json!({"seedFrom": "c", "text": "hi", "scope": {"kind": "dispatch", "x": 1}, "requestId": "r", "y": 2});
        call(&ctx, "assistant.ask", params, &mut bridge)
            .await
            .unwrap();
        call(
            &ctx,
            "assistant.cancel",
            json!({"turnId": "t", "y": 2}),
            &mut bridge,
        )
        .await
        .unwrap();
        call(
            &ctx,
            "assistant.summarise",
            json!({"id": "c", "y": 2}),
            &mut bridge,
        )
        .await
        .unwrap();
        assert_eq!(
            bridge.0,
            [
                json!({"op": "assistant.ask", "params": {"text": "hi", "scope": {"kind": "dispatch", "days": 7}, "requestId": "r", "seedFrom": "c"}}),
                json!({"op": "assistant.cancel", "params": {"turnId": "t"}}),
                json!({"op": "assistant.summarise", "params": {"id": "c"}}),
            ]
        );
    }

    #[tokio::test]
    async fn refusals_never_reach_core() {
        let dir = tempfile::tempdir().unwrap();
        let mut bridge = Recording::default();
        let plain = ctx(dir.path(), &[]);
        let invalid = call(&plain, "assistant.cancel", json!({}), &mut bridge)
            .await
            .unwrap_err();
        assert_eq!(invalid.code, Code::InvalidInput);
        assert!(bridge.0.is_empty());
    }

    #[tokio::test]
    async fn mentions_cross_the_bridge_parsed_and_absent_ones_stay_absent() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path(), &[]);
        let mut bridge = Recording::default();
        let scope = json!({"kind": "dispatch"});
        let mentions = json!([{"kind": "task", "id": "t", "x": 1}, {"kind": "repo", "repo": "/r"}]);
        call(
            &ctx,
            "assistant.ask",
            json!({"text": "hi", "scope": scope, "mentions": mentions, "requestId": "r"}),
            &mut bridge,
        )
        .await
        .unwrap();
        call(
            &ctx,
            "assistant.ask",
            json!({"text": "hi", "scope": scope, "requestId": "r"}),
            &mut bridge,
        )
        .await
        .unwrap();
        assert_eq!(
            bridge.0[0]["params"]["mentions"],
            json!([{"kind": "task", "id": "t"}, {"kind": "repo", "repo": "/r"}])
        );
        assert!(bridge.0[1]["params"].get("mentions").is_none());
    }

    #[tokio::test]
    async fn six_mentions_are_refused_before_core() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path(), &[]);
        let mut bridge = Recording::default();
        let six: Vec<_> = (0..6)
            .map(|_| json!({"kind": "executor", "id": "e"}))
            .collect();
        let error = call(
            &ctx,
            "assistant.ask",
            json!({"text": "hi", "scope": {"kind": "dispatch"}, "mentions": six, "requestId": "r"}),
            &mut bridge,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, Code::InvalidInput);
        assert_eq!(
            error.message,
            "mentions: Too big: expected array to have <=5 items"
        );
        assert!(bridge.0.is_empty());
    }
}
