# pacer CLI and skill

For full agent control, use [discoverable operations, session/file commands and the surface coverage matrix](agent-control.md).

## Command list

Run `pacer help` for the same list, or `pacer <command> --help` for one command. The list is
generated from the command table and checked against it in CI.

<!-- BEGIN generated verb list (crates/cli/tests/docs.rs; UPDATE_GOLDEN=1 rewrites it) -->
**Core loop**

- `status [--line [--width N] [--no-color] [--json] | --json | --hook <planner>]`: budget status (default: text report)
- `pause <for>`: pause delegation
- `resume`: resume delegation
- `route [kind] [--repo <path-or-key>] [--difficulty <d>] [--json] | --explain [--repo <r>] [--kind <k>] [--goal <text> | --goal-file <path>] [--executor <id>] [--via delegate|dispatch] [--json]`: executors pacer would use, in order (default repo: current directory)
- `project strategy list [--json]`: list repository executor policies
- `project strategy show --repo <path-or-key> [--json]`: show one repository's executor policy
- `project strategy set --repo <path-or-key> --executors <id,id> [--json]`: choose the executors for one repository
- `project strategy remove --repo <path-or-key> [--json]`: use the global strategy for one repository
- `delegate [--title <text>] [--brief-file <path|->] [--goal <text>] [--repo <dir>] [--kind <k>] [--scope <s>] [--acceptance <cmd>] [--acceptance-timeout-min <n>] [--acceptance-pipefail] [--constraints <s>] [--context <s>] [--executor <id>] [--difficulty <simple|standard|complex>] [--model <id>] [--timeout-min <n>] [--wait] [--json] [--force] [--worktree current|new|auto] [--worktree-base default|head] [--worktree-reason <text>] [--interactive] [--group <name>]`: create and route a task
- `wait <task-id> [--timeout <seconds>] [--json]`: wait for a task to settle (default 600, max 3000); exit 2 on timeout
- `review <task-id> --accept|--reject|--send-back|--retry-on <executor> [--note <text>] [--kind <k>] [--json]`: record a review
- `task request-review <task-id> --note <text> [--expect-rev <n>] [--json]`: request a human decision
- `dismiss <task-id...>`: hide settled tasks
- `tasks prune [--dry-run] [--json]`: archive old settled tasks
- `tasks restore <task-id> [--json]`: restore archived artifacts
- `tasks [<task-id>] [--all] [--json] [--include-run-steps]`: recent tasks; --include-run-steps adds workflow step tasks
- `stop <task-id> [--json]`: stop a running task
- `answer <task|question> "<text>" [--note <text>] [--expect-rev <n>] [--json] [--]`: answer a question; resumes the session or retries
- `send <task> "<message>" [--force] [--json]`: deliver a message into a running interactive lane's live terminal
- `retry <task-id> [--executor <id>] [--json]`: re-delegate a task's stored brief
- `clean [--dry-run] [--force] [--json]`: remove worktrees of reviewed or dismissed tasks (branches stay)
- `report --task <task-id> --outcome done|failed|needs-input|running --summary <text>`: report a delegated task's outcome
- `report-limit <provider> [--until <unix-seconds>]`: record an executor limit
- `limits check [--json] | refresh [account] [--json]`: inspect or refresh account usage
- `use <strategy>`: switch strategy ("default" is strategy.yaml)
- `strategy list`: list strategies and the active one
- `strategy show <name>`: show one strategy
- `strategy preview [--from <name>] [--set <key=value>] [--unset <key>]`: validate a draft and compare its routing; writes nothing
- `strategy save <name> [--from <name>] [--set <key=value>] [--unset <key>] [--reason <text>] [--overwrite]`: write a strategy from a draft
- `strategy use <name>`: switch strategy
- `strategy rm <name>`: delete a strategy that is not active
- `strategy build [--agent <id>] [--from <name>] [--brief <text>]`: build a strategy with an agent
- `config get [key] [--json] | set <key> <value> | migrate`: read and change settings
- `dispatch preview|submit|child|list|tree|events|wait|review|retry|answer|stop|dependencies|waive|models|refresh|analytics|enforcement|probe|learning-reset ... [--json]`: select models and manage scoped work
- `attachment list|upload|remove|download --draft <id> [--file <path>] [--id <id>] [--out <path>] [--json]`: draft attachments
- `ask "<question>" [--scope dispatch|task:<id>|repo:<path>] [--json] | --type <kind> [--option ...] [--recommend] [--blocks] [--artifact] [--step] [--attempt] "<text>"`: ask the assistant (executors: record one question and stop the task)
- `dashboard [--plain] [--once [--screen home|review|sessions|settings] [--width N]]`: live interactive terminal dashboard

**Accounts and plugins**

- `account list [--json] | add <kind> <name> [options] | models <name> [--refresh] | test <name> | edit <name> | signin <name> | rm <name> [--delete-home]`: accounts
- `runner list [--json] | add <agent#account> [--model <m>] | rm <agent#account>`: runners
- `executor set <id> [--enabled true|false] [--model <m>] [--max-tasks <n>] | models <id> [--default <m>] [--allow <m>:<tier>] [--remove <m>] | block <id> [--for <duration>] [--reason <text>] | unblock <id> | list`: executor settings, models and blocks
- `plugin list|enable|disable|remove|doctor | settings get|set | ui list | tools [id on|off]`: manage plugins
- `x <plugin> <command> [args...]`: run a plugin's command; its arguments are passed as typed

**Install and service**

- `install <planner> [--mcp|--no-mcp]`: wire pacer into claude-code, codex, cursor or opencode
- `uninstall <planner> | --all [--yes] [--binary]`: undo pacer install (restores backups); --all removes everything
- `init [--planner <id>] [--yes] [--service] [--agents a,b] [--no-dashboard] [--json]`: set up strategy, service and agents
- `setup [--planner <id>] [--yes] [--service] [--agents a,b] [--no-dashboard] [--json]`: connect detected agent CLIs
- `store recover`: rebuild a lost task database from the frozen task JSON (stop pacer first, set PACER_PORT if it is not on the default port; stopped tasks are not killed)
- `doctor [--json]`: check strategy, CLIs, usage and installed integrations
- `integrations refresh [--json]`: refresh previously connected agent integrations
- `update [--check [--json]] [--to <v>] [--base <url>] [--no-restart] [--no-reinstall] [--release-ownership [--force]]`: update binary, refresh integrations, restart the service
- `service install [--replace] [--release-ownership [--force]] | uninstall [--stop-work] [--yes] | status [--json] | restart | logs [-n N]`: install, remove and inspect the background service
- `desktop-update status|check|download|restart|cancel|configure|adopt|adopt-cancel --installation <id> [--json] [--revision <n>] [--request-id <id>] [--version <v>] [--auto-download on|off] [--from-service <path> --to-service <path>]`: desktop app updates
- `open [--print] [--logout] [--browser] [<screen>]`: open the pacer app (requires pacer serve)
- `self-repair [--base <url>]`: install pacer-core next to pacer

**Sessions and messaging**

- `session start|end|resume|io`: work interactively or stream JSON session I/O
- `attach <task-id> [--read-only] [--control] [--force] [--replay] [--attempt <n>] [--open [terminal|tmux]]`: attach a terminal to a running task
- `takeover <task-id> [--no-attach]`: take over a headless run
- `watch <task-id> [--timeout <seconds>] [--json]`: stream output until settled (default 600, max 3000)
- `msg hook session|stop|prompt --planner <planner>`: planner message hook
- `msg send|inbox|log|read|confirm|close|policy`: message other agents
- `tree <task>`: turn state of a task tree
- `question escalate <id> --suggested <text> --reason <text> [--expect-rev N] | get <id> | list [--run <id>] [--status open|answered|withdrawn] | convert <task-id> [--json]`: workflow questions
- `host list [--json] | check <alias> [--repo <path>] [--json] | setup <alias> [--repo <path>] | clean <alias> [--json]`: remote hosts
- `machine show|rename|rotate`: show, rename or rotate this machine's identity
- `discovery ls|on|off|pair|later|ignore|mute-network|network`: pacer machines on this LAN and whether this one is advertised
- `mcp [--assistant]`: run the MCP server on stdio

**Workflow and canvas**

- `run start <workflow> [--json] [--brief <value>] [--repo <value>] [--title <value>] [--priority <value>] [--publish <value>]`: start a workflow run
- `run list [--json] [--status <value>]`: list runs
- `run show <id> [--json]`: show a run
- `run graph <id> [--json] [--version <value>]`: show generated graph versions
- `run submit-graph [--json] [--file <value>] [--id <value>] [--step <value>]`: submit a generated graph
- `run answer <id> <step> <answer...> [--json]`: answer a run step
- `run stop <id> [--json]`: stop a run
- `run retry-orchestrator <id> [--json]`: retry the workflow planner
- `run sync <id> [--json]`: sync a run’s base
- `run pause <id> [--json]`: pause a run
- `run resume <id> [--json]`: resume a run
- `run seen <id> [--json]`: mark a run seen
- `run publish <id> [--json] [--title <value>] [--body-file <value>] [--draft]`: publish a run
- `run cleanup <id> [--json] [--delete-branch] [--yes]`: clean up a run
- `run auto <id> <value> [--json]`: set automatic planning
- `run planner <id> <value> [--json]`: select the workflow planner
- `run priority <id> <value> [--json]`: set run priority
- `run budget <id> [--json] [--turns <value>] [--messages <value>]`: set run budgets
- `run decide [args...] [--json [<object>]] [--reason <text>]`: record a run decision
- `run choose <id> <step> <workflow> [--json] [--reason <value>]`: choose a workflow
- `run [--json]`: start and follow runs
- `step result [--json <object>] [--file <path>]`: report a step’s result
- `step artifact <path> [--json] [--label <value>]`: attach a step artifact
- `step skip <id> <step> [--json] [--branch <value>]`: skip a step
- `step retry <id> <step> [--json] [--branch <value>]`: retry a step
- `run artifact <path> [--json] [--label <value>]`: run artifact
- `run skip <id> <step> [--json] [--branch <value>]`: run skip
- `run retry <id> <step> [--json] [--branch <value>]`: run retry
- `step [--json]`: report or resolve a workflow step
- `workflow list [--json]`: list workflow files
- `workflow validate <file> [--json]`: check a workflow file
- `workflow add <file> [--json]`: install a workflow file
- `workflow [--json]`: check, install and list workflow files
- `canvas list|open|create|show|boards|board get|board set|board remove|findings|check|revisions|restore|export|close|screenshot|set|attach|detach|comments|reply|addressed|resolve|reopen|comment|send|wait`: design canvas projects, boards and comments

**Meta**

- `api list [--json] [--prefix <prefix>] [--search <text>]`: discover protocol v3 operations
- `api describe <op> [--json]`: describe one operation
- `api call <op> [--json] [--params <json>] [--params-file <path|->]`: invoke one operation
- `api --stdio`: JSON-RPC over stdio (send hello with protocol 3 first)
- `serve [--port <n>]`: local HTTP service (default port 4317)
- `help [command...]`: print this message, or the help of one command
- `version`: print the pacer version
- `statusline`: capture Claude rate limits and print budget status
- `session-start --planner <p>`: print planner policy and budget context
- `guard --planner <p>`: guard planner subagent execution

**Retired**

- `bench`: the classifier benchmark was removed and has no replacement
- `plugin install`: the Orca panel plugin was removed; manage plugins with `pacer plugin list|enable|disable|remove`
- `plugin update`: the Orca panel plugin was removed; manage plugins with `pacer plugin list|enable|disable|remove`
- `plugin status`: the Orca panel plugin was removed; manage plugins with `pacer plugin list|enable|disable|remove`
- `plugin uninstall`: the Orca panel plugin was removed; manage plugins with `pacer plugin list|enable|disable|remove`
- `orca`: the Orca panel was removed; use `pacer open` for the app, and `pacer tasks` or `pacer status` in a terminal
<!-- END generated verb list -->

`pacer store recover` also repairs task state columns that drifted from the task JSON and reports each repair. It refuses a `tasks.db` or `tasks.lock` that is a symbolic link.

`pacer init` connects detected agents after asking. To connect an agent later,
use `pacer install <planner>`; it installs the pacer skill and planner policy/hooks. Supported
planners are claude-code, codex, cursor and opencode. Skills live at
`~/.claude/skills/pacer/SKILL.md`, `${CODEX_HOME:-~/.codex}/skills/pacer/SKILL.md`,
`~/.cursor/skills/pacer/SKILL.md`, or `${XDG_CONFIG_HOME:-~/.config}/opencode/skills/pacer/SKILL.md`.
Cursor and OpenCode also read `~/.claude/skills`; Cursor also reads `~/.codex/skills`.
Identical pacer skill copies may appear in their skill lists; update refresh keeps the installed copies identical.
The install manifest tracks files and backups; `pacer uninstall <planner>` reverses the install
while preserving later user edits. `pacer doctor` reports skill integrity.

MCP is optional: `pacer install <planner> --mcp` registers it. A default reinstall
leaves an existing pacer MCP entry unchanged; `--no-mcp` explicitly removes it.
`pacer update` replaces the binary and refreshes every installed planner’s skill, policy and hooks
with the new binary, preserving each planner’s MCP choice.
`--no-reinstall` skips the refresh;
`--check` only checks, and `--to <version>` forces replacement and refresh even at the same version.
Refresh failures warn and do not stop other integrations or fail the update.

Restart a running MCP client after updating pacer. CLI commands always run the current binary.

`pacer api list --json`, `describe <op> --json`, and `call <op> --params-file <path|-> --json`
discover and invoke v3 operations. Use filters to load only relevant descriptions.

`pacer api --stdio` runs client protocol 3 as newline-delimited JSON-RPC 2.0
on stdin/stdout, without a daemon. Send `hello {protocol:3}` first: protocol 2 was removed, and until a hello succeeds every request fails with `invalid_input` naming v3. The `--stdio` flag is required for the persistent JSON-RPC transport.
One-shot discovery and calls use `api list`, `api describe` and `api call` instead. `hello` returns the protocol and pacer versions,
operation names and event types; `snapshot` returns the current snapshot with
its sequence number. Every core operation is available by its registry name
(for example, `task.get` with `params: {"id":"<task-id>"}`).
Requests run concurrently and responses carry the request's `id`; notifications
without an `id` receive no response. `subscribe` accepts optional `since` (a
non-negative sequence number), replies with `{ "subscribed": true, "last": N }`,
and streams `event` notifications. A `reset` event means re-fetch the snapshot.
Closing stdin stops subscription polling and drains outstanding requests.

Read `pacer status --json`, choose an executor with `pacer route <kind> --json`
(add `--difficulty complex` for a large task, so the planner tier fallback below is
considered), then write a brief JSON file:

```json
{"goal":"Fix the flaky test","repo":"/absolute/repo","kind":"debug","difficulty":"standard","scope":"test/","acceptance":"bun test","worktree":"current","worktree_reason":"Follow-up on uncommitted work"}
```

Run `pacer delegate --brief-file brief.json --json`, or pipe the JSON to
`pacer delegate --brief-file - --json`. Flags override file fields. The brief supports
`goal`, `repo` (defaults to cwd), `kind`, `difficulty`, `model`, `scope`, `acceptance`, `acceptance_timeout_min`, `acceptance_pipefail`, `constraints`, `context`,
`worktree_base` (`default` or `head`), `executor`, `timeout_min` (1–240), `worktree` (current/new/auto), and `worktree_reason`
(max 200 characters). Executors may create child work only with a scoped work grant.

`pacer delegate --difficulty simple|standard|complex` sets the task difficulty.
Use `--model <id>` to pin an exact model; both flags override the brief fields.
Include `difficulty` in new briefs. During Release A, omission remains accepted,
uses `standard`, and returns a `difficulty_missing` warning. The legacy
`dispatch.difficulty` field is accepted too; conflicting values are rejected.
A model pin must be declared when the chosen executor has an allowed model list.
It does not bypass eligibility or managed requirements. See
[model choice](dispatch.md#model-choice-by-difficulty) for tier selection and fallback.

Human-started delegated tasks can coordinate sub-agents through a scoped work grant by
default (`messaging.grants.user_started_tasks: on`). Use `pacer delegate --no-grant`,
or `grant: false` with `task.delegate`, to opt out for one task. Planner delegates
and conversations do not receive this default grant. Managed tasks run with strict
enforcement; unsupported interactive launches are refused instead of silently changed to headless; their children use `dispatch.review`.

`acceptance_timeout_min` (or `--acceptance-timeout-min`) is an integer from 1 to 120, default 10. It limits the acceptance command separately from the executor timeout. Retries preserve it. Timed-out results include `timedOut: true`, the deadline in the tail/summary, and a hint to raise this field.

`acceptance` runs exactly as written, as `bash -c "<cmd>"` (or `sh -c` where bash is
unavailable): idioms like `grep -v ... | (! grep .)` or `git log | grep -q ...` keep
their ordinary meaning. Set `acceptance_pipefail: true` (or `--acceptance-pipefail`),
or write `set -o pipefail;` at the start of the command yourself, to fail the check on
a non-final pipeline stage's exit code too. The result always reports the acceptance
command's exit code and which shell/options ran it; a 141 (SIGPIPE) or an instant,
empty-output failure comes with a hint, since both often mean a piped command raced
past an earlier stage rather than the task actually failing.

Delegate accepts kind aliases in `--kind` and brief files: `bugfix`, `fix`, and `bug`
map to `debug`; `test` maps to `tests`; `doc` maps to `docs`; and `perf` maps to
`performance`. Tasks store the canonical kind. Invalid kinds list the allowed
values and suggest the closest kind.

Choose current for uncommitted work, research/review, installed dependencies, or small
follow-ups. Choose new for parallel tasks, concurrent user edits, or risky experiments;
omit the choice for auto placement.

`pacer watch <id> [--timeout 600] [--json]` streams the current attempt's output from the start,
then new output and observed state changes until it settles. It uses the service's
`task.get` and `task.log` operations, checking every half second. Re-running it
replays available output. Automatic executor rerouting resets offsets for the new
log source. stdout and stderr retain their own order; ordering between the two
streams is not guaranteed. Archived output must first be restored
with `pacer tasks restore <id>`.

The final event reports the outcome and a next command. Exit 0 means settled,
including failed or needs-input outcomes; it does not mean acceptance passed.
Timeout defaults to 600 seconds (integer 1–3000); timeout or error exits 2.
Ctrl-C exits 130. Timeout and Ctrl-C stop observation; the task continues independently.
Use `pacer stop <id>` to cancel execution, or `pacer attach <id>` for a live terminal.

`--json` emits newline-delimited JSON. Every event contains `type` and `task_id`:

| Type | Additional fields |
| --- | --- |
| `state` | `state` (initial state and each observed change) |
| `output` | `stream` (`stdout` or `stderr`), `source` (opaque log identity when supported by the service), `offset`, `next` (byte offsets), `text` |
| `settled` | `state`, `summary`, `question` (or null), `next` (suggested command) |
| `timeout`, `interrupted` | No additional fields |
| `error` | `message`; also printed to stderr |

Use watch in planner workflows instead of repeatedly tailing private log files.
Use wait when only the final task summary is needed.

`pacer wait <id> --timeout 600 --json` blocks until a task leaves queued/running, or times out.
Timeout defaults to 600 seconds, maximum 3000; exit 0 means settled, exit 2 means timeout
(or invalid input). Review the diff and run acceptance before
`pacer review <id> --accept|--reject [--kind <kind>] --json`.
Use `pacer stop <id> --json` to cancel.
`pacer retry <task-id> [--executor <id>] [--json]`: Re-delegate a task's stored brief.
`--executor` picks the runner; otherwise routing chooses. Refused while the task
already has a queued or running retry.
`pacer ask "<question>" [--scope dispatch|task:<id>|repo:<path>] [--json]` outside an executor session asks the
[assistant](assistant.md) once and prints the answer and its sources. Proposed actions are printed as the equivalent
`pacer` commands and are never run.
Executors that cannot continue run `pacer ask "<one question>"` once and stop.
This requires an executor session with `PACER_TASK_ID`; the task settles as
`needs_input` and raises a question under Needs you. Use
`pacer answer <task-id> "<text>"` to answer. A local direct-backend task with a
resumable session continues: the asking executor resumes its own session in the same
worktree, after the same project policy admission as a new attempt (another admitted
executor replays the thread if policy now excludes it). Otherwise, or when policy holds
the continuation, the answer retries on the same executor; the retry brief
includes cumulative `qa: [{ q, a }]`, rendered as `## Question / Answer`.
Answers contain 1–2000 characters. `--json` prints the returned
`{ task, retry }` result as JSON. Answer text that starts with `--` is given after a
separator: `pacer answer <task-id> -- "--flag off"` treats `--flag off` as the answer,
not as options. Answering twice or answering a task that is
not waiting for input returns a conflict. `pacer stop <id>` closes a waiting question.
Messages already waiting for the task, pacer's nudges and other tasks' run-end reports
do not close the question: they are delivered with the answer, or after the retry's run
if the task, or its answer, becomes a retry. A message sent to the waiting task with `pacer msg send` resumes it
at once without an answer and closes the question.
API clients use `task.answer { id, text, expect_rev? }`; MCP planners use
`task_answer { task_id, text, expect_rev? }`. Both return `{ task, retry }`. Task summaries (including MCP `task_status`)
include the question, its timestamp and any recorded answer.

`pacer delegate --interactive [--group <name>]` starts a routed, budgeted, reviewable
delegated task with a live terminal, instead of a one-shot run; see
[Interactive lanes](dispatch.md#interactive-lanes). `pacer send <task-id> "<message>" [--force]`
delivers one message into an interactive lane's running agent without starting a new attempt. Nothing
is typed unless the agent is its terminal's foreground process. API clients use
`task.send { id, text, force?, expect_rev? }`; MCP planners use `task_send`.

Use `pacer report-limit <provider>` to record a quota limit, and
`pacer dismiss <id...>` to hide cards. Unknown ids are reported and the command
exits 2; known ids are still dismissed.

`pacer limits check [--json]` shows where each account's usage comes from,
when it was captured, its age and freshness, and its verdict and usage window.
Text output lists one line per account, with `no data` and `never` for missing
readings and a `stale` marker for old readings. An indented second line shows
an error or a hint when available. JSON returns an array with `account`, `kind`,
`source`, `capturedAt`, `ageS`, `stale`, `verdict`, `usedPct`, `window`, `resetsAt`,
`runners`, `error` and `hint`. A successful check exits 0.

Task attempts save their final diff and file statistics in the run directory. Review can still show these changes after the worktree is removed; older tasks without saved evidence still require their checkout.

`pacer clean [--dry-run] [--force] [--json]` removes pacer-owned worktrees of
terminal tasks that have been reviewed, dismissed or resolved. Only tasks run
in a new worktree under pacer's worktrees directory are eligible. Dirty worktrees
are kept with `uncommitted changes; use --force` unless `--force` is given.
`--dry-run` reports what would be removed without changing files. Cleanup deletes
disposable run files while retaining saved review diffs, and always keeps branches. Text output
lists removed or kept task IDs and reasons, or `nothing to clean`; exit status is 0.

If a task's source repository was deleted, plain clean keeps the task with
`source repository is missing; use --force to delete the worktree`. With `--force`,
clean deletes only that task's own worktree, `<worktrees>/<repo-tag>/<task-id>`, after
checking that no path component is a symlink. It renames the folder to a
`.pacer-delete-*` name inside the worktrees folder, verifies it is still the same
folder, then deletes it; if a check fails, the task is kept and nothing is deleted.
`--dry-run` shows the same decisions and renames nothing. A symlinked worktrees
folder blocks only this forced direct delete (`worktrees folder is a symlink; not
deleted`); normal cleans, with the repository present, still use `git worktree
remove`. A `.pacer-delete-*` folder left by an interrupted forced clean is listed
as kept and must be removed by hand. Remote tasks whose repository is missing are
kept, because remote cleanup needs the local repository.

JSON contracts:

| Command | Top-level fields |
| --- | --- |
| status | generatedAt, strategy, planner, mode, disabled, calendarPace, providers, executors |
| route | kind, ranked, excluded |
| limits check | Array of per-account usage, source, capture time, freshness, runners, error and hint rows |
| delegate | id, createdAt, kind, requestedExecutor, timeoutS, brief, state, attempts, placement; optional runtime fields, including executorFallback |
| tasks id, wait, stop, retry | task_id, state, kind, requested_executor, optional executor_fallback, placement, attempts (each with executor, model and account), optional current_attempt (executor, account, model, started_at of the in-flight attempt), result, review, resolved |
| tasks | Array of task summaries |
| review | recorded |
| clean | removed (task IDs), kept (objects with id and reason) |

The task summary matches MCP task_status; delegate keeps returning the full task record.
The text form of `pacer tasks` and `pacer tasks <id>` shows `executor · account · model` for the in-flight attempt, else the latest one.

`pacer tasks` omits workflow run step tasks (a workflow step, its retry, or work it delegated) and engine-owned tasks (`orchestrate` and `workflow-root`). `--include-run-steps` adds the step tasks and still omits engine-owned tasks. `--all` includes archived ordinary records; step tasks stay omitted unless `--include-run-steps` is also set. `pacer tasks <id>` shows a step or an engine-owned task by id, including an archived record.

When `--executor` names an executor that cannot run (for example signed out,
blocked, out of quota or at its limit), pacer keeps its fallback behavior and
runs the next eligible executor, but records it: `executorFallback` (task record)
or `executor_fallback` (summary) holds `{requested, reason, executor}`, `tasks <id>`
and `delegate --wait` print `executor: requested <id>, ran on <id>: <reason>`, and
the `tasks` list adds `(requested <id>: <reason>)` to the row. `placement` is about
the worktree, not the executor.
Needs attention clears for partial/failed tasks reviewed with either verdict, whose worker
worktree was removed, or whose tracked/untracked file contents already match the base branch
tip. The brain checks at most once per task per minute and exposes `resolved` with reason
`reviewed`, `worktree removed`, or `already on <branch>`. Running and attention cards with
live Orca terminals open their session on click or Enter/Space; unavailable sessions show a
short action error.

## Agent messages

`pacer msg send <task> "<text>" [--wait]` sends a message to a task's agent;
`--wait` returns its reply. Use `--question` for a question and
`--answer <message-id>` to answer one. `pacer msg inbox [--wait]` reads your
messages, `pacer msg read <message-id>...` marks them handled, and
`pacer msg log <task>` shows the task thread. `pacer msg close <task>` closes
the conversation without a review verdict. `pacer tree <task>` shows turn state.
Messages to a settled agent resume its native session in the same worktree.

`pacer msg policy` shows the effective rules and their layers. Add
`--check --from <participant> --to <participant> --kind <kind>` to explain a
route without sending. `pacer msg policy --project <repo-path>` reads one
repository's rules; `--set-file rules.json --expect-rev N` sets them and
`--remove --expect-rev N` removes them. The file can contain a rules array or an
object with `rules`, optional `max_turns` and `liveness`. The project layer wins
over global rules; tree overrides win over the project layer.

Claude Code and Codex planner installs include `SessionStart`, `PreToolUse`,
`Stop` and `UserPromptSubmit` hooks. The last two surface pending messages;
the default Stop hook can block a planner twice for the same message set. Set
`messaging.hooks.stop` to `inject_only` or `off` to opt out of blocking. Hooks
do not mark messages read; answer or mark them read after handling them.

## Design canvas

`pacer canvas` manages design canvas projects (a folder with `canvas.json` and
standard HTML boards) and does everything the canvas screen does except show the
picture. Every subcommand accepts `--json`; paths are resolved to absolute paths.

```
pacer canvas list
pacer canvas open <path>
pacer canvas create <path> --name <name>
pacer canvas show <id>
pacer canvas boards <id>
pacer canvas board get <id> <board> [--view <view>]
pacer canvas board set <id> <board> [--title <t>] [--status draft|ready|approved [--override-findings]] [--x <n> --y <n> --w <n> --h <n>] [--section <s>] [--viewport phone|tablet|desktop] [--variant-of <board>|none]
pacer canvas board remove <id> <board>
pacer canvas findings <id> [--board <b>] [--view <view>] [--severity block|warn|info]
pacer canvas check <id> [--board <b>] [--view <view>]
pacer canvas revisions <id> <board>
pacer canvas restore <id> <board> <hash>
pacer canvas export <id> --out <dir>
pacer canvas close <id>
pacer canvas screenshot <id> <board> [--view <view>] [--viewport <w>x<h>] [--theme light|dark] [--out <file>]
pacer canvas set <id> [--send-mode batch|immediate] [--forget-check-kinds]
pacer canvas attach <id> [--view <view>] [--lease <lease>]
pacer canvas detach <id> --lease <lease> [--view <view>]
pacer canvas comments <id> [--board <b>] [--state open|addressed|resolved] [--lease <lease>]
pacer canvas reply <thread> <text> [--lease <lease>]
pacer canvas addressed <thread> --revision <hash>
pacer canvas resolve <thread>
pacer canvas reopen <thread>
pacer canvas comment <id> <board> <text> [--at <x>,<y>] [--view <view>]
pacer canvas send <id> [--new-agent] [--view <view>]
pacer canvas wait <id> --lease <lease> [--view <view>] [--confirm <hand_over>] [--timeout <s>]
pacer canvas build <id> <board>... [--workflow <id>]
pacer canvas kinds
pacer canvas enable <kind> [--yes]
pacer canvas disable <kind>
pacer canvas start <kind> --brief <text> [--repo <path>] [--title <t>] [--input key=value]...
```

`show` prints one line per board: id, status, view, problem (`-` when none) and title.
Writes read the project's current revision first and send it as `expect_rev`, so a
concurrent change returns `conflict`. Setting `approved` is for the person.

`findings` lists what check plugins found about each board's current content, one line per
finding: id, severity (`block`, `warn` or `info`), board and view, the plugin and rule, the
element selector when there is one, and the message. `check` runs the checks now and prints
the same list; it needs the running service, as `screenshot` does, and takes a few seconds per
board. The service also checks a board by itself when it changes. A check plugin that is
slow, fails or answers badly leaves one `info` finding naming it and does not hold up the
others. A board with no layout report (no pacer page shows the canvas) has a blocking
`render.unverified` finding: "Not verified: no renderer". While a board has a blocking finding,
`board set --status ready` and `--status approved` are refused with `conflict`, and a `ready`
or `approved` written into `canvas.json` is shown as `draft` with a note. The person can pass
`--override-findings` with the status; the override holds for that content only, and it covers every finding on that content, also one made later (an override made while a board was "not verified" also covers what a plugin finds once a page renders it). Agents cannot.
With no check plugin enabled none of this applies.

A check plugin applies only to a project whose current or remembered `kind` it declares in
`canvasCheck`; a project with no `kind` gets no checks, and naming one later narrows the
checks to it. "No renderer" never clears by itself: pacer looks at the board again when you
open the board's canvas page (a page that can show the project connects; at most once a minute for one content, however often a tab reconnects), and `check`
asks again. While no page is connected the service runs no check loop. An executor reads
findings (`canvas findings`) but cannot run checks (`canvas check` is refused): in its own
process it can set `ready` only on a project no check plugin applies to, and otherwise the
service's stored findings decide and it is told so. Finding text is the plugin's words, not
pacer's or yours, and is marked that way wherever an agent reads it.

pacer remembers every `kind` a project's `canvas.json` has named, so changing or removing
`kind` there does not switch a check plugin off; `pacer canvas set <id> --forget-check-kinds`
(the person's) clears them. A board that no check has looked at yet, or whose shared files
changed since, is shown as `draft` ("checking") rather than `ready`. Checks run in the pacer
service only: `board set --status approved` from a terminal reads what the service has
stored for the content, and says to start pacer when it is not running.

`build` is the person's step after approval, answered by the running service: it refuses a board the service holds no approval of for its current content (canvas.json's word does not count), refuses with "commit the design first: <paths>" while the project folder has uncommitted changes (its `handoff/` folder aside), calls the kind's own handoff tool as the person's tool call without writing into your checkout, and starts a run (default workflow `pacer-dev/feature`; an unknown one is refused with the installed list). The handoff files are committed on the run's own branch before its first step, so each step's worktree has them; your checkout, index and branch are not changed. The run's brief names the handoff files by repository-relative path and the command that checks each built screen.

`kinds` lists the canvas kinds that plugins offer and whether each is on. A kind is off in a
fresh home, so a fresh install behaves as before. `enable <kind>` is the person's one step: it
shows what it will do, asks (or takes `--yes`), then enables the plugin that serves the kind and
grants the capabilities it declares, lets planner sessions list its tools and run its commands
(`pacer x`, the same opt-in as `pacer plugin tools <id> on`), and installs its skill into each
connected harness through the installer, undoable like the pacer skill. Its tools reach only the
registered canvas project folders and the design system sources those projects link, for the
duration of a call; an executor's call reaches only the projects inside its own worktree.
`disable <kind>` reverses all three. Both are for the person at a terminal, outside executor and
planner sessions; `canvas.kind.enable` with `preview: true` shows the same plan to anyone who may
use the operations. The core names no kind: its id and title come from the plugin's manifest.

`start <kind>` starts the workflow a kind offers (`pacer canvas start design --brief "A pricing page"`
starts a design run) and prints the run id, the workflow and the project folder. It is the person's, like
`enable`: an agent, in an executor or planner session, is refused. The kind has to be on, otherwise it says
`Turn on <title> first`. The project lives in `<kind>/<slug>/` in the repository (`--repo`, default the current
repository), where the slug is the title (default: the brief's first line) lowercased, with every run of other
characters turned into `-`, at most 48 characters; a folder that exists, or that another run has planned,
gets `-2`, `-3`. The first line of the run's brief names the folder (`Project folder: design/<slug>/`).
`--input variants=<n>` picks the number of variants the kind offers (for design: 1 to 3, default 2);
any other input is refused. The operation is `canvas.kind.start`.

`screenshot` needs a running service (an executor takes it in its own process, under its worktree's scope) and Chrome, Chromium, Edge or Brave on its machine;
`PACER_CANVAS_BROWSER`, in the service's environment, names a browser's program elsewhere. It
shows the board at its own size, or `--viewport`, in a browser with no network, and prints
the path of the PNG, or copies it to `--out`. Without a browser it fails with `no_renderer`.

The comment subcommands and `export` run in the calling process, so the caller's
identity is its own environment. `set`, `comment`, `send`, `resolve` and `reopen`
are the person's and work only from a terminal outside executor and planner
sessions; an agent pacer recognizes by its environment does not count as the person
even in a terminal, and neither does a call with a lease. An agent attaches, which prints a lease; `wait`, `comments` and `reply`
take it with `--lease`. `wait` returns the comments with a `hand_over`; pass it back
as `--confirm` on the next wait, before editing, or list or reply with the lease.
`comments <id> --lease <lease>` (the MCP `canvas_comments_list` with the lease)
confirms the comments it lists without blocking; `wait --confirm` also waits for new
comments. Unconfirmed comments come back. Text that looks like a flag, such as a reply
of `--json`, goes after a bare `--`: `pacer canvas reply <thread> --lease <lease> -- <text>`. Keep the lease private. The MCP tools
`canvas_attach`, `canvas_comments_wait`, `canvas_comments_list`,
`canvas_comment_reply` and `canvas_comment_addressed` do the same for agent sessions.

## Setup

`pacer init [--planner <id>] [--yes] [--agents a,b] [--no-dashboard] [--json]`
sets up planner selection, strategy, login service and agent integrations in
order. `pacer setup` is an alias. Planner choices are
claude-code, codex, cursor and opencode. With several detected planners, a TTY
shows a numbered choice defaulting to the current strategy's planner. Explicit
`--planner` skips the question. With no CLIs, init creates a valid starter using
claude-code and explains how to choose another later.

Existing strategies are preserved; changing planner updates only the planner
line. Completed steps print “✓ … (already done)”. Each unconnected detected agent
shows a file preview and undo command before its own y/N consent prompt. `--yes`
accepts these setup steps; `--agents` limits selection. No MCP servers are added. Undo an
integration with `pacer uninstall <agent>`.

Non-TTY runs set up strategy and service without prompts. Agents connect only
with `--yes` or `--agents`; `--json` returns the summary as data. Non-TTY runs
never launch the dashboard. Setup then prints a summary and opens the dashboard unless `--no-dashboard` is supplied.

Before opening the dashboard, interactive init offers a first delegation when
an executor is ranked and no task has been reviewed or the exercise skipped:
`Try a first delegation now? It runs a tiny docs task in a scratch repo. [Y/n]`.
`--yes` still asks this question because the exercise spends executor budget;
non-TTY and `--json` runs never ask or start it. Declining records the skip.

Accepting calls the v3 `onboarding.try` operation with `{}`. It creates a fresh
git repo with a committed README under `PACER_HOME/onboarding/try-<timestamp>/`
and routes a 15-minute docs task: summarize README.md in three bullet points
into SUMMARY.md, checked with `test -s SUMMARY.md`. It returns
`{task_id, executor, repo}` and init prints the task's executor and review command.
Review with `pacer review <id>` or `pacer open`; accepting or rejecting completes
the first-delegation step. Failures use the normal retry flow.

The dashboard offers `t try a first delegation` while that step is pending and
an executor is ranked, alongside `s` service, `c` connect, `e` add executor and
`k` skip. The task carries `source: "onboarding"`, stays in the task list and review
queue, and is excluded from finished-today statistics. Scratch repos are removed
with `pacer uninstall --all` as part of `PACER_HOME` cleanup.

## Remove pacer

`pacer uninstall --all [--yes] [--binary] [--json]` prints a complete removal
plan from the install manifest, including each connected agent and its account
folder, the installed login service, a leftover Orca plugin from an earlier
pacer, `PACER_HOME`, and the binary path. In a terminal it asks once: `Remove all of this? [y/N]`.
Without a terminal, pass `--yes`; otherwise it prints the plan and exits 2.

Removal runs in order: agent integrations (using their recorded undo operations
and restoring backups), service, plugin, then all of `PACER_HOME`. For a leftover
plugin, remove pacer from Orca Settings > Plugins yourself; the command prints that
instruction. It continues after individual failures, reports each step as `ok` or
`failed`, and exits 1 if any step failed. Review the plan carefully: `PACER_HOME`
contains configuration, history and account data. Paths resolving to your home
directory or `/` are refused.

The binary is left in place unless you pass `--binary`. Development runs refuse
to delete the shared Bun/Node runtime; use an installed pacer binary for that
option. If the binary is inside `PACER_HOME`, removal requires `--binary`.
`--json` returns `{plan, results}`; prompts and errors use stderr.
Existing `pacer uninstall <planner>` remains available for a single integration.

## Orca panel plugin (removed)

`pacer plugin install|update|status|uninstall` and `pacer orca` managed pacer's own
Orca panel and are retired: each prints `pacer: <command> was retired: <hint>` and
exits 2. Use the desktop app (`pacer open`) and `pacer tasks` or `pacer status`.
Plugins in general are managed with `pacer plugin list|enable|disable|remove`.

## Plugins (unreleased)

pacer's own plugin host (usage readers, executors, …) is separate from the Orca panel:

```sh
pacer plugin list --json
pacer plugin doctor pacer-usage --json
pacer plugin disable pacer-usage
pacer plugin enable pacer-usage
```

`list` shows bundled and installed plugins, their state and capabilities.
`doctor` checks an enabled plugin's handshake and liveness, starting it if
needed. It does not verify a provider login or fetch fresh quota data. `pacer-usage` supplies the
[usage readers](accounts.md#usage-reader-plugin-unreleased). Disabling it stops
new reads through that plugin without selecting a built-in fallback.

Installed plugins need a grant before use. `enable` asks before granting requested
capabilities; `--yes` grants without the interactive question. A version requesting
additional capabilities needs another grant. `remove <id>` removes an installed
plugin; bundled plugins can be disabled but cannot be removed.

### Plugin commands and tools

A plugin can add commands:

```sh
pacer x <plugin> <command> [args...]
```

Everything after the command goes to the plugin as typed, flags that pacer knows included, and never through a shell.
Piped or redirected input (text, up to 256 KiB with the arguments) is passed along; `pacer x` waits for it to end, so add
`</dev/null` where nothing is piped in. pacer removes terminal escape sequences from the output and exits with the
command's exit code. A command that could not run prints why and exits 1. A command has 60 seconds.

A plugin can also add tools for agents. They appear in pacer's MCP server as `plugin__<plugin>__<tool>`, their
descriptions start with `[plugin <plugin>]`, and each result says that its content is the plugin's. An executor with a
work grant sees the tools of every enabled plugin and can run its commands. Your planner sessions see a plugin's tools,
and can call them and run its commands (`pacer x` in a planner session), only after you allow it:

```sh
pacer plugin tools                  # which plugins have tools or commands, and whether planner sessions may use them
pacer plugin tools <plugin> on      # or off
```

Run it in your own terminal: pacer refuses it from an agent's session. A planner session that is already open picks up
the change when it next lists its tools. The allowance covers a plugin's tools and its commands alike, because a skill
can tell a planner to run `pacer x`. You at a terminal, and executors with a work grant, need no allowance.

Commands and tools need the running service (the app, or `pacer serve`), which works out who is calling. An executor
is recognized only by its work grant, and its call may read and change files in its own task's folder if the plugin has
the `fs.tree` capability. Your own and your planner's calls bring no folder. Orchestrator turns and paired machines
cannot call plugins. The API equivalents are `plugin.tool.list`, `plugin.tool.call`, `plugin.command.run` and
`plugin.tool.allow`. [The example plugin](../plugins/examples/pacer-example-tools/README.md) has both.

## pacer open

`pacer open [--print] [--logout] [--browser] [<screen>]` opens the pacer app
using a one-time sign-in link: in an Orca browser tab when Orca is running,
otherwise in your default browser (`--browser` forces the default browser). The app currently shows a placeholder
until the full app ships. An optional screen selects a page, for example
`pacer open sessions`.

The daemon must already be running (`pacer service install` installs the
background service; `pacer serve` runs it in the foreground). If it is down,
`pacer open` exits 1 and prints `pacer service install` as the next step.
`PACER_PORT` selects the port (default 4317).

- `--print` prints the sign-in URL instead of opening the browser. The link
  expires after 60 seconds and works once.
- `--logout` signs out all browser sessions and exits without opening the app.

## Terminal dashboard

`pacer dashboard [--plain] [--once [--screen home|review|sessions|settings] [--width N]]`
opens a full-screen terminal UI that mirrors the app. It reads and writes only through
the versioned API, connecting to `pacer serve` when it runs and working in-process
otherwise. It refreshes on events and every two seconds; network requests never block
the display. An interactive TTY is required unless `--once` prints a single frame.

Screens are tabs in the app's order: **1 Home** (Needs you, Running, Capacity, Done
today), **2 Review** (evidence and verdicts), **3 Sessions** (running and recent
sessions, watch and timeline) and **4 Settings** (planner and pacing, accounts,
executors, routing, project strategies, strategies, updates, notifications,
appearance). While setup is incomplete, **5 Setup** replaces the work screens.

- `1`–`5` or Tab/Shift-Tab switch screens; `,` opens Settings; `?` lists every key.
- Arrows or `j`/`k` select a row; Enter runs the row's primary action, which the key
  bar names; `.` opens a numbered menu of all the row's actions.
- `d` delegates a task; `f` cycles the repo scope; `R` or Ctrl-R refreshes; `q` quits.
- Review: `a` accept, `s` send back, `r` reject, `t` retry on another executor.
- Sessions: Enter watches here, `t` opens a terminal window, `m` a tmux pane, `s` stops.
- Destructive actions (stop, remove, update, accept) always ask to confirm. Escape
  closes a dialog or goes back.

Status is always a glyph and a label, never color alone. Colors follow the design
system tokens in truecolor, 256 or 16 colors, for dark or light terminals
(`PACER_THEME=light|dark` overrides detection; `PACER_ASCII=1` uses ASCII glyphs). `NO_COLOR` removes color,
`--plain` also removes glyphs, boxes and redraw effects for screen readers and logs,
and `PACER_NO_ANIM` freezes the loading spinner. Exiting, Ctrl-C, SIGTERM and errors
restore the normal screen, cursor and input mode.

### Update checks

`pacer update --check [--json]` checks `latest.json` and reports the current CLI,
latest release and availability.
It exits successfully even when offline and never installs anything. Checks time out
after three seconds; failures are recorded in `~/.pacer/update-check.json`.
The shared check caches results for 24 hours; explicit checks force a refresh.
Text `pacer status` displays a cached update notice; `--line`, `--json`, and `--hook`
never check or display update notices.

Set `PACER_NO_UPDATE_CHECK=1` or add top-level `update_check: false` to the active
strategy YAML to disable checks (including explicit checks). No telemetry is sent:
the only release request is a GET of `latest.json` (and of `cli-nightly.json` on the
nightly channel, below). `PACER_RELEASE_BASE`, including
`file://` bases, works as it does for `pacer update`.

In the dashboard, Settings › Updates checks immediately and asks to confirm before
updating; Escape or `n` cancels. These checks never install a newer release
automatically.

#### Nightly channel

`pacer config set update_channel nightly` subscribes this installation to nightly
builds: signed prereleases of `main`, versioned `<next-minor>-nightly.<YYYYMMDDHHmm>`
(for example `0.16.0-nightly.202611171700`). They are untested daily snapshots.
`pacer update`, `pacer update --check`, the service's `update.check`, text
`pacer status` and Settings › Updates then read both `latest.json` and
`cli-nightly.json` and offer the newer release, so a stable release that is newer than
every nightly is still offered. If one feed cannot be read or holds no valid version,
the other is used and the failed feed's error is reported. The nightly feed is
`https://raw.githubusercontent.com/lamtuanvu/pacer/desktop-updates/cli-nightly.json`,
or `<base>/cli-nightly.json` with `PACER_RELEASE_BASE`. `update-check.json` records the
channel it was computed for, so switching channels refreshes the next check.

With the desktop app installed, Settings › Updates also offers a Stable/Nightly
choice that sets the same key (see
[desktop update channel](desktop-updates.md#update-channel)).
`pacer config set update_channel stable` switches back. pacer never downgrades: an
installed nightly stays until a stable release newer than it ships. `pacer update --to
<version>` still installs exactly the version given, on either channel.

## Console retirement

`pacer console` and its command lines were removed in protocol 3.0. Use
`pacer dashboard` for terminal actions or `pacer open` for the app.

## Remote hosts

See [Remote runners over SSH](remote-hosts.md) for prerequisites and the
`hosts:` strategy table. Host scripts run under `bash -lc`; Linux hosts need
`setsid` from `util-linux`.

```text
pacer host list [--json]
pacer host check <alias> [--repo <path>] [--json]
pacer host setup <alias> [--repo <path>]
pacer host clean <alias> [--json]
```

`list` shows configured aliases, repository keys and running task counts. JSON
rows include `alias`, `ssh`, `maxTasks`, `repos`, `runners` and `running`.
`check` returns `{alias, ok, checks: [{name, ok, detail}]}` in JSON, or one line
per check in text. It exits 0 on success, 1 for failed checks and 2 for invalid
input. `--repo` selects a local repository's mapping; without it, all mapped
checkouts are checked against the current local repository's identity.

`setup` uses the current local repository unless `--repo` is supplied. It asks
separately before cloning a missing host checkout and before setting repo-local
identity, then checks the result. Its y/N prompts require a TTY to approve
changes; it has no `--json` mode. `clean` removes eligible settled tasks' host
worktrees and run directories after review, dismissal or resolution, returning
`{removed, kept}` in JSON. Remote branches are deleted only when their local
task branch exists.

Use `pacer delegate --executor codex@box --worktree new` to select a remote
runner. Results return as a verified git bundle on `pacer/<task-id>` for local
review and acceptance. The API exposes `host.list` and `host.check`; setup and
cleanup are CLI-only.

## Accounts, runners and configuration

See [Accounts and runners](accounts.md) for sign-in, endpoint connections and
budgets, Orca links and account folder behavior.

```text
pacer account list [--json]
pacer account add
pacer account add <claude|codex> <name> [--home <dir>] [--no-login]
pacer account add <claude|codex> <name> --orca <id>
pacer account add opencode <provider> [--model <id>] [--cap-usd <n>] [--usage <quota|metered|unmetered>] [--name <name>] [--no-test]
pacer account add endpoint <name> --usage <quota|metered|unmetered> [--quota-source arkcli] [--weekly-tokens <n>]
pacer account add endpoint <name> --base-url <url> --key <keychain|file|env:VAR|none> --models <id,...> --usage <quota|metered|unmetered> [--context <n>] [--output <n>] [--quota-source arkcli] [--weekly-tokens <n>] [--no-test]
pacer account models <name> [--refresh]
pacer account test <name>
pacer account edit <name> [--base-url <url>] [--key <keychain|file|env:VAR|none>] [--models <id,...>] [--context <n>] [--output <n>] [--usage <quota|metered|unmetered>] [--quota-source arkcli] [--weekly-tokens <n>]
pacer account set <name> --allow-paid true|false
pacer account rm <name> [--delete-home] [--delete-key]
pacer runner list [--json]
pacer runner add <agent#account> [--model <m>]
pacer runner rm <agent#account>
pacer config get [key] [--json]
pacer config set <key> <value>
pacer config migrate
```

Interactive `account add` offers **Model endpoint (OpenCode)**: it lists providers
already signed in to OpenCode, local model servers, a catalog search (OpenCode
stores the key) and **Enter a URL yourself** (URL, hidden key, model
discovery/selection, limits, usage and an optional test). `account add opencode
<provider>` adds a signed-in provider in one command, using the recommended model
unless `--model` is given; `--cap-usd` sets a weekly dollar cap. The explicit
connection form creates the provider and runner automatically and tests by
default; `--no-test` leaves it Not tested. Only a passing test reports Ready.
For `--key keychain` or `file`, read the key from stdin; `env:VAR` refers to an
environment variable, and `none` requires no key. Model limits default to 128K
context and 16K output; size flags accept `K`, `M` and `G` suffixes.

`account models` lists selected models; `--refresh` discovers and prompts for
a new selection. `account edit` without flags is interactive and offers adoption
for an External OpenCode provider, asking for a new key rather than copying one
from OpenCode's config. Flag-based edits and model refreshes leave the endpoint
Not tested; use `account test` to rerun the temporary-repo test. Not working and
Key missing runners are excluded from routing. `account rm --delete-key` removes
a stored Keychain/file key; environment keys remain untouched. The usage-only
endpoint add form above retains the legacy externally configured provider flow.

Commands write the active strategy and validate the whole result. Refused edits
leave its bytes unchanged; successful edits preserve comments and untouched
layout. Legacy provider strategies load unchanged until migration; account and
runner edits ask you to run `pacer config migrate` first. Migration saves the
original as `<file>.pre-accounts.bak` and prints how to restore it.

`config get` returns each effective value and its source: the strategy filename
or `default` (`env PACER_BACKEND` when that override is set). With a key, JSON is `{value, source}`; without a key, JSON maps
setting names to those objects. `config set` prints the change and an undo
command. Account and runner list JSON are arrays (see the accounts guide).

| Key | Value |
| --- | --- |
| execution.backend | `orca` or `direct`; unset and `auto` display as `direct`. `PACER_BACKEND` overrides the saved setting. |
| planner | A runner id, such as `claude-code#work` or `codex`; moves the installed planner integration |
| pacing.order | Comma-separated runner ids; `opencode` means the OpenCode group; `''` clears the order |
| pacing.policy | Existing engine policies: `priority`, `even`, `burn-before-reset`, `cheapest-first` |
| pacing.planner_reserve | Percent, 0–99 (default 15); scales the planner's pace, and is not the probe floor below |
| pacing.planner_reserve_headroom | Percent, 0–99 (default 25); measured headroom a planner account must keep before Pacer will spend its quota on a certification probe |
| pacing.planner_probe | `ask` (default), `auto` or `off`; whether scheduled certification probes may run, given that each spends the certified account's own quota |
| pacing.accounts | `spread` or `fill` (default `spread`) |
| pacing.fill_threshold | Percent, 50–100 (default 90) |
| pacing.balance | `off` (default) or `least-loaded`; spread work across equally acceptable executors by current load |
| pacing.planner_tier_fallback | `on` (default) or `off`; send a complex task to the planner's own account, even when it is ahead of pace, when no other executor declares a model at the complex-task tier |
| update_check | `true` or `false` (default `true`) |
| update_channel | `stable` (default) or `nightly`; which releases `pacer update`, update checks and Settings › Updates offer (see [Update checks](#update-checks)) |

For example:

```sh
pacer config get pacing.accounts --json
pacer config set pacing.accounts fill
pacer config set pacing.order codex#team,claude-code,opencode
pacer config set planner claude-code#work
```

`runner add` uses the id itself, rather than a nickname, and adds the runner to
the default routing rule. Remote `@host` ids require a declared host and support
`codex` and `claude-code`; non-default accounts also need a host account folder.
Account removal refuses accounts used by a runner or planner; runner removal
refuses the planner and the last runner. Homes are retained unless
`--delete-home` is supplied and its y/N prompt confirmed. Logins inherit the
terminal and are started only for newly created pacer-managed accounts unless
`--no-login` is given.

## Plugins

`pacer plugin list|enable|disable|remove|doctor` manage plugins. A plugin that contributes UI (plugin protocol 1.2) is granted its surface kinds as well as its capabilities, and `enable` lists both.

- `pacer plugin ui list [--json]` lists the activity items, panel tabs, settings pages and status items of enabled plugins.
- `pacer plugin settings get <id>` prints a plugin's settings schema, values and revision as JSON.
- `pacer plugin settings set <id> --values '<json object>' [--rev <n>]` validates the values against the schema from the plugin's manifest and saves them. A stale `--rev` fails with `conflict`.

Settings are stored in `$PACER_HOME/plugin-settings.json` (mode 0600), not in the strategy file. The app's plugin pages use the same operations. Secrets are never values: a `secretRef` field holds the name of a secret reference.

## Machine

Every pacer home has a machine identity: a long-lived key, an id derived from it, and a display name.

- `pacer machine show [--json]` prints the name, id and revision. It also warns when the home looks copied from another machine.
- `pacer machine rename <name> [--json]` changes the name. Names are display-only (1–64 characters; control and bidirectional characters are removed) and never change the id. A rename that races another client fails with `conflict`.
- `pacer machine rotate --yes [--json]` replaces the key, prints the old and new ids, and forgets every plugin's recorded transport key. Machines paired with the old id must be told or pair again. Without `--yes` it refuses and exits 2.

The id changes only on rotation. The private key never appears in command output. The API equivalents are `machine.get {}`, `machine.set { name, expect_rev }` and `machine.rotate {}`. Executor sessions may call `machine.get` but not `machine.set` or `machine.rotate`, through the API or the CLI: `pacer machine rename` and `rotate` exit 2 when `PACER_ROLE=executor`. Their client still has to be accepted by the service, for example through a scoped work grant, so `pacer machine show` run from an executor shell can fail.

## Discovery

pacer machines on the same local network can notice each other and offer to pair. Names and versions they announce are unverified. See [LAN discovery](discovery.md) for what is advertised and how prompts are limited.

- `pacer discovery ls [--json]` shows whether this machine is advertised on the current network, under which name, and up to 100 of the pacer machines found, most recent first (`<id prefix>  <name>  <version>`, marked `silenced` when you answered Later or Ignore). It prints a warning when discovery's state file could not be read and discovery was turned off.
- `pacer discovery on|off [--json]` turns listening and advertising on or off on this machine. It works before `pacer setup`, because the switch is kept in discovery's own state, not in the strategy.
- `pacer discovery pair|later|ignore <id-prefix>` answers a found machine. The prefix must match exactly one machine; otherwise the command exits 2. `pair` hands the machine to a plugin that provides pairing, or says that none is installed. `later` silences it for 7 days and `ignore` permanently.
- `pacer discovery mute-network` stops prompts on the current network.
- `pacer discovery network [--advertise on|off] [--json]` lists the networks you answered for, marking the current one with `*`, or sets whether this machine is advertised on the current network. It exits 2 when the current network is unknown.

The API equivalents are `discovery.list`, `discovery.set { enabled, expect_rev? }`, `discovery.respond { discoveryId, action }`, `discovery.network.get` and `discovery.network.set { network, advertise?, muted?, resetId?, expect_rev }`, where `expect_rev` is the `networksRev` that `discovery.list` and `discovery.network.get` return; machines seen on the LAN do not change it. Executor sessions may read but not call `discovery.set`, `discovery.respond` or `discovery.network.set`: `pacer discovery on|off|pair|later|ignore|mute-network` and `network --advertise` exit 2 when `PACER_ROLE=executor`.

## Pause and resume delegation

Set `PACER=off` for a session (for example, `PACER=off claude`) to disable
planner pacing enforcement. Run `pacer pause <duration>` (for example,
`pacer pause 30m`) to pause new work for up to seven days. Durations accept
whole minutes, hours or days, such as `30m`, `1h` or `1d`.
The tray menu also offers **Pause 1h**.
Running tasks continue. New tasks wait with the `paused` queue reason and resume
on the next queue drain after expiry. `pacer resume` ends the pause early.
The API equivalents are `delegation.pause { for, reason? }` and
`delegation.resume {}`. `mode.hold { mode, until? }` holds a budget mode until the
planner window resets (seven days if unknown); `mode.release {}` ends the hold.

Use `pacer executor set <id> --enabled false --model <model> --max-tasks 2` to
change executor settings. Executor readiness, host checks and updates expose
shared progress through `job.get`, `job.list` and `job.cancel` when cancellable.

## Executor models

```sh
pacer executor models <id>
pacer executor models <id> --default <m>
pacer executor models <id> --allow <m>:small --allow <other>:frontier
pacer executor models <id> --remove <m>
```

The full form is `pacer executor models <id> [--default <m>] [--allow <m>:<tier>]... [--remove <m>]`.
Without edit flags it lists the executor's default, allowed and available models.
Tiers are `small`, `medium`, `frontier` or `unknown`. The default must stay in a
nonempty allowed list; change it when removing that model.

The API equivalents are `runner.models.get {id}` → `{revision, runner, default, models}`
and `runner.models.set {id, expectedRevision, default, models}`. The latter saves
the default and full allowed list atomically. Use the revision from a fresh read;
on conflict, read again before editing. Available models come from
`executor.models.available {runner, refresh?}`. See [executor models](executors.md#default-and-allowed-models).

New worktrees fetch `origin` and start at `origin/<default-branch>` rather than the source checkout's current branch. The task JSON records `baseBranch` and the immutable `baseSha`. Use `--worktree-base head` (brief/API: `worktree_base: head`) to opt in to the current HEAD, including detached HEAD. An explicit brief `base` or configured `execution.base_branch` still selects that ref. Fetch or default-branch discovery failures stop creation rather than silently using a stale checkout.

An explicit `--repo` preserves that checkout's real path, including linked worktrees; repository identity can still be shared for project policy. Registered repo keys select the saved checkout when a path is not supplied. Blocked executors and executors with confirmed exhaustion where paid execution is forbidden are excluded from automatic selection and fallback; requesting one explicitly returns an error. A review retry reuses the original local worktree, including uncommitted work.

## Eligibility evidence

Status and routing expose the same eligibility decision used at launch. `route --json` adds `eligibility` on candidates and exclusions, `fallback: "uncertain"` on fallback candidates, and an `uncertain` subset. Human output labels uncertainty and shows historical quota without inventing a reset. See [execution eligibility](executors.md#execution-eligibility-and-evidence).
