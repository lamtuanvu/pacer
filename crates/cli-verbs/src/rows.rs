//! Every verb form of `pacer`. Rows for verbs that still run in `pacer-core` are `Core` rows with a
//! text syntax; they carry the role set and the exit codes today's verbs have, so help and the
//! role gate cover them from the start. A row moves to `Native` when its piece ports the verb.
use crate::table::{Arg, ErrMap, Flag, Group, Op, Verb, exit};
use crate::{
    roles::{RoleSet as R, is_structured_ask},
    table::HookKind,
    verbs,
};

const P: R = R::PERSON;
const W: R = R::WORK;
const S: R = R::STEP_WORKER;
const PA: R = R::PARTICIPANT;
const RUN: R = R::RUN_GRANT;
const A: R = R::ASSISTANT;
const E: R = R::EXECUTOR_STRICT;

use Group::{Accounts, CoreLoop, Install, Meta, Sessions, Workflow};

const STATUS_JSON: &str =
    "status: generatedAt, strategy, planner, mode, disabled, calendarPace, providers, executors.";
const LINE_JSON: &str = "status --line --json: online, planner, agent, usedPct, pacePct, verdict, resetsAt, running, attention, mode.";
const ROUTE_JSON: &str = "route: kind, ranked, excluded.";
const DELEGATE_JSON: &str = "delegate: TaskRecord (id, createdAt, kind, requestedExecutor, timeoutS, brief, state, attempts, placement; optional runtime fields).";
const TASK_JSON: &str = "tasks <id>, wait, stop, retry: task_id, state, kind, requested_executor, placement, attempts, result, review, resolved.";

const PANEL_PLUGIN: &str = "the Orca panel plugin was removed; manage plugins with `pacer plugin list|enable|disable|remove`";

pub static VERBS: &[Verb] = &[
    // Core loop.
    Verb::new(&["status"], CoreLoop, "budget status (default: text report)", P)
        .text("[--line | --json | --hook <planner>]")
        .hook(HookKind::UserPlanner)
        .json_fields(&[STATUS_JSON, LINE_JSON]),
    Verb::new(&["pause"], CoreLoop, "pause delegation", P)
        .args(verbs::delegation::PAUSE_ARGS)
        .op(Op::Call("delegation.pause"))
        .native(verbs::delegation::pause),
    Verb::new(&["resume"], CoreLoop, "resume delegation", P)
        .op(Op::Call("delegation.resume"))
        .native(verbs::delegation::resume),
    Verb::new(&["route"], CoreLoop, "executors pacer would use, in order (default repo: current directory)", P)
        .text("[kind] [--repo <path-or-key>] [--difficulty <d>] [--json] | --explain [--repo <r>] [--kind <k>] [--goal <text> | --goal-file <path>] [--executor <id>] [--via delegate|dispatch] [--json]")
        .json_fields(&[ROUTE_JSON]),
    Verb::new(&["project", "strategy", "list"], CoreLoop, "list repository executor policies", P)
        .flags(verbs::strategy::PROJECT_LIST_FLAGS)
        .op(Op::Call("project.strategy.list"))
        .native(verbs::strategy::project_list),
    Verb::new(&["project", "strategy", "show"], CoreLoop, "show one repository's executor policy", P)
        .flags(verbs::strategy::PROJECT_SHOW_FLAGS)
        .op(Op::Call("project.strategy.get"))
        .native(verbs::strategy::project_show),
    Verb::new(&["project", "strategy", "set"], CoreLoop, "choose the executors for one repository", P)
        .flags(verbs::strategy::PROJECT_SET_FLAGS)
        .op(Op::Call("project.strategy.set"))
        .native(verbs::strategy::project_set),
    Verb::new(&["project", "strategy", "remove"], CoreLoop, "use the global strategy for one repository", P)
        .flags(verbs::strategy::PROJECT_SHOW_FLAGS)
        .op(Op::Call("project.strategy.remove"))
        .native(verbs::strategy::project_remove),
    Verb::new(&["project", "strategy"], CoreLoop, "repository executor policy", P)
        .text("list | show | set | remove")
        .hidden()
        .native(verbs::strategy::usage),
    Verb::new(&["project"], CoreLoop, "repository executor policy", P)
        .text("strategy list | show | set | remove")
        .hidden()
        .native(verbs::strategy::usage),
    Verb::new(&["delegate"], CoreLoop, "create and route a task", P)
        .text("[--title <text>] [--brief-file <path|->] [--goal <text>] [--repo <dir>] [--kind <k>] [--scope <s>] [--acceptance <cmd>] [--acceptance-timeout-min <n>] [--acceptance-pipefail] [--constraints <s>] [--context <s>] [--executor <id>] [--difficulty <simple|standard|complex>] [--model <id>] [--timeout-min <n>] [--wait] [--json] [--force] [--worktree current|new|auto] [--worktree-base default|head] [--worktree-reason <text>] [--interactive] [--group <name>]")
        .json_fields(&[DELEGATE_JSON]),
    Verb::new(&["wait"], CoreLoop, "wait for a task to settle (default 600, max 3000); exit 2 on timeout", P)
        .text("<task-id> [--timeout <seconds>] [--json]"),
    Verb::new(&["review"], CoreLoop, "record a review", P.or(W).or(RUN))
        .text("<task-id> --accept|--reject|--send-back|--retry-on <executor> [--note <text>] [--kind <k>] [--json]"),
    Verb::new(&["task", "request-review"], CoreLoop, "request a human decision", P)
        .text("<task-id> --note <text> [--expect-rev <n>] [--json]"),
    Verb::new(&["dismiss"], CoreLoop, "hide settled tasks", P).text("<task-id...>"),
    Verb::new(&["tasks", "prune"], CoreLoop, "archive old settled tasks", P).text("[--dry-run] [--json]"),
    Verb::new(&["tasks", "restore"], CoreLoop, "restore archived artifacts", P).text("<task-id> [--json]"),
    Verb::new(&["tasks"], CoreLoop, "recent tasks; --include-run-steps adds workflow step tasks", P)
        .text("[<task-id>] [--all] [--json] [--include-run-steps]")
        .json_fields(&[TASK_JSON]),
    Verb::new(&["stop"], CoreLoop, "stop a running task", P.or(RUN))
        .text("<task-id> [--json]")
        .exit(&[exit("conflict", 1)]),
    Verb::new(&["answer"], CoreLoop, "answer a question; resumes the session or retries", P.or(RUN))
        .text("<task|question> \"<text>\" [--note <text>] [--expect-rev <n>] [--json] [--]"),
    Verb::new(&["send"], CoreLoop, "deliver a message into a running interactive lane's live terminal", P)
        .text("<task> \"<message>\" [--force] [--json]"),
    Verb::new(&["retry"], CoreLoop, "re-delegate a task's stored brief", P).text("<task-id> [--executor <id>] [--json]"),
    Verb::new(&["clean"], CoreLoop, "remove worktrees of reviewed or dismissed tasks (branches stay)", P)
        .text("[--dry-run] [--force] [--json]"),
    Verb::new(&["report"], CoreLoop, "report a delegated task's outcome", P)
        .text("--task <task-id> --outcome done|failed|needs-input|running --summary <text>"),
    Verb::new(&["report-limit"], CoreLoop, "record an executor limit", P).text("<provider> [--until <unix-seconds>]"),
    Verb::new(&["limits"], CoreLoop, "inspect or refresh account usage", P)
        .text("check [--json] | refresh [account] [--json]")
        .exit(&[exit("refresh failed", 1)]),
    Verb::new(&["use"], CoreLoop, "switch strategy (\"default\" is strategy.yaml)", P)
        .args(verbs::strategy::USE_ARG)
        .op(Op::Call("strategy.use"))
        .native(verbs::strategy::use_strategy),
    Verb::new(&["strategy", "list"], CoreLoop, "list strategies and the active one", P)
        .op(Op::Call("strategy.list"))
        .json_errors()
        .native(verbs::strategy::list),
    Verb::new(&["strategy", "show"], CoreLoop, "show one strategy", P)
        .args(verbs::strategy::NAME_ARG)
        .op(Op::Call("strategy.show"))
        .json_errors()
        .native(verbs::strategy::show),
    Verb::new(&["strategy", "preview"], CoreLoop, "validate a draft and compare its routing; writes nothing", P)
        .flags(verbs::strategy::PREVIEW_FLAGS)
        .op(Op::Call("strategy.preview"))
        .json_errors()
        .native(verbs::strategy::preview),
    Verb::new(&["strategy", "save"], CoreLoop, "write a strategy from a draft", P)
        .args(verbs::strategy::NAME_ARG)
        .flags(verbs::strategy::SAVE_FLAGS)
        .op(Op::Call("strategy.save"))
        .json_errors()
        .native(verbs::strategy::save),
    Verb::new(&["strategy", "use"], CoreLoop, "switch strategy", P)
        .args(verbs::strategy::NAME_ARG)
        .op(Op::Call("strategy.use"))
        .json_errors()
        .native(verbs::strategy::strategy_use),
    Verb::new(&["strategy", "rm"], CoreLoop, "delete a strategy that is not active", P)
        .args(verbs::strategy::NAME_ARG)
        .op(Op::Call("strategy.remove"))
        .json_errors()
        .native(verbs::strategy::remove),
    Verb::new(&["strategy", "build"], CoreLoop, "build a strategy with an agent", P)
        .text("[--agent <id>] [--from <name>] [--brief <text>]"),
    Verb::new(&["strategy"], CoreLoop, "inspect, draft and build strategies", P)
        .text("list|show <name>|preview|save <name>|use <name>|rm <name>|build")
        .hidden()
        .json_errors()
        .native(verbs::strategy::usage),
    Verb::new(&["config"], CoreLoop, "read and change settings", P).text("get [key] [--json] | set <key> <value> | migrate"),
    Verb::new(&["dispatch"], CoreLoop, "select models and manage scoped work", P.or(W))
        .text("preview|submit|child|list|tree|events|wait|review|retry|answer|stop|dependencies|waive|models|refresh|analytics|enforcement|probe|learning-reset ... [--json]"),
    Verb::new(&["attachment"], CoreLoop, "draft attachments", P)
        .text("list|upload|remove|download --draft <id> [--file <path>] [--id <id>] [--out <path>] [--json]")
        .args(verbs::attachment::ARGS).flags(verbs::attachment::FLAGS).native(verbs::attachment::attachment),
    Verb::new(&["ask"], CoreLoop, "ask the assistant (executors: record one question and stop the task)", P.or(RUN).or(S))
        .text("\"<question>\" [--scope dispatch|task:<id>|repo:<path>] [--json] | --type <kind> [--option ...] [--recommend] [--blocks] [--artifact] [--step] [--attempt] \"<text>\"")
        .form(is_structured_ask).args(verbs::run::WORDS).flags(verbs::ask::FLAGS).native(verbs::ask::ask)
        .exit(&[exit("assistant no answer", 1)]),
    Verb::new(&["dashboard"], CoreLoop, "live interactive terminal dashboard", P)
        .text("[--plain] [--once [--screen home|review|sessions|settings] [--width N]]"),
    Verb::new(&["bench"], CoreLoop, "benchmark classifier adapters", P)
        .retired("the classifier benchmark was removed and has no replacement"),
    // Accounts and plugins.
    Verb::new(&["account"], Accounts, "accounts", P)
        .text("list [--json] | add <kind> <name> [options] | models <name> [--refresh] | test <name> | edit <name> | signin <name> | rm <name> [--delete-home]").args(verbs::s2::FAMILY_ARGS).flags(verbs::accounts::FLAGS).native(verbs::accounts::run),
    Verb::new(&["runner"], Accounts, "runners", P)
        .text("list [--json] | add <agent#account> [--model <m>] | rm <agent#account>").args(verbs::s2::FAMILY_ARGS).flags(verbs::runners::FLAGS).native(verbs::runners::run),
    Verb::new(&["executor"], Accounts, "executor settings, models and blocks", P)
        .text("set <id> [--enabled true|false] [--model <m>] [--max-tasks <n>] | models <id> [--default <m>] [--allow <m>:<tier>] [--remove <m>] | block <id> [--for <duration>] [--reason <text>] | unblock <id> | list").args(verbs::s2::FAMILY_ARGS).flags(verbs::executors::FLAGS).native(verbs::executors::run),
    Verb::new(&["plugin", "run"], Accounts, "run a plugin worker", P)
        .args(&[Arg::required("id", "plugin id")]).native(verbs::plugins::worker).hidden(),
    Verb::new(&["plugin", "install"], Accounts, "install the Orca panel plugin", P).retired(PANEL_PLUGIN),
    Verb::new(&["plugin", "update"], Accounts, "update the Orca panel plugin", P).retired(PANEL_PLUGIN),
    Verb::new(&["plugin", "status"], Accounts, "Orca panel plugin status", P).retired(PANEL_PLUGIN),
    Verb::new(&["plugin", "uninstall"], Accounts, "remove the Orca panel plugin", P).retired(PANEL_PLUGIN),
    Verb::new(&["plugin"], Accounts, "manage plugins", P)
        .text("list|enable|disable|remove|doctor | settings get|set | ui list | tools [id on|off]").args(verbs::s2::FAMILY_ARGS).flags(verbs::plugins::FLAGS).native(verbs::plugins::run)
        .exit(&[exit("not ok", 1), exit("consent declined", 1)]),
    Verb::new(&["x"], Accounts, "run a plugin's command; its arguments are passed as typed", P.or(W))
        .text("<plugin> <command> [args...]").args(verbs::x::ARGS).raw_args().native(verbs::x::run)
        .exit(&[exit("plugin command", 1)]),
    Verb::new(&["orca"], Accounts, "Orca runtime, bound run and live pacer workers", P)
        .retired("the Orca panel was removed; use `pacer open` for the app, and `pacer tasks` or `pacer status` in a terminal"),
    // Install and service.
    Verb::new(&["install"], Install, "wire pacer into claude-code, codex, cursor or opencode", P)
        .text("<planner> [--mcp|--no-mcp]"),
    Verb::new(&["uninstall"], Install, "undo pacer install (restores backups); --all removes everything", P)
        .text("<planner> | --all [--yes] [--binary]"),
    Verb::new(&["init"], Install, "set up strategy, service and agents", P)
        .text("[--planner <id>] [--yes] [--service] [--agents a,b] [--no-dashboard] [--json]")
        .answered_elsewhere()
        .exit(&[exit("failure during the run", 1)]),
    Verb::new(&["setup"], Install, "connect detected agent CLIs", P)
        .text("[--planner <id>] [--yes] [--service] [--agents a,b] [--no-dashboard] [--json]")
        .answered_elsewhere()
        .exit(&[exit("failure during the run", 1)]),
    Verb::new(&["doctor"], Install, "check strategy, CLIs, usage and installed integrations", P)
        .text("[--json]")
        .exit(&[exit("check failed", 1)]),
    Verb::new(&["integrations"], Install, "refresh previously connected agent integrations", P)
        .text("refresh [--json]")
        .exit(&[exit("conflict", 1)]),
    Verb::new(&["update"], Install, "update binary, refresh integrations, restart the service", P)
        .text("[--check [--json]] [--to <v>] [--base <url>] [--no-restart] [--no-reinstall] [--release-ownership [--force]]"),
    Verb::new(&["service"], Install, "install, remove and inspect the background service", P)
        .text("install [--replace] [--release-ownership [--force]] | uninstall [--stop-work] [--yes] | status [--json] | restart | logs [-n N]"),
    Verb::new(&["desktop-update"], Install, "desktop app updates", P)
        .text("status|check|download|restart|cancel|configure|adopt|adopt-cancel --installation <id> [--json] [--revision <n>] [--request-id <id>] [--version <v>] [--auto-download on|off] [--from-service <path> --to-service <path>]"),
    Verb::new(&["open"], Install, "open the pacer app (requires pacer serve)", P)
        .text("[--print] [--logout] [--browser] [<screen>]")
        .exit(&[exit("service not running", 1)]),
    Verb::new(&["self-repair"], Install, "install pacer-core next to pacer", P)
        .text("[--base <url>]")
        .answered_elsewhere(),
    // Sessions and messaging.
    Verb::new(&["session"], Sessions, "work interactively or stream JSON session I/O", P)
        .text("start|end|resume|io")
        .args(verbs::session::ARGS).flags(verbs::session::FLAGS).native(verbs::session::session)
        .needs_service(),
    Verb::new(&["attach"], Sessions, "attach a terminal to a running task", P)
        .text("<task-id> [--read-only] [--control] [--force] [--replay] [--attempt <n>] [--open [terminal|tmux]]")
        .args(verbs::attach::ARGS)
        .flags(verbs::attach::FLAGS)
        .op(Op::Stream)
        .native(verbs::attach::attach),
    Verb::new(&["takeover"], Sessions, "take over a headless run", P)
        .text("<task-id> [--no-attach]")
        .args(verbs::takeover::ARGS)
        .flags(verbs::takeover::FLAGS)
        .native(verbs::takeover::takeover)
        .needs_service()
        .exit(&[exit("ended", 1)]),
    Verb::new(&["watch"], Sessions, "stream output until settled (default 600, max 3000)", P)
        .text("<task-id> [--timeout <seconds>] [--json]")
        .args(verbs::watch::ARGS).flags(verbs::watch::FLAGS).native(verbs::watch::watch),
    Verb::new(&["msg", "hook"], Sessions, "planner message hook", P)
        .answered_elsewhere().text("session|stop|prompt --planner <planner>")
        .hook(HookKind::UserPlanner),
    Verb::new(&["msg"], Sessions, "message other agents", P).text("send|inbox|log|read|confirm|close|policy")
        .args(verbs::messages::ARGS).flags(verbs::messages::FLAGS).native(verbs::messages::msg),
    Verb::new(&["tree"], Sessions, "turn state of a task tree", P).text("<task>")
        .args(verbs::messages::TREE_ARGS).flags(verbs::messages::TREE_FLAGS).native(verbs::messages::tree),
    Verb::new(&["question"], Sessions, "workflow questions", P.or(RUN))
        .text("escalate <id> --suggested <text> --reason <text> [--expect-rev N] | get <id> | list [--run <id>] [--status open|answered|withdrawn] | convert <task-id> [--json]")
        .args(verbs::question::ARGS).flags(verbs::question::FLAGS).native(verbs::question::question),
    Verb::new(&["host"], Sessions, "remote hosts", P)
        .text("list [--json] | check <alias> [--repo <path>] [--json] | setup <alias> [--repo <path>] | clean <alias> [--json]")
        .args(verbs::hosts::ARGS).flags(verbs::hosts::FLAGS).native(verbs::hosts::host)
        .exit(&[exit("check failed", 1)]),
    Verb::new(&["machine"], Sessions, "show, rename or rotate this machine's identity", P).text("show|rename|rotate")
        .args(verbs::machines::ARGS).flags(verbs::machines::MACHINE_FLAGS).native(verbs::machines::machine),
    Verb::new(&["discovery"], Sessions, "pacer machines on this LAN and whether this one is advertised", P)
        .text("ls|on|off|pair|later|ignore|mute-network|network")
        .args(verbs::machines::ARGS).flags(verbs::machines::DISCOVERY_FLAGS).native(verbs::machines::discovery),
    Verb::new(&["mcp"], Sessions, "run the MCP server on stdio", P.or(W).or(RUN).or(A))
        .text("[--assistant]"),
    // Workflow and canvas.
    Verb::new(&["run", "start"], Workflow, "start a workflow run", P)
        .args(&[Arg::required("workflow", "workflow")])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::valued("brief", "<value>", "brief"), Flag::valued("repo", "<value>", "repo"), Flag::valued("title", "<value>", "title"), Flag::valued("priority", "<value>", "priority"), Flag::valued("publish", "<value>", "publish")])
        .native(verbs::run::run)
        .op(Op::Call("run.start"))
        .strict_sub(),
    Verb::new(&["run", "list"], Workflow, "list runs", P.or(RUN).or(PA))
        .args(&[])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::valued("status", "<value>", "status")])
        .native(verbs::run::run)
        .op(Op::Call("run.list")),
    Verb::new(&["run", "show"], Workflow, "show a run", P.or(RUN).or(PA))
        .args(&[Arg::required("id", "id")])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::run)
        .op(Op::Call("run.get")),
    Verb::new(&["run", "graph"], Workflow, "show generated graph versions", P)
        .args(&[Arg::required("id", "id")])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::valued("version", "<value>", "version")])
        .native(verbs::run::run)
        .op(Op::Call("run.get"))
        .strict_sub(),
    Verb::new(&["run", "submit-graph"], Workflow, "submit a generated graph", P.or(RUN))
        .args(&[])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::valued("file", "<value>", "file"), Flag::valued("id", "<value>", "id"), Flag::valued("step", "<value>", "step")])
        .native(verbs::run::run)
        .op(Op::Call("run.submit_graph"))
        .strict_sub(),
    Verb::new(&["run", "answer"], Workflow, "answer a run step", P)
        .args(&[Arg::required("id", "id"), Arg::required("step", "step"), Arg { variadic: true, ..Arg::required("answer", "answer") }])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::run)
        .op(Op::Call("run.answer"))
        .strict_sub(),
    Verb::new(&["run", "stop"], Workflow, "stop a run", P)
        .args(&[Arg::required("id", "id")])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::run)
        .op(Op::Call("run.stop"))
        .strict_sub(),
    Verb::new(&["run", "retry-orchestrator"], Workflow, "retry the workflow planner", P)
        .args(&[Arg::required("id", "id")])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::run)
        .op(Op::Call("run.retry_orchestrator"))
        .strict_sub(),
    Verb::new(&["run", "sync"], Workflow, "sync a run’s base", P.or(RUN))
        .args(&[Arg::required("id", "id")])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::run)
        .op(Op::Call("run.sync_base"))
        .strict_sub(),
    Verb::new(&["run", "pause"], Workflow, "pause a run", P)
        .args(&[Arg::required("id", "id")])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::run)
        .op(Op::Call("run.pause"))
        .strict_sub(),
    Verb::new(&["run", "resume"], Workflow, "resume a run", P)
        .args(&[Arg::required("id", "id")])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::run)
        .op(Op::Call("run.resume"))
        .strict_sub(),
    Verb::new(&["run", "seen"], Workflow, "mark a run seen", P)
        .args(&[Arg::required("id", "id")])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::run)
        .op(Op::Call("run.seen"))
        .strict_sub(),
    Verb::new(&["run", "publish"], Workflow, "publish a run", P.or(RUN))
        .args(&[Arg::required("id", "id")])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::valued("title", "<value>", "title"), Flag::valued("body-file", "<value>", "body-file"), Flag::boolean("draft", "draft")])
        .native(verbs::run::run)
        .op(Op::Call("run.publish"))
        .strict_sub(),
    Verb::new(&["run", "cleanup"], Workflow, "clean up a run", P)
        .args(&[Arg::required("id", "id")])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::boolean("delete-branch", "delete-branch"), Flag::boolean("yes", "yes")])
        .native(verbs::run::run)
        .op(Op::Call("run.cleanup"))
        .strict_sub(),
    Verb::new(&["run", "auto"], Workflow, "set automatic planning", P)
        .args(&[Arg::required("id", "id"), Arg::required("value", "value")])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::run)
        .op(Op::Call("run.set_auto"))
        .strict_sub(),
    Verb::new(&["run", "planner"], Workflow, "select the workflow planner", P)
        .args(&[Arg::required("id", "id"), Arg::required("value", "value")])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::run)
        .op(Op::Call("run.set_planner"))
        .strict_sub(),
    Verb::new(&["run", "priority"], Workflow, "set run priority", P)
        .args(&[Arg::required("id", "id"), Arg::required("value", "value")])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::run)
        .op(Op::Call("run.set_priority"))
        .strict_sub(),
    Verb::new(&["run", "budget"], Workflow, "set run budgets", P)
        .args(&[Arg::required("id", "id")])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::valued("turns", "<value>", "turns"), Flag::valued("messages", "<value>", "messages")])
        .native(verbs::run::run)
        .op(Op::Call("run.set_budget"))
        .strict_sub(),
    Verb::new(&["run", "decide"], Workflow, "record a run decision", P.or(RUN))
        .args(verbs::run::WORDS)
        .flags(verbs::run::DECIDE_FLAGS)
        .native(verbs::run::run)
        .op(Op::Call("run.decide"))
        .strict_sub(),
    Verb::new(&["run", "choose"], Workflow, "choose a workflow", P.or(RUN))
        .args(&[Arg::required("id", "id"), Arg::required("step", "step"), Arg::required("workflow", "workflow")])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::valued("reason", "<value>", "reason")])
        .native(verbs::run::run)
        .op(Op::Call("run.choose"))
        .strict_sub(),
    Verb::new(&["run"], Workflow, "start and follow runs", P)
        .args(&[])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::run)
        .strict_sub(),
    Verb::new(&["step", "result"], Workflow, "report a step’s result", P.or(RUN).or(S))
        .args(&[])
        .flags(&[Flag::valued("json", "<object>", "result object"), Flag::path("file", "<path>", "result file")])
        .native(verbs::run::step)
        .op(Op::Call("step.result"))
        .strict_sub(),
    Verb::new(&["step", "artifact"], Workflow, "attach a step artifact", P.or(RUN).or(S))
        .args(&[Arg::required("path", "path")])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::valued("label", "<value>", "label")])
        .native(verbs::run::step)
        .op(Op::Call("step.artifact"))
        .strict_sub(),
    Verb::new(&["step", "skip"], Workflow, "skip a step", P.or(RUN))
        .args(&[Arg::required("id", "id"), Arg::required("step", "step")])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::valued("branch", "<value>", "branch")])
        .native(verbs::run::step)
        .op(Op::Call("step.skip"))
        .strict_sub(),
    Verb::new(&["step", "retry"], Workflow, "retry a step", P.or(RUN))
        .args(&[Arg::required("id", "id"), Arg::required("step", "step")])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::valued("branch", "<value>", "branch")])
        .native(verbs::run::step)
        .op(Op::Call("step.retry"))
        .strict_sub(),
    Verb::new(&["run", "artifact"], Workflow, "run artifact", P.or(RUN).or(S))
        .args(&[Arg::required("path", "path")])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::valued("label", "<value>", "label")])
        .native(verbs::run::step)
        .op(Op::Call("step.artifact"))
        .strict_sub(),
    Verb::new(&["run", "skip"], Workflow, "run skip", P.or(RUN))
        .args(&[Arg::required("id", "id"), Arg::required("step", "step")])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::valued("branch", "<value>", "branch")])
        .native(verbs::run::step)
        .op(Op::Call("step.skip"))
        .strict_sub(),
    Verb::new(&["run", "retry"], Workflow, "run retry", P.or(RUN))
        .args(&[Arg::required("id", "id"), Arg::required("step", "step")])
        .flags(&[Flag::boolean("json", "print JSON"), Flag::valued("branch", "<value>", "branch")])
        .native(verbs::run::step)
        .op(Op::Call("step.retry"))
        .strict_sub(),
    Verb::new(&["step"], Workflow, "report or resolve a workflow step", P)
        .args(&[])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::step)
        .strict_sub(),
    Verb::new(&["workflow", "list"], Workflow, "list workflow files", P.or(RUN).or(PA))
        .args(&[])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::workflow)
        .op(Op::Call("workflow.list"))
        .strict_sub(),
    Verb::new(&["workflow", "validate"], Workflow, "check a workflow file", P.or(RUN).or(PA))
        .args(&[Arg::required("file", "file")])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::workflow)
        .op(Op::Call("workflow.validate"))
        .strict_sub(),
    Verb::new(&["workflow", "add"], Workflow, "install a workflow file", P)
        .args(&[Arg::required("file", "file")])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::workflow)
        .op(Op::Call("workflow.add"))
        .strict_sub(),
    Verb::new(&["workflow"], Workflow, "check, install and list workflow files", P)
        .args(&[])
        .flags(&[Flag::boolean("json", "print JSON")])
        .native(verbs::run::workflow)
        .strict_sub(),
    Verb::new(&["canvas"], Workflow, "design canvas projects, boards and comments", P.or(W))
        .args(verbs::canvas::ARGS)
        .flags(verbs::canvas::FLAGS)
        .native(verbs::canvas::canvas)
        .text("list|open|create|show|boards|board get|board set|board remove|findings|check|revisions|restore|export|close|screenshot|set|attach|detach|comments|reply|addressed|resolve|reopen|comment|send|wait"),
    // Meta.
    Verb::new(&["api", "list"], Meta, "discover protocol v3 operations", P.or(W).or(RUN))
        .args(&[])
        .flags(verbs::api::LIST_FLAGS)
        .op(Op::Call("api.list"))
        .err_map(ErrMap::Api)
        .json_errors()
        .native(verbs::api::list),
    Verb::new(&["api", "describe"], Meta, "describe one operation", P.or(W).or(RUN))
        .args(verbs::api::NAME_ARG)
        .flags(verbs::api::DESCRIBE_FLAGS)
        .op(Op::Call("api.describe"))
        .err_map(ErrMap::Api)
        .json_errors()
        .native(verbs::api::describe),
    Verb::new(&["api", "call"], Meta, "invoke one operation", P.or(W).or(RUN))
        .args(verbs::api::NAME_ARG)
        .flags(verbs::api::CALL_FLAGS)
        .op(Op::None)
        .err_map(ErrMap::Api)
        .json_errors()
        .native(verbs::api::call),
    Verb::new(&["api", "--stdio"], Meta, "JSON-RPC over stdio (send hello with protocol 3 first)", P.or(W).or(RUN))
        .answered_elsewhere(),
    Verb::new(&["api"], Meta, "discover and invoke protocol v3 operations", P.or(W).or(RUN))
        .text("list|describe <op>|call <op> [--json] | --stdio")
        .err_map(ErrMap::Api)
        .hidden()
        .native(verbs::api::usage),
    Verb::new(&["serve"], Meta, "local HTTP service (default port 4317)", P)
        .text("[--port <n>]")
        .answered_elsewhere(),
    Verb::new(&["help"], Meta, "print this message, or the help of one command", P)
        .args(verbs::help::ARGS)
        .op(Op::Local)
        .native(verbs::help::help),
    Verb::new(&["version"], Meta, "print the pacer version", P)
        .op(Op::Local)
        .answered_elsewhere(),
    // Hooks. They run in the planner's event path and fail open.
    Verb::new(&["statusline"], Meta, "capture Claude rate limits and print budget status", P)
        .hook(HookKind::UserPlanner)
        .text("").answered_elsewhere(),
    Verb::new(&["session-start"], Meta, "print planner policy and budget context", P)
        .hook(HookKind::UserPlanner).text("--planner <p>").answered_elsewhere(),
    Verb::new(&["guard"], Meta, "guard planner subagent execution", P.or(E))
        .hook(HookKind::Guard)
        .text("--planner <p>").answered_elsewhere()
        .exit(&[exit("denied", 2)]),
    // Internal. Never listed.
    Verb::new(&["_activity"], Meta, "rebuild the activity profile", P).hook(HookKind::Worker).hidden().answered_elsewhere(),
    Verb::new(&["_task-history"], Meta, "maintenance worker", P)
        .answered_elsewhere().hook(HookKind::Worker)
        .hidden()
        .exit(&[exit("maintenance failure", 1)]),
    Verb::new(&["_session"], Meta, "interactive session host", P).text("<run-dir>").hidden().answered_elsewhere(),
    Verb::new(&["_session-hook"], Meta, "interactive session hook", P).text("<run-dir>").hidden().answered_elsewhere(),
    Verb::new(&["_attempt"], Meta, "attempt wrapper", P).hidden().answered_elsewhere(),
    Verb::new(&["_attempt-exec"], Meta, "attempt wrapper exec", P).hidden().answered_elsewhere(),
    Verb::new(&["_service-reload"], Meta, "service reload helper", P)
        .text("<label> <file> [<previous>]")
        .hidden()
        .answered_elsewhere(),
    Verb::new(&["--version"], Meta, "same as version", P).hidden().answered_elsewhere(),
    Verb::new(&["--pacer-component-descriptor"], Meta, "machine-readable build identity", P).hidden().answered_elsewhere(),
    Verb::new(&["_run"], Meta, "runner process", P).text("<task>").hidden(),
    Verb::new(&["--pacer-identity"], Meta, "machine-readable identity", P).hidden(),
    Verb::new(&["--pacer-fixture-startup-cleanup"], Meta, "fixture-only probe", P).hidden(),
    Verb::new(&["--pacer-native-transport-test"], Meta, "fixture-only probe", P).hidden(),
];
