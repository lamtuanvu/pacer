use pacer_config_ops::{a_ops, b_ops};

pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    match op {
        "a.run" => a_ops::a_stays_forwarded(ctx, params),
        _ => b_ops::b_check(ctx, op),
    }
}
