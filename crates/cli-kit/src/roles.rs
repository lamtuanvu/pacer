//! Who may run which verb. The table's `roles` column is the one allow-list; `gate` applies it in
//! the order the TypeScript dispatcher does, and a verb added without a role set does not compile.
//! The server's caller policy must agree with it: a verb present in only one is a privilege hole.
use crate::{
    env::CliEnv,
    table::{HookKind, Verb},
};

/// A set of caller roles (a small bit set).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleSet(u8);

impl RoleSet {
    /// No grant and no role: the person at the terminal.
    pub const PERSON: Self = Self(1);
    /// A work grant (scoped dispatch).
    pub const WORK: Self = Self(2);
    /// A work grant verified as one workflow step's worker. The server verifies; the CLI lets the
    /// call through when this role is listed and the verb's `form` holds.
    pub const STEP_WORKER: Self = Self(4);
    /// A work grant whose caller is a resolved run participant (reads only). Verified by the server.
    pub const PARTICIPANT: Self = Self(8);
    /// A run grant, or the orchestrator role (which then needs a run grant to reach the service).
    pub const RUN_GRANT: Self = Self(16);
    /// An assistant grant: the MCP server only.
    pub const ASSISTANT: Self = Self(32);
    /// An executor in strict mode with its enforcement token: the guard only.
    pub const EXECUTOR_STRICT: Self = Self(64);
    /// A work grant running one of the canvas commands a design step's prompts use (`form` decides
    /// which; `isGrantCanvasCommand`). The service still decides each call.
    pub const GRANT_CANVAS: Self = Self(128);

    pub const fn or(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    pub const fn has(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

pub const WORK_REFUSAL: &str = "pacer: work grants only allow scoped dispatch commands";
pub const ASSISTANT_REFUSAL: &str = "pacer: an assistant grant only allows the MCP server";
pub const ORCHESTRATOR_REFUSAL: &str = "pacer: orchestrator role only allows review, stop, step result|skip|retry|artifact, run decide|choose|submit-graph|sync|publish|show|list, workflow list|validate, answer, question, ask --type ...";
pub const EXECUTOR_REFUSAL: &str = "Executor client requires a scoped work grant";
pub const ORCHESTRATOR_NO_GRANT: &str = "PACER_ROLE=orchestrator requires a live PACER_RUN_GRANT";

#[derive(Debug, PartialEq, Eq)]
pub enum Gate {
    Allow,
    /// A planner hook under a grant: success, no output, nothing dispatched.
    Silent,
    Refuse(&'static str),
}

const PLANNERS: [&str; 4] = ["claude-code", "codex", "cursor", "opencode"];
const GUARD_PLANNERS: [&str; 3] = ["claude-code", "codex", "cursor"];

/// The exact planner hook commands `pacer install` writes into a planner's settings.
fn is_user_planner_hook(verb: &Verb, rest: &[String]) -> bool {
    if verb.hook != Some(HookKind::UserPlanner) {
        return false;
    }
    let args: Vec<&str> = rest.iter().map(String::as_str).collect();
    match verb.path {
        ["statusline"] => args.is_empty(),
        ["status"] => matches!(args.as_slice(), ["--hook", planner] if PLANNERS.contains(planner)),
        ["msg", "hook"] => {
            matches!(args.as_slice(), [phase, "--planner", planner]
                if ["session", "stop", "prompt"].contains(phase) && ["claude-code", "codex"].contains(planner))
        }
        _ => false,
    }
}

/// `guard --planner <p>` keeps its policy under a grant; strict enforcement is not widened.
fn is_planner_guard(verb: &Verb, rest: &[String], env: &CliEnv) -> bool {
    verb.hook == Some(HookKind::Guard)
        && !env.enforcement_strict
        && matches!(rest, [flag, planner] if flag == "--planner" && GUARD_PLANNERS.contains(&planner.as_str()))
}

/// Only `report` still enters as attempt plumbing: it proves itself with the run directory and
/// the report token (`_session` and `_session-hook` are answered before the table).
fn is_attempt_plumbing(verb: &Verb, env: &CliEnv) -> bool {
    verb.path == ["report"] && env.run_dir.is_some() && env.report_token.is_some()
}

/// Applies the table's roles to this caller, in the order the TypeScript dispatcher does.
/// `rest` is what follows the matched verb path.
pub fn gate(env: &CliEnv, verb: &Verb, rest: &[String]) -> Gate {
    let orchestrator = env.orchestrator();
    if (orchestrator || env.work_grant.is_some())
        && env.assistant_grant.is_none()
        && is_user_planner_hook(verb, rest)
    {
        return Gate::Silent;
    }
    let exempt = is_attempt_plumbing(verb, env) || is_planner_guard(verb, rest, env);
    if env.work_grant.is_some() && !exempt {
        let step = verb.roles.has(RoleSet::STEP_WORKER) && verb.form.is_none_or(|form| form(rest));
        let allowed = verb.roles.has(RoleSet::WORK)
            || (verb.roles.has(RoleSet::EXECUTOR_STRICT) && env.strict_executor())
            || step
            || (verb.roles.has(RoleSet::GRANT_CANVAS) && verb.form.is_none_or(|form| form(rest)))
            || verb.roles.has(RoleSet::PARTICIPANT);
        if !allowed {
            return Gate::Refuse(WORK_REFUSAL);
        }
    }
    if env.assistant_grant.is_some() && !verb.roles.has(RoleSet::ASSISTANT) {
        return Gate::Refuse(ASSISTANT_REFUSAL);
    }
    if !exempt && orchestrator && !verb.roles.has(RoleSet::RUN_GRANT) {
        return Gate::Refuse(ORCHESTRATOR_REFUSAL);
    }
    Gate::Allow
}

/// Whether a caller of this role may run the verb, for tests that walk the whole table.
/// `STEP_WORKER` and `PARTICIPANT` count when the verb lists them.
pub fn permits(role: RoleSet, verb: &Verb) -> bool {
    verb.roles.has(role)
}

/// The `pacer canvas` commands a design step may run under its work grant, each calling only canvas
/// operations the work grant already allows (`isGrantCanvasCommand`): never a comment of its own,
/// sending, closing, restoring, export, project settings or kinds. `rest` is what follows `canvas`,
/// flags included, as the TypeScript read it.
pub fn is_grant_canvas(rest: &[String]) -> bool {
    const COMMANDS: [&str; 13] = [
        "open",
        "create",
        "show",
        "boards",
        "findings",
        "check",
        "screenshot",
        "attach",
        "detach",
        "comments",
        "reply",
        "addressed",
        "wait",
    ];
    let sub = rest.first().map(String::as_str).unwrap_or("");
    COMMANDS.contains(&sub)
        || sub == "board" && matches!(rest.get(1).map(String::as_str), Some("get" | "set"))
}

/// `ask` with a structured flag is the step worker's form; the plain question is the assistant's.
pub fn is_structured_ask(args: &[String]) -> bool {
    const FLAGS: [&str; 7] = [
        "--type",
        "--option",
        "--recommend",
        "--blocks",
        "--artifact",
        "--step",
        "--attempt",
    ];
    args.iter().any(|arg| {
        FLAGS
            .iter()
            .any(|flag| arg == flag || arg.strip_prefix(flag).is_some_and(|r| r.starts_with('=')))
    })
}
