# M3 A3c divergences: strict delegation enforcement with the core off

With the TypeScript core off, the native queue drain and attempt runner now enforce strict work as `src/tasks/runner.ts` does. Before A3c a strict managed task was routed and launched as cooperative work with its token: no `PACER_ENFORCEMENT_MODE`, no strict Claude settings, no certificate read, no `enforcement.checked`, no `unmanageUnreachableRoot`, so a plugin-chosen runner that nothing had certified could run strict work where TypeScript queues or fails it (A3b review P1-1). The rule is to fail closed: where the certificate or its evidence cannot be read, the work does not launch.

Where the pieces live (`pacer-runner` stays below `pacer-dispatch-ops`, so the certificate reads reach the drain through the host trait, CRATE-4):

| Piece | Where |
| --- | --- |
| Enforcement at resolve (`enforcementExclusion` on the task-bound preview) | on for every strict work node: `pacer_runner::drain::managed::strict`, the `strict` flag of `Resolve`, `preview_ops::task_dispatch` |
| The check before the launch, its three outcomes, `enforcement.checked` and the evidence on the decision | `pacer_runner::drain::strict` (`strict_launch`), called after the launch-time resolve |
| `unmanageUnreachableRoot` | `pacer_runner::drain::strict::unmanage_unreachable_root`, called where `runner.ts` calls it (`:607` no candidate, `:930` failed check) |
| The certificate read (`certificateEvidence`) and the strict Claude settings | `DrainHost::strict_check` and `DrainHost::strict_claude_settings`; `ServeHost` answers them from `pacer_dispatch_ops::certify` (about 20 lines of glue). The defaults refuse, so a host that cannot read certificates launches no strict work |
| The attempt's environment, settings and marker | `pacer_runner::attempt::strict`, used by `attempt::prepare`; the settle step reads the marker |

The check is made twice on purpose. The drain makes the TypeScript check right before it calls the launcher and records its outcome. The attempt runner makes it again as the last step before any file for the launch exists, because a launch that did not pass through that drain pass (startup recovery relaunches a reserved attempt, R45) must not start on a certificate nobody read. Only the drain writes `enforcement.checked`.

Outcomes, with TypeScript's texts:

| Case | Result |
| --- | --- |
| Certified | The evidence (`policy`, `adapter`, `version`, `account`, `fingerprint`, `entryPoints`, `probedAt`, `expiresAt`) is merged into the attempt's `work_decisions` row as `enforcement`, and `enforcement.checked` `{attempt, runner, state: "certified", certificate}` is appended. The agent starts with `PACER_ENFORCEMENT_MODE=strict`, `PACER_ENFORCEMENT_TOKEN`, `PACER_GUARD_FAILURE_MARKER=<home>/guard-failures/<task>-<attempt>` (folder 0700, marker removed first) and, for Claude, `--settings <run dir>/strict-claude-settings.json` (0600, the `PreToolUse` guard on `Agent\|Task`) |
| Not certified at resolve | The runner is excluded (`<runner>: Native subagent control has not been verified` or `...verification expired` or `Executor or native control configuration changed`); with no candidate the task waits `waiting_retry` with that text, fails on `onNoMatch: fail` |
| A human root with no children and no strict-ready route | The work node, its reservations, decisions, waits, grants, tokens and events are deleted, `managedSkip: {reason: "refused", detail: "<runner>: <reason>; ..."}` is written, and the task runs as plain work |
| Not certified at the launch (including unreadable or forged evidence, a changed CLI, a conversation launch) | The reservation is released and the task waits `waiting_retry` for 30 s: `Native subagent control unverified for <runner>: <reason>`. Nothing is launched |
| A guard that could not report its denial | The marker is removed when the attempt settles, `enforcement.lost` is appended and the decision's `enforcement.loss` is set |

Also in A3c (folded from the A3b review): the launch-time resolve of a managed task holds the task for an error that says "try again later" and fails it with `pacer runner error: ...` for any other, as the first resolve does; an `uncertain` pick yields to an eligible, permitted, untried runner (the task's own requested runner and the planner tier fallback excepted); `launchEvidenceCurrent` is checked under the launch locks; the usage refresh is skipped for an account whose `usageRefreshCapability` is `unavailable`; a classifier plugin's answer is checked as the zod schema checks it (`probabilities` an object of numbers, never `null`; `costUsd` a number, never `null`); the classifier key is read when the plugin's request names its reference, not before every call.

| Area | Native behaviour | TypeScript behaviour | Reason | Closes |
| --- | --- | --- | --- | --- |
| Interactive runners (`session: interactive`, `STRICT_INTERACTIVE_REASON`) | Every native attempt is a structured headless launch (R38), so a runner declared interactive is certified and launched headless; the refusal text and the immediate failure of a requested interactive runner (`runner.ts:576`, `:933`) cannot be produced. `strict_interactive_refusal` stays for a host that does report that reason | The runner is excluded from strict work, and a requested one fails the task at once | There is no PTY launch to refuse. Strict work is safer here, not less safe: no runner escapes the check | accepted (R38) |
| Resume of a handed-over attempt (`resuming && handedOver`) | The check is made on every launch | The check is skipped for a resumed hand-over | Takeover is not part of the native drain; checking more is fail-closed | accepted |
| Where the first launch check is made | In the drain after the launch-time resolve, and again in the attempt runner | In the runner after the pick | See above | accepted |
| `--settings` placement | After the driver's argv (before a `--` if there is one) | Before the last argument | The native Claude argv carries no prompt operand | accepted |
| Strict environment | The service environment, as certified (`STRICT_SERVICE_ENV`), with no login shell | The same | | matches |
| Evidence that cannot be parsed | A refusal (`Native subagent control evidence is unreadable`); before A3c `certificate_evidence` accepted a certified row whose evidence was garbage and returned no entry points | `JSON.parse` throws and the runner queues | Fail closed | fixed in A3c |
| Planner turns (`kind: orchestrate`) | Not judged by the engine, not reserved and not checked for native-control enforcement, although native gives them a work node as a child of the run root | A planner turn is made with `createTask` (no work node), ranked over the run's planner alone (`rankTurnPlanner`) and launched without the strict environment | A3b ran them through the managed resolve, which drops the planner's own runner (`includePlanner` false), so a one-runner strategy never launched a planner turn (found by `run_grant`, `workflow_questions`, `workflow_turns`); the skip restores the TypeScript behaviour | fixed in A3c |
| Revoking enforcement tokens when the attempt ends | Not part of A3c (the native settle does not revoke them; they expire with the attempt's timeout) | `revokeEnforcementTokens` | Outside this piece | open: noted for the settle owner |
| Remote hosts, Codex, Cursor, OpenCode | Not certifiable (`support_reason`): strict work cannot use them | The same | | matches |
| Real Claude, macOS | Proved with the stub Claude on Linux | Real | A real CLI needs a real account | UNVERIFIED |

Test evidence: `crates/acceptance/tests/strict_enforcement.rs` (core off), drain unit tests in `crates/runner/src/drain/tests.rs`, `crates/dispatch-ops/src/certify/tests.rs` (unreadable evidence), `crates/routing/src/classifier/plugin.rs` (answer shape). The stub Claude answers the host's canary by running the strict settings' real `pacer guard` hook (`pacer_acceptance::stubs::claude`), so a certificate in a test is one the host observed, never one a test wrote. `managed_engine.rs` uses cooperative roots: its scenarios are about the engine's choice and its Codex and Grok stubs cannot be certified.
