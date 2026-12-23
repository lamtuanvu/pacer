//! The caller-role table (R28b, FIX21): who may call which operation, in one place.
//!
//! Every door asks [`Caller::check`] before it answers or forwards an operation: the stdio
//! door with the caller's own environment, the HTTP
//! door through [`http_grant_gate`] for a scoped bearer. The table is a port of
//! `assertCallerCanInvoke` (`src/api/caller-policy.ts`) and of the name-based part of
//! `authorizeWorkOperation` (`src/core/work.ts`), with FIX21 added: `dispatch.submit` and
//! `dispatch.retry` are refused to an executor session without a work grant, over the API as
//! well as in the CLI guard.
//!
//! A bearer (`pwg_`, `pag_`, `prg_`, `pet_`) is checked through [`pacer_hooks::resolve_grant`]:
//! the core's verdict (here the grant store, [`StoreCaller`]) is combined with the hook's
//! [`GrantHook::authorize`], so a hook can deny but never widen, and a bearer kind nothing
//! knows is refused.
#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_hooks::{GrantHook, GrantTarget, resolve_grant};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::PathBuf};

pub const EXECUTOR_DELEGATE_ERROR: &str = "PACER_ROLE=executor: pacer executors cannot delegate onward; complete the assigned task directly.";
pub const TASK_REVIEW_REFUSAL: &str = "PACER_ROLE=executor: executors cannot review their own task; only a child they dispatched this run (use pacer dispatch review).";
pub const TASK_REVIEW_VARIANTS_REFUSAL: &str = "PACER_ROLE=executor: send_back and retry verdicts are for the planner or a person; retry or answer a child with pacer dispatch retry / pacer dispatch answer.";
pub const UPGRADE_REFUSAL: &str =
    "PACER_ROLE=executor: upgrades are not allowed from a delegated task.";
/// What a step worker may call on its own step with its attempt credential (`STEP_SELF_OPS`,
/// `src/workflow/step-identity.ts`, ADR 0029 decision 10).
pub const STEP_SELF_OPS: &[&str] = &["step.result", "step.artifact", "question.ask"];
pub const WORKFLOW_OPS_REFUSAL: &str = "PACER_ROLE=executor: workflow and run operations are for the person and the planner; report your result with step.result.";
pub const GRANT_REQUIRED: &str = "A scoped work grant is required";

/// Operations a live `prg_` grant may call (`RUN_GRANT_OPS`, `src/workflow/run-grant.ts`).
pub const RUN_GRANT_OPS: &[&str] = &[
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
pub const RUN_READ_OPS: &[&str] = &["run.get", "run.list", "workflow.list", "workflow.validate"];
const PLUGIN_CALL_OPS: &[&str] = &["plugin.tool.list", "plugin.tool.call", "plugin.command.run"];
const LAUNCH_OPS: &[&str] = &[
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
/// What a work grant may call besides messaging, canvas and plugin operations.
const WORK_GRANT_OPS: &[&str] = &[
    "dispatch.child",
    "dispatch.tree",
    "dispatch.events",
    "dispatch.wait",
    "dispatch.review",
    "dispatch.retry",
    "dispatch.answer",
    "dispatch.stop",
    "task.get",
    "task.wait",
    "task.log",
    "task.diff",
    "task.review",
];
/// The canvas operations a work grant may call (`authorizeWorkOperation`).
const WORK_GRANT_CANVAS_OPS: &[&str] = &[
    "canvas.project.open",
    "canvas.project.create",
    "canvas.project.get",
    "canvas.board.list",
    "canvas.board.get",
    "canvas.board.set",
    "canvas.board.report",
    "canvas.board.screenshot",
    "canvas.finding.list",
    "canvas.check.run",
    "canvas.attach",
    "canvas.detach",
    "canvas.comment.list",
    "canvas.comment.reply",
    "canvas.comment.setState",
    "canvas.comment.wait",
];
const WORK_GRANT_REVIEW_OPS: &[&str] = &[
    "dispatch.review",
    "dispatch.retry",
    "dispatch.answer",
    "task.review",
];
const WORK_GRANT_PASS_OPS: &[&str] = &[
    "msg.send",
    "msg.inbox",
    "msg.wait",
    "msg.log",
    "msg.read",
    "msg.close",
    "msg.policy",
    "tree.status",
    "liveness.status",
];

pub fn is_run_read_op(op: &str) -> bool {
    RUN_READ_OPS.contains(&op)
}

fn upgrade_op(op: &str) -> bool {
    matches!(op, "update.apply" | "service.install" | "service.handover")
        || (op.starts_with("desktop.reconcile.") && op != "desktop.reconcile.status")
        || (op.starts_with("desktop.update.") && op != "desktop.update.status")
}

fn workflow_management_op(op: &str) -> bool {
    op.starts_with("workflow.") || op.starts_with("run.")
}

fn refuse(message: &str) -> CoreError {
    CoreError::new(Code::NotAllowed, message)
}

fn nonempty<'a>(env: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    env.get(name).map(String::as_str).filter(|v| !v.is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BearerKind {
    Work,
    Assistant,
    Run,
    Enforcement,
}

impl BearerKind {
    pub fn of(token: &str) -> Option<Self> {
        let prefix = token.get(..4)?;
        Some(match prefix {
            "pwg_" => Self::Work,
            "pag_" => Self::Assistant,
            "prg_" => Self::Run,
            "pet_" => Self::Enforcement,
            _ => return None,
        })
    }
    fn stored(self) -> &'static str {
        match self {
            Self::Work => "work",
            Self::Assistant => "assistant",
            Self::Run => "run",
            Self::Enforcement => "enforcement",
        }
    }
}

/// A live grant: its row is unrevoked and unexpired, and the kind matches the prefix.
#[derive(Clone, Debug, PartialEq)]
pub struct Bearer {
    pub kind: BearerKind,
    /// The task a work grant is bound to, or the turn an assistant or run grant is.
    pub task_id: String,
    /// The conversation or run an assistant or run grant is bound to.
    pub scope_id: String,
}

/// The workflow step a task runs (`StepRow` identity).
#[derive(Clone, Debug, PartialEq)]
pub struct StepRef {
    pub step_id: String,
    pub attempt: i64,
    pub branch: String,
}

/// What the table asks of the rest of the system (the core's side of every verdict).
pub trait Ports {
    fn executor_session(&self) -> bool;
    /// The live grant `token` names, or `None` when it is malformed, unknown, expired or revoked.
    fn bearer(&self, token: &str) -> Option<Bearer>;
    /// `requireWorkScope`: is `id` inside the subtree the work grant owns (`review`: strictly below)?
    fn in_scope(&self, token: &str, id: &str, review: bool) -> bool;
    /// `callerRunParticipant`: the caller is a verified participant of a run (S6).
    fn run_participant(&self) -> bool {
        false
    }
    /// The store half of `verifiedStepWorker`: the workflow step task `id` runs, unless the
    /// task is an orchestrator turn.
    fn step_of(&self, _id: &str) -> Option<StepRef> {
        None
    }
    fn run_operation(&self, _token: &str, _op: &str, _params: &Value) -> Result<(), CoreError> {
        Ok(())
    }
    /// `assertCanvasCall` for an executor session (S6.C).
    fn canvas(&self, _op: &str, _params: &Value) -> Result<(), CoreError> {
        Ok(())
    }
}

pub struct Caller<'a> {
    pub env: &'a HashMap<String, String>,
    pub ports: &'a dyn Ports,
    pub grants: &'a dyn GrantHook,
}

impl Caller<'_> {
    /// The core's verdict on `token`, combined with the hook's through `resolve_grant`.
    fn bearer_ok(&self, token: &str, op: &str, params: &Value) -> Option<Bearer> {
        let known = BearerKind::of(token).is_some();
        let bearer = self.ports.bearer(token);
        let target = GrantTarget {
            run_id: bearer
                .as_ref()
                .filter(|b| b.kind == BearerKind::Run)
                .map(|b| b.scope_id.clone())
                .or_else(|| text(params, &["runId", "run_id", "run"])),
            task_id: text(params, &["id", "taskId"]),
        };
        let decision = self.grants.authorize(token, op, &target);
        resolve_grant(bearer.is_some(), known, &decision)
            .then_some(bearer)
            .flatten()
    }

    /// May this caller invoke `op`? `Err` is the reply, with no effect.
    pub fn check(&self, op: &str, params: &Value) -> Result<(), CoreError> {
        let env = self.env;
        if let Some(token) = nonempty(env, "PACER_ASSISTANT_GRANT") {
            return self.assistant(token, op, params);
        }
        let orchestrator = env.get("PACER_ROLE").is_some_and(|r| r == "orchestrator");
        if let Some(token) = nonempty(env, "PACER_RUN_GRANT") {
            return self.run_grant(token, op, params);
        }
        if orchestrator {
            // No live `prg_`: never the operator, never an executor (M1).
            if RUN_GRANT_OPS.contains(&op) || (is_run_read_op(op) && self.ports.run_participant()) {
                return Err(refuse(
                    "PACER_ROLE=orchestrator requires a live PACER_RUN_GRANT",
                ));
            }
            return Err(refuse(
                "PACER_ROLE=orchestrator: only run-grant operations are allowed on this turn.",
            ));
        }
        // A step worker reports on its own step with its attempt credential. Anything that does
        // not verify falls through to the refusals below.
        if STEP_SELF_OPS.contains(&op)
            && let Some(step) = self.verified_step_worker(op, params)
        {
            if op == "question.ask" && !question_stays_on_step(&step, params) {
                return Err(refuse("A step worker may ask only about its own step"));
            }
            return Ok(());
        }
        if let Some(token) = nonempty(env, "PACER_WORK_GRANT") {
            return self.work_grant(token, op, params);
        }
        if let Some(token) = nonempty(env, "PACER_ENFORCEMENT_TOKEN") {
            return self.enforcement(token, op, params);
        }
        if op == "dispatch.enforcement.denied" {
            return Err(refuse("An enforcement identity is required"));
        }
        if env.get("PACER_ROLE").is_some_and(|r| r == "executor") || self.ports.executor_session() {
            return self.executor(op, params);
        }
        Ok(())
    }

    /// `verifiedStepWorker`: an executor session whose every credential is live and names
    /// `PACER_TASK_ID`, and that task runs a workflow step.
    fn verified_step_worker(&self, op: &str, params: &Value) -> Option<StepRef> {
        let env = self.env;
        let id = nonempty(env, "PACER_TASK_ID")?;
        let grant = nonempty(env, "PACER_WORK_GRANT");
        let token = nonempty(env, "PACER_ENFORCEMENT_TOKEN");
        if grant.is_none() && token.is_none() {
            return None;
        }
        if nonempty(env, "PACER_RUN_GRANT").is_some()
            || nonempty(env, "PACER_ASSISTANT_GRANT").is_some()
            || env.get("PACER_ROLE").is_some_and(|r| r == "orchestrator")
        {
            return None;
        }
        let executor =
            env.get("PACER_ROLE").is_some_and(|r| r == "executor") || self.ports.executor_session();
        if !executor {
            return None;
        }
        for (credential, kind) in [(token, BearerKind::Enforcement), (grant, BearerKind::Work)] {
            if let Some(credential) = credential {
                let bearer = self
                    .bearer_ok(credential, op, params)
                    .filter(|b| b.kind == kind)?;
                if bearer.task_id != id {
                    return None;
                }
            }
        }
        self.ports.step_of(id)
    }

    fn assistant(&self, token: &str, op: &str, params: &Value) -> Result<(), CoreError> {
        let Some(grant) = self
            .bearer_ok(token, op, params)
            .filter(|b| b.kind == BearerKind::Assistant)
        else {
            return Err(refuse(
                if BearerKind::of(token) == Some(BearerKind::Assistant) {
                    "Expired or revoked assistant grant"
                } else {
                    "Invalid assistant grant"
                },
            ));
        };
        if op != "assistant.tool" {
            return Err(refuse("An assistant grant runs assistant.tool only."));
        }
        match params.get("turnId").and_then(Value::as_str) {
            Some(turn) if !turn.is_empty() => {
                if turn == grant.task_id {
                    Ok(())
                } else {
                    Err(refuse("This assistant grant belongs to another turn."))
                }
            }
            _ => Err(CoreError::new(Code::InvalidInput, "turnId is required")),
        }
    }

    fn run_grant(&self, token: &str, op: &str, params: &Value) -> Result<(), CoreError> {
        let allowed = RUN_GRANT_OPS.contains(&op) || is_run_read_op(op);
        if !allowed {
            return Err(refuse(
                "PACER_ROLE=orchestrator: only run-grant operations are allowed on this turn.",
            ));
        }
        let Some(bearer) = self
            .bearer_ok(token, op, params)
            .filter(|b| b.kind == BearerKind::Run)
        else {
            return Err(refuse("Expired or revoked run grant"));
        };
        self.mismatch(&bearer)?;
        self.ports.run_operation(token, op, params)
    }

    fn mismatch(&self, bearer: &Bearer) -> Result<(), CoreError> {
        match nonempty(self.env, "PACER_TASK_ID") {
            Some(id) if !bearer.task_id.is_empty() && id != bearer.task_id => {
                Err(refuse("Credential does not match the task identity"))
            }
            _ => Ok(()),
        }
    }

    fn work_grant(&self, token: &str, op: &str, params: &Value) -> Result<(), CoreError> {
        let Some(bearer) = self
            .bearer_ok(token, op, params)
            .filter(|b| b.kind == BearerKind::Work)
        else {
            return Err(refuse("Expired or revoked work grant"));
        };
        self.mismatch(&bearer)?;
        if is_run_read_op(op)
            && (self.ports.run_participant() || self.ports.step_of(&bearer.task_id).is_some())
        {
            return Ok(());
        }
        if op == "dispatch.enforcement.denied" {
            return Err(refuse("An enforcement identity is required"));
        }
        // The CLI guard ran first in TS: a delegated task never launches work onward.
        if LAUNCH_OPS.contains(&op) {
            return Err(refuse(EXECUTOR_DELEGATE_ERROR));
        }
        if op == "task.review" {
            self.review_scope(token, params)?;
        }
        if WORK_GRANT_PASS_OPS.contains(&op)
            || WORK_GRANT_CANVAS_OPS.contains(&op)
            || PLUGIN_CALL_OPS.contains(&op)
        {
            return Ok(());
        }
        if !WORK_GRANT_OPS.contains(&op) {
            return Err(refuse("Operation is not allowed by this work grant"));
        }
        if op == "dispatch.child" {
            return Ok(());
        }
        let Some(id) = params.get("id").and_then(Value::as_str) else {
            return Err(CoreError::new(Code::InvalidInput, "Task id is required"));
        };
        if self
            .ports
            .in_scope(token, id, WORK_GRANT_REVIEW_OPS.contains(&op))
        {
            Ok(())
        } else {
            Err(refuse("Operation is outside the delegated subtree"))
        }
    }

    /// F4: an executor may accept or reject only a child inside its own work grant.
    fn review_scope(&self, token: &str, params: &Value) -> Result<(), CoreError> {
        if matches!(
            params.get("verdict").and_then(Value::as_str),
            Some("send_back" | "retry")
        ) {
            return Err(refuse(TASK_REVIEW_VARIANTS_REFUSAL));
        }
        match params.get("id").and_then(Value::as_str) {
            Some(id) if !id.is_empty() && self.ports.in_scope(token, id, true) => Ok(()),
            _ => Err(refuse(TASK_REVIEW_REFUSAL)),
        }
    }

    fn enforcement(&self, token: &str, op: &str, params: &Value) -> Result<(), CoreError> {
        let Some(bearer) = self
            .bearer_ok(token, op, params)
            .filter(|b| b.kind == BearerKind::Enforcement)
        else {
            return Err(refuse("Expired or revoked enforcement token"));
        };
        self.mismatch(&bearer)?;
        if is_run_read_op(op) {
            return if enforcement_participant_read(
                self.env,
                op,
                self.ports.run_participant() || self.ports.step_of(&bearer.task_id).is_some(),
            ) {
                Ok(())
            } else {
                Err(refuse(
                    "Enforcement identity only reports a native child denial",
                ))
            };
        }
        if op == "dispatch.enforcement.denied" {
            return Ok(());
        }
        Err(refuse(
            "Enforcement identity only reports a native child denial",
        ))
    }

    /// An executor session with no bearer: by `PACER_ROLE=executor` or a task worktree cwd.
    fn executor(&self, op: &str, params: &Value) -> Result<(), CoreError> {
        let env = self.env;
        if upgrade_op(op) {
            return Err(refuse(UPGRADE_REFUSAL));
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
        if workflow_management_op(op) {
            if is_run_read_op(op) && self.ports.run_participant() {
                return Ok(());
            }
            return Err(refuse(WORKFLOW_OPS_REFUSAL));
        }
        let message = match op {
            "step.retry" | "step.skip" | "question.answer" => Some(
                "PACER_ROLE=executor: answering workflow questions and retrying or skipping steps are for the person and the planner.",
            ),
            "plugin.enable" => Some(
                "PACER_ROLE=executor: enabling a plugin, and granting it access, is for the person; a plugin they turned off stays off.",
            ),
            "plugin.disable" | "plugin.remove" => Some(
                "PACER_ROLE=executor: turning plugins off or removing them is for the person; a check plugin that is off no longer holds a board back.",
            ),
            "plugin.tool.allow" => Some(
                "PACER_ROLE=executor: allowing planner sessions to use plugin tools and commands is for the person.",
            ),
            "dispatch.explain" => Some(
                "PACER_ROLE=executor: route explanations are for planners and people; executors do not choose where work goes.",
            ),
            "files.search" => Some(
                "PACER_ROLE=executor: file search over registered repositories is for planners and people; work in your own worktree.",
            ),
            "issue.import" | "issue.search" => Some(
                "PACER_ROLE=executor: issue import is for planners and people starting tasks; executors work from their brief.",
            ),
            "machine.set" | "machine.rotate" => Some(
                "PACER_ROLE=executor: renaming or rotating this machine is for the operator, not executor sessions.",
            ),
            "discovery.set" | "discovery.respond" | "discovery.network.set" => Some(
                "PACER_ROLE=executor: pairing and LAN discovery settings are for the operator, not executor sessions.",
            ),
            "task.clean" | "task.prune" => Some(
                "PACER_ROLE=executor: cleaning or pruning tasks, their worktrees and archives is for the person, not executor sessions.",
            ),
            "task.hand_back" => Some(
                "PACER_ROLE=executor: handing a taken-over task back is for the person driving it.",
            ),
            "notifications.test"
            | "notifications.ack"
            | "notifications.request"
            | "notifications.health"
            | "setup.skip" => Some(
                "PACER_ROLE=executor: notification prompts and the setup skip are for people, not executor sessions.",
            ),
            "agent.undo" | "agent.connect" | "agent.disconnect" => Some(
                "PACER_ROLE=executor: connecting, disconnecting or undoing agent integrations rewrites real agent folders; it is for the operator, not executor sessions.",
            ),
            _ => None,
        };
        if let Some(message) = message {
            return Err(refuse(message));
        }
        if op.starts_with("plugin.ui.") || op.starts_with("plugin.settings.") {
            return Err(refuse(
                "PACER_ROLE=executor: plugin UI and settings are for the app and the operator, not executor sessions.",
            ));
        }
        if PLUGIN_CALL_OPS.contains(&op) {
            return Err(refuse(
                "PACER_ROLE=executor: an executor calls plugin tools and commands with its work grant.",
            ));
        }
        if op == "task.review" {
            if matches!(
                params.get("verdict").and_then(Value::as_str),
                Some("send_back" | "retry")
            ) {
                return Err(refuse(TASK_REVIEW_VARIANTS_REFUSAL));
            }
            // No work grant here (the bearer branch took those): an executor reviews nothing.
            return Err(refuse(TASK_REVIEW_REFUSAL));
        }
        if op == "task.ask" {
            let own = nonempty(env, "PACER_TASK_ID");
            if own.is_none() || params.get("id").and_then(Value::as_str) != own {
                return Err(refuse("pacer ask works only inside a delegated task"));
            }
        }
        if op == "config.set" && params.get("key").and_then(Value::as_str) == Some("planner") {
            return Err(refuse(
                "PACER_ROLE=executor: changing the planner with config.set connects real agent folders; run it outside a delegated task.",
            ));
        }
        if op.starts_with("canvas.") {
            self.ports.canvas(op, params)?;
        }
        // FIX21: the API refuses what the CLI guard already did.
        if matches!(op, "dispatch.submit" | "dispatch.retry") {
            return Err(refuse(GRANT_REQUIRED));
        }
        if env.get("PACER_ROLE").is_some_and(|r| r == "executor") && op.starts_with("dispatch.") {
            return Err(refuse(GRANT_REQUIRED));
        }
        if LAUNCH_OPS.contains(&op) {
            return Err(refuse(EXECUTOR_DELEGATE_ERROR));
        }
        Ok(())
    }
}

fn text(params: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| params.get(*k).and_then(Value::as_str))
        .map(str::to_owned)
}

/// `enforcementParticipantRead`: a strict step reads its run with only its enforcement token.
/// A work, run or assistant grant is a different credential and never takes this path.
pub fn enforcement_participant_read(
    env: &HashMap<String, String>,
    op: &str,
    participant: bool,
) -> bool {
    nonempty(env, "PACER_ENFORCEMENT_TOKEN").is_some()
        && nonempty(env, "PACER_WORK_GRANT").is_none()
        && nonempty(env, "PACER_RUN_GRANT").is_none()
        && nonempty(env, "PACER_ASSISTANT_GRANT").is_none()
        && env.get("PACER_ROLE").is_some_and(|r| r == "executor")
        && is_run_read_op(op)
        && participant
}

/// The grant store and the filesystem: the default [`Ports`].
pub struct StoreCaller<'a> {
    pub ctx: &'a Ctx,
    pub cwd: PathBuf,
}

impl StoreCaller<'_> {
    /// The task still runs and `attempt` is its current one.
    fn running_attempt(&self, task: &str, attempt: i64) -> bool {
        let Ok(mut store) = pacer_store::TaskStore::open(&self.ctx.pacer_home) else {
            return false;
        };
        let Some(record) = store.read(task).ok().flatten() else {
            return false;
        };
        let attempts = record["attempts"].as_array().map_or(0, Vec::len) as i64;
        record["state"] == "running" && attempt == attempts + 1
    }

    fn db(&self) -> Option<rusqlite::Connection> {
        let path = self.ctx.pacer_home.join("state").join("tasks.db");
        rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()
    }
}

impl Ports for StoreCaller<'_> {
    fn run_participant(&self) -> bool {
        self.db().is_some_and(|db| {
            pacer_workflow_run::participant::caller(self.ctx, &db)
                .ok()
                .flatten()
                .is_some()
        })
    }

    fn run_operation(&self, token: &str, op: &str, params: &Value) -> Result<(), CoreError> {
        let mut ctx = self.ctx.clone();
        ctx.env.insert("PACER_RUN_GRANT".into(), token.into());
        pacer_workflow_run::grant::authorize(&ctx, op, params).map(|_| ())
    }

    fn executor_session(&self) -> bool {
        let providers = || {
            pacer_config::strategy::load_strategy(&self.ctx.pacer_home)
                .ok()
                .and_then(|s| {
                    s.get("providers")?
                        .as_object()
                        .map(|m| m.keys().cloned().collect())
                })
                .unwrap_or_default()
        };
        if pacer_lifecycle::files_search::executor_session(self.ctx, &self.cwd, providers) {
            return true;
        }
        // The process cwd is canonical (`/private/var/...`); the home may be spelled through a link.
        let Ok(home) = self.ctx.pacer_home.canonicalize() else {
            return false;
        };
        if home == self.ctx.pacer_home {
            return false;
        }
        let mut real = self.ctx.clone();
        real.pacer_home = home;
        pacer_lifecycle::files_search::executor_session(&real, &self.cwd, providers)
    }

    fn bearer(&self, token: &str) -> Option<Bearer> {
        let kind = BearerKind::of(token)?;
        let hex = token.get(4..)?;
        if hex.len() != 64
            || !hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return None;
        }
        let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
        let db = self.db()?;
        if kind == BearerKind::Run {
            let grant = pacer_workflow_run::grant::verify(&db, token, self.ctx.now).ok()??;
            return Some(Bearer {
                kind,
                task_id: pacer_workflow_run::grant::task_id(&db, &grant)
                    .ok()?
                    .unwrap_or_default(),
                scope_id: grant.run_id,
            });
        }
        if kind == BearerKind::Enforcement {
            // `authorizeEnforcementToken`: its own table, a running task on this attempt, strict.
            let (task, attempt, expires, revoked): (String, i64, f64, i64) = db
                .query_row(
                    "SELECT task_id, attempt, expires, revoked FROM enforcement_tokens WHERE hash=?1",
                    [&hash],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .ok()?;
            if revoked != 0 || expires <= self.ctx.now || !self.running_attempt(&task, attempt) {
                return None;
            }
            let options: String = db
                .query_row(
                    "SELECT options FROM work_nodes WHERE task_id=?1",
                    [&task],
                    |r| r.get(0),
                )
                .ok()?;
            let strict = serde_json::from_str::<Value>(&options)
                .ok()
                .is_some_and(|o| o["delegationEnforcement"] == "strict");
            return strict.then_some(Bearer {
                kind,
                task_id: task,
                scope_id: String::new(),
            });
        }
        let (stored, task, scope, attempt, expires, revoked): (String, String, String, i64, f64, i64) = db
            .query_row(
                "SELECT kind, task_id, conversation_id, attempt, expires, revoked FROM work_grants WHERE hash=?1",
                [&hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .ok()?;
        if stored != kind.stored() || revoked != 0 || expires <= self.ctx.now {
            return None;
        }
        if kind == BearerKind::Work && !self.running_attempt(&task, attempt) {
            return None;
        }
        Some(Bearer {
            kind,
            task_id: task,
            scope_id: scope,
        })
    }

    fn step_of(&self, id: &str) -> Option<StepRef> {
        let db = self.db()?;
        let kind: Option<String> = db
            .query_row(
                "SELECT json_extract(record, '$.kind') FROM tasks WHERE id=?1 AND json_valid(record)",
                [id],
                |r| r.get(0),
            )
            .ok()?;
        if kind.as_deref() == Some("orchestrate") {
            return None;
        }
        db.query_row(
            "SELECT step_id, attempt, branch FROM workflow_steps WHERE task_id=?1 ORDER BY attempt DESC LIMIT 1",
            [id],
            |r| {
                Ok(StepRef {
                    step_id: r.get(0)?,
                    attempt: r.get(1)?,
                    branch: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                })
            },
        )
        .ok()
    }

    fn in_scope(&self, token: &str, id: &str, review: bool) -> bool {
        let Some(caller) = self.bearer(token) else {
            return false;
        };
        let Some(db) = self.db() else {
            return false;
        };
        let mut cursor = Some(id.to_owned());
        let mut seen = std::collections::HashSet::new();
        while let Some(node) = cursor.take() {
            if !seen.insert(node.clone()) {
                break;
            }
            if node == caller.task_id {
                return !(review && id == caller.task_id);
            }
            cursor = db
                .query_row(
                    "SELECT parent_id FROM work_nodes WHERE task_id=?1",
                    [&node],
                    |r| r.get::<_, Option<String>>(0),
                )
                .ok()
                .flatten();
        }
        false
    }
}

/// `questionStaysOnStep`: no run, and nothing that differs from the worker's own step row.
fn question_stays_on_step(step: &StepRef, params: &Value) -> bool {
    let differs = |key: &str, own: Value| params.get(key).is_some_and(|v| *v != own);
    // An unbranched step has no branch at all (TS `undefined`): any `branch` key, `null`
    // included, differs from it.
    let branch_ok = if step.branch.is_empty() {
        params.get("branch").is_none()
    } else {
        !differs("branch", Value::from(step.branch.clone()))
    };
    params.get("runId").is_none()
        && !differs("stepId", Value::from(step.step_id.clone()))
        && !differs("attempt", Value::from(step.attempt))
        && branch_ok
}

/// The HTTP door's gate for a scoped bearer: liveness, the `client.*` refusal and the table.
/// `None`: the bearer is not a live grant, so the caller answers 401 (core off) or leaves the
/// verdict to the core. `Some(Err)`: refused (403).
///
/// With the core off the door acts on the refusal. It calls this twice: `serve/scoped.rs` with the
/// request's own params, for every operation `scoped::handles`, and `serve/mod.rs` with null params
/// for the rest. An operation whose verdict needs its params must therefore be in `scoped::handles`.
/// With the core on the door acts on liveness only: the core has the last word.
pub fn http_grant_gate(
    ports: &dyn Ports,
    grants: &dyn GrantHook,
    bearer: &str,
    op: &str,
    params: &Value,
) -> Option<Result<(), CoreError>> {
    let known = BearerKind::of(bearer).is_some();
    let live = ports.bearer(bearer);
    let decision = grants.authorize(bearer, op, &GrantTarget::default());
    if !resolve_grant(live.is_some(), known, &decision) {
        return None;
    }
    let mut env = HashMap::new();
    let name = match live.as_ref().map(|b| b.kind) {
        Some(BearerKind::Work) => "PACER_WORK_GRANT",
        Some(BearerKind::Assistant) => "PACER_ASSISTANT_GRANT",
        Some(BearerKind::Run) => "PACER_RUN_GRANT",
        Some(BearerKind::Enforcement) => "PACER_ENFORCEMENT_TOKEN",
        None => return None,
    };
    env.insert(name.to_owned(), bearer.to_owned());
    if let Some(identity) = &live {
        if !identity.task_id.is_empty() {
            env.insert("PACER_TASK_ID".into(), identity.task_id.clone());
        }
        if identity.kind != BearerKind::Run {
            env.insert("PACER_ROLE".into(), "executor".into());
        }
    }
    if op.starts_with("client.") {
        return Some(Err(refuse(
            "client operations are not available to a scoped grant",
        )));
    }
    let caller = Caller {
        env: &env,
        ports,
        grants,
    };
    Some(caller.check(op, params))
}

/// The door's one call: the caller's own environment, the grant store, no hook (S1 compiles none).
pub fn door_check(
    ctx: &Ctx,
    env: &HashMap<String, String>,
    op: &str,
    params: &Value,
) -> Result<(), CoreError> {
    let ports = StoreCaller {
        ctx,
        cwd: std::env::current_dir().unwrap_or_default(),
    };
    Caller {
        env,
        ports: &ports,
        grants: &pacer_hooks::NoopGrant,
    }
    .check(op, params)
}

#[cfg(test)]
#[path = "caller_role/tests.rs"]
mod tests;
