# M3 A6c1 divergences: interactive tasks with the core off

## A new plain task that no runner can take (RC5-1)

A TypeScript delegate started a runner at once; when that runner found nobody it ended the task (the end of `runTaskOnce`, `src/tasks/runner.ts`). The native drain left such a task `queued` with no reason. It now ends it (`crates/runner/src/drain/nobody.rs`): `failed`, or `limit` when a runner is out of budget, with `no executor available (<runner>: <reason>, ...)`, the requested runner's own text, or `executor not working: <reason>` for a broken one.

| Area | Native | TypeScript | Why | Status |
| --- | --- | --- | --- | --- |
| Which tasks end | A plain task on its first look (no `queue` entry), and a person's root that just lost its work node | The same: a runner exists only for those; a task that already waits is the drain's and goes on waiting | | matches |
| Managed work, a person's strict root included | Never ends here; it waits as before | `no_candidate`'s rules | A3d holds are untouched (tested) | matches |
| A requested runner that is not available | Blocked by the person or out of budget: the task fails at once. Any other reason: another ranked runner takes it, `executorFallback` is recorded and the report starts with `requested <x> unavailable (...)`. Full: it is waited for | The same | Native pinned the request and waited for ever | fixed |
| A conversation whose chosen runner is unavailable, and a planner turn whose planner is | Wait `waiting_retry` with the reason, looked at again every 30 s | Wait with the reason | Only the `nextAt` differs | matches |
| Runners removed by route policy | `excluded by plugin <ids>` names every policy plugin that was asked | Names the plugin that removed it | The native gate does not report which plugin removed a runner | accepted |
| A continued turn (`Turn requested`) whose runner is unavailable | Goes on waiting | Its runner ends the task | It has a `queue` entry natively; not a new task | open, reported |

## Interactive tasks

With the core off, `task.delegate` with `interactive: true` (`pacer delegate --interactive`) opens a real terminal session, as `src/exec/direct.ts` does for a conversation. The pieces:

| Piece | Where |
| --- | --- |
| How an agent runs in a terminal: arguments, CLI probe, native session, reporting hooks, Claude folder trust, run end, waiting time, screen limits, live answers | `pacer-interactive` (new crate) |
| The launch (credentials, environment, record before spawn), the tracker, recovery after a restart | `pacer_runner::attempt::interactive`, over `pacer_session_host::run_dir::start_run` |
| Admission and the task fields; retry and answer | `pacer_lifecycle::admit`; `pacer_task_ops::task_delegation_ops` |
| `session.end` and `session.resume` of such a task | `pacer_session_ops::conversation` hands them to the task's stop and to the drain |

The launcher has a second kind, the reporting run: a task of kind `orchestrate` with `interactive: true` (a planner turn of an interactive workflow step) works unattended, is told to finish with `pacer report --outcome` and ends with it. The workflow engine still asks for headless turns; A6c2 connects it.

| Area | Native | TypeScript | Why | Status |
| --- | --- | --- | --- | --- |
| `session: interactive` on a runner, `execution.launch_mode: interactive` and its default | A delegated task without `interactive: true` stays headless and structured | An interactive reporting run | R38 | accepted (R38) |
| Strict work that asks for a terminal | Waits with `Native child blocking for conversation launches has not been verified`, or the certificate's own reason when there is none; the launcher refuses it again by itself | The same | | matches |
| A child of managed work or a workflow step with `interactive: true` | Refused at admission | No request can say it | A guard: no public operation passes the field | matches |
| Claude's folder trust and project MCP prompts | Answered in the account's config for the worktree pacer made for the task, and nowhere else; the note says what was not answered | The same | | matches |
| `pacer ask` in a conversation that ends before the answer | `needs_input`; the answer starts a new terminal session whose request carries the question and the answer. Review feedback of a retry is carried the same way | The new session gets the first request only, so the agent never sees the answer | Nothing else would tell the agent | better, needs a yes |
| An agent with no terminal session (Cursor, Grok, Antigravity) or a CLI without the options | The attempt fails with exit 127, marks the runner broken for 30 minutes and falls back | The same | | matches |
| A stopped conversation whose terminal text mentions a limit | Never marks the account exhausted | The mark is skipped because the task is already stopped | | matches |
| Progress of an interactive run | Phase, output and change times; `files` and `commits` are 0, as for every native attempt | Counts both | S1 | accepted |
| Token usage | None (`source` extractor `none`) | Read from the agent's logs where it has an extractor | A terminal carries no usage events | open, reported |
| The host was killed | The attempt is `lost` (137) once its agent is confirmed gone too; until then the task keeps its slot | `lost` at once | No other runner starts beside a living agent | stricter |
| A stop that cannot be confirmed for 10 minutes | Settled `stopped`, and the lease stays (R46) | Waits | As a native headless stop | accepted |
| Resuming a conversation whose clean worktree was given back after its end | The attempt fails with `original task worktree is unavailable; restore it before retrying` | The same | | matches |
| Resuming on another account or runner | Never: the saved session is used only by the runner and account that made it; another one starts a new session | Passes the saved id to whichever runner takes the task | The id means nothing elsewhere | better |
| A chat (`session.create`) in the queue | The drain leaves it alone | Its runner starts it | Session operations own native chats; the drain could take one between its creation and its launch and run it headless | fixed |
| Paused for a desktop update | Not ported; the session host outlives the service | `pausedForUpdate` leaves conversations alone too | M0-N2 | matches |
| Orca | Not in this build | An interactive lane may run on Orca | Orca was dropped | accepted |
| Real agents | Stub agents only | | A real agent needs a real account | UNVERIFIED |
