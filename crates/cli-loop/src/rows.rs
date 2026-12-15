//! The table rows of the core-loop read verbs. `pacer-cli-verbs` lists them in help order.
//! The usage text stays the one the TypeScript CLI printed; the flags and arguments drive the
//! parser.
use crate::{lifecycle, limits, route, status, tasks};
use pacer_cli_kit::{
    roles::RoleSet,
    table::{Group, Op, Verb, exit},
};

const STATUS_JSON: &str =
    "status: generatedAt, strategy, planner, mode, disabled, calendarPace, providers, executors.";
const LINE_JSON: &str = "status --line --json: online, planner, agent, usedPct, pacePct, verdict, resetsAt, running, attention, mode.";
const ROUTE_JSON: &str = "route: kind, ranked, excluded.";
const DELEGATE_JSON: &str = "delegate: task_id, title, goal, state, kind, placement, queue, attempts, result (the task summary; warnings when the brief drew any).";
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

pub const DELEGATE: Verb = Verb::new(
    &["delegate"],
    Group::CoreLoop,
    "create and route a task",
    RoleSet::PERSON,
)
.text("[--title <text>] [--brief-file <path|->] [--goal <text>] [--repo <dir>] [--kind <k>] [--scope <s>] [--acceptance <cmd>] [--acceptance-timeout-min <n>] [--acceptance-pipefail] [--constraints <s>] [--context <s>] [--executor <id>] [--difficulty <simple|standard|complex>] [--model <id>] [--timeout-min <n>] [--wait] [--json] [--force] [--worktree current|new|auto] [--worktree-base default|head] [--worktree-reason <text>] [--interactive] [--group <name>]")
.flags(lifecycle::DELEGATE_FLAGS)
.op(Op::Call("task.delegate"))
.native(lifecycle::delegate)
.exit(&[exit("failed", 1), exit("service_not_running", 1)])
.json_fields(&[DELEGATE_JSON]);

pub const WAIT: Verb = Verb::new(
    &["wait"],
    Group::CoreLoop,
    "wait for a task to settle (default 600, max 3000); exit 2 on timeout",
    RoleSet::PERSON,
)
.text("<task-id> [--timeout <seconds>] [--json]")
.args(lifecycle::WAIT_ARGS)
.flags(lifecycle::WAIT_FLAGS)
.op(Op::Call("task.wait"))
.native(lifecycle::wait)
.exit(&[exit("timeout", 2), exit("service_not_running", 1)]);

pub const STOP: Verb = Verb::new(
    &["stop"],
    Group::CoreLoop,
    "stop a running task",
    RoleSet::PERSON.or(RoleSet::RUN_GRANT),
)
.text("<task-id> [--json]")
.args(lifecycle::STOP_ARGS)
.flags(lifecycle::JSON_FLAG)
.op(Op::Call("task.stop"))
.native(lifecycle::stop);

pub const RETRY: Verb = Verb::new(
    &["retry"],
    Group::CoreLoop,
    "re-delegate a task's stored brief",
    RoleSet::PERSON,
)
.text("<task-id> [--executor <id>] [--json]")
.args(lifecycle::RETRY_ARGS)
.flags(lifecycle::RETRY_FLAGS)
.op(Op::Call("task.retry"))
.native(lifecycle::retry);
