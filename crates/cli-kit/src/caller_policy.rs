//! The caller policy `pacer api call` applies before it connects or reads a token (TypeScript
//! `assertCallerCanInvoke`). A call forwarded on the operator token reaches the service as the
//! person, so an executor shell, detected from its role or from a working directory inside a task
//! worktree, is refused here for what only the person does.
//!
//! Two checks need stored state the CLI does not read, so they fail closed:
//!
//! - a run read by a participant (run and workflow reads): with the core on the TypeScript core
//!   decides ([`Policy::Core`]); with the core off the read is refused;
//! - canvas calls and `task.review` by an executor: allowed only under a work grant, which makes
//!   the grant the bearer so the service enforces its scope.
use crate::{client::RUN_READ_OPS, env::CliEnv, error::CliError};
use pacer_foundation::{Ctx, api::Code};
use std::path::Path;

/// Operations a live run grant may call.
pub const RUN_GRANT_OPS: [&str; 17] = [
    "task.review",
    "task.stop",
    "step.result",
    "step.artifact",
    "step.skip",
    "step.retry",
    "run.get",
    "run.choose",
    "run.decide",
    "run.submit_graph",
    "run.sync_base",
    "run.publish",
    "question.ask",
    "question.answer",
    "question.escalate",
    "question.get",
    "question.list",
];

const UPGRADES: [&str; 3] = ["update.apply", "service.install", "service.handover"];
const PLUGIN_CALL_OPS: [&str; 3] = ["plugin.tool.list", "plugin.tool.call", "plugin.command.run"];
const LAUNCHES: [&str; 12] = [
    "account.usage.check",
    "task.delegate",
    "task.retry",
    "task.retry_all",
    "task.answer",
    "task.send",
    "session.create",
    "session.resume",
    "task.takeover",
    "strategy.build",
    "onboarding.try",
    "doctor.fix.delegate",
];

pub const TASK_REVIEW_REFUSAL: &str = "PACER_ROLE=executor: executors cannot review their own task; only a child they dispatched this run (use pacer dispatch review).";
pub const TASK_REVIEW_VARIANTS_REFUSAL: &str = "PACER_ROLE=executor: send_back and retry verdicts are for the planner or a person; retry or answer a child with pacer dispatch retry / pacer dispatch answer.";
const WORKFLOW_OPS_REFUSAL: &str = "PACER_ROLE=executor: workflow and run operations are for the person and the planner; report your result with step.result.";
const ORCHESTRATOR_OPS_REFUSAL: &str =
    "PACER_ROLE=orchestrator: only run-grant operations are allowed on this turn.";

/// What the policy decided for a call it did not refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    Allow,
    /// Only the TypeScript core can decide (a participant read); hand the command to it.
    Core,
}

fn refuse(message: &str) -> CliError {
    CliError::new(Code::NotAllowed, message)
}

fn is_upgrade(op: &str) -> bool {
    UPGRADES.contains(&op)
        || (op.starts_with("desktop.reconcile.") && op != "desktop.reconcile.status")
        || (op.starts_with("desktop.update.") && op != "desktop.update.status")
}

fn providers(ctx: &Ctx) -> Vec<String> {
    pacer_config::strategy::load_strategy(&ctx.pacer_home)
        .ok()
        .and_then(|strategy| {
            strategy
                .get("providers")?
                .as_object()
                .map(|map| map.keys().cloned().collect())
        })
        .unwrap_or_default()
}

/// Whether this shell is an executor session: the role, or a working directory inside a pacer
/// task worktree or an Orca task lane. An orchestrator is never one.
pub fn executor_session(env: &CliEnv, cwd: &Path) -> bool {
    session(env, cwd, env.orchestrator())
}

fn session(env: &CliEnv, cwd: &Path, orchestrator: bool) -> bool {
    if orchestrator {
        return false;
    }
    if env.executor() {
        return true;
    }
    let detect = |pacer_home: &Path| {
        let ctx = Ctx::with(
            env.home.clone(),
            pacer_home.to_owned(),
            env.vars.clone(),
            pacer_foundation::ctx::unix_now(),
        );
        pacer_lifecycle::files_search::executor_session(&ctx, cwd, || providers(&ctx))
    };
    // The working directory is the real path; the home may be spelled through a link.
    detect(&env.pacer_home)
        || env
            .pacer_home
            .canonicalize()
            .is_ok_and(|real| real != env.pacer_home && detect(&real))
}

/// Runs the policy for `op` with `params`, from `cwd`. `Err` is the refusal, exit 1.
pub fn check(
    env: &CliEnv,
    op: &str,
    params: &serde_json::Map<String, serde_json::Value>,
    cwd: Option<&Path>,
) -> Result<Policy, CliError> {
    // A run grant or the orchestrator role: only the run-grant operations, before the executor
    // test so a mis-set role cannot widen the surface.
    if env.orchestrator() {
        if RUN_GRANT_OPS.contains(&op) {
            return Ok(Policy::Allow);
        }
        if RUN_READ_OPS.contains(&op) {
            if env.run_grant.is_some() {
                return Ok(Policy::Allow);
            }
            if env.core {
                return Ok(Policy::Core);
            }
        }
        return Err(refuse(ORCHESTRATOR_OPS_REFUSAL));
    }
    // The working directory decides whether this shell is an executor. When it cannot be read (a
    // deleted directory) the call is refused with no connection, as TypeScript does when
    // `process.cwd()` throws.
    let in_executor = if env.executor() {
        true
    } else if let Some(cwd) = cwd {
        executor_session(env, cwd)
    } else {
        return Err(CliError::new(Code::Internal, "Service request failed"));
    };
    if !in_executor {
        return Ok(Policy::Allow);
    }
    let grant = env.work_grant.is_some();
    // PACER_ROLE=executor with no grant at all: the client refuses every service call before it
    // connects ("Executor client requires a scoped work grant"), which is what the TypeScript
    // CLI printed for these two, so the policy text stays out of the way. A holder of a work or
    // assistant grant connects with it, and a worktree shell without the role has no client
    // refusal; all of those get the policy text below.
    if matches!(op, "task.clean" | "task.prune")
        && env.executor()
        && !grant
        && env.assistant_grant.is_none()
    {
        return Ok(Policy::Allow);
    }
    if op == "account.set"
        && params
            .get("allow_paid")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
    {
        return Err(refuse(
            "PACER_ROLE=executor: enabling allow_paid can spend paid credits; ask the user to run it outside a delegated task.",
        ));
    }
    if is_upgrade(op) {
        return Err(refuse(
            "PACER_ROLE=executor: upgrades are not allowed from a delegated task.",
        ));
    }
    if op.starts_with("session.agent.") {
        return Err(refuse(
            "Executor sessions cannot manage interactive agents.",
        ));
    }
    if op.starts_with("assistant.") {
        return Err(refuse(
            "PACER_ROLE=executor: executors cannot use the assistant or read its history.",
        ));
    }
    if op.starts_with("workflow.") || op.starts_with("run.") {
        if RUN_READ_OPS.contains(&op) && env.core {
            return Ok(Policy::Core);
        }
        return Err(refuse(WORKFLOW_OPS_REFUSAL));
    }
    let person_only: &[(&[&str], &str)] = &[
        (
            &["step.retry", "step.skip", "question.answer"],
            "PACER_ROLE=executor: answering workflow questions and retrying or skipping steps are for the person and the planner.",
        ),
        (
            &["plugin.enable"],
            "PACER_ROLE=executor: enabling a plugin, and granting it access, is for the person; a plugin they turned off stays off.",
        ),
        (
            &["plugin.disable", "plugin.remove"],
            "PACER_ROLE=executor: turning plugins off or removing them is for the person; a check plugin that is off no longer holds a board back.",
        ),
        (
            &["plugin.tool.allow"],
            "PACER_ROLE=executor: allowing planner sessions to use plugin tools and commands is for the person.",
        ),
        (
            &["dispatch.explain"],
            "PACER_ROLE=executor: route explanations are for planners and people; executors do not choose where work goes.",
        ),
        (
            &["files.search"],
            "PACER_ROLE=executor: file search over registered repositories is for planners and people; work in your own worktree.",
        ),
        (
            &["issue.import", "issue.search"],
            "PACER_ROLE=executor: issue import is for planners and people starting tasks; executors work from their brief.",
        ),
        (
            &["machine.set", "machine.rotate"],
            "PACER_ROLE=executor: renaming or rotating this machine is for the operator, not executor sessions.",
        ),
        (
            &[
                "discovery.set",
                "discovery.respond",
                "discovery.network.set",
            ],
            "PACER_ROLE=executor: pairing and LAN discovery settings are for the operator, not executor sessions.",
        ),
        (
            &["task.clean", "task.prune"],
            "PACER_ROLE=executor: cleaning or pruning tasks, their worktrees and archives is for the person, not executor sessions.",
        ),
        (
            &["task.hand_back"],
            "PACER_ROLE=executor: handing a taken-over task back is for the person driving it.",
        ),
        (
            &[
                "notifications.test",
                "notifications.ack",
                "notifications.request",
                "notifications.health",
                "setup.skip",
            ],
            "PACER_ROLE=executor: notification prompts and the setup skip are for people, not executor sessions.",
        ),
        (
            &["agent.undo", "agent.connect", "agent.disconnect"],
            "PACER_ROLE=executor: connecting, disconnecting or undoing agent integrations rewrites real agent folders; it is for the operator, not executor sessions.",
        ),
    ];
    for (ops, message) in person_only {
        if ops.contains(&op) {
            return Err(refuse(message));
        }
    }
    if op.starts_with("plugin.ui.") || op.starts_with("plugin.settings.") {
        return Err(refuse(
            "PACER_ROLE=executor: plugin UI and settings are for the app and the operator, not executor sessions.",
        ));
    }
    if PLUGIN_CALL_OPS.contains(&op) && !grant {
        return Err(refuse(
            "PACER_ROLE=executor: an executor calls plugin tools and commands with its work grant.",
        ));
    }
    if op == "task.review" {
        let verdict = params.get("verdict").and_then(|v| v.as_str());
        if matches!(verdict, Some("send_back" | "retry")) {
            return Err(refuse(TASK_REVIEW_VARIANTS_REFUSAL));
        }
        // The work grant is the bearer, and the service checks the child's scope against it.
        if !grant {
            return Err(refuse(TASK_REVIEW_REFUSAL));
        }
    }
    // Canvas scope (an executor's own worktree, person-only approval) is decided from stored
    // state; without a grant the call would reach the service as the person.
    if op.starts_with("canvas.") && !grant {
        return Err(refuse(
            "PACER_ROLE=executor: canvas operations need the executor's work grant, so the service can limit them to its own worktree.",
        ));
    }
    if LAUNCHES.contains(&op) {
        return Err(refuse(
            "PACER_ROLE=executor: pacer executors cannot delegate onward; complete the assigned task directly.",
        ));
    }
    Ok(Policy::Allow)
}

/// Full executor detection shared with the native account mutation boundary.
pub fn executor_session_by_role(env: &CliEnv, cwd: &Path) -> bool {
    let ctx = Ctx::with(
        env.home.clone(),
        env.pacer_home.clone(),
        env.vars.clone(),
        pacer_foundation::ctx::unix_now(),
    );
    pacer_account_ops::caller_policy::executor_session_by_role(&ctx, cwd)
}

/// TypeScript `localHuman`: only an interactive, unmarked local person may
/// exchange operator credentials for human cookie authority.
pub fn local_human(env: &CliEnv, cwd: &Path, tty: bool) -> bool {
    let present = |key: &str| env.vars.get(key).is_some_and(|v| !v.is_empty());
    tty && !env.orchestrator()
        && !executor_session_by_role(env, cwd)
        && ![
            "CURSOR_AGENT",
            "OPENCODE",
            "AI_AGENT",
            "CODEX_THREAD_ID",
            "CODEX_SANDBOX",
            "PACER_PLANNER_SESSION",
        ]
        .iter()
        .any(|key| present(key))
        && env.vars.get("CLAUDECODE").map(String::as_str) != Some("1")
}
