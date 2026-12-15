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
pub(crate) mod core_on;
pub(crate) mod desktop;
pub(crate) mod dispatch;
pub(crate) mod host;
pub(crate) mod job;
pub(crate) mod messaging;
pub(crate) mod runner;
pub(crate) mod service;
pub(crate) mod session;
pub(crate) mod strategy;
pub(crate) mod workflow;

use pacer_foundation::Ctx;
use serde_json::Value;

type AreaFn = fn(&Ctx, &str, &Value) -> bool;

/// Static table of per-area forward decisions, one entry per area; order is irrelevant (see module docs).
static AREAS: &[(&str, AreaFn)] = &[
    ("canvas", canvas::stays_forwarded),
    ("messaging", messaging::stays_forwarded),
    ("workflow", workflow::stays_forwarded),
    ("dispatch", dispatch::stays_forwarded),
    ("desktop", desktop::stays_forwarded),
    ("job", job::stays_forwarded),
    ("runner", runner::stays_forwarded),
    ("service", service::stays_forwarded),
    ("account", account::stays_forwarded),
    ("host", host::stays_forwarded),
    ("strategy", strategy::stays_forwarded),
    ("session", session::stays_forwarded),
    ("client", client::stays_forwarded),
    ("assistant", assistant::stays_forwarded),
    ("core_on", core_on::stays_forwarded),
];

/// Operations whose predicate in another area only matters while a core exists to take them (the
/// planner-install forward of `config.set` and the remote-worktree forward of `task.clean`): they
/// never forward with the core off.
const CORE_OFF_NATIVE: &[&str] = &["config.set", "task.clean"];

/// Whether `op` with `params` stays forwarded to the TypeScript core. Both the
/// HTTP (serve) and stdio doors call this; `ctx` must be current (at `now`).
///
/// No S1 operation forwards with the core off. With the core on these S1 inputs still do, each
/// a named exception in the ledger and `docs/testing/s1-divergences.md`: a plugin decision
/// engine in `dispatch.preview`/`dispatch.explain` (X1), attention items no task derives (X2),
/// `snapshot.get` while a workflow run is live (X3), delegation and review with policy plugins
/// in play (X4), `task.stop` of a task that is not queued (X5), the Claude usage probe of
/// `account.usage.check` (X6) and a runner on a remote host, an executor plugin or an Orca
/// account (X7; `core_on`), a remote-worktree `task.clean` (X12) and the planner install of `config.set` (X13), an attention item the native raise cannot find (X8, after the
/// native call), a body only `JSON.parse` reads (X9, at the HTTP door) and a `messaging`
/// override on `task.delegate` (X10; `core_on`).
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    if pacer_foundation::core_off::is_off() && CORE_OFF_NATIVE.contains(&op) {
        return false;
    }
    AREAS.iter().any(|(_, area)| area(ctx, op, params))
}
