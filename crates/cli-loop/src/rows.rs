//! The table rows of the core-loop read verbs. `pacer-cli-verbs` lists them in help order.
//! The usage text stays the one the TypeScript CLI printed; the flags and arguments drive the
//! parser.
use crate::{
    clean, config, dispatch, lifecycle, limits, prune, report, review, route, status, tasks,
};
use pacer_cli_kit::{
    roles::RoleSet,
    table::{Group, Op, Verb, exit},
};

const STATUS_JSON: &str =
    "status: generatedAt, strategy, planner, mode, disabled, calendarPace, providers, executors.";
const LINE_JSON: &str = "status --line --json: online, planner, agent, usedPct, pacePct, verdict, resetsAt, running, attention, mode.";
const ROUTE_JSON: &str = "route: kind, ranked, excluded.";
const DELEGATE_JSON: &str = "delegate: task_id, title, goal, state, kind, placement, queue, attempts, result (the task summary; warnings when the brief drew any).";
const REVIEW_JSON: &str = "review: the result of the verdict (task, retry when the verdict started one; merge and resolution_task on a merge conflict).";
const REQUEST_JSON: &str = "task request-review: task.";
const PRUNE_JSON: &str = "tasks prune: dryRun, bytesSaved, workingSetBytes, tasks (id, archivePath, files, bytes, bytesSaved).";
const CLEAN_JSON: &str = "clean: removed, kept (id, reason), worktree_bytes (id, bytes).";
const TASK_JSON: &str = "tasks <id>, wait, stop, retry: task_id, state, kind, requested_executor, placement, attempts, result, review, resolved.";

pub const STATUS: Verb = Verb::new(
    &["status"],
    Group::CoreLoop,
    "budget status (default: text report)",
    RoleSet::PERSON,
)
.text("[--line [--width N] [--no-color] [--json] | --json | --hook <planner>]")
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

pub const REVIEW: Verb = Verb::new(
    &["review"],
    Group::CoreLoop,
    "record a review",
    RoleSet::PERSON.or(RoleSet::WORK).or(RoleSet::RUN_GRANT),
)
.text("<task-id> --accept|--reject|--send-back|--retry-on <executor> [--note <text>] [--kind <k>] [--json]")
.args(review::REVIEW_ARGS)
.flags(review::REVIEW_FLAGS)
.op(Op::Call("task.review"))
.native(review::review)
.exit(&[exit("merge conflict", 1), exit("service_not_running", 1)])
.json_fields(&[REVIEW_JSON]);

pub const REQUEST_REVIEW: Verb = Verb::new(
    &["task", "request-review"],
    Group::CoreLoop,
    "request a human decision",
    RoleSet::PERSON,
)
.text("<task-id> --note <text> [--expect-rev <n>] [--json]")
.args(review::REQUEST_ARGS)
.flags(review::REQUEST_FLAGS)
.op(Op::Call("task.request_review"))
.native(review::request_review)
.json_fields(&[REQUEST_JSON]);

pub const DISMISS: Verb = Verb::new(
    &["dismiss"],
    Group::CoreLoop,
    "hide settled tasks",
    RoleSet::PERSON,
)
.text("<task-id...>")
.args(review::DISMISS_ARGS)
.flags(review::DISMISS_FLAGS)
.op(Op::Call("task.dismiss"))
.native(review::dismiss)
.exit(&[exit("a task id is unknown", 2)]);

pub const ANSWER: Verb = Verb::new(
    &["answer"],
    Group::CoreLoop,
    "answer a question; resumes the session or retries",
    RoleSet::PERSON.or(RoleSet::RUN_GRANT),
)
.text("<task|question> \"<text>\" [--note <text>] [--expect-rev <n>] [--json] [--]")
.args(review::ANSWER_ARGS)
.flags(review::ANSWER_FLAGS)
.op(Op::Call("task.answer"))
.native(review::answer)
.exit(&[exit("service_not_running", 1)]);

pub const SEND: Verb = Verb::new(
    &["send"],
    Group::CoreLoop,
    "deliver a message into a running interactive lane's live terminal",
    RoleSet::PERSON,
)
.text("<task> \"<message>\" [--force] [--json]")
.args(review::SEND_ARGS)
.flags(review::SEND_FLAGS)
.op(Op::Call("task.send"))
.native(review::send)
.exit(&[exit("service_not_running", 1)]);

pub const PRUNE: Verb = Verb::new(
    &["tasks", "prune"],
    Group::CoreLoop,
    "archive old settled tasks",
    RoleSet::PERSON,
)
.text("[--dry-run] [--json]")
.args(&[])
.flags(prune::PRUNE_FLAGS)
.op(Op::Call("task.prune"))
.native(prune::prune)
.json_fields(&[PRUNE_JSON]);

pub const RESTORE: Verb = Verb::new(
    &["tasks", "restore"],
    Group::CoreLoop,
    "restore archived artifacts",
    RoleSet::PERSON,
)
.text("<task-id> [--json]")
.args(prune::RESTORE_ARGS)
.flags(prune::RESTORE_FLAGS)
.op(Op::Call("task.restore"))
.native(prune::restore)
.json_fields(&[TASK_JSON]);

pub const CLEAN: Verb = Verb::new(
    &["clean"],
    Group::CoreLoop,
    "remove worktrees of reviewed or dismissed tasks (branches stay)",
    RoleSet::PERSON,
)
.text("[--dry-run] [--force] [--json]")
.args(&[])
.flags(clean::FLAGS)
.op(Op::Call("task.clean"))
.native(clean::clean)
.json_fields(&[CLEAN_JSON]);

pub const REPORT: Verb = Verb::new(
    &["report"],
    Group::CoreLoop,
    "report a delegated task's outcome",
    RoleSet::PERSON,
)
.text("--task <task-id> --outcome done|failed|needs-input|running --summary <text>")
.args(report::REPORT_ARGS)
.flags(report::REPORT_FLAGS)
.native(report::report);

pub const REPORT_LIMIT: Verb = Verb::new(
    &["report-limit"],
    Group::CoreLoop,
    "record an executor limit",
    RoleSet::PERSON,
)
.text("<provider> [--until <unix-seconds>]")
.args(report::LIMIT_ARGS)
.flags(report::LIMIT_FLAGS)
.op(Op::Call("limits.report"))
.native(report::report_limit);

pub const CONFIG: Verb = Verb::new(
    &["config"],
    Group::CoreLoop,
    "read and change settings",
    RoleSet::PERSON,
)
.text("get [key] [--json] | set <key> <value> | migrate")
.args(config::ARGS)
.flags(config::FLAGS)
.op(Op::Call("config.get"))
.native(config::config);

pub const DISPATCH: Verb = Verb::new(
    &["dispatch"],
    Group::CoreLoop,
    "select models and manage scoped work",
    RoleSet::PERSON.or(RoleSet::WORK),
)
.text("preview|submit|child|list|tree|events|wait|review|retry|answer|stop|dependencies|waive|models|refresh|analytics|enforcement|probe|learning-reset ... [--json]")
.args(dispatch::ARGS)
.raw_args()
.native(dispatch::dispatch);
