# M3 A6c1 divergences: interactive tasks with the core off

## A new plain task that no runner can take (RC5-1)

A TypeScript delegate started a runner at once; when that runner found nobody it ended the task (the end of `runTaskOnce`, `src/tasks/runner.ts`). The native drain left such a task `queued` with no reason. It now ends it (`crates/drain/src/nobody.rs`): `failed`, or `limit` when a runner is out of budget, with `no executor available (<runner>: <reason>, ...)`, the requested runner's own text, or `executor not working: <reason>` for a broken one.

| Area | Native | TypeScript | Why | Status |
| --- | --- | --- | --- | --- |
| Which tasks end | A plain task on its first look (no `queue` entry), and a person's root that just lost its work node | The same: a runner exists only for those; a task that already waits is the drain's and goes on waiting | | matches |
| A plain task pinned to a model | A runner that declares its models without that one is left out, whether it was asked for, would stand in or was ranked: `pinned model <m> is not declared by <runner>` | The same | | matches |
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
| The host was killed | The attempt is `lost` (137) once its agent is confirmed gone too; until then the task keeps its slot. A `ps` that cannot run confirms nothing | `lost` at once | No other runner starts beside a living agent | stricter |
| A stop after the host was killed | The agent's process group is stopped, only while its saved pid still has its saved start time; what it leaves in the group then gets KILL, only while a process seen beside it is still there. The group of an agent that was gone already is left alone | Nothing stops the agent | The host that owned it is gone | better |
| A stop that cannot be confirmed for 10 minutes, with or without a host | Settled `stopped`, and the lease stays (R46) | Waits | As a native headless stop | accepted |
| Retrying, answering or resuming after a stop that was given up on | Refused (`conflict`) while the last agent is not confirmed gone | Not refused | It may still work in the checkout | stricter |
| Agents added to an interactive task (SW5) | As for any task: they may join it once it runs, not while its result is tested; its stop, and `session.end`, end them before the answer; its result is not tested, reviewed, retried or waited out before they end | The same, except that a stop answers before they end (SW5-11) | | matches |
| An attempt told to work in a checkout where another task's added agent, or the checks after one, work | Refused with `another pacer task is running in the current worktree`; without that order it takes a worktree of its own. The choice and its record are made under `session-create`, which every added agent takes too | The same | The native runner had looked at tasks only | fixed |
| Resuming a conversation whose clean worktree was given back after its end | The attempt fails with `original task worktree is unavailable; restore it before retrying` | The same | | matches |
| Resuming on another account or runner | Never: the saved session is used only by the runner and account that made it; another one starts a new session | Passes the saved id to whichever runner takes the task | The id means nothing elsewhere | better |
| A chat (`session.create`) in the queue | The drain leaves it alone | Its runner starts it | Session operations own native chats; the drain could take one between its creation and its launch and run it headless | fixed |
| A chat whose service died between its creation or resume and its launch | Ends `failed` with `pacer stopped before this session opened. Start it again.` on the next liveness pass | Its runner starts it | Nothing else starts a native chat; it can be resumed or retried | accepted |
| `task.retry` of a chat | Starts a headless delegated task with the chat's first request | The same | | matches |
| A task in a folder its base commit does not have | Fails and says so; the runner is not marked | Exit 127 at the spawn, and the runner is marked broken | The fault is the checkout's | better |
| Paused for a desktop update | Not ported; the session host outlives the service | `pausedForUpdate` leaves conversations alone too | M0-N2 | matches |
| Orca | Not in this build | An interactive lane may run on Orca | Orca was dropped | accepted |
| Real agents | Stub agents only | | A real agent needs a real account | UNVERIFIED |

## A person's write that names no revision

`expect_rev` left out means "the task as it is": another write, such as the tracker's, never refuses it.

| Area | Native | TypeScript | Why | Status |
| --- | --- | --- | --- | --- |
| An answer typed into a terminal, a dismissal, the end of a session | Read and saved under the task lock; only a revision the caller named can be stale. An answer never goes to another question than the one it was read for; once that one is closed or its run is over, a live answer is refused | The same | Native had saved by a revision read before the lock | fixed |
| An answer that continues or retries a settled task, a retry, a workflow answer, the verification turn of a hand-back | Decided again on the changed task, three tries at most (`pacer_lifecycle::unnamed`), and only while the task's verdict is what it was; an answer only while the same question is open, whether in the same run or, when its session went on meanwhile, in the next | Refused when the task changes while a retry is prepared (`Task changed during retry admission`) | A change the person did not make is no reason to refuse | better |

## Endpoint keys (SEC-2)

| Area | Native | TypeScript | Why | Status |
| --- | --- | --- | --- | --- |
| `PACER_KEY_*` in the service's environment or the login shell | Removed for every agent (first launch, retry, fallback, resume, planner turn, chat, takeover) and for the enforcement canary. The account's own key comes with its launch: on fd 3, or in the terminal's environment | Every agent gets every key | SEC-2: another account's key is not the agent's | better |
| Acceptance commands | Get no `PACER_KEY_*` and none of pacer's own credentials (`PACER_AUTH_TOKEN` and the rest of the executor denylist) | The whole service environment | They run what the agent wrote | better, may need a note for a person whose acceptance command calls an endpoint with such a key |
| A key kept as `env:<OTHER_NAME>` | The variable reaches every agent under that name | The same | The person chose the variable, and it may also be a CLI's own login (`OPENAI_API_KEY`): removing it could break a working runner | matches, accepted |
| Version, sign-in and status probes of the CLIs | The service's environment without `PACER_KEY_*`, pacer's credentials and the planner's session variables; a CLI's own login stays | The whole service environment | They need the CLI's login only | better |
