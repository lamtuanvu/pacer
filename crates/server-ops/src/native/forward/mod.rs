//! Per-area "does this request stay forwarded" predicates.
//!
//! Each area owns one small module in `crates/server-ops/src/native/forward/`,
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
pub(crate) mod canvas;
pub(crate) mod client;
pub(crate) mod desktop;
pub(crate) mod dispatch;
pub(crate) mod host;
pub(crate) mod insights;
pub(crate) mod job;
pub(crate) mod messaging;
pub(crate) mod planning;
pub(crate) mod runner;
pub(crate) mod service;
pub(crate) mod session;
pub(crate) mod status;
pub(crate) mod strategy;
pub(crate) mod workflow;

use pacer_foundation::Ctx;
use serde_json::Value;

type AreaFn = fn(&Ctx, &str, &Value) -> bool;

/// Static table of per-area forward decisions, one entry per area; order is irrelevant (see module docs).
static AREAS: &[(&str, AreaFn)] = &[
    ("canvas", canvas::stays_forwarded),
    ("status", status::stays_forwarded),
    ("messaging", messaging::stays_forwarded),
    ("workflow", workflow::stays_forwarded),
    ("dispatch", dispatch::stays_forwarded),
    ("desktop", desktop::stays_forwarded),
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
    ("assistant", assistant::stays_forwarded),
];

/// The S1 operations (S1.15 steps 2 and 3) whose core-off answer is native for every input: the
/// routing, retry-options, mode-hold, limits-refresh, usage-check, insights and job operations
/// (step 2), then the dispatch preview, explain, enforcement, waive, refresh, stop and review
/// operations, the attention actions, `task.send` and `doctor.fix.delegate` (step 3). Each
/// reproduces the TypeScript text for the inputs its area predicate used to forward (a strategy
/// that does not load, an unregistered relative repo, an `until` past the JS-exact range, a job
/// file the registry cannot describe). With the core off there is no core to forward to, so they
/// never forward; the core-on predicates stay until the forwards are removed (step 15.7).
const CORE_OFF_NATIVE: &[&str] = &[
    "routing.route",
    "task.retry_options",
    "mode.hold",
    "limits.refresh",
    "account.usage.check",
    "insights.summary",
    "job.list",
    "job.get",
    "job.cancel",
    // Sweep B (S1.15 step 3).
    "dispatch.preview",
    "dispatch.explain",
    "dispatch.enforcement",
    "dispatch.enforcement.consent",
    "dispatch.enforcement.denied",
    "dispatch.enforcement.probe",
    "dispatch.dependencies.waive",
    "dispatch.refresh",
    "dispatch.stop",
    "dispatch.review",
    "attention.dismiss",
    "attention.snooze",
    "task.send",
    "doctor.fix.delegate",
    // S1.16.4 fix round 1: the planner-install forward and the remote-worktree forward only
    // matter while a core exists to take them.
    "config.set",
    "task.clean",
];

/// Whether `op` with `params` stays forwarded to the TypeScript core. Both the
/// HTTP (serve) and stdio doors call this; `ctx` must be current (at `now`).
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    if pacer_foundation::core_off::is_off() && CORE_OFF_NATIVE.contains(&op) {
        return false;
    }
    AREAS.iter().any(|(_, area)| area(ctx, op, params))
}
