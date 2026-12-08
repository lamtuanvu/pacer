//! Fixture: the per-area table both doors call through.
pub(crate) mod area;
pub(crate) mod config;

type AreaFn = fn(&Ctx, &str, &Value) -> bool;

static AREAS: &[(&str, AreaFn)] = &[
    ("config", config::stays_forwarded),
    ("area", area::stays_forwarded),
];

pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    AREAS.iter().any(|(_, area)| area(ctx, op, params))
}
