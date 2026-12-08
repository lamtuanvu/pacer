//! Per-area "does this request stay forwarded" predicates.
//!
//! Each area owns one small module in `crates/server/src/native/forward/`,
//! exposing a `stays_forwarded(ctx, op, params)` with a common signature.
//! [`stays_forwarded`] iterates a single static table of those per-area
//! functions so the HTTP (serve) and stdio doors share one forward decision
//! and can no longer drift apart.
//!
//! The table is grouped by area and is not the original chain order. Order is
//! irrelevant because every predicate is a side-effect-free boolean term and
//! the terms are combined with OR. A predicate with side effects must not be
//! added here.

pub(crate) mod account;
pub(crate) mod assistant;
pub(crate) mod client;
pub(crate) mod config;
pub(crate) mod desktop;
pub(crate) mod discovery;
pub(crate) mod dispatch;
pub(crate) mod host;
pub(crate) mod insights;
pub(crate) mod job;
pub(crate) mod messaging;
pub(crate) mod planning;
pub(crate) mod repo;
pub(crate) mod runner;
pub(crate) mod service;
pub(crate) mod session;
pub(crate) mod status;
pub(crate) mod strategy;
pub(crate) mod terminal;
pub(crate) mod workflow;

use pacer_foundation::Ctx;
use serde_json::Value;

type AreaFn = fn(&Ctx, &str, &Value) -> bool;

/// Static table of per-area forward decisions, one entry per area; order is irrelevant (see module docs).
static AREAS: &[(&str, AreaFn)] = &[
    ("config", config::stays_forwarded),
    ("status", status::stays_forwarded),
    ("repo", repo::stays_forwarded),
    ("messaging", messaging::stays_forwarded),
    ("workflow", workflow::stays_forwarded),
    ("dispatch", dispatch::stays_forwarded),
    ("discovery", discovery::stays_forwarded),
    ("desktop", desktop::stays_forwarded),
    ("assistant", assistant::stays_forwarded),
    ("insights", insights::stays_forwarded),
    ("planning", planning::stays_forwarded),
    ("job", job::stays_forwarded),
    ("runner", runner::stays_forwarded),
    ("service", service::stays_forwarded),
    ("account", account::stays_forwarded),
    ("host", host::stays_forwarded),
    ("strategy", strategy::stays_forwarded),
    ("session", session::stays_forwarded),
    ("client", client::stays_forwarded),
    ("terminal", terminal::stays_forwarded),
];

/// Whether `op` with `params` stays forwarded to the TypeScript core. Both the
/// HTTP (serve) and stdio doors call this; `ctx` must be current (at `now`).
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    AREAS.iter().any(|(_, area)| area(ctx, op, params))
}
