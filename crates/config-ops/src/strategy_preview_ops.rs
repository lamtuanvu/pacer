//! Native `strategy.preview` (`src/strategy/service.ts` `preview`). Rust applies,
//! serializes and validates the draft, then ranks each strategy over the usage-broker
//! rows TypeScript computed for it: the bridge runs `preview`'s two read-only
//! `computeStatus` calls, which share one readings map, and returns `{current, draft}`
//! parts. A base strategy `strategy_load` leaves to TypeScript forwards, as does a
//! draft source whose YAML Bun may read differently or that Rust cannot read. A
//! missing or schema-invalid base strategy fails natively.
#![allow(clippy::result_large_err)]
use crate::config_writes::STRATEGY_HINT;
use pacer_config::strategy_write::{DraftPreview, preview_draft};
use pacer_engine::usage_broker;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use serde_json::{Value, json};

fn enforcement(ctx: &Ctx) -> Result<(), CoreError> {
    if ctx
        .env
        .get("PACER_ENFORCEMENT_TOKEN")
        .is_some_and(|token| !token.is_empty())
    {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Enforcement identity only reports a native child denial",
        ));
    }
    Ok(())
}

/// The usage-broker params `strategy.preview` sends: its draft, for `preview`'s statuses.
pub fn broker_params(params: &Value) -> Value {
    match params.get("draft") {
        Some(draft) if draft.is_object() => json!({"draft": draft}),
        _ => json!({}),
    }
}

pub fn strategy_preview_stub(_: &Ctx, _: Value) -> OpFuture<'_> {
    Box::pin(async {
        Err(CoreError::new(
            Code::Unavailable,
            "strategy.preview requires the usage broker bridge",
        ))
    })
}

fn ranked(ctx: &Ctx, strategy: &Value, parts: &Value) -> Vec<Value> {
    usage_broker::routing_status(ctx, strategy, parts)["executors"]["ranked"]
        .as_array()
        .map(|rows| rows.iter().map(|row| row["id"].clone()).collect())
        .unwrap_or_default()
}

fn invalid_response() -> CoreError {
    CoreError::new(Code::Unavailable, "invalid usage broker response")
}

fn failed(yaml: String, errors: Value, current_ranking: Vec<Value>, current: &Value) -> Value {
    json!({
        "ok": false,
        "errors": errors,
        "yaml": yaml,
        "summary": "",
        "ranking": {"current": current_ranking, "draft": []},
        "routing": {"current": current["routing"], "draft": []},
    })
}

/// Params are checked before the broker rows are requested.
pub async fn strategy_preview(
    ctx: &Ctx,
    params: Value,
    parts: OpFuture<'_>,
) -> Result<Value, CoreError> {
    enforcement(ctx)?;
    let params = crate::config_params::parse("strategy.preview", params)?;
    // `strategyAction` turns the plain `loadStrategy` error into `invalid_input` with its hint.
    let current = match crate::strategy_load::native_load(&ctx.pacer_home) {
        Some(Ok(value)) => value,
        Some(Err(error)) => {
            return Err(CoreError::new(Code::InvalidInput, error.to_string()).hint(STRATEGY_HINT));
        }
        None => return Err(CoreError::new(Code::Unavailable, "strategy could not be loaded")),
    };
    let preview = preview_draft(&ctx.pacer_home, &params["draft"]);
    let parts = parts.await?;
    let current_ranking = ranked(
        ctx,
        &current,
        parts.get("current").ok_or_else(invalid_response)?,
    );
    Ok(match preview {
        DraftPreview::Valid {
            yaml,
            strategy,
            summary,
        } => match (parts.get("draft"), parts.get("errors")) {
            (Some(draft), _) => json!({
                "ok": true,
                "errors": [],
                "yaml": yaml,
                "summary": summary,
                "ranking": {"current": current_ranking, "draft": ranked(ctx, &strategy, draft)},
                "routing": {"current": current["routing"], "draft": strategy["routing"]},
            }),
            // `preview` reports a draft status that fails after validation with its message.
            (None, Some(errors)) if errors.is_array() => {
                failed(yaml, errors.clone(), current_ranking, &current)
            }
            (None, _) => return Err(invalid_response()),
        },
        DraftPreview::Invalid { yaml, problems } => {
            failed(yaml, json!(problems), current_ranking, &current)
        }
        DraftPreview::Unreadable => {
            return Err(CoreError::new(
                Code::Unavailable,
                "strategy.preview: the draft source could not be read",
            ));
        }
    })
}

#[cfg(test)]
mod tests;
