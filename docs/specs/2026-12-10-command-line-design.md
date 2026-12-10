# The pacer command line in Rust (piece C0)

Date: 2026-12-10. Status: proposed. Decision T3 (one argument table drives parsing, help and docs) was accepted on 2026-12-09, as were A1 (retire the terminal dashboard), A2 (retire the Orca panel and its verbs) and A7 (drop the classifier bench).
Applies to: `crates/cli/` and, until each verb moves, `src/cli.ts`, `src/commands/`, `src/render/`.
Builds on: the core-loop design (process layer, caller roles), [CLI and skill](../cli.md), [agent control](../agent-control.md), ADR 0021 (installation owner).

## Problem

`pacer` is a client of the v3 operations. The Rust front door answers nine forms natively (`--version`, `version`, `status --line`, `guard` in strict executor mode, `serve`, `api --stdio`, `_session`, `_session-hook`, `self-repair`, and the component descriptor). Every other form replaces the process with `pacer-core`, or exits 69 with `PACER_CORE=off`. About 100 command forms live in `src/cli.ts` (1,023 lines) and 35 files of `src/commands/`. Three things in the TypeScript code are implicit and must become explicit before verbs can be ported safely:

1. Parsing is ad hoc: `parseFlags` treats a flag as boolean when it is last, usage text is a hand-written string, and two lists (the usage text and the role allow-lists) can drift from the commands.
2. Authority is decided in the dispatcher by string comparisons (`PACER_WORK_GRANT`, `PACER_RUN_GRANT`, `PACER_ROLE`, `PACER_ASSISTANT_GRANT`). A verb added without updating both the CLI and the server is a privilege hole.
3. Exit codes, output shape and fail-open behaviour for hook commands are conventions, not rules.

This spec defines the table, the client, the grants, the exit codes and the help rules. It does not change what any verb does; each verb keeps its TypeScript behaviour until its own piece ports it (C2 to C7, S6.W9, S6.C6).

## Goals

1. **One table.** A single static table of verbs drives parsing, usage errors, `--help`, the role allow-lists, the hook list and a generated section of `docs/cli.md`.
2. **One client.** One function chooses how a command reaches the operations, with the order of today's `connectClient`, and no verb talks to the network or the registry itself.
3. **Explicit exit codes and output.** Every code has one meaning; scripts can rely on them.
4. **Hook commands cannot hurt the planner.** Fail open, bounded in time, silent under a grant.
5. **No `pacer-core`.** At the end no verb starts a second program (rule R3 of the build plan; exit gate C8).

Non-goals: shell completion; a plugin mechanism for verbs (plugin commands run through `pacer x`); changing any operation's parameters.

## The argument table

The table lives in `crates/cli/src/table.rs` as static data. Every verb is one row; subcommands (`run start`) are rows whose path has two or more words. Rows are plain Rust structs so a test can walk them.

```
Verb {
  path: &["run", "start"],          // words after `pacer`; unique across the table
  summary: "start a workflow run",  // one line, imperative, no trailing period
  args: &[Arg { name, kind, required, variadic, help }],   // positionals, in order
  flags: &[Flag { name, short, kind, repeatable, required, default, env, help }],
  op: Op::Call("run.start") | Op::Local | Op::Stream | Op::None,
  roles: RoleSet,                    // who may run it, see below
  needs_service: bool,               // refuses in-process mode, see Client
  hook: Option<HookKind>,            // fail-open hot-path verbs
  json: Json::{None, Flag, Always},  // whether --json exists
  stage: Stage::{Native, Core, Retired(&str)},   // transition only
  hidden: bool,                      // internal verbs, never listed
}
```

`kind` is one of `bool`, `string`, `int(min,max)`, `enum(&[..])`, `path`, `duration`, `op-name`, `text-or-stdin`. A flag with `kind = bool` never takes a value; every other kind requires one. This replaces the "boolean if last" guess of `parseFlags`.

`stage` exists only while verbs move. `Core` rows are executed by handing the process to `pacer-core` exactly as today; `Native` rows run in Rust; `Retired(hint)` rows exit 2 with the hint. Piece C8 deletes the `Core` variant and `core_exec.rs`; after it a `Core` row cannot be written.

### Parsing rules

1. Words before the first flag select the verb by longest match on `path`. The remaining words are positionals and flags in any order, except that a flag value may not start with `--` unless written `--flag=value`.
2. `--flag value` and `--flag=value` are equal. `-` alone is a positional meaning stdin for `text-or-stdin` and `path` kinds that declare it (`--brief-file -`, `--params-file -`). `--` ends flag parsing.
3. Short flags exist only for `-h` (help). No other short flags are added.
4. An unknown flag, a repeated non-repeatable flag, a missing required argument, a value outside a range or an unknown enum value is a **usage error**: one line `usage: pacer <verb path> <usage>` on stderr and exit 2. The line names the problem first when the usage alone would not (`pacer wait: timeout must be 1 to 3000`).
5. Flags may precede the subcommand word (`run --json show`), because scripts written for the TypeScript CLI do this. The parser collects the leading flags that the verb family accepts and then matches the path.
6. Sizes are bounded at parse time: `--params`, `--params-file` and `--brief-file` at most 256 KiB (matches `api call`); a longer input is exit 2 with `too_large`.
7. Text arguments (`answer <id> "<text>"`, `send`, `ask`) are one positional each. Variadic positionals are declared (`dismiss <task-id...>`).
8. Numbers are decimal integers; no locale parsing. Durations are the forms the operation already accepts (`pause <for>` is passed through as a string and validated by the operation).
9. The environment is read once at start-up into a `CliEnv` value (`PACER_HOME`, `PACER_PORT`, `PACER_API`, `PACER_ROLE`, the four grant variables, `PACER_ENFORCEMENT_*`, `NO_COLOR`, `COLUMNS`). No verb reads the environment itself.

### Output rules

- Success output goes to stdout, diagnostics and errors to stderr. Output always ends with exactly one newline.
- Errors from the CLI are `pacer: <message>` (`pacer <verb>: <message>` for usage errors that name a verb). With `--json` an error is one line `{"error":{"code":"...","message":"...","hint":"..."}}` on stderr (the shape `pacer api` uses today); success JSON is on stdout.
- `--json` exists exactly where `json != None`; the table says so and the help shows it. JSON field names are the operation's.
- Text from untrusted sources (task titles, plugin output, discovered machines, message bodies) has terminal control sequences stripped before it is printed (as `x` does today). Raw bytes are printed only by verbs that declare `Op::Stream` for a recording or a terminal.
- Secrets: any parameter value whose key ends in `key`, `token`, `secret`, `password` or `credential` is replaced with `[redacted]` in every echoed error, as `api call` does. The CLI never prints a grant or the token file.
- Colour only when stdout is a terminal and `NO_COLOR` is unset. Width is `COLUMNS`, else the terminal width, else 80.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | The command did what was asked. Includes "nothing to do" and hook commands that failed open. |
| 1 | The command ran and failed: the operation returned an error that is not a usage or refusal error (`not_found`, `conflict`, `unavailable`, `internal`, `timeout` of a transport), the service is unreachable for a verb that needs it, a result is a merge conflict or a failed check. |
| 2 | Usage error; a refusal (`not_allowed`, from the CLI's role check or from the service); `invalid_input`, `too_large`, `unknown_op`; and a **wait timeout** (`wait`, `msg send --wait`, `canvas wait`), which is the documented meaning for waiters. |
| 69 | Transition only: the verb is not available in this build (`PACER_CORE=off` with a `Core` row). Removed with C8. |
| 130 | Interrupted by Ctrl-C (SIGINT) in a long-running verb. The observed task is not stopped. |

Two exit cases carry over from TypeScript and are listed so nothing changes by accident: `guard` exits 2 when it denies, as the planner hook protocol requires; `pacer api call` returns 1 today for `not_allowed` and this spec makes it 2, so a refusal is 2 everywhere (a recorded difference; scripts that tested for 1 on a refusal need the change). A write failure on stdout or stderr exits 1.

The mapping from an operation's error `code` to the exit code is one function in `crates/cli/src/exit.rs`, with a test that lists every code the protocol defines.

## Help text rules

Generated from the table; nothing is hand-written except each row's `summary`, argument and flag help.

1. `pacer help`, `pacer --help`, `pacer -h` and `pacer <verb> --help` print help and exit 0. `pacer` with no arguments runs `status` (as today).
2. The top-level help is a list of rows in a fixed group order (core loop, accounts and plugins, install and service, sessions and messaging, workflow and canvas, meta), each `  <usage>   <summary>` with summaries aligned in one column. Hidden and retired rows are not listed. It ends with the JSON field lines the current help carries for `status`, `route`, `delegate` and the task verbs, which are a table property of those rows (`json_fields`).
3. Usage syntax: `<arg>` required, `[arg]` optional, `a|b` alternatives, `...` variadic, `[--flag <value>]` optional flag with value, `[--flag]` boolean. Required flags are unbracketed.
4. A verb's help is its usage line, its summary, then one line per argument and flag (`help` field), then its environment variables.
5. An unknown command prints `pacer: unknown command "<word>"`, then a pointer `Run: pacer help`, exit 2. It does not dump the full help.
6. A retired verb (`dashboard`, `orca`, `bench`, `config migrate`, `plugin install|update|status|uninstall`) prints `pacer: <name> was retired: <hint>` and exits 2. The hint names the replacement (for `dashboard`: `status`, `tasks`, `watch`, `attach`, or `open` for the web app). Retired rows are removed one release after they first ship.
7. Help is stable text: `crates/cli/tests/golden/help.txt` holds the full top-level help and one verb's help per family. A change to a summary or usage updates the golden file in the same change, so script authors can see it in review.
8. `docs/cli.md` contains a verb list between two marker comments; a test regenerates it from the table and fails on a difference. Prose stays hand-written.

## Client and grants

The client is `crates/cli/src/client.rs`. It returns a handle with `call(op, params)`, `hello()` and `subscribe(since)`, and it is the only code that decides between the service and the local registry. The choice, in order (first match wins):

1. `PACER_ASSISTANT_GRANT` set: only the `mcp` verb may run (the table's role check refuses everything else before any client is built).
2. `PACER_WORK_GRANT` set: HTTP to the service with the grant as bearer. Never the token file, never in-process.
3. `PACER_RUN_GRANT` set: the same with the run grant (API-5b).
4. The call is one of the strict-step enforcement reads and `PACER_ENFORCEMENT_TOKEN` is set: in-process, read-only. Any other operation under that token needs a work grant.
5. `PACER_ROLE=orchestrator` with no run grant, or `PACER_ROLE=executor` with no work grant: refused (`not_allowed`), exit 2, no network call.
6. `PACER_API=inprocess`: in-process.
7. A token file exists at `$PACER_HOME/token`, is mode 0600 and owned by the caller, and `GET /health` answers 200 with header `X-Pacer: 1` within 300 ms: HTTP with the token as bearer. A token file that is readable by group or others is refused with a hint (`chmod 600`); this check is new and is called out in the review because the TypeScript client does not make it.
8. Otherwise: in-process, running the same native operation registry the service uses. Not a second implementation and no `PACER_CORE`.

Rules that hold for every branch:
- The base URL is always `http://127.0.0.1:<port>`; the port comes from `PACER_PORT` (default 4317) and is validated as 1 to 65535. The host is never read from the environment, so a bearer cannot be sent to another machine. The service checks the `Host` header (SEC-3).
- **Service-only operations** refuse in-process mode with exit 1 and the hint "Start pacer serve; set PACER_PORT to select its connection": `task.takeover`, `session.*`, `client.control.*`, `desktop.*`, `canvas.board.report`, `canvas.board.screenshot`, `canvas.check.run`, and every plugin call operation. The table marks these verbs `needs_service`.
- With an explicit `PACER_PORT` and no service answering, the CLI fails instead of falling back to in-process mode (the selected service is unavailable).
- Long operations (`assistant.selftest`, `assistant.ask`, `assistant.summarise`) use a 360 s client timeout; the default is 15 s.
- The CLI sets `X-Pacer-Client: cli` and sends the protocol version it was built for (`hello` check: an unsupported service version is `unknown_op`, exit 2, with the hint to upgrade).

### Role allow-lists

One function `permits(role, verb)` reads `roles` from the table. The roles are: `person` (no grant, no role), `work_grant`, `step_worker` (a work grant verified as one step's worker), `participant` (a work grant whose caller is a resolved run participant), `run_grant` (orchestrator), `assistant_grant`, `executor_strict` (enforcement token), `executor_plain` (no grant). The allowed set per role is:

| Role | May run |
|---|---|
| `person` | every non-hidden verb |
| `work_grant` | `dispatch`, `mcp`, `api`, `review`, `x`; the planner hooks as silent no-ops (below); `guard` with an enforcement token in strict mode |
| `step_worker` | the above plus `step result`, `step artifact`, and a structured `ask` for its own step |
| `participant` | the above plus `run show`, `run list`, `workflow list`, `workflow validate` (reads only) |
| `run_grant` | `review`, `stop`, `step result|skip|retry|artifact`, `run decide|choose|submit-graph|sync|publish|show|list`, `workflow list|validate`, `answer`, `question`, `ask --type ...`, `api`, `mcp`. Never `delegate`, `run answer`, `run cleanup`. |
| `assistant_grant` | `mcp` |
| `executor_strict` | `guard` |
| `executor_plain` | nothing (refused before any call) |

A refusal prints the sentence the TypeScript CLI prints for that role (for example `pacer: work grants only allow scoped dispatch commands`) and exits 2. The server's tests import the same table (`crates/cli` exposes it as a library item) and assert that every operation a verb calls is permitted for that role by the server's own caller policy, and the reverse for refusals. A verb added to the table with no `roles` value fails to compile.

`status` under a work grant (other than the hook form) is refused with `pacer: work grants cannot read global status`, exit 2, as the Rust front door does today.

### Hook commands

Verbs with `hook = Some(..)`: `statusline`, `status --hook <planner>`, `session-start --planner <planner>`, `guard --planner <planner>` (non-strict), `msg hook session|stop|prompt --planner <planner>`, and `_activity`, `_task-history` as hidden maintenance workers. They run in the planner's event path on every prompt, tool use and stop, so:

1. They never block longer than 1.5 s in total. Any service call is bounded below that. A timeout is an error.
2. On any error (service down, bad cache, corrupt file, internal fault) they print nothing and exit 0. The fault is written to the log file (`logs/hooks.log`, rotated), never to stdout or stderr.
3. Under a work grant, a run grant or an orchestrator role they exit 0 with no output and dispatch nothing, so the user's own planner session is not blocked by a refusal.
4. `status --hook` answers from local files when the service is down.
5. `guard` is the exception to rule 2 in one case: in strict mode a forbidden action is a denial, exit 2, logged. An internal fault in `guard` fails open (exit 0) unless the enforcement token is present and strict mode is set, in which case it fails closed (exit 2).
6. Warm latency target: under 100 ms for `session-start` and `status --hook`, measured on the build host; no interpreter or second binary starts.

### Long-running and interactive verbs

- `wait <id> [--timeout <s>]` default 600, range 1 to 3000, exit 2 on timeout, exit 130 on Ctrl-C. Timeout and Ctrl-C stop observation only.
- `watch <id>` streams until the task settles, same timeout range and codes.
- `attach` needs a raw terminal; it restores the terminal on every exit path, including a signal. `--open terminal|tmux` hands the terminal to the opener (no `orca`).
- `mcp [--assistant]` serves JSON-RPC on stdio; closed stdin exits 0. It builds its own connection through the client rules above (an assistant grant selects the assistant tool set).
- `serve [--port <n>]` and `api --stdio` are native today and keep their forms. `serve --internal` and the secrets-on-stdin frame are removed with the core.

### Internal verbs

`_session <run-dir>`, `_session-hook <run-dir>`, `_attempt`, `_attempt-exec`, `_task-history`, `_activity` are `hidden`. They are not in help or docs, run only when their environment proves who started them (the admission directory and session variables, or the run directory and report token), and are exempt from the role gate exactly as `is_session_attempt_plumbing` is today. `--pacer-component-descriptor` and `--pacer-identity` are hidden machine-readable forms and take no other argument.

## Verb inventory and owners

Groups and the piece that makes each native. Operation names are the table's `op` values.

| Group | Verbs | Piece |
|---|---|---|
| Core loop | `status`, `pause`, `resume`, `route`, `project strategy`, `delegate`, `wait`, `review`, `task request-review`, `dismiss`, `tasks`, `tasks prune|restore`, `stop`, `answer`, `send`, `retry`, `clean`, `report`, `report-limit`, `limits`, `use`, `strategy`, `config get|set`, `dispatch ...` (25 forms) | step 1 pieces, table rows by C1, hooks by C2 |
| Hooks | `statusline`, `session-start`, `status --hook`, `guard`, `msg hook`, `_activity`, `_task-history` | C2 |
| Accounts and plugins | `account`, `runner`, `executor`, `plugin list|enable|disable|remove|doctor|settings|ui|tools|run`, `x` | C3 |
| Install and service | `install`, `uninstall`, `init`, `setup`, `doctor`, `integrations refresh`, `update`, `service`, `desktop-update`, `open` | C4 (or step 3) |
| Sessions and messaging | `session`, `attach`, `takeover`, `watch`, `msg`, `tree`, `question`, `host`, `machine`, `discovery`, `attachment`, `mcp` | C5 |
| Workflow and canvas | `run`, `step`, `workflow`, `canvas`, `ask` | S6.W8, S6.W9, S6.C6 |
| Meta | `api list|describe|call`, `api --stdio`, `serve`, `help`, `version`, `--version` | C1, C7 |
| Retired | `dashboard`, `orca`, `bench`, `config migrate`, `plugin install|update|status|uninstall`, `self-repair`, `--pacer-fixture-startup-cleanup`, `--pacer-native-transport-test` | D, C7, C8 |

Verbs whose operation is still in the core (the table's `Core` rows) keep working through the hand-off until their piece lands; the table is complete from the start of C1 (every current form has a row), so help and the role check cover them too.

## Tests

1. **Table invariants** (unit): paths are unique; every row has a summary, a usage string, a `roles` value and, when `op` is `Call`, a name that exists in the operation catalog; flag names are unique within a row; no flag is both `bool` and valued; `hidden` rows have no docs entry.
2. **Parser** (unit, table-driven): each rule above has a case; fuzz the parser with random argv for no panics.
3. **Exit mapping**: every protocol error code maps to 0, 1 or 2 as the table above says.
4. **Golden help**: `help.txt` and one file per family.
5. **Docs check**: the `docs/cli.md` verb list equals the table.
6. **Roles** (cross-crate): the server's caller policy and the CLI's `permits` agree for every verb and role.
7. **Client** (acceptance, `crates/acceptance`, temporary `PACER_HOME`, separate port): see C1.

## Pieces that implement this spec

- **C1 Framework (tier L / L, size 4).** `args`, `table`, `client`, `router`, `output`, `roles`, `exit`; every current form has a row; behaviour of ported verbs unchanged. Acceptance: (1) with a running service and a token file, `pacer api call task.list` returns the operation's JSON, exit 0; (2) with no service, a read operation runs in-process and `delegate --wait` fails fast with a hint; (3) `PACER_ROLE=executor` and no grant: `pacer tasks` exits 2 with the refusal text and makes no network call (a listener in the test records zero connections); (4) `PACER_WORK_GRANT` set: `pacer status` exits 2 with "work grants cannot read global status" and only scoped verbs run; (5) an unknown verb exits 2 with `unknown command` and, with `PACER_CORE=off`, exit 69 is gone for every table row that is `Native`; (6) a hook command with a service that answers 500 prints nothing and exits 0; (7) a token file with mode 0644 is refused with a `chmod 600` hint and no request is sent; (8) a `PACER_PORT` that is not 1 to 65535 exits 2; (9) a service-only operation in-process exits 1 with the hint.
- **C7 Meta verbs and help (tier m / m, size 2).** Help generation, golden files, the `docs/cli.md` check. Acceptance: (1) `pacer --help` lists every verb that exists and none that do not; (2) every verb's usage error is one line starting `usage: pacer <verb>`; (3) the `docs/cli.md` verb list equals the table.
- **C8 Exit (tier m / m, size 1.5).** Delete `src/cli.ts`, `src/commands/`, `src/render/`, `core_exec.rs`, the exit-69 path and the `Core` stage. Acceptance: (1) with `PACER_CORE` unset no verb starts a second program (a tripwire `pacer-core` on `PATH` is never run); (2) every verb passes its acceptance with the core unreachable; (3) `exec_core` has no match in `crates/cli`.

## Security review points

- The client decides where a bearer goes. Loopback only, port validated, no host from the environment, no redirect following.
- The role table is the privilege boundary of every grant. It lives in one place, is a compile-time requirement per row, and is tested against the server.
- Hook commands run inside the user's planner on every event; a hang or a panic harms the user's session. Bounded time and fail-open are tested with a stalled service.
- The token file permission check is new behaviour and may surface on installs that created the file with another mode; the hint names the fix.
- Tests and live runs use a temporary `PACER_HOME`, the fixture bundle and a separate port. They never read the real `~/.pacer/token`, never call the installed `pacer`, and never signal a process they did not start (AGENTS.md).

## Not decided here

- Whether `pacer api call` exit 1 to 2 for `not_allowed` ships in the same release as C1 or with the first single-binary release (it changes script-visible behaviour; the maintainer may prefer to keep 1 for `api call` only and record the exception).
- The default value of the hook time budget (1.5 s) and the log rotation size; C2 measures them on the build host.
- Whether `status` should print its JSON field summary in the help when `--json` is the only difference; C7 may trim the field lines if the golden file becomes noisy.
