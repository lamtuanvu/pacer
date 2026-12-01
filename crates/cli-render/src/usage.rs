//! Pure usage text and renderers, ported from `src/cli.ts` and `src/commands/api.ts`.

/// `USAGE` plus the `EXTRA_COMMANDS` lines, without the final write-rule newline.
pub fn help() -> String {
    r####"usage: pacer <command>
  dashboard                                      live interactive terminal dashboard
  status [--line | --json | --hook <planner>]   budget status (default: text report)
    --line [--width N] [--no-color] [--json]     compact local status; columns default to COLUMNS or 80
  pause <for> | resume                          pause or resume delegation
  route [kind] [--repo <path-or-key>] [--difficulty <d>] [--json]       executors pacer would use, in order (default repo: current directory)
  route --explain [--repo <r>] [--kind <k>] [--goal <text> | --goal-file <path>] [--executor <id>] [--via delegate|dispatch] [--json]
                                                 read-only: where this request would go, and why
  project strategy list | show | set | remove   repository executor policy (--repo, --executors, --json)
  delegate [--title <text>] [--brief-file <path|->] [--goal <text>] [--repo <dir>] [--kind <k>] [--scope <s>] [--acceptance <cmd>]
           [--acceptance-timeout-min <n>] [--acceptance-pipefail] [--constraints <s>] [--context <s>] [--executor <id>] [--difficulty <simple|standard|complex>] [--model <id>] [--timeout-min <n>] [--wait] [--json] [--force]
           [--worktree current|new|auto] [--worktree-base default|head] [--worktree-reason <text>]
           [--interactive] [--group <name>]        interactive: routed/reviewed like any delegated task, with a live terminal;
                                                     group: lanes nested under one named Orca parent worktree
  wait <task-id> [--timeout <seconds>] [--json]   wait (default 600, max 3000); exit 2 on timeout
  review <task-id> --accept|--reject|--send-back|--retry-on <executor> [--note <text>] [--kind <k>] [--json] record review
  task request-review <task-id> --note <text> [--expect-rev <n>] [--json] request a human decision
  dismiss <task-id...>                           hide settled tasks
  tasks [<task-id>] [--all] [--json]             recent tasks, including archives with --all
  tasks prune [--dry-run] [--json]               archive old settled tasks
  tasks restore <task-id> [--json]               restore archived artifacts
  executor set <id> [--enabled true|false] [--model <m>] [--max-tasks <n>]
  executor models <id>                            print available and allowed models
                    [--default <m>] [--allow <m>:<tier>] [--remove <m>]  save them
  executor block <id> [--for <duration>] [--reason <text>] | unblock <id> | list
  report --task <task-id> --outcome done|failed|needs-input|running --summary <text>
  takeover <task-id> [--no-attach]
  attach <task-id> [--read-only] [--control] [--force] [--replay] [--attempt <n>] [--open [terminal|tmux|orca]]
  stop <task-id> [--json]                         stop a running task
  answer <task-id> "<text>"                       answer a question; resumes the session or retries
  send <task-id> "<message>" [--force] [--json]  deliver a message into a running interactive lane's live terminal
  retry <task-id> [--executor <id>] [--json]       re-delegate a task's stored brief
  clean [--dry-run] [--force] [--json]           remove worktrees of reviewed or dismissed tasks (branches stay)
  ask "<question>" [--scope ..] [--json]       ask the assistant (executors: record one question and stop the task)
  report-limit <provider> [--until <unix-seconds>] record an executor limit
  host list [--json] | check <alias> [--repo <path>] [--json] | setup <alias> [--repo <path>] | clean <alias> [--json]
  limits check [--json] | refresh [account] [--json]  inspect or refresh account usage
  mcp [--assistant]                               run the MCP server on stdio; --assistant serves only the assistant's tools for one turn
  api list|describe <op>|call <op> [--json]       discover and invoke protocol v3 operations
  api --stdio                                    JSON-RPC (v2 default, v3 negotiation)
  serve [--port <n>] [--internal]                local HTTP status endpoint (default 4317)
  use <strategy>                                 switch to ~/.pacer/strategies/<strategy>.yaml ("default" = strategy.yaml)
  account list [--json] | add <kind> <name> [options] | set <name> --allow-paid true|false | rm <name> [--delete-home]
  runner list [--json] | add <agent#account> [--model <m>] | rm <agent#account>
  config get [key] [--json] | set <key> <value> | migrate
  setup [--planner <id>] [--yes] [--service] [--agents a,b] [--no-dashboard] [--json]                connect detected agent CLIs
  help                                           this message
JSON: status: generatedAt, strategy, planner, mode, disabled, calendarPace, providers, executors.
status --line --json: online, planner, agent, usedPct, pacePct, verdict, resetsAt, running, attention, mode.
route: kind, ranked, excluded. delegate: TaskRecord (id, createdAt, kind, requestedExecutor, timeoutS, brief, state, attempts, placement; optional runtime fields).
tasks <id>, wait, stop, retry: task_id, state, kind, requested_executor, placement, attempts, result, review, resolved.
tasks: array of those task summaries. review: { task, retry? }. Flags override brief-file fields; repo defaults to cwd.
install <planner> [--mcp|--no-mcp]: skill and hooks; MCP is optional.
update refreshes installed skills, policy and hooks; --no-reinstall skips refresh.
Cursor and OpenCode also read ~/.claude/skills; Cursor also reads ~/.codex/skills.
Identical pacer skill copies may appear; update refresh keeps them identical.
  dispatch preview|submit|child|list|tree|events|wait|review|retry|answer|stop|dependencies|waive|models|refresh|analytics|enforcement|probe|learning-reset    select models and manage scoped work
  attachment list|upload|remove|download --draft <id> [--file <path>] [--id <id>] [--out <path>] [--json]
  orca status [--json]                           Orca runtime, bound run and live pacer workers
  integrations refresh [--json]                  refresh previously connected agent integrations
  install <planner> [--mcp|--no-mcp]             wire pacer into claude-code, codex, cursor or opencode
  uninstall <planner>                            undo pacer install (restores backups); uninstall --all [--yes] [--binary] removes everything
  init [--planner <id>] [--yes] [--service] [--agents a,b] [--no-dashboard] [--json]set up strategy, service, agents and Orca live panel
  doctor [--json]                                check strategy, CLIs, usage and installed integrations
  guard --planner <p>                            guard planner subagent execution
  statusline                                     capture Claude rate limits and print budget status
  session-start --planner <p>                    print planner policy and budget context
  _activity                                      rebuild the activity profile (internal)
  bench [--decision d] [--adapters rules,ollama,jev] [--since 30d] [--limit n] [--json]
  version                                        print the pacer version
  --version                                      same as version
  update [--check [--json]] [--to <v>] [--base <url>] [--no-restart] [--no-reinstall] [--release-ownership [--force]]update binary, refresh integrations, restart the service; running work keeps going
  strategy list|show|preview|save|use|rm|build      inspect, draft and build strategies
  service install [--replace] [--release-ownership [--force]]|uninstall [--stop-work] [--yes]|status [--json]|restart|logs [-n N]
  open [--print] [--logout] [--browser] [<screen>]  open the pacer app (requires pacer serve)
  desktop-update status|check|download|restart|cancel|configure|adopt|adopt-cancel --installation <id> [--json] [--revision <n>] [--request-id <id>] [--version <v>] [--auto-download on|off] [--from-service <path> --to-service <path>]
  plugin list|enable|disable|remove|doctor       manage plugins (install/update/status/uninstall: the Orca panel plugin)
  session start|end|resume|io        work interactively or stream JSON session I/O
  machine show|rename|rotate                     show, rename or rotate this machine's identity
  discovery ls|on|off|pair|later|ignore|network  pacer machines on this LAN and whether this one is advertised
  msg send|inbox|log|read|confirm|close|policy    message other agents
  tree <task>    turn state of a task tree
  workflow validate|add <file> | list    check, install and list workflow files
  run start|list|show|graph|submit-graph|answer|stop|retry-orchestrator|sync|publish|cleanup|auto|planner|budget|priority|pause|resume|seen|decide|choose    start and follow runs
  step result --json <object> | --file <path> | artifact <path> --label <text> | skip <id> <step> | retry <id> <step>    report or resolve a workflow step
  usage: pacer question escalate <id> --suggested <text> --reason <text> [--expect-rev N] | get <id> | list [--run <id>] [--status open|answered|withdrawn] | convert <task-id> [--json]
  watch <task-id> [--timeout <seconds>] [--json]   stream output until settled (default 600, max 3000)"####.to_owned()
}

/// The bare `USAGE` constant (`src/cli.ts:89-144`), used by command-level refusals.
/// `help()` is `USAGE` plus the `EXTRA_COMMANDS` lines; refusals use only this base.
pub fn usage() -> String {
    let full = help();
    let base_end = full
        .find("\n  dispatch preview|")
        .map(|at| at + 1)
        .unwrap_or(full.len());
    full[..base_end].trim_end_matches('\n').to_owned()
}

/// The core's unknown-command frame (`src/cli.ts:1000`).
pub fn unknown(cmd: &str) -> String {
    format!("pacer: unknown command \"{cmd}\"\n{}", help())
}

pub const SERVE_HELP: &str =
    "usage: pacer serve [--port <n>]\n\nLocal HTTP service (default port 4317).";
