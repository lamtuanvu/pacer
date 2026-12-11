use pacer_assistant_ops::assistant_ops::turn_tools;
use pacer_foundation::Ctx;
use serde_json::Value;

/// `assistant.tool` runs natively only for a turn whose tools this process opened (S6.A2); any other turn's
/// tools live in the TypeScript core's turn engine until S6.A3 moves it. With the core off there is no other turn
/// engine, so the call is answered here (and refused: no turn of it is open).
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    op == "assistant.tool"
        && !pacer_foundation::core_off::is_off()
        && params
            .get("turnId")
            .and_then(Value::as_str)
            .is_none_or(|turn| turn_tools::find(ctx, turn).is_none())
}
