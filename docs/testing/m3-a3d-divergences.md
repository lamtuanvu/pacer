# M3 A3d divergences: user-started strict work with the core off

A person who runs `task.delegate` has the task registered as strict managed work when a runner it could be routed to is certified, as `userStartedWork` does in `src/tasks/api.ts`. Before A3d native admission registered only dispatch work (`work_options`), so with the core off a person's task ran as plain work with unguarded native subagents and `unmanageUnreachableRoot` was unreachable in production (A3c review P2-1). The rule is to fail closed: a host that cannot judge readiness registers nothing.

Where the pieces live:

| Piece | Where |
| --- | --- |
| `userStartedWork` (human origin, not a child, not a conversation, `grants.user_started_tasks` on, `grant` not false, a retry follows `getWork`) and the registration with `strict` enforcement | `pacer_lifecycle::admit` (`user_started`), inside the creation transaction |
| `strictCandidateSkip` (candidates, `executorExclusion`, readiness, `managedSkip`) | `pacer_dispatch_ops::strict_skip`, reached through `AdmitHost::strict_candidate_skip` (the default refuses) |
| `strictReadiness` | `pacer_routing::enforcement::readiness` |
| `enforcement.checked` and the decision evidence | `pacer_runner::attempt::strict`, on every launch |

| Area | Native | TypeScript | Why | Status |
| --- | --- | --- | --- | --- |
| Readiness | From stored certificates only; it spawns no `--version` and runs no probe, as `strictReadiness` | The same | The launch check stays authoritative | matches |
| Store or strategy unreadable | No registration, and the default host answer is a skip (`unavailable`) | An exception fails the delegate | Fail closed | stricter |
| Interactive runners | The `interactive` code never occurs | `strictReadiness` can answer `interactive` for a headless caller | Native runs headless only (R38) | matches |
| Caller reach and the messaging override | Unchanged: they are set on the record by `build_record` and `request.extra` before registration | The same record fields | | matches |
| Recovery relaunch evidence, stale `enforcement.checked`, `machineHeld` | Fixed (A3c review P3-2, P3-4, P3-5) | | | fixed |
| Strict variants of the managed engine scenarios (P3-3) | `strict_enforcement.rs` runs G2 (a failing engine falls back to the ladder) on a strict root with a certified stub Claude; the `managed_engine.rs` scenarios stay cooperative, and G5 (retry) has no strict variant | | Their Codex and Grok stubs cannot be certified | partly fixed (G2); G5 open (round 2: not done, coverage only) |
| Who counts as a person | The service door now derives the caller for `task.delegate` and `task.retry_all` as it does for message and review ops, so an app cookie or a signed-in `X-Pacer-Session` delegate has origin `human`. Before, only the message and review ops did, so a person's delegate over the door was `external:local` and never user-started | `callerParticipant` on every op | Without it `userStartedWork` could not fire from the app | fixed (a one-line change in `serve/mod.rs`) |
| A terminal `pacer delegate` | The person at a terminal (`local_human`: a TTY, no executor, planner or agent marker) calls `task.delegate` as the human (`call_as_human`, as `review` does), so the task is user-started; a script or agent stays `external:local`. `pacer retry` inherits the retried task's origin, and `answer` and `review` already use the human call | `origin = localHuman(ctx)` in `cli.ts` | | matches (round 2; round 1 wrongly said the CLI never was) |
| A caller that is not a person | A bearer without a session, a work-grant bearer and a planner environment never get `human` on `task.delegate` or `task.retry_all` (tested) | The same | | matches |
| `strictCandidateSkip` repo path and `headless` | The path is the repo record's, else `realpath(brief.repo)` as `realpathSafe`. `headless` is not passed: a native launch is always headless, so a workflow step's runner is judged as TS judges it with `headless: true`; for any other task TS can answer `interactive` for a runner declared `session: interactive`, which native launches headless and certifies instead | `headless` for workflow steps and their retries | R38 | matches for steps; accepted for the rest |
