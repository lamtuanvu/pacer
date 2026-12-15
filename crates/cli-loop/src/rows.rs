//! The table rows of the core-loop read verbs. `pacer-cli-verbs` lists them in help order.
//! The usage text stays the one the TypeScript CLI printed; the flags and arguments drive the
//! parser.
use crate::{limits, route, status, tasks};
use pacer_cli_kit::{
    roles::RoleSet,
    table::{Group, Op, Verb, exit},
};

const STATUS_JSON: &str =
    "status: generatedAt, strategy, planner, mode, disabled, calendarPace, providers, executors.";
const LINE_JSON: &str = "status --line --json: online, planner, agent, usedPct, pacePct, verdict, resetsAt, running, attention, mode.";
const ROUTE_JSON: &str = "route: kind, ranked, excluded.";
const TASK_JSON: &str = "tasks <id>, wait, stop, retry: task_id, state, kind, requested_executor, placement, attempts, result, review, resolved.";

pub const STATUS: Verb = Verb::new(
    &["status"],
    Group::CoreLoop,
    "budget status (default: text report)",
    RoleSet::PERSON,
)
.text("[--line | --json | --hook <planner>]")
.hook(pacer_cli_kit::table::HookKind::UserPlanner)
.flags(status::FLAGS)
.op(Op::Call("routing.status"))
.native(status::status)
.json_fields(&[STATUS_JSON, LINE_JSON]);

pub const ROUTE: Verb = Verb::new(
    &["route"],
    Group::CoreLoop,
    "executors pacer would use, in order (default repo: current directory)",
    RoleSet::PERSON,
)
.text("[kind] [--repo <path-or-key>] [--difficulty <d>] [--json] | --explain [--repo <r>] [--kind <k>] [--goal <text> | --goal-file <path>] [--executor <id>] [--via delegate|dispatch] [--json]")
.args(route::ARGS)
.flags(route::FLAGS)
.op(Op::Call("routing.route"))
.native(route::route)
.json_fields(&[ROUTE_JSON]);

pub const TASKS: Verb = Verb::new(
    &["tasks"],
    Group::CoreLoop,
    "recent tasks; --include-run-steps adds workflow step tasks",
    RoleSet::PERSON,
)
.text("[<task-id>] [--all] [--json] [--include-run-steps]")
.args(tasks::ARGS)
.flags(tasks::FLAGS)
.op(Op::Call("task.list"))
.native(tasks::tasks)
.json_fields(&[TASK_JSON]);

pub const LIMITS: Verb = Verb::new(
    &["limits"],
    Group::CoreLoop,
    "inspect or refresh account usage",
    RoleSet::PERSON,
)
.text("check [--json] | refresh [account] [--json]")
.args(limits::ARGS)
.flags(limits::FLAGS)
.op(Op::Call("limits.check"))
.native(limits::limits)
.exit(&[exit("refresh failed", 1)]);
