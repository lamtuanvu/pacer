# Core loop design: status, route, delegate, run, track and review with no TypeScript core

Date: 2026-12-09. Status: proposed. The maintainer accepted the direction on 2026-12-08 and made the decisions recorded in [decisions.md](../../.project/decisions.md). The amendments this spec relies on (section 9) take effect only when the maintainer merges the governance PR that proposes them.

Decision record: [ADR 0036](../decisions/0036-rust-by-design-clean-build.md). Governance: constitution amendment 0.30.0 (RUST-7 replaced, P13 and ARCH-12, RUST-3, SEC-5, the SQLite task-store ADR, ADR 2026-10-28) and the rules P4, P13, ARCH-12, API-5, SEC-1 to SEC-8, CT-11, CRATE-1 to CRATE-11.

Applies to: the Rust product on the `rust/build` branch, its first capability slice (S1). Reads: `src/` (the TypeScript core, "TS" below) and `crates/` at the commit where this spec was written. File and line citations are into those trees; a `~` before a line number means the line may be off by a few.

## Conventions

- **Labels.** R = keep the TS behaviour. FIX = a deliberate change that fixes a defect. DROP = a TS behaviour that is not carried over. Every FIX and DROP names its user-visible effect.
- **Operations.** Sources are `src/api/ops.ts` ("OPS") and `docs/testing/m2-ledger.md` ("LED"); the numbers in parentheses are line numbers. N = native only; S = selective (native for some inputs, forwarded to the TypeScript core for the rest); `+b` = a native handler that still calls the TypeScript core through `crates/core-bridge`. When S1 exits every listed operation is N with no bridge, in core-off mode.
- **Core-off** means the service runs with no TypeScript core process at all (section 4).
- **Slices.** S0 is the foundations slice, S1 this one, S2 first-party adapters, S3 the CLI, S4 install and update, S5 sessions, messaging, remote hosts and MCP, S6 workflows, assistant and canvas, S7 the terminal dashboard, S8 removal of `src/`. See ADR 0036.

## 0. Summary

S1 rebuilds the delegation product in Rust as one service process that owns state and runs every task loop.

- **Runner.** The TypeScript per-task runner (`pacer _run`) and the SIGUSR2 handover go away. A detached native wrapper, `pacer _attempt`, keeps each agent alive across service restarts, owns its stdio and journals the protocol. Its crash windows are specified write-ahead (§3.5).
- **Agent drivers.** Pacer drives agents over their structured protocols, not a terminal: the Claude Code stream-json control protocol (what the Agent SDK wraps), the Codex app-server, and ACP. One `AgentDriver` trait, three drivers (§3.6). There is no PTY on the task path.
- **Runtime.** One supervised scheduler runs the loops off the request path.
- **Store.** One writer, typed records, and a named transition table built from the TS state writes. There is no rollback path to a TypeScript release, so the JSON task files are imported once and no longer written (A5).
- **Adapters.** They sit behind traits. S1 compiles in the agent drivers, the rules classifier and the claude/codex/reactive usage readers, under amendment A2 (see [Governance](#9-governance)).
- **Fixes.** S1 fixes #1099–#1103, #898 and #965, and #1224 in part, instead of porting the defects.

## 1. Scope

### 1.1 Operations (`/v3`)

Notation:
- **Sources.** OPS lines are `src/api/ops.ts`; LED lines are `docs/testing/m2-ledger.md`.
- **States.** N = native only; S = selective (native for some inputs, forwarded for the rest); +b = a native handler that still calls Core through `crates/core-bridge`.
- **Exit.** Every op listed is N with no bridge when S1 exits, in core-off mode.

| Group | Ops (OPS line) | Ledger (LED line) |
|---|---|---|
| Status | `snapshot.get` status part (266) | N+b (74) |
| | `routing.status` (634), `limits.check` (626), `limits.report` (633) | N+b (89, 87, 86) |
| | `limits.refresh` (628), `account.usage.check` (627) | S (88, 147) |
| | `activity.list` (304) | N (59) |
| | `delegation.pause` (309), `delegation.resume` (310), `mode.hold` (311), `mode.release` (312) | N (83-85) |
| | `job.get`, `job.list`, `job.cancel` (314-316), usage-refresh jobs only | S (170) |
| Config | `config.get` (392), `config.set` (397) | N+b, S (47, 48) |
| | `routing.get` (380), `routing.set` (381) | N (91, 65) |
| | `strategy.list`, `.show`, `.use`, `.save`, `.remove`, `.preview` (679-684) | N/S (63, 64, 163) |
| | `project.strategy.list`, `.get`, `.set`, `.remove` (286-299) | S (169) |
| | `dispatch.config.get` (635), `dispatch.tierTargets.get` (636), `dispatch.tierTargets.set` (637) | N/S (110, 177-178) |
| | `notifications.get` (398), `notifications.set` (399) | N (67) |
| Runners | `runner.list`, `runner.block`, `runner.unblock` (623-625) | N (160) |
| | `runner.set`, `runner.reorder`, `runner.remove` (377-379) | S/N (66, 65) |
| | `runner.settings.get`, `runner.settings.save` (372-373) | N (55) |
| | `runner.models.get`, `runner.models.set`, `runner.models.set_many` (374-376) | S (174-176) |
| Routing | `routing.route` (677), `task.retry_options` (463) | S (90, 98) |
| | `dispatch.preview` (656), `dispatch.explain` (657) | S+b (113) |
| | `dispatch.models` (672), `dispatch.analytics` (674), `dispatch.learning.reset` (676) | N (120, 122) |
| Lifecycle | `task.delegate` (483), `task.retry` (518), `task.retry_all` (532), `task.answer` (504), `task.ask` (317), `task.send` (513) | S (93, 95, 159). Today `admit()` returns `Admission::Core` for every valid request (`crates/task-ops/src/task_delegation_ops.rs:476`) |
| | `task.get` (462), `task.list` (470) | N+b (73, 72) |
| | `task.wait` (502), `task.stop` (503), `task.review` (563) | S+probe (96, 94, 97) |
| | `task.request_review` (558) | N (92) |
| | `task.dismiss` (606) | N+b (70) |
| | `task.prune`, `task.restore` (468-469) | N (69) |
| | `task.log` (621), `task.diff` (622) | N (68, 71) |
| | `attention.dismiss`, `attention.snooze` (604-605) | S (180) |
| Managed dispatch | `dispatch.submit`, `dispatch.child` (660-661) | S, refusals only (114) |
| | `dispatch.wait`, `dispatch.review`, `dispatch.retry`, `dispatch.answer`, `dispatch.stop` (665-669) | S, refusals only (116, 117) |
| | `dispatch.list`, `dispatch.tree`, `dispatch.events` (662-664) | N (115) |
| | `dispatch.dependencies` (670), `dispatch.dependencies.waive` (671) | N/S (118-119) |
| | `dispatch.refresh` (673) | S (121) |
| | `dispatch.enforcement`, `dispatch.enforcement.probe`, `dispatch.enforcement.consent`, `dispatch.enforcement.denied` (638-641) | S (111-112) |

Ops S1 needs but does not own. In core-off they return `unavailable` until their slice lands:
- **S2:** `account.*` writes and sign-in, `runner.add`, `runner.check`, `executor.setup.*`, `executor.models.available`.
- **S5:** `host.*`, `repo.*` (S1 calls the repo library directly), `task.takeover`, `task.hand_back`, `task.session`, `task.attach`, `session.*`, `msg.*`, `tree.status`, and `strategy.build` (it opens a planning terminal).
- **S6:** workflow ops.

### 1.2 CLI
Native in Rust today (`crates/cli/src/dispatch.rs:15-143`): `status --line`, `api --stdio`, `serve`, `--version`, `self-repair`, and strict `guard`.

S1 makes these native (`src/cli.ts` line in brackets): `status` (717); `pause`, `resume` (598-605); `route [--explain]` (719); `delegate [--wait]` (721); `tasks [id|prune|restore]` (735); `task request-review` (723); `wait`, `review`, `dismiss`, `retry`, `stop` (737-804); `answer` (614), `send` (645), `ask` (653); `clean` (805); `report-limit` (710), `report --task` (954); `limits check|refresh` (835); `config get|set` (610); `use` (1008); `project strategy` (611); `executor list|block|unblock|set|models` (716); `runner list|rm` (609); `dispatch …` (`src/commands/dispatch.ts:9`); `api list|describe|call` (862).

Removed: `_run` and `_task-history` (937); see DROP7. Added (internal): `_attempt`, `_attempt-exec` (§3.5).

### 1.3 Background loops

S1 owns these TS loops; they move onto one scheduler (§3.2):

| TS loop | Interval | Source |
|---|---|---|
| Supervision | 5 s in-process, or 10 s + jitter in the worker; reconcile every 60 s | `src/serve/http.ts:902`, `src/tasks/supervision-worker.ts:31-60` |
| Pump/drain | ≤500 ms | `src/serve/background-worker.ts:133`, `src/link/pump.ts:270` |
| Usage | 15 min | `background-worker.ts:141` |
| Observations | 60 s | `background-worker.ts:144` |
| Sweep | hourly | `background-worker.ts:139` |
| Retention child | daily | `src/tasks/history.ts:50-51` |
| Snapshot and status | 2 s and 60 s | `http.ts:1086-1087` |
| Certification | 10 min | `background-worker.ts:140` |
| Pause expiry | in the pump | `pump.ts:~257-265` |

Not S1: broker and messaging (S5), terminals (S5), workflow and canvas (S6), the desktop update coordinator (S4), plugin supervision (S2).

### 1.4 HTTP, SSE and files
- **Routes.** `POST /v3/ops/<name>`. `GET /v3/events`, which is already native (`crates/server/src/serve/events_sse.rs:93,154`). `GET /v3/tasks/:id/log?follow=1`, which still holds `CoreChild` (`log_sse.rs:202`).
- **`/_internal` routes.** S1 deletes the ones its ops use.
- **Files.** Everything under `$PACER_HOME` that S1 touches is listed in §7.

## 2. Intended behaviour (testable rules)

**Labels.** R = keep. FIX = deliberate change that fixes a defect. DROP = TS behaviour not carried over. Every FIX and DROP names its user-visible effect.

**Governance.** FIX and DROP items depend on amendment A1, which replaces RUST-7 (see [Governance](#governance)).

### 2.1 Config and strategy
- **R1 Active file.** `strategies/<active>.yaml` if `active` is non-empty, else `strategy.yaml` (`src/config/strategy.ts:355-363`). `use default` deletes `active` (`:416-426`). Names match `^[a-z0-9][a-z0-9-]{0,39}$`.
- **R2 Errors.** A missing file gives `MissingStrategy`. YAML or schema errors give one error listing every problem (`strategy.ts:132-147,380-397`).
- **R3 Pacing defaults** (`strategy.ts:206-262`): `priority`; reserve 15, headroom 25; probe `ask`; ahead 10, behind -10; accounts `spread`; fill 90; balance `off`; tier fallback `on`.
- **R4 Routing.** Default is one rule over all runners. Lookup order: first kinds match, then first default rule, then all runners (`strategy.ts:267-299`; `src/engine/rank.ts:55-64`).
- **R5 Execution keys and defaults** (`src/config/execution.ts:42-144`):
  - `auto_clean` true; memory limit critical; load limit off; `launch_mode` interactive.
  - Worktree `child-of-current`, or `new-child` when `base_branch` is set.
  - Idle 10 min, idle-fail 30 min, no-progress max(30 min, idle + 60 s).
- **R6 `config get`/`config set`.**
  - Allow-list and value grammar as `src/core/config.ts:30-75`.
  - `set` validates the whole edited document first. A file changed meanwhile gives `conflict` "Strategy changed during edit".
  - `set` publishes a `config` event and returns `{key,value,previous,diff,undo,notes}` (`:99-176`).
- **R7 `project-strategies.json`** (`src/config/project-strategies.ts:11-60`; `src/engine/project-routing.ts:16-26`):
  - Schema `{version:1,projects:{<key>:{rev,executors|null}}}`. A missing file means empty. An invalid file gives `invalid_input`, never a fallback to global routing.
  - Writes are compare-and-swap on `rev` under `project-strategies`, atomic, mode 0600.
  - Saving refuses the planner and unknown ids.
- **R7a Legacy `providers:` schema** (`strategy.ts:150-190`; decided by the maintainer on 2026-12-08): refused with `invalid_input` and the hint "run `pacer config migrate` with the last TypeScript release". No silent conversion.
- **FIX1 Validate everything at load.** TS already validates five execution keys at load (`strategy.ts:301-307`). The rest of `validateExecution` runs lazily, inside the drain (`slots.ts:38`), and classifier errors are swallowed (`src/classify/classifier-hooks.ts:49-55`). S1 validates all of it, plus unknown top-level keys, at load.
  - Effect: an error appears at once in `config get`, `status` warnings and drain health.
  - Writes are refused; the queue is untouched, as TS does on a load error (`src/tasks/drain.ts:120`).
- **FIX2 Backend `auto`.** `config get` shows `auto` and `config set` accepts it; TS collapses it to `direct` (`config.ts:36`). Effect: display only.

### 2.2 Usage, status and pace
- **R8 Verdicts** (`src/engine/verdict.ts:15-49`; constants in `src/usage/freshness.constants.json`):
  - Stale or rolled over → UNKNOWN. ≥97 % → EXHAUSTED.
  - Unpaced window: ≥90 % → NEAR_LIMIT.
  - Paced window: ≤9 active hours left with ≥25 % unused → EXPIRING; otherwise AHEAD, BEHIND or ON_PACE against ahead/behind.
  - The binding window is chosen by hard-verdict rank, then paced rank.
- **R9 Staleness.** Age ≥7200 s for windows ≤6 h, ≥86400 s otherwise; `capturedAt` missing or in the future also counts (`src/usage/freshness.ts:22-30`).
- **R10 Planner.** The planner account is paced at `1-reserve/100` (`src/engine/status.ts:221,296`). Mode: EXHAUSTED → emergency; AHEAD/NEAR_LIMIT → strict; BEHIND/EXPIRING → relaxed; else normal. A hold overrides (`src/engine/mode.ts:7-23`).
- **R11 Activity profile** (`src/pace/activity.ts:29-254`; `src/pace/clock.ts:3-33`):
  - 168 bins over 28 days, read from `~/.claude/projects/*/*.jsonl` and `~/.codex/sessions/**/rollout-*.jsonl`.
  - Stored in `activity.json` (24 h), rebuilt under `activity.lock`.
  - Calendar fallback below 7 days. Read-only reads write nothing.
- **R12 Usage reads** (`src/usage/index.ts:37-114`, `store.ts:13-47`, `refresh.ts:15-41`):
  - 60 s memo, shared in-flight, 10 s timeout. A failed read returns the last good reading marked `stale:true`; auth or subscription failures replace history; `capturedAt` never regresses.
  - Persisted in `state/usage/<id>.json`. Automatic refresh at most once per 15 min per account.
- **R13 Limit marks.** `exhausted.json` holds a mark until `until`, capped at 7 days (`src/executors/availability.ts:23`). A mark counts as a 100 % limit fact (`src/usage/reactive.ts:8-43`).
- **R14 Status shape** (`status.ts:30-48`): `{policy, generatedAt, strategy, planner, mode, disabled, paused, modeHold, calendarPace, warnings, accounts[], providers[], executors{ranked,excluded,tierFallback}}`. `installed` comes from the login PATH (`login_path.rs` in the status crate).
- **FIX3 (#1102) Project policy in status and route.** `routing.status`/`snapshot.get` take an optional `repo` (the CLI passes the cwd's repo). Status and `route` list non-allowed runners as `excluded`, reason `project policy (<key>)`. Today `route` drops them (`src/core/routing.ts:37-41`). Effect: the budget block stops offering executors that delegate would refuse.
- **FIX4 (#965) Snapshot conflicts.** A session-slot snapshot conflict (`src/session/agents-state.ts:90-104`) retries, then publishes with a `degraded` warning. It never fails a committed write. Every door returns JSON `CoreError`, never an HTML 500.
- **DROP1 `usage_source: orca`.** Already ignored, with a warning (`engine/status.ts:178-179`). Effect: the warning text goes away.
- **DROP2 Reader shims.** The `readClaude`/`readCodex` compatibility shims (`src/usage/claude.ts:92-95`, `codex.ts:57-60`). Effect: none.

### 2.3 Classification, routing and ranking
- **R15 Rules classifier** (`plugins/pacer-classify/rules.ts:22-83`; `src/classify/decide.ts:30-93`):
  - Kind: a planner tag gives confidence 1; exactly one of nine regexes gives 0.7; a feature verb gives `feature` at 0.6; else `default` at 0.5.
  - Difficulty: a base score per kind, minus 0.1 for each of brief >2000 chars, >5 scope items, >5000 files.
  - `decide()` falls back to rules below 0.6 confidence or on error, with a 3 s timeout and redacted logs.
- **R16 Exclusion precedence** (`rank.ts:111-121`): planner, disabled, not configured, unavailable, "Blocked by you", "Not working · …", not installed, signed out, budget ineligible. "Uncertain" candidates sink below the rest.
- **R17 Ordering** (`rank.ts:139-203`; `src/engine/balance.ts:32-65`):
  - `priority`: `pacing.order`, with EXPIRING first and AHEAD last.
  - `even`, `burn-before-reset` and `cheapest-first` score as in the source.
  - Accounts: `spread`/`fill`; `least-loaded` reorders within bands.
  - A project selection fixes the order (`rank.ts:129-138`).
- **R18 Planner tier fallback.** When the work is complex or has a `minTier` and no non-planner runner reaches it, the planner goes to the head with `tierFallback{targetTier,reason}` (`rank.ts:218-250`; `src/dispatch/tier-fallback.ts:9`).
- **R19 Project policy** (`src/core/project-policy.ts:13-41`):
  - Strict once any project has executors.
  - An unverifiable repo gives `invalid_input` "Cannot establish repository identity for project routing".
  - A forbidden requested executor gives `not_allowed` "<ex> is forbidden by project policy for <key>". This applies at delegate and at drain.
- **R20 Machine guard** (`src/engine/machine.ts`; `slots.ts:41-58`):
  - Local runners only, new starts only. A missing signal leaves it open.
  - macOS: `sysctl kern.memorystatus_vm_pressure_level` (2 s) is compared with the limit rank.
  - Load: `loadavg1/cores` greater than the limit.
  - Memory is checked first. Samples are shared for 5 s.
- **R21 Slots** (`slots.ts:12-58`; `src/tasks/capacity.ts:15-29`):
  - A slot is held by a `running` task, or `needs_input` with a live worker and no `retriedBy`.
  - Limits: executor `max_tasks` (default 1), then host, then `local_max_tasks`, then the guard.
  - Reasons: `no_slot`, `machine_memory_pressure`, `machine_load`.
- **R22 Tool needs.** Runners must advertise every needed tool. If none qualifies, the task fails with the tool decision's reason or "no executor available". A requested executor pins the route if it qualifies (`drain.ts:190-213`).
- **R23 Remote exclusion** (`src/remote/eligibility.ts:91-107`): paused, unreachable (60 s cache), repo not set up, or placement `current`. In S1 the `HostRunner` is local only, so host runners are excluded with "remote hosts not available".
- **R24 Dispatch preview** (`src/core/dispatch.ts:52-130`; `src/dispatch/ladder.ts:12-55`, `engines.ts:30-62`): cached status; no reservation; no plugin start; the tier ladder; 256 KiB caps; the uncertainty sentence.
- **FIX5 One classification step.** `route` uses rules while the drain uses `task.kind`, which can be null (`routing.ts:27-34` vs `classifier-hooks.ts:63-75`). One function now serves `route`, preview and drain. A kind-less task is classified once, at its first drain pass, and stored (`kind`, `kindSource`). Effect: `route` shows the drain's order.

### 2.4 Admission, policy hooks and caller role
- **R25 Validation.** Input is validated as `src/tasks/api.ts:~225-330`; all problems join into one `invalid_input`. Unknown executor, the planner, or an undeclared model is refused.
- **R26 Idempotency.** The same `request_id` within 600 s returns the existing task; a different goal or repo gives `conflict`. Same-key calls wait on `delegate-request-<h>` with a 20 s timeout (`src/core/tasks.ts:~103-136`).
- **R27 Creation admission.** The repo dir identity is checked before and after the policy hook (R28a); a change gives `conflict`. Single use (`src/tasks/creation-admission.ts`).
- **R28 Queueing.** Paused → `queued` with reason `paused`; pending dependencies → `waiting_retry`; otherwise queued for the drain. Timeout defaults to 1800 s (1..240 min). Ids look like `t-YYYYMMDD-HHMMSS-xxxx` (`api.ts:~486-512`; `src/tasks/store.ts:12,368-385`).
- **R28a PolicyHook (decided by the maintainer on 2026-12-08).** `applyPolicy` gates `delegate` (`creation-admission.ts:55`), `route` (`src/tasks/policy-route.ts:40`) and `review` (`src/core/tasks.ts:275`). Closed mode vetoes when a policy is unavailable (`src/plugins/policy-evaluator.ts:106,147`).
  - S1 defines `PolicyHook` (§3.4) with no built-in implementation.
  - **Closed mode** (`plugins.policy.mode: closed`) with any installed policy plugin: delegate and review return `unavailable` "policy plugin unavailable in this build". The drain holds with `waiting_retry` and does not fail.
  - **Open mode:** a status warning only.
  - Plugin executors: excluded with "executor plugin not available in this build"; Orca-backed runners with "orca backend not available in this build" (decided by the maintainer on 2026-12-08), never silently direct.
  - Plugin-only usage readers: the reading is `unsupported` and eligibility is "uncertain".
- **R28b Caller role.** An executor session is `PACER_ROLE=executor` or a cwd inside `$PACER_HOME/worktrees/<repo>/<task>` (`src/install/role.ts:18-24`). Orchestrator and run-grant sessions are limited to `RUN_GRANT_OPS` (`src/api/caller-policy.ts:46-51`, S6).

  | Op (executor session) | Rule | Source |
  |---|---|---|
  | `task.delegate`, `task.retry`, `task.retry_all`, `task.answer`, `task.send`, `account.usage.check`, `strategy.build` | `not_allowed` "PACER_ROLE=executor: pacer executors cannot delegate onward; complete the assigned task directly." | `caller-policy.ts:84-86`; `api.ts:57`; `core/tasks.ts:603` |
  | `task.review` accept/reject | Only on a strict descendant inside its `PACER_WORK_GRANT` scope | `caller-policy.ts:30-41,74-77`; `core/work.ts:48,381` |
  | `task.review` send_back/retry | Always refused | `caller-policy.ts:75` |
  | `task.ask` | Only its own `PACER_TASK_ID` | `core/tasks.ts:89` |
  | `dispatch.explain` | Refused | `caller-policy.ts:66` |
  | `config.set planner` | Refused | `config.ts:115` |
  | `dispatch.child`, `dispatch.review`, `dispatch.wait` | Need a work grant scoped to the parent | `core/work.ts` |
  | `dispatch.submit`, `dispatch.retry` | **FIX21:** refused without a grant | Today only the CLI guard refuses (`docs/testing/live-validation.md:326`) |
  | Every other S1 op (reads, `pause`, `config.set` other keys, `strategy.*`, `stop`) | Allowed, as in TS | Tightening is on the later list |

  FIX21 effect: an API caller can no longer bypass the guard.
- **R29 Child delegation** (`src/core/work.ts:63-115`; `src/dispatch/work.ts:21-100`):
  - `requestId` is required; the key is `work_requests(scope,key)`.
  - A child must use its parent's repo.
  - Depth, descendants, concurrency and attempts are each the minimum of parent and request. Strict mode cannot be weakened.
- **FIX6 (#1103) Duplicate brief.** The check moves to admission. It ignores tasks with `stopPending` and settled tasks; `force` still bypasses it (`runner.ts:276`; `cli.ts:351`). Effect: re-delegating right after `stop` works, and a real duplicate gives `conflict` with no failed card.
- **FIX7 (#1101) Missing difficulty.** The result carries `warnings:[{code:"difficulty_missing"}]`. The CLI prints one stderr line and exits 0. TS printed a JSON object (`cli.ts:352`).
- **DROP3 One delegate implementation.** Today there are two, with different lock names and hints (`core/tasks.ts` vs `tasks/api.ts`). Effect: the "use a new request_id" hint is always shown.

### 2.5 Queue drain and pause
- **R30 Candidates.** Nothing happens read-only or while the desktop update lease blocks (`drain.ts:99-106`). Candidates are queued tasks with a `queue` entry, ordered by priority, then `createdAt`, then id (`:105-110`). Desktop work leases (`beginWorkSync`, `admission.sqlite`) are kept, because the shipped updater depends on them.
- **R31 Per-task order.** Pause (FIX9), then deadline expiry ("Work dispatch deadline expired"), `nextAt`, dependencies, repo identity resolved and written back (`:133`), route admission with R28a.
- **R32 Reservation.** Atomic under `slots` then `project-strategies`, with compare-and-swap on task rev, strategy fingerprint, project rev and pause. It takes the first candidate that is not excluded or slot-blocked and commits `reserve` (§3.3). With no slot the task stays queued with a refreshed reason; `since` and `position` are kept (`drain.ts:51-72,256-321`).
- **R33 Terminal failures.** "<req> was removed while the task waited" (`:175-184`); policy forbidden (`:164-174`); no project executor (`:269-280`, DROP4).
- **R34 Pause.** Duration `^\d+(m|h|d)$`, at most 7 days. It blocks launches only. The loop lifts it on expiry and emits `pause{removed:true}` (`src/core/pause.ts`; `pump.ts:~257-265`).
- **FIX8 Transient errors hold.** Repo-identity lock or git timeouts, "repo folder is not responding", and conflict/unavailable errors hold the task: `waiting_retry`, `nextAt=+30 s`, as TS route-policy errors do (`drain.ts:87-95`). Reports become `{code,message,hint}` without the "CoreError: " prefix. Effect: a briefly unreachable repo no longer fails work.
- **FIX9 Pause first.** A paused drain changes nothing (TS checks pause after deadline and identity, `drain.ts:120-141`).
- **FIX10 Deadline CAS.** Deadline expiry is a compare-and-swap (TS `drain.ts:121` is unguarded).
- **FIX11 Position.** The displayed queue position equals launch order.
- **FIX12 Corrupt pause file.** A corrupt `state/pause.json` keeps launches held and warns (TS unpauses, `pause.ts:21-23`).
- **DROP4 No project executor** (decided by the maintainer on 2026-12-08). The state changes from `limit` to `failed` (code `no_project_executor`) (`drain.ts:273`). Effect: the card says "failed".
- **DROP5 Admission retries.** TS retries admission 20 times (`route-admission.ts:22,209`); S1 makes 3 optimistic attempts, then holds `waiting_retry`. A stop always wins.

### 2.6 Attempt: worktree, launch, limits, fallback, accounting
- **R35 Placement.** Explicit, then busy → `new`, then research → `current`, then dirty plus uncommitted wording → `current`, then the strategy default (`src/tasks/types.ts:163-178`). Refusal texts as `src/exec/direct.ts:560-600`.
- **R36 Worktree** (`src/supervisor/worktree.ts:9-90`):
  - Path `<home>/worktrees/<basename>-<sha1(realpath)[:8]>/<task>`, branch `pacer/<task>`.
  - Created with `git worktree add -q -b pacer/<id> <path> <baseSha>`, 60 s timeout. Removal keeps the branch.
  - Base: `brief.base`, then HEAD (`worktree_base=head`), then `base_branch`, then the origin default after fetch. A fetch failure is an error. The base is pinned to a SHA. Retries reuse the worktree or restore it.
- **R37 Run directory** `runs/<task>/<attempt>/`: `launch.json`, `environment.json` (names only), `protocol.jsonl` (the journal, §3.5), `ctl.sock`, `stderr`, `pid`, `child`, `started`, `harness-session`, `exit`, `report.md`, `active-time.json`, `admission.json`. Files 0600, the directory 0700 (SEC-7).
- **R38 Launch (§3.6).** Every attempt runs through an `AgentDriver` over a structured protocol; argv and handshakes are in the §3.6 table. TS's text and PTY argv (`src/exec/launch.ts:86-177`) are not carried over.
  - Executor → driver: claude-code → Claude; codex → Codex app-server; opencode (and endpoint accounts, which run through it), grok, cursor → ACP. `agy` has none of the three protocols and is excluded with "agy has no structured agent protocol; not available in this build" (§8 Q1).
  - The brief is the first turn's text; no prompt file or argv prompt. A turn is capped at 8 MiB (`too_large`); argv ≤32 × 4096 bytes.
  - Autonomy is product intent and the worktree is the containment, as today: the `autonomous` permission profile (§3.6) is the protocol form of today's bypass flags.
- **R39 Accounts and keys.** `CLAUDE_CONFIG_DIR`/`CODEX_HOME` come from the account home. Endpoint keys reach only the agent, as `PACER_KEY_<NAME>` (SEC-2; `launch.ts:15-47`).
- **R40 Limits and fallback.**
  - Limit detection from protocol events first: Claude `system/api_retry` with `error` `rate_limit` or `billing_error`, or a `result` with `is_error`; Codex `turn/completed` `failed` with `error.codexErrorInfo`; ACP a failed `session/prompt`. The TS text rules (`src/exec/limits.ts:9-176`, last 8000 chars) then run on the error text and stderr. `until` comes from the reset text, else the earliest window ≥90 %, else the cooldown.
  - Broken (`src/exec/broken.ts:14-34`): the handshake fails, or the process exits ≤10 s with 126/127 or a usage error and an unchanged tree. Holds for 30 min.
  - Fallback: each executor at most once, at most 3 attempts, recorded as `executorFallback{requested,reason,executor}` (`runner.ts:84,324-628`). No free slot during fallback → `requeue` with `no_slot` (`runner.ts:615`).
- **R41 Outcome** (`runner.ts:1156-1238`):
  - An open question request → stored `running`, visible `needs_input` (R48). A turn that ends with a question in its final text and no edits → `needs_input`, as TS; this heuristic is the only question path for ACP and for Codex when `experimentalApi` is refused, and the runner check then reports "questions: final-text only".
  - Broken or limit → mark the executor, try the next one.
  - Turn ended `completed`/`end_turn` → close the session, then verify: changes with a failed turn or acceptance failure → partial; else done. Interrupted by pacer's deadline → timeout as R43.
  - All executors exhausted → `limit` if any limit was seen, else `failed`, with the TS texts ("every executor tried hit a limit (…)", "attempt limit reached (3); …").
- **R42 Acceptance.** `bash -c <acceptance>` (or `sh -c` when bash is missing, `exec/verify.ts:32-40`) in the worktree, 600 s, optional pipefail, a hint on exit 141 (`src/exec/verify.ts:17-63`). Under A4.
- **R43 Deadlines and progress.** The deadline is start + `timeoutS` + time spent waiting on an open question, with 5 s stop grace (`direct.ts:314`; `supervise.ts:47-50`). Progress is the last protocol event of kind text, tool or plan, or a worktree change. Idle and no-progress as R5 count from it; a turn waiting on a question is never idle. Idle-fail text "pacer: stopped after N min without agent activity or file changes".
- **R43a Attempt usage.** At attempt end, inside the transaction that writes the attempt (`src/tokens/store.ts:25-49`):
  - Tokens come from the driver's usage events: `claude-sdk@1` (`result.usage`, `total_cost_usd`; measured), `codex-app-server@1` (`thread/tokenUsage/updated`, else `turn.tokenUsage`; measured), `acp@1` (`usage_update` and any prompt-result usage; partial). This replaces `claude-stream-json@1`/`codex-text@1` (`src/tokens/extract.ts:103-221`), which stay readable.
  - Upserted into `attempt_usage` keyed `(task_id, attempt)`, with `root_id, executor, account, model, extractor, ended_at, kind, repo_key, outcome, ladder_rule, coverage, input, cache_read, cache_write, output, reasoning, total, turns, source, self_reported, captured_at, note`. Coverage never degrades (measured > partial > unknown). It feeds `dispatch.analytics`, `insights.summary` and learned fit.
- **R43b Report.** The report is the final assistant text of the last turn (Claude `result.result`; Codex the last `agentMessage` item; ACP the last turn's `agent_message_chunk`s), written to `report.md`.
- **FIX13 (#1099) Stalled work.** A delegated task past `no_progress_min` gets an attention item, a `notify` event and `progress.phase="stalled"`. Today `no_progress_min` is only validated (`execution.ts:113-115,142`). No new config key; automatic stop is on the later list. Effect: stalls are visible.
- **FIX14 (#1100) Live attempt.** While running, `task.get` has `current_attempt{executor,account,model,started_at,phase,harness_session}`. Phase changes produce task events, coalesced to 1 s.
- **DROP6 One backend.** The legacy path (`src/exec/direct.ts`) and the owned-plugin path (`src/plugins/executor-production.ts`, `plugins/pacer-exec-direct`) become one native attempt runner over drivers, keeping the intent journal (`worktreeIntent`, `startIntent`, `executorExitReceipt`). Effect: none.
- **DROP7 No runner process.** `pacer _run` (`api.ts:152-183`) and the SIGUSR2 handover (`src/tasks/handover.ts`) go away. The service owns the state machine; the wrapper outlives restarts (§3.5). Effect: `runnerPid` and `handover` stay unset. Linux survival depends on `KillMode=process` (ADR 2026-10-29, S4).
- **DROP8 Test seams.** `PACER_TEST_*` in production (in the earlier service crate) and `PACER_IDLE_SCALE` (`direct.ts:190`) exist only under the `test-seams` feature.
- **DROP9 One timeout rule.** Deadline, then the driver's interrupt, 5 s, then SIGTERM to the group, 5 s, then SIGKILL. This replaces the 2 s/+10 s/Orca-30 min variants.
- **DROP12 No JSON task files.** Rust imports `tasks/*.json` once and never writes them (§3.3, A5). Effect: a TS binary cannot read tasks created after cutover; there is no rollback.
- **DROP13 No terminal on the task path.** Gone: PTY attempts, `launch_mode: interactive` as a terminal, report hooks and `pacer _session-hook` (`session/reports.ts:116-172`), `PACER_REPORT_TOKEN` and `pacer report` for attempts (`reports.ts:198-232`), the 120 s quiet heuristic (`direct.ts:259`), banner and limit scraping from the PTY recording (`direct.ts:153-164,219`), the ADR 2026-10-28 Claude prompt handling, and the interactive-only UI: slash commands typed by a person, `/` menus, the IDE bridge, the managed status line. `PACER_REPORT_TOKEN` stays set and checked outside attempts until S5 (`crates/session-host/src/run_dir.rs:280`, `crates/plugin-capabilities/src/native_run.rs:917`; `src/session/reports.ts:201-225`, `cli.ts:482`), and stays on the env denylist. `launch_mode` stays accepted and has no effect until S5 defines attach (§3.7). Effect: no terminal viewer for delegated tasks; ADR 2026-10-28 is superseded for delegated attempts (A6); its conversation and takeover parts stay until S5.

### 2.7 Supervision and recovery
- **R44 Liveness.** Supervision covers queued, running and handover-gap stopped tasks (<24 h) (`api.ts:799-820`). A wrapper is dead when the reaper has collected it, or its pid is gone, or its state is Z or E (FIX15). A running task whose wrapper is dead with no `exit` is `lost`: exit 137, and the agent group is killed under R46's guard.
- **R45 Restart recovery.** On start-up, supervision decides per running task:

  | Run-dir state | Action |
  |---|---|
  | Live wrapper | Re-attach: connect `ctl.sock`, re-fold `protocol.jsonl` (§3.5) |
  | `exit` written | Finish from the receipt and the journal |
  | No `started`, but a live `_attempt <dir>` found by process scan | Adopt it |
  | No `started` and no wrapper | `relaunch` the same attempt (one relaunch), else `requeue`. The exec gate (§3.5) guarantees no agent ran |
  | Agent group alive without a wrapper | Kill the group (R46 guard), then `requeue` |
  | `started`, no wrapper, no `exit`, agent dead (for example after a reboot) | R44 `lost`, as TS |

  It never fails a task for the service's own crash. "The pacer runner never started" and "exited unexpectedly" (`api.ts:783-791`) are dropped, because there is no runner any more.
- **R46 Stop and orphans.** `stopPending` has a 600 s deadline.
  - A known exit settles verified.
  - Otherwise, kill the agent group from `child` only if the wrapper is gone and the child's birth time lies inside the run window (pid-reuse guard; `src/supervisor/orphan.ts:40-119`). Texts as `api.ts:~636-700`.
- **FIX15 (#898)** In the orphan scan, state E counts as dead, like Z. Group membership is checked with `kill(-pgid,0)` (`orphan.ts:62-69`). Effect: stop no longer leaves the agent running.
- **FIX16 "Stopped before an executor ran"** is used only when no attempt started.
- **FIX17 Stop versus done** (decided by the maintainer on 2026-12-08). A task stays `done` only if its exit receipt and verification were committed before `stopPending.requestedAt`; otherwise it becomes `stopped`. TS always overrides with stopped (`runner.ts:145`). Effect: a run that finished before the stop keeps its result.
- **FIX18** Named, enforced transitions (§3.3). `needs_input` does not set `settledAt`.

### 2.8 Review, retry, stop, answer, wait, ask
- **R47 `ask`** 1..1000 chars. Running tasks only; already asked gives `conflict` (`core/tasks.ts:96-114`).
- **R48 `answer`** 1..2000 chars. Requires `needs_input` with an unanswered question and no `retriedBy`. Delivery, in order (`core/tasks.ts:602-709`):
  1. an open question request in the live attempt: the driver answers it (`AgentDriver::answer`); the turn continues in the same process, no transition;
  2. a settled task with a recorded `harness_session`: `resume_turn` (§3.3) queues a new attempt that resumes that harness session and sends the answer as its first turn (`AgentDriver::send_turn`);
  3. otherwise a retry with `qa` appended.
  Step 2 is the same mechanism as `dispatch.retry`/`dispatch.answer` (M6) and S5's messaging turns.
- **R49 `retry`** creates a new task with `retryOf`/`retriedBy`. One active retry at a time. The worktree is reused or restored and feedback is joined (`core/tasks.ts:456-594`). When a retry ends `done`, its whole `retryOf` chain is marked `dismissed` (`runner.ts:164-176`).
- **R50 `review`**: accept, reject, send_back (needs a note) or retry (needs an executor).
  - Terminal tasks only; `expect_state`/`expectRev` give `conflict`; R28a applies.
  - Records `review{…}` and `resolved="reviewed"`, then auto-cleans. Blocked while agent sessions or checks are active (`core/tasks.ts:242-380`; `api.ts:116-123`).
  - Workflow merge-on-accept is S6's, through `PlannerHooks::on_review`.
- **R51 `request_review`** takes a 1..2000-char note, on done or partial tasks (`:159-174`). **`dismiss`** sets `dismissed`, returns unknown ids, then auto-cleans (`:383-395`).
- **R52 `stop`** (`api.ts:862-916`):
  - Running → `stopPending{attempt,requestedAt,graceMs:5000,reason:"user"}`.
  - Queued or `needs_input` → `stopped`. A repeated stop is a no-op.
  - Terminal → no-op, except terminal with active agent sessions → `stop_forced` (`:866`).
  - Stop during reserve or spawn: after recording the pid, the runner re-reads `stopPending` and stops at once.
  - Stopping a running attempt sends the driver's interrupt first (Claude `interrupt`, Codex `turn/interrupt`, ACP `session/cancel`), then DROP9's signals.
- **R53 `wait`** takes an integer 1..3000 s. It returns the record when terminal or at the deadline; a non-terminal record on timeout is not an error (`core/tasks.ts:140-147`). It wakes on the change notifier, plus `data_version` for writes from other processes (§3.2). With no service, `delegate --wait` fails fast with `service_not_running`.
- **R54 `log`** reads a text rendering of `protocol.jsonl` (assistant text, tool calls, results) and `stderr` by offset, 256 KiB at a time. `done` once the task is terminal or `exit` exists (`core/tasks.ts:413-430`).

### 2.9 Cleanup and retention
- **R55 Cleanable** (`src/tasks/cleanup.ts:38-297`): terminal, no open question, reviewed, dismissed or resolved, and the whole chain cleanable.
  - Auto-clean when `auto_clean` is not false. Only `mode=new` worktrees under `<worktrees>/<tag>/<task>`, with no symlinks, are touched.
  - Kept worktrees log "Kept worktree: <reason>". Branches are kept and run files pruned. Hourly sweep.
- **R56 Retention** (`src/tasks/retention.ts:17-191`):
  - Default 14 days; 0 = off.
  - Eligible: settled, reviewed or dismissed, and no worktree on disk. Logs are gzipped into `archive/YYYY-MM/<id>/` and the task marked `archived`.
  - Pages of 25 under `task-retention` (timeout 0), daily. `restore` reverses it.
- **R57 Resolution.** A partial or failed task whose changes are already on its base, or whose worktree is gone, becomes `resolved`. Checked at most every 60 s (`src/tasks/resolution.ts:68-90`).
- **FIX19 (#1224, part).** `worktreeBytes` is computed by the sweep, and `clean --dry-run` shows sizes. Pruning moves to the later list.
- **FIX20** `dismiss` and `msg.close` honour `auto_clean=false` on every door (the TS helper `autoCleanTask` in `src/tasks/cleanup.ts:275-277` checks it; the Rust paths must too).

### 2.10 Events and notifications
- **R58 Outbox** (`src/link/publish.ts:9-25`, `store.ts:17-175`, `pump-recovery.ts:80`):
  - Line format `{seq,at,envelope}`, mode 0600, published under `link` (5 s).
  - `latest.json` is written atomically. Rotation at 1.25× of 1000 lines or 1 MiB.
  - A receipt journal repairs half-written publishes.
- **R59 Pump.** Driven by the `task_changes` cursor plus the active set, with a reconcile every 600 s or on a gap. A task event goes out only when its data changed; progress is coalesced over 1 s. The checkpoint and the publish share one transaction.
- **R60 Alerts.**
  - First terminal state: an activity line plus alert `task-<id>`. Failed always alerts; done alerts when the task ran over 600 s or came from the panel.
  - Also: broken; quota EXHAUSTED/NEAR_LIMIT with a 30 min guard; mode changes.
- **R61 Notifications** (`src/notify/decide.ts:193`; `src/attention/rules.ts:12-14`):
  - Levels off, important (default) or all. Ledger `state/notified.json`, 7 days; 30 min cooldown.
  - Delivered as a presenter `notify` event, otherwise through `Notifier` (5 s, title ≤256, body ≤2048).
- **R62 SSE** (`src/api/http.ts`): `Last-Event-ID` or `since`; `: connected`; keepalive every 15 s; `reset` past the retention window. Wire seq is `V3_CURSOR_BASE+seq`; `alert` is sent as `notify` and `budget` as `planner`.
- **DROP10 Legacy link ledgers** (`link/task-*.json`, `src/link/ledger.ts:164-179`) and **DROP11 console registration** (`link/console*`, ARCH-10). Effect: none.


## 3. Architecture in Rust

### 3.1 Crates (one-way dependencies; CRATE-1 target ≤5,000 LOC)

| Layer | Crate | Responsibility | Disposition |
|---|---|---|---|
| 1 | `pacer-foundation` | Locks plus a rank table, atomic writes, `CoreError` | keep |
| 2 | `pacer-store` | `tasks.db` owner, typed `TaskRecord`, transitions, one-time JSON import (§3.3), change feed | restructure |
| 3 | `pacer-config` | Typed `Strategy`, full validation, project strategies | finish |
| 4 | `pacer-repos` | Repo identity, plus a `worktree` module | extend |
| 5 | `pacer-engine` | Verdicts, rank, balance, slot math | Pure; replace the `&Value -> Value` entries (`lib.rs:367,667`; `status.rs:188,272`) with typed APIs |
| 5 | `pacer-exec` (new) | Spawn, `_attempt` wrapper with gate, journal and control socket, env, login env, secrets, kill/orphan, limit/broken text rules, verify, `AgentDriver` trait | new |
| 5 | `pacer-agents` (new) | The Claude, Codex app-server and ACP drivers (§3.6), protocol types, the static responder | new |
| 6 | `pacer-status` | status crate: usage store, `UsageReader`, activity, status composition | finish |
| 6 | `pacer-routing` (new) | `Classifier` and rules, ranking with policy and project selection, tool needs, `HostRunner`, machine guard, capacity, preview and ladder | absorbs `pacer-dispatch` and `lifecycle/src/{capacity,strategy}.rs` |
| 7 | `pacer-lifecycle` | Admission, `PolicyHook` calls, caller role, review, stop, dismiss and request-review records, wait | Split below 8,000 LOC (from 11,178) |
| 7 | `pacer-runner` (new) | Drain, reservation, attempt state machine, outcome, `attempt_usage`, supervision and recovery | new |
| 7 | `pacer-cleanup` (new) | Auto-clean, sweep, resolution, retention | from the earlier service crate (`clean.rs`, `history.rs`) |
| 7 | `pacer-events` (new) | Pump, alerts, notifications, `Notifier` | from the earlier service crate (`pump*`) and `store/src/{outbox,publish}.rs` |
| 8 | `pacer-runtime` (new) | Scheduler, loops, health, shutdown, runtime lease | replaces the earlier `crates/service` |
| 8 | `pacer-task-ops`, `pacer-config-ops`, `pacer-dispatch-ops` | Thin op handlers | restructure |
| 9 | `pacer-server` | Doors, auth, core-off switch, registry | Split below 12,000 LOC |
| 10 | `pacer-cli` | Native verbs | extend |

Rules:
- Layers 2–7 never depend on runtime, server, `core-bridge` or plugin crates. Adapters arrive as `Arc<dyn Trait>` from `pacer-runtime` (CRATE-4).
- `core-bridge` is imported only by `pacer-server` behind the `core` feature. `xtask deps` forbids `core-bridge` and `plugin-runtime` in S1 crates.

### 3.2 Runtime: one supervised scheduler


### 3.2 Runtime: one supervised scheduler
- **Ownership.** Only `pacer serve` runs loops. It holds `run/runtime.lock` (`flock`) for its lifetime. stdio and CLI processes never run loops.
- **Threads.** A multi-thread tokio runtime. Loop bodies that touch git, `ps`, `sysctl`, files or SQLite run in `spawn_blocking` (pool capped at 32). A single current-thread runtime, as an earlier service crate used, would let one blocking loop stall the rest. The request path never waits on a loop.
- **Loop contract.**
  ```rust
  trait Loop: Send + Sync {
      fn name(&self) -> LoopName;
      fn schedule(&self) -> Schedule;   // first_delay, every, jitter, wake: Option<WakeKey>
      fn tick(&self, cx: &TickCx) -> Result<TickReport, LoopError>; // blocking; cx has a CancellationToken
  }
  ```
  - Ticks are single-flight, with deadlines: supervise 30 s, drain and pump 10 s, usage 60 s, sweep and retention 10 min.
  - An overrun is reported, and the next tick is skipped until the current one returns.
- **Restart.** A panic or error is caught at the join boundary. Backoff is `min(1 s·2^(n-1), 30 s)`, reset after 10 min (TS `http.ts:53-64,156-166`). A loop that fails once must not stay stopped.
- **Health.** Per loop: `{state: starting|ok|backoff|overrun|stopped, lastOk, lastError, ticks}`, in `/health` and `service.status`. It is written to `state/background-worker.json` on change, and reading it never blocks.
- **Wake-ups.** A `ChangeNotifier` fires after every local commit. `PRAGMA data_version` is polled every 250 ms for writes from other processes. This replaces TS's 1 s wait poll and 500 ms pump.
- **Lock heartbeat.** File-lock heartbeats (30 s) run on a dedicated timer task, not inside ticks, so a long tick holding `drain` or `slots` cannot go stale.
- **Shutdown.** SIGTERM cancels the token; sleeps `select!` on it; ticks get 5 s. Agents keep running.
- **S1 loops.** `drain` 500 ms and on notify; `supervise` 2 s (merges TS's 2 s attempt poll and 5/10 s sweep; owns the reaper and the journal readers); `pump` 250 ms (also pause expiry); `usage` 15 min (first run at 3 s); `observations` 60 s; `status` 60 s; `sweep` 1 h; `retention` 24 h; `certification` 10 min; `activity-rebuild` on demand.

### 3.3 State, SQLite, transitions and locks
- **Connections.** In the service, one writer connection is owned by a store thread. Each write is a closure run as `BEGIN IMMEDIATE … COMMIT`. Reads use a pool of 4 read-only connections (`query_only`).
  - A writer closure does no I/O besides SQLite.
  - Git, process and file work happens outside transactions, with compare-and-swap on `rev` at commit.
- **Pragmas** (TS `store.ts:218,251-263`): WAL, `busy_timeout=5000`, file 0600, directory 0700. The writer runs `create` and every state transition with `synchronous=FULL` (switched between transactions) and other writes with `NORMAL`, so a power loss cannot lose a transition that the JSON copy used to cover (A5).
- **Other processes.** stdio and CLI processes use a short-lived writer with the same pragmas. `SQLITE_BUSY` maps to `rate_limited` with a hint.
- **JSON task files (A5).** There is no rollback and no TS reader after cutover, and SQLite's WAL commit is the crash-recovery boundary, so the D3a write-through serves nothing. At first open, Rust imports every `tasks/*.json` and archived task JSON once (higher `rev` wins, mtime breaks ties; `src/tasks/store.ts:146-190`; Rust `store/src/task.rs:511-516`), records `state/json-import.json`, and never writes, renames or deletes JSON. Corrupt files are warned about and left. Re-running the import is idempotent.
- **Schema.** `pacer-store` is the only owner. Changes are additive DDL, as today (`task.rs:471-501`), with `user_version=1`. The work tables (`lifecycle/src/work.sql`) move under it.
- **Typed record.** `TaskRecord` keeps unknown fields through `#[serde(flatten)] extra`. `rev` goes up by 1 per effective write; a no-op write writes nothing.
- **Transitions.** Built from every TS `t.state =` write (grep of `src/`, excluding assistant, jobs and terminal records). Every write names its transition; an unnamed pair gives `conflict` "task state changed".

  | Name | From → to | TS writes | Owner |
  |---|---|---|---|
  | `create` | ∅ → queued | `tasks/store.ts:386`; `api.ts:455` | S1 |
  | `reserve` | queued → running | `drain.ts:316` | S1 |
  | `refallback` | running → running (executor changes) | `runner.ts:632` | S1 |
  | `refuse` | queued → failed | `drain.ts:123,137,168,178,195`; `runner.ts:397,565` | S1 |
  | `refuse_limit` | queued → limit | `drain.ts:273` (read-compatible only; DROP4 writes failed) | S1 |
  | `requeue` | running → queued | `drain.ts:341`; `runner.ts:223,553,602,615,660,922` | S1 |
  | `settle` | running → needs_input/done/partial/failed/limit/stopped | `runner.ts:153`; `api.ts:787` | S1 |
  | `stop` | queued/running/needs_input → stopped | `api.ts:887,902` | S1 |
  | `stop_forced` | terminal → stopped (agent sessions active) | `api.ts:866` | S1 |
  | `resume_turn` | done/failed/partial/limit/needs_input → queued (a new attempt resumes the harness session, R48) | `core/work.ts:265,299`; `messaging/turns.ts:131`; `api/ops-session.ts:145` | S1: enabled with R48 step 2 and managed `dispatch.retry` and `dispatch.answer`; S5 adds the messaging and session callers |
  | `reattach` | stopped (handover `handed-over`) → running | `runner.ts:267` | S1, cutover adoption only |
  | `session_fail` | queued → failed | `session/create.ts:210`; `ops-session.ts:157` | S5 |
  | `step_start`, `step_stop`, `step_hold`, `step_ask` | queued/? → running, → stopped, → queued, → needs_input | `workflow/worknode.ts:82,108,124,142,153,188,235`; `hold.ts:17`; `engine.ts:627,1788`; `orchestrator.ts:1277,1736`; `branch.ts:698`; `workflow/review.ts:280` (needs_input → stopped) | S6 |
  | `orca_settle` | needs_input → partial | `plugins/orca-attempt.ts:162-168` | Orca excluded in S1 (R28a) |
  | `annotate` | any → same (field changes only: review, dismissed, resolved, archived, queue) | many | all |

  - Stored versus visible: a stored `running` task with an unanswered question is shown as `needs_input` (`types.ts:412-429`). The table governs stored states.
  - Rows owned by S5, S6 and Orca are defined now and refuse until those slices enable them.
  - Tests: one store test per row, plus refused pairs (`queued → done`, `done → running`, `stopped → queued`, `failed → running`).
- **File locks.**
  - Same protocol as TS: `orca/<name>.lock`, `create_new`, 0600, `pid:` token, stale after 120 s, release only by its token (`crates/foundation/src/lock.rs:13-108`).
  - In the service, an in-process async mutex sits in front of each file lock, and file locks are taken in `spawn_blocking`.
- **Lock rank (outer → inner), with timeouts.** Taking locks out of rank order is a debug assertion.

  | Rank | Locks | Timeout |
  |---|---|---|
  | 1 | `delegate-request-<h>`, `work-request-<h>` | 20 s |
  | 2 | `retry-<id>`, `ask-<id>`, `work-retry-<id>` | 20 s |
  | 2 | `review-<id>`, `work-review-<root>` | `review-<id>` 120 s, keep-alive |
  | 3 | `drain` | 0 in a tick |
  | 4 | `clean-<ids sorted>` | 20 s |
  | 5 | `brief-<h>` | 20 s |
  | 6 | `slots` | 20 s |
  | 7 | `project-strategies` | 20 s |
  | 8 | `session-create` | 0, gives conflict |
  | 9 | `agent-sessions` | stale 600 s |
  | 10 | `task-<id>` (sorted by id) | request path 0 (conflict); loops 20 s |
  | 11 (leaves) | `repos` | 250 ms in the drain |
  | 11 | `link` | 5 s |
  | 11 | `task-retention` | 0 |
  | 11 | `certification-schedule` | 10 s, stale 30 s |
  | 11 | `executor-settings`, `runner-checks`, `config`, `exhausted-evidence`, `evidence-<id>`, `usage-store:<id>`, `notifications`, `attention` | 20 s |
  | 11 | `activity.lock` | separate file |
  | 11 | `run/runtime.lock` | flock |

  - TS has an inversion: retry takes `task-<id>` before `session-create` (`core/tasks.ts:488-495`), while delegate takes them the other way (`api.ts:396`). Rust follows the rank everywhere.
  - Git runs before `drain` and `slots` are taken. The task rev is re-validated under the lock.

### 3.4 Adapter and hook traits (`Send + Sync`, blocking, run on `spawn_blocking`)
```rust
pub trait UsageReader { fn id(&self)->&str; fn supports(&self,a:&AccountSpec)->bool;
    fn read(&self,a:&AccountSpec,mode:ReadMode,now:Ts,deadline:Instant)->Result<UsageReading,AdapterError>; }
pub trait Classifier { fn decide(&self,q:&Decision,brief:&Brief,deadline:Instant)->Result<Answer,AdapterError>; }
pub trait AgentDriver { /* §3.6 */ }
pub trait PolicyHook { fn id(&self)->&str; fn mode(&self)->PolicyMode;      // R28a; built-in: none
    fn decide(&self,point:PolicyPoint/*Delegate|Route|Review*/,input:&Value,deadline:Instant)->Result<PolicyReceipt,AdapterError>; }
pub trait PlannerHooks { fn pin_executor(&self,t:&TaskView)->Option<Pin>;  // S6 orchestrate pin
    fn on_review(&self,t:&TaskView,v:&Verdict)->Result<ReviewEffect,AdapterError>; }
pub trait HostRunner { fn host(&self)->&str; fn reachability(&self,max_age:Duration)->Reachability;
    fn exclusion(&self,r:&RunnerSpec,repo:&RepoKey,p:Placement)->Option<Exclusion>; }
pub trait Notifier { fn id(&self)->&str; fn notify(&self,n:&Notification,deadline:Instant)->Result<(),AdapterError>; }
```
**Built-ins compiled into S1** (amendment A2): the three agent drivers, rules classifier, claude/codex/reactive/unmetered readers, presenter notifier, local host. Never a built-in `PolicyHook`. Why: core-off has no plugin path (native plugin owner off by default, `crates/plugin-runtime/src/bridge_listener.rs:813-823`; the status crate reaches usage through `/_internal/plugins`, `extension_calls.rs:80,108`). S2's plugin-backed implementations slot in behind the same traits.

### 3.5 Attempt process model (SEC-2, SEC-5, SEC-7; RUST-1/3/4)
- **Write-ahead order.**
  1. **Reserve.** Compare-and-swap: `run={attempt:N, dir, state:"reserved"}`.
  2. **Prepare.** Create `runs/<id>/<N>/` with `O_EXCL` (0700) and write `launch.json` (0600: driver, argv, cwd, env names, permission profile, harness session to create or resume; no secrets).
  3. **Spawn.** Start `pacer _attempt <dir>` with `posix_spawn` + `POSIX_SPAWN_SETSID` (wrapper only; A3); stdio `/dev/null`; explicit env; secrets on fd 3.
  4. **Wrapper, gated exec.** The wrapper writes `pid`, then spawns `pacer _attempt-exec` with `CommandExt::process_group(0)` and the agent's stdin/stdout as pipes it owns, stderr to an `O_EXCL` 0600 file. `_attempt-exec` blocks reading fd 3 (a gate pipe). The wrapper writes `child` (pid, pgid, birth time) atomically, then writes one byte to the gate; `_attempt-exec` then `exec`s the agent argv (no shell). If the wrapper dies before releasing the gate, `_attempt-exec` reads EOF and exits 0 without running the agent. The wrapper writes `started` after the driver handshake (§3.6).
  5. **Record.** The service records `run.pid` (`spawned`), then re-reads `stopPending` (R52).
- **Recovery by gap** (R45; X1–X3):

  | Crash point | Recovery |
  |---|---|
  | After 1 | No dir → relaunch |
  | After 2 | Dir, no wrapper → relaunch the same N after removing the dir |
  | After 3 | Live wrapper found by scan → adopt |
  | Wrapper killed between spawning `_attempt-exec` and the gate | No agent ran (gate EOF) → relaunch |
  | After 4, wrapper dead, `child` alive | Kill the group under the guard → requeue |

  Exactly one agent per attempt is the invariant. A relaunch creates a new harness session; it never resumes the dead attempt's.
- **Protocol ownership across restarts.** The wrapper, not the service, owns the agent's stdin and stdout, so a service restart never closes the agent's pipes.
  - **Journal.** Every line in either direction is appended to `protocol.jsonl` as `{seq, dir: "in"|"out", at, msg}` (0600), flushed per line and `fdatasync`ed at most every 200 ms. A torn last line (crash mid-write) is skipped by the fold and counted in `journal_torn`; it never fails the attempt. Cap 256 MiB; past it the wrapper interrupts the turn and the attempt fails `protocol_journal_full` "protocol journal full (256 MiB)", shown in `task.get`. Same sensitivity as today's PTY recording; R55/R56 own its retention (pruned or archived with the run dir).
  - **Control socket.** macOS limits `sun_path` to 104 bytes, and test homes under `/var/folders/…` exceed it, so the socket lives in a short runtime dir: `$PACER_RUNTIME_DIR`, default `/tmp/pacer-<uid>/` (created 0700; owner uid and not-a-symlink checked with `lstat`), named `<first 16 hex of sha256(run dir)>.sock` (0600); `launch.json` records the path, and a path over 100 bytes fails the launch before spawn. The wrapper checks the peer uid. Stale socket: the wrapper binds only for a fresh attempt dir and unlinks an existing path only if it is our socket and `connect` gives ECONNREFUSED; the service treats ECONNREFUSED/ENOENT plus a dead wrapper pid as the "wrapper dead" recovery row, and a live pid that refuses three times as a broken wrapper (kill group, requeue), never a retry loop. One service connection at a time. Frames: `hello{from_seq}` (the wrapper replays the journal from there, then streams), `send{msg}` (written to the agent and journaled), `stop{grace_ms}`. JSON-RPC ids and control `request_id`s that the service originates are strings prefixed `s-`; the wrapper's own are prefixed `w-`, so they never collide.
  - **Static responder.** Permission requests are answered inside the wrapper from the profile in `launch.json` (`AgentDriver::respond_static`), so a service outage never stalls a turn on a permission. Questions stay open until the service answers through `send`.
  - **Reattach.** The service re-folds the journal into driver state (`AgentDriver::decode` is a pure fold) and applies lifecycle writes by compare-and-swap, so replay is idempotent. The fold state is checkpointed every 10,000 lines (`fold.ckpt`, 0600, with its seq), so a reattach replays at most 10,000 lines. An open question at restart is still open; an answer is sent once, keyed by request id. If the wrapper dies, its open questions and permissions die with it (R44, new session on requeue); a late `answer` gets `conflict` "attempt gone".
- **Reaper.** The supervise loop owns a reaper task: `waitpid(pid, WNOHANG)` for every wrapper this process spawned; earlier lives' wrappers are reparented to init. Liveness = not reaped by us, `kill(pid,0)` succeeds, `ps` state not Z or E, command contains `_attempt <dir>`. During cutover `run.sh <dir>` and `_session <dir>` also count (`run.ts:105-111`). Cached 5 s.
- **Wrapper signals.** SIGTERM, SIGINT or SIGHUP: the driver's interrupt, grace, SIGTERM to the agent group, SIGKILL, `exit=143`. umask 077 for bookkeeping; the agent's umask is restored (`wrapper.ts:9-33`).
- **Env.** Service env minus `PACER_AUTH_TOKEN`, `PACER_HOST_SOCKET`, `PACER_RUN_GRANT`, `PACER_REPORT_TOKEN`, `PACER_RUN_DIR`, `PACER_TRANSCRIPT_REPORT`, `PACER_ADMISSION_*`, `PACER_INTERNAL_*`, `PACER_TEST_*` (release builds), planner-session variables and core-secret names (`src/exec/process.ts:8-60`); overlay the login env except `HOME` and `PACER_*` (`login-env.ts:92-97`); set `PACER_ROLE=executor`, `PACER_TASK_ID`, the account directories. `environment.json` records names and sources only.
- **Login env.** The probe: setsid, stderr `/dev/null`, 5 s, 4 MiB, `killpg`, 60 s cache including failures, the constant `-l -i -c` script, `PACER_LOGIN_ENV=off`. Fixes: unset `OLDPWD`; passwd shell by uid; re-warm on TTL. direnv/mise never `allow`.
- **Secrets (SEC-2).** Keys come from the Keychain, `secrets/<name>.key` or env; over a fd-3 pipe (`pacer-core-secrets/1 <len>\n<json>`, `src/core-secrets.ts`) into the agent env only, as `PACER_KEY_*`. Pacer writes no key to the journal, logs, `launch.json` or the outbox (a test greps them); the agent's own tool output may echo its environment, as today's recordings can.
- **SEC-5.** Argv only; `_attempt-exec` execs the argv directly. The acceptance command is the one exception (A4).
- **Kill.** Interrupt, then SIGTERM to the agent group, then the wrapper, 5 s, SIGKILL; `exit=137` with no receipt (`run.ts:138-245`). Orphans follow R46; birth time from `ps -o lstart=`.

### 3.6 Agent drivers 
The maintainer's decision: "use claude sdk, codex server, ACP for interacting with agent harness". Read as: pacer is a protocol client of each harness. Claude: the `claude` CLI's stream-json input/output with the control protocol that the Agent SDK wraps; there is no Rust SDK, so pacer speaks the wire protocol. Codex: `codex app-server`. Everything else: ACP. Pacer already has all three in TypeScript for ask-mode (`src/assistant/{claude-control-turn,codex-turn,acp-turn}.ts`; `harness.ts:56-64`); no Rust implementation exists (`crates/plugin-host/src/spawn_spec.rs:10-28` has only a one-shot Codex rate-limit read).

```rust
pub trait AgentDriver: Send + Sync {
    fn id(&self) -> DriverId;                                   // claude | codex-app-server | acp
    fn supports(&self, r: &RunnerSpec, probe: &HarnessProbe) -> Support; // version, capabilities
    fn launch(&self, t: &TaskView, r: &RunnerSpec, a: &AttemptPlan) -> Result<LaunchSpec, AdapterError>; // argv, env, profile, session new|resume
    fn open(&self, ch: &mut dyn Channel, s: &LaunchSpec) -> Result<SessionRef, AdapterError>; // handshake; harness session id
    fn send_turn(&self, ch: &mut dyn Channel, s: &SessionRef, input: &TurnInput) -> Result<TurnRef, AdapterError>;
    fn answer(&self, ch: &mut dyn Channel, req: &RequestId, a: &Answer) -> Result<(), AdapterError>;
    fn interrupt(&self, ch: &mut dyn Channel, t: &TurnRef) -> Result<(), AdapterError>;
    fn close(&self, ch: &mut dyn Channel);                      // end input; graceful exit
    fn decode(&self, line: &JournalLine, st: &mut DriverState) -> Vec<AgentEvent>; // pure fold
    fn respond_static(&self, msg: &Value, p: &PermissionProfile) -> Option<Value>;  // runs in the wrapper
}
pub enum AgentEvent { SessionStarted{id, model, capabilities}, Progress{kind /*Text|Tool|Plan*/},
    Request{id, kind /*Permission|Question*/, summary}, RequestResolved{id}, Usage{tokens, cost, coverage},
    Retry{category, delay_ms}, TurnEnded{status /*Completed|Interrupted|Failed{category,text}|Refused|MaxTokens*/, final_text} }
```

| | Claude | Codex app-server | ACP |
|---|---|---|---|
| Wire | NDJSON on stdio | JSON-RPC 2.0 as JSONL on stdio, no `"jsonrpc"` field | JSON-RPC 2.0, newline-delimited, stdio; stdout carries only ACP |
| Argv | `claude -p --input-format stream-json --output-format stream-json --verbose --permission-prompt-tool stdio --permission-mode <profile> (--session-id <uuid> \| --resume <id>) [--model]` | `codex app-server` | `opencode acp`; `grok agent stdio`; cursor: not verified |
| Open | `control_request{subtype:"initialize"}`; `system/init` gives `session_id`, `capabilities` | `initialize{clientInfo, capabilities:{experimentalApi:true}}` → `initialized`; assert the returned approval/sandbox settings; `thread/start{cwd, approvalPolicy, sandbox, model}` or `thread/resume{threadId}` | `initialize{protocolVersion:1, clientCapabilities:{fs:false, terminal:false}}`; `session/new{cwd, mcpServers:[]}` or `session/load` if `loadSession` |
| Turn | `{"type":"user","message":{…}}` on stdin | `turn/start{threadId, input}` | `session/prompt{sessionId, prompt}` |
| Progress | `assistant`/`user` messages | `item/started`, `item/completed`, `item/agentMessage/delta` | `session/update`: `agent_message_chunk`, `tool_call`, `tool_call_update`, `plan` |
| Permission | inbound `control_request` `can_use_tool` | `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/permissions/requestApproval` | `session/request_permission` |
| Question | `can_use_tool` for `AskUserQuestion` (not verified) | `tool/requestUserInput` and `item/tool/requestUserInput`, both decoded (experimental; the Codex driver work records which is emitted) | none in the core protocol; final-text heuristic (R41) |
| Turn end | `result` (`is_error`, `result`, `usage`, `total_cost_usd`, `permission_denials`) | `turn/completed` `completed`/`interrupted`/`failed` + `error` | `session/prompt` result `stopReason`: `end_turn`, `max_tokens`, `max_turn_requests`, `refusal`, `cancelled` |
| Usage | `result.usage`, `total_cost_usd` | `thread/tokenUsage/updated` (fields not verified; `turn.tokenUsage` recorded at 0.173.0, `codex-turn.ts:362-374`) | `usage_update{used, size, cost?}` |
| Retry, limit | `system/api_retry{error}` | `error.codexErrorInfo` | prompt error |
| Interrupt | `control_request{subtype:"interrupt"}` | `turn/interrupt` | `session/cancel` (notification); every pending `session/request_permission` is answered `cancelled` |
| Resume | `--resume <session id>` | `thread/resume{threadId}` | `session/load` (opencode does not rehydrate, `acp-turn.ts:311-316`; then replay the brief and history) |

**Sources, checked 2026-12-08.**
- Claude: code.claude.com/docs/en/headless (flags, `system/init` `capabilities`, `system/api_retry`, `--permission-prompts`, SIGTERM vs interrupt). The `control_request` shapes are not in the public docs; they are recorded from Claude Code 2.1.332 in `claude-control-turn.ts:7-9,221-598`. The driver feature-detects through `capabilities` and pins a tested version range in the runner check.
- Codex: learn.chatgpt.com/docs/app-server (transport, handshake, methods, approval decisions `accept|acceptForSession|decline|cancel`).
- ACP: agentclientprotocol.com (overview, prompt-turn, tool-calls, transports, agents list: opencode and Grok native, Cursor listed without a command).
- Confirmed: `--dangerously-skip-permissions` ≡ `--permission-mode bypassPermissions` (permission-modes doc); since v2.1.302 `-p` starts in Manual mode, so the driver always sets the mode.
- Not verified; each driver records them against installed versions before it merges: the `control_request` shapes, AskUserQuestion delivery as `can_use_tool`, Codex token-usage fields and stdin-close behaviour, ACP permission outcome shapes (the spec has `selected`/`cancelled`; rejection is selecting a `reject_once` option; TS sends `rejected`, `acp-turn.ts:277-280`), `grok agent stdio` and Cursor's argv.

**Lifecycle mapping.**
- `needs_input` = an open Question request; stored `running`, visible `needs_input`; answered by R48 step 1.
- Done (Codex, ACP) = `TurnEnded{Completed}` with no open request → `close`, then the outcome (R41) and the report (R43b).
- Done (Claude) = `result` with no open request → close stdin (stdout is read to the end) → wait for process exit within a grace of min(remaining deadline, 10 min, the CLI's own background-wait ceiling). A `result` arriving in that window replaces the outcome and the report. If the grace ends first: interrupt, DROP9's signals, the outcome from the last `result`, and a warning "background work cut off".
- Progress, idle and no-progress = protocol events or worktree changes (R43). Usage → `attempt_usage` (R43a). Limits → R40.
- Gone: idle prompts, report hooks, PTY scraping, the quiet heuristic (DROP13).

**Permission profile `autonomous` : no wider than today's launch.** Today every executor runs with its harness's bypass and no permission host, so anything the harness would still prompt for is denied.
- **Claude** (today `--dangerously-skip-permissions`, `src/exec/launch.ts:91,176`): `--permission-mode bypassPermissions` plus `--permission-prompt-tool stdio`. The responder denies every `can_use_tool` (explicit `ask` rules, critical-path `rm`, `requiresUserInteraction` MCP tools, connector transfers, out-of-directory access), except `AskUserQuestion`, which becomes a Question for the human, as the default interactive launch shows it today.
- **Codex** (today `--dangerously-bypass-approvals-and-sandbox`, `launch.ts:159-161`): `approvalPolicy:"never"`, `sandbox:"danger-full-access"`. The driver asserts that `thread/start`'s response reports `never` and full access (the live server may override launch settings, `codex-turn.ts:208-221`) and refuses the attempt otherwise; the Codex driver work records whether the response says `danger-full-access` or `sandboxPolicy.type` `dangerFullAccess`. Any approval request that still arrives is declined and journaled as an anomaly with a warning event.
- **ACP** (today opencode `--auto` with `default_agent: build`, `launch.ts:31-33,137,149`; grok `--always-approve`, `launch.ts:104`, which approve every tool prompt): `allow_once` for tool kinds `read`, `edit`, `delete`, `move`, `search`, `execute`, `think`, `fetch` and `other`; `reject_once` for `switch_mode`, a missing or unknown kind, or a request without an `allow_once` option.
- **Never persisted:** no `acceptForSession`, `allow_always` or execpolicy amendment.
- **Fail closed:** unknown request types are declined or get a JSON-RPC error. Pacer adds no MCP servers (`mcpServers:[]`; executors never had pacer-injected servers, `launch.ts:31-33`; the user's own harness configuration still loads) and installs no hooks.
- **SEC rules touched:** SEC-2 (keys only in the agent env), SEC-5 (argv, no shell), SEC-7 (journal, socket, runtime dir, run dir). The scoped SEC-1 exception of ADR 2026-10-28 (`.claude.json` folder-trust and MCP pre-approval) is proposed withdrawn for delegated attempts (A6).

**Harnesses without one of the three protocols.** `agy` (no structured interface found, `config/agent-id.ts:3`) is excluded by default with the R38 message; §8 Q1 offers a one-shot exec driver instead. Cursor is ACP-listed but its argv is unverified; until the ACP driver work verifies it, the runner is excluded with "cursor ACP not verified in this build".

### 3.7 Consequences for S5 (not designed here)
- Human attach becomes a protocol client view: the attempt's journal and events streamed to the viewer, with send-turn (Codex `turn/steer`), answer and interrupt. It replaces the terminal viewer for delegated tasks.
- Takeover becomes stop plus "resume this harness session yourself" (`claude --resume`, `codex resume`, `opencode --session`) in the worktree. Hand-back is `resume_turn`.
- PTY remains only for terminals the user opens (`terminal.*`, `/v3/terminals`, `crates/session-host`). It is not needed on the task path. Delete when S5 lands: `src/session/{screen,recording,reports,agent-reporting}.ts`, `takeover.ts`'s relaunch path and the hook scripts.
- `session.agent.*` (PTY agent sessions, `src/session/agents*.ts`), messaging turns, S6 planner sessions and the assistant's ask-mode use the same `AgentDriver`s. One implementation, not two.



## 4. Core-off mechanics
- **Switch.** `PACER_CORE=off|on`, read once by `serve`, `api --stdio` and the CLI, and logged; on `rust/build` the default is on until S1 exits, then off. The `core` cargo feature (default on) compiles in `core-bridge`, `CoreChild` and `proxy`; S8 deletes it. CI builds S1 with an explicit feature list without `core` and runs the suite twice: on a release-feature build (every scenario without seams) and with `test-seams` (fault and clock scenarios).
- **Behaviour in core-off.** No `pacer-core` child; `PACER_FORWARD_OPS` is ignored with a warning. Every forward, predicate or bridge site returns `unavailable` "<op> is not available in this build yet" with `data.slice` (a new `slice` field in `op_catalog.json`); `/v2` is gone (S0). `snapshot.get` fills S1 sections natively and lists the rest in an additive `degraded` field (API-1). A non-native CLI verb exits 69.
- **Tripwire.** `PACER_CORE_ARGV` points to a script that writes `core-spawned` and exits 99. Every scenario asserts the marker is absent.

## 5. Acceptance

**Harness** (S0):
- Temp `HOME` and `PACER_HOME`; a git repo with a bare origin; `PACER_CORE=off`; driven through `api --stdio`, `/v3` HTTP and the CLI; assertions also read `$PACER_HOME`.
- Protocol-speaking fake agents on `PATH`, one per driver: `claude` (stream-json control), `codex` (`app-server`), `opencode` and `grok` (ACP). Each is built by its driver sub-slice against recorded transcripts.
- Recipes:
  - `ok`: writes `out.txt` and ends the turn completed;
  - `slow N`;
  - `limit`: Claude `api_retry rate_limit` then an error result "usage limit … resets in 2h"; Codex `turn/completed failed`;
  - `broken`: exit 127 before the handshake;
  - `ask`: a question request;
  - `perm(tool)`: a permission request;
  - `usage`: usage events;
  - `drift`: an unknown request type.

### 5.1 Scenarios

**Config (C)**
- **C1** `config.get`: every key as `{value,source}`, plus `machine`.
- **C2** `config.set execution.local_load_limit 1.5`: result fields correct; file and `config` event written.
- **C3** `execution:{exec_backend:x}`: a status warning; a queued task stays put for 3 ticks; `set` gives `invalid_input`.
- **C4** File changes mid-set: `conflict`, and the file keeps the external content.
- **C5** `strategy.save foo`, then `use foo`, then `use default`: `active` written, then deleted.
- **C6** `project.strategy.set` with a stale rev: `conflict{expected,actual}`, file unchanged, 0600.
- **C7** Invalid `project-strategies.json`, then delegate with a repo: `invalid_input`, no task.
- **C8** A `providers:` strategy: `invalid_input` with the migrate hint (R7a).

**Status (S)**
- **S1** Codex rollout fixture at 50 % weekly: R8 verdict; `installed` true via the login PATH stub.
- **S2** Future `exhausted.json` mark: account EXHAUSTED, runner excluded "exhausted".
- **S3** 10 days of activity logs: `calendarPace` false and `activity.json` written; a read-only `status` writes nothing.
- **S4** Policy allows only codex: `status` in the repo lists claude-code excluded "project policy (<key>)".
- **S5** `delegation.pause 1h`: `paused.until` and the status line.
- **S6** Pause expiry (clock seam): `pause{removed:true}` event; the file is gone.
- **S7** Corrupt `pause.json`: delegate gives queued `paused` and a warning.
- **S8** `mode.hold` plus 20 concurrent `snapshot.get`: all JSON, no 500.

**Routing (R)**
- **R1** `routing:[{default:[codex]}]` with two runners: codex first.
- **R2** Goal "fix the flaky test", no kind: `route` and the drain use the same kind; `kindSource` stored.
- **R3** Runner in `blocked.json`: excluded "Blocked by you".
- **R4** `local_max_tasks:1` with one running: the second is queued `no_slot`, `limit:"machine"`, `capacity{1,1}`.
- **R5** Pressure seam critical: queued `machine_memory_pressure`; starts when cleared.
- **R6** Runner tools `[browser]`, task needs `desktop`: failed "no executor available".
- **R7** Host runner: excluded "remote hosts not available".
- **R8** Complex work, only small-tier executors: planner first with `tierFallback`.
- **R9** `dispatch.preview`: uncertainty sentence, no `work_reservations` row.
- **R10** After E1, a new unpinned delegate: avoids the exhausted account.
- **R11** An `agy` runner, an orca-backed runner and an unverified cursor runner: each excluded with its message.

**Delegate (D)**
- **D1** `ok` with acceptance `test -f out.txt`, `delegate --wait --json`, once per driver: exit 0, `done`, acceptance passed; worktree, branch `pacer/<id>`, `runs/<id>/1/{launch.json,protocol.jsonl,report.md}` exist.
- **D2** The same `request_id` within 600 s: same id. **D3** Same key, different goal: `conflict`.
- **D4** Unknown executor: `invalid_input` listing the configured ones; no task.
- **D5** Same brief while one is running: `conflict` "same brief is already active", no card. With `--force`: accepted.
- **D6** Re-delegate right after `stop`, while the first has `stopPending`: accepted.
- **D7** No difficulty: `warnings[difficulty_missing]`, one stderr line, exit 0.
- **D8** Paused: queued `paused`; runs after resume.
- **D9** Strict policy, repo with no identity: `invalid_input` "Cannot establish repository identity…".
- **D10** Strict policy forbids the requested executor: `not_allowed` "<ex> is forbidden by project policy for <key>".
- **D11** `delegate --wait` exit codes: done 0; failed 1; invalid input 2; service down gives `service_not_running` and exits 1 at once.
- **D12** Executor role: `delegate` from an env with `PACER_ROLE=executor`, and from a cwd inside a task worktree, gives `not_allowed` with the TS text. `review --accept` of its own task: refused. `dispatch.submit` without a grant: refused (FIX21).
- **D13** Closed-mode policy plugin installed: delegate and review give `unavailable`; a queued task holds `waiting_retry`. In open mode: a status warning only.

**Drain (Q)**
- **Q1** Three queued with priorities: launch order is priority, then age; positions match.
- **Q2** `orca/repos.lock` held: the task stays `waiting_retry` and starts after release.
- **Q3** The strategy drops the requested executor: failed "<x> was removed while the task waited".
- **Q4** Paused, plus an expired deadline: no change while paused.
- **Q5** Second `serve` on the same home: it runs no loops; no double launch.

**Exec and drivers (E)**
- **E1** claude `limit`, codex `ok`: done on codex; `executorFallback` recorded; mark `until` about +2 h.
- **E2** `broken` pinned: failed "executor not working: …"; a 30 min mark.
- **E3** `timeout_min 1` with `slow 120`: interrupt sent and journaled, then timeout; `kill -0 -pgid` fails afterwards.
- **E4** Endpoint key: the stub sees `PACER_KEY_K`; the key bytes appear nowhere in `runs/` (including `protocol.jsonl`), `logs/`, the outbox or `environment.json`.
- **E5** Service has `PACER_AUTH_TOKEN`: the stub lacks it, and has `PACER_ROLE=executor` and `PACER_TASK_ID`.
- **E6** Goal contains `$(touch pwned)`: no `pwned` file; the turn text is journaled verbatim.
- **E7** A failed turn with changes: `partial`.
- **E8** Dirty repo with `worktree: current`: refused "current worktree has uncommitted changes".
- **E9** `usage` stub per driver: an `attempt_usage` row with the driver's extractor id and coverage (measured, measured, partial); `dispatch.analytics` reflects it.
- **E10** Every runner hits `limit`: final `limit` with "every executor tried hit a limit (…)"; at most 3 attempts.
- **E11** Fallback finds no free slot: `requeue` to queued `no_slot`, launched later on a free slot.
- **E12** A brief over 8 MiB: `too_large`, no task.
- **E13** No wider than today : Claude `can_use_tool` for a critical-path `rm` → deny, and `AskUserQuestion` → a Question; Codex `item/permissions/requestApproval` under `never` → `decline`, anomaly journaled and warned; ACP `edit` → `allow_once`, `switch_mode` or an unknown kind → `reject_once`. Never `acceptForSession`/`allow_always`. A Codex `thread/start` response without `never`/full access → attempt refused.
- **E14** `drift`: the unknown request is declined or answered with a JSON-RPC error, the turn continues, and a warning event is recorded.
- **E15** Claude stub without the `interrupt_receipt_v1` capability (or outside the tested version range): the runner check marks it "uncertain" with the version, and the attempt still runs. A Codex stub that refuses `experimentalApi`: questions fall back to the final-text heuristic and the runner check says so.
- **E16** Claude stub emits `result`, then after stdin closes a background turn and a second `result`, then exits: the outcome and `report.md` come from the second. A stub that never exits: cut off at the grace with "background work cut off" .
- **E17** ACP stop while a `session/request_permission` is pending: `session/cancel` sent, the pending request answered `cancelled`, `stopReason` `cancelled`, task `stopped`.

**Supervision and crashes (V, X)**
- **V1** `slow 20`, then SIGKILL `serve` and restart: same agent pid; journal re-folded; `done`; result recorded once.
- **V2** SIGKILL the wrapper: `lost` within 2 polls, exit 137, and the agent group gone.
- **V3** `task.stop`: interrupt, `stopPending`, then `stopped` within grace; group gone; "Executor exited after stop was requested".
- **V4** #898 fixture: the agent is killed; no "cleanup was not confirmed".
- **V5** Run dir from a TS `run.sh` wrapper, TS runner dead: re-attached and finished from `exit`.
- **V6** `no_progress_min 2` with a stub that emits no events: attention item and `phase:"stalled"`. A stub waiting on a question is not stalled.
- **V7** Running task: `task.get` shows `current_attempt` with `harness_session`.
- **V8** Stop between reserve and spawn (seam): no agent left running; `stopped`.
- **V9** `ask` stub, then SIGKILL `serve` and restart: the question is still open, `needs_input` is shown, `answer` is delivered once, and the turn completes `done` in the same agent process.
- **X1** Seam kills `serve` after reserve, before spawn: on restart the attempt relaunches; `done`; never "never started".
- **X2** Seam kills `serve` after spawn, before the pid is recorded: exactly one agent, adopted; `done`.
- **X3** Seam kills `serve` after the wrapper writes `pid`, before `child`: no duplicate agent; `done`. Then a seam SIGKILLs the *wrapper* after spawning `_attempt-exec` and before releasing the gate: `_attempt-exec` exits without running the agent, the attempt relaunches, and exactly one agent ever ran (the stub records each start).
- **X4** Live TS `_run` (fixture process with the TS `runnerPacer`) at first core-off start: not adopted until the runner exits; one finisher.
- **X5** Handed-over `stopped` task from TS with a live `run.sh`: `reattach`, then `done`.
- **X6** Torn journal tail (seam truncates the last line) then a `serve` restart: the fold skips it, `journal_torn` is 1, the task finishes `done`. A journal past the cap: `failed` `protocol_journal_full` with the cap in `task.get`.

**Review and answers (W)**
- **W1** `review --accept` on `done`: `accepted`, `resolved:"reviewed"`; worktree removed; branch kept.
- **W2** `auto_clean:false`, stdio `dismiss`: worktree kept.
- **W3** `--send-back "note"`: `resume_turn` resuming the harness session with "Review feedback: note", else a retry.
- **W4** Stale `expectRev`: `conflict`.
- **W5** `ask` stub, then `answer`, per driver that supports questions: the driver answers the open request; the same agent process continues; `done`. An ACP stub that ends its turn with a question: `needs_input`; `answer` → `resume_turn` → `session/load` or replay.
- **W6** `wait --timeout 1` on `slow 5`: non-terminal record; a later `wait` returns `done`. The same from a separate CLI process while the service writes (`data_version` path).
- **W7** `retry`, then a second `retry`: one active; the second gives `conflict`. A retry that ends `done` marks the chain `dismissed`.
- **W8** `task.log` and `/v3/tasks/:id/log?follow=1`: rendered protocol chunks, then `event: done`.

**Cleanup and events (K)**
- **K1** Reviewed task with uncommitted changes, sweep: kept, "Kept worktree: uncommitted changes; use --force".
- **K2** Settled 15 days, reviewed, no worktree: archived; `restore` reverses it.
- **K3** SSE `since` older than retention: `reset` first, then v3 seq.
- **K4** Failed task: alert `task-<id>` as `notify` on SSE; activity line; `notified.json`.
- **K5** Seam kills `serve` mid-publish: no gap or duplicate seq; journal repaired.

**Managed dispatch (M)**
- **M1** `dispatch.submit`: a root `work_nodes` row; queued; strict stored; in `dispatch.tree`.
- **M2** `dispatch.child` twice with one key: one child. A different fingerprint: `conflict`.
- **M3** Child in another repo, or past `maxDepth`: `not_allowed`.
- **M4** `dispatch.wait` on a child, then the child finishes: settled child returned; `work_events` rows.
- **M5** Strict grant in an executor env: `dispatch.enforcement.denied` recorded; a cookie or task caller is refused.
- **M6** `dispatch.retry` (message turn) on a done managed task: `resume_turn` to queued `waiting_retry` "Restart requested"; the new attempt resumes the recorded harness session; `attempts` grows.

**Forward migration (F)**
- **F1** A home written by the last TS release (`tasks.db`, `tasks/*.json` with one task newer in JSON than in the DB, archived JSON, run dirs): first core-off start imports once and records `state/json-import.json`; a second start changes nothing; Rust never writes JSON afterwards.
- **F2** A TS interactive attempt live at cutover (`_session <dir>` wrapper): not driven and not killed; when it exits, the task settles from its `exit` receipt and the TS report file if present, else `partial` "finished under the previous version".
- **F3** A crash mid-import (seam): the next start completes the import idempotently; no task is lost or duplicated.

**Process (P)**
- **P1** In every scenario the tripwire is absent.
- **P2** `canvas.list`: `unavailable` with `data.slice`; `pacer workflow` exits 69.
- **P3** `snapshot.get`: S1 sections filled; `degraded` lists the others.
- **P4** Drain panics once (seam): health shows `backoff`, then `ok`; `task.get` answers in under 100 ms throughout.
- **P5** 10 concurrent delegates over stdio and HTTP: 10 tasks; no `database is locked`; p95 `task.get` under 50 ms (load recorded).
- **P6** SIGTERM `serve` with tasks running: exits within 6 s; agents still alive.
- **P7** SEC-7 audit after D1, K2 and E9: modes of `launch.json`, `environment.json`, `protocol.jsonl`, `ctl.sock`, `pid`, `exit`, `tasks.db` and its `-wal`/`-shm`, `state/*.json` and `archive/**` are 0600 in 0700 directories. Another uid connecting to `ctl.sock` is refused.
- **P8** A 90-byte `PACER_HOME`: the socket path stays under 100 bytes (runtime dir), D1 passes; a stale socket file left by a killed wrapper is replaced, not retried.

Count: C8, S8, R11, D13, Q5, E17, V9, X6, W8, K5, M6, F3, P8 = **107 scenarios**.

### 5.2 Existing tests
- **Reusable as they are:** `crates/engine/tests/goldens.rs`; `crates/lifecycle/tests/{transitions,admission_state,review_regressions,json_strings}.rs`; `crates/store/tests/{task_store,publication,task_history}.rs`; `crates/status/tests/{login_path,runtime_inputs}.rs`; the earlier service crate's `drain.rs` cases, rehomed; foundation lock tests.
- **Inputs to port:** harness cases from `test/e2e.test.ts`, `drain`, `tasks-drain-positions`, `runner-queue`, `runner-routing`, `supervisor-{orphan,resume,run,supervise}`, `tasks-stop-pending-supervision`, `review-verdicts`, `tasks-retention`, `link-pump*`, `limits`, `slots`, `executor-role`; driver fixtures from the TS ask-mode tests and transcripts of `claude-control-turn`, `codex-turn`, `acp-turn`.
- **Discovery only** (core-on versus core-off): `native-*-parity`, `-snapshot-get-`, `native-status-parity`/goldens, `-config-set-`, `-project-strategy-`, `tasks-rust-{admission,store}-parity`.
- **Dropped:** `test/tasks-handover*`, `link-retired`, `serve-task-supervisor`, and the PTY attempt, report-hook and screen tests (DROP13).

### 5.3 Live validation rows (`docs/testing/live-validation.md`)
All on `PACER_CORE=off`:
- "CLI and API" (lines 294-301).
- "Real delegation" with real Claude Code, Codex and opencode through their drivers: delegate, a permission request, a question answered live, wait, tasks, review (lines 324-339).
- "Web and tray": the task, status and review screens (lines 303-309).
- "Desktop" (lines 341-351).
- `upgrade-headless`, adapted to a `serve` restart onto a new binary mid-turn: agent identity unchanged, journal re-folded, report recorded once (line 527).
- **UNVERIFIED:** TUI (lines 311-322), which is S7; attach and takeover, which are S5.



## 6. Compatibility (forward only)
- **Kept in `tasks.db`:** `tasks`, `task_changes` and its triggers, `task_first_settle`, `pump_*` (`src/tasks/store.ts:265-314`); `work_*`, `enforcement_*`, `attempt_usage`, `work_requests` (`src/dispatch/store.ts:23-40`; `core/work.ts:74`); `task_cost_*_v1`. Preserved untouched: `messages`, `msg_*`, `workflow_*`, `canvas_*`, `agent_sessions`, `attachments*`, `assistant_*`.
- **Kept files:**

  | Area | Files |
  |---|---|
  | Strategy and policy | `strategy.yaml`, `strategies/*.yaml`, `active`, `project-strategies.json`, `blocked.json`, `exhausted.json` |
  | State | `state/{pause,mode-hold,mode-hold-ended,runner-checks,repos,repo-paths,usage/*,exhausted-evidence,auth-failed,activity-cursors,notified,attention,background-worker,json-import}.json`, `state/activity.jsonl` |
  | Activity | `activity.json`, `activity.lock` |
  | Tasks | `tasks/*.json` (read once, then left untouched), `archive/YYYY-MM/<id>/`, `runs/<task>/<n>/` |
  | Worktrees | `worktrees/<tag>/<task>` |
  | Link | `link/{outbox.jsonl,latest.json,pump-publish*,quota-alerts.json}` |
  | Other | `logs/runner.log`, `orca/*.lock`, `secrets/*.key`, `admission.sqlite` (desktop leases) |

- **First core-off start (idempotent, logged):**
  1. The one-time JSON import (§3.3).
  2. `user_version=1`.
  3. Adoption under R45; never adopt a task whose `runnerPid` is a live TypeScript runner (X4). A live TS interactive or headless wrapper is left to finish and settled from its receipts (F2, V5).
- **No rollback.** There is no path back to a TypeScript release. The schema stays additive anyway, and `orca/` lock names are unchanged.

## 7. Risks
| Risk | Mitigation |
|---|---|
| Claude's control protocol is not publicly documented and changes with CLI releases | Feature detection via `system/init` `capabilities`; recorded transcripts per version as fixtures; a tested version range in the runner check (E15); the selftest pattern of `src/assistant/selftest.ts` |
| Protocol facts not yet verified (§3.6) | Each driver records them against installed versions before it merges |
| Two writers in core-on mode during the build | Core-on is for discovery only; never dogfood it |
| Managed dispatch is large and security-relevant | Built and reviewed as its own part, at the strictest review tier |
| Typed records lose fields | `flatten` plus a round-trip test on real records |
| `pacer-server` and `pacer-lifecycle` over their LOC limits | Split them inside S1 |

Three that are most likely to be underestimated:
1. **Attempt crash and restart windows,** now including the journal and reattach (§3.5).
2. **Routing fidelity:** every §2.3 rule needs a multi-runner fixture.
3. **TypeScript consumers of S1 state** (workflow, messaging, attention): `src/tasks` has 29 importers. TypeScript deletion is leaf-only, and the gate counts the rest.


## 8. Open question

**`agy`.** The `agy` agent CLI has none of the three structured protocols. The maintainer has not decided between:
- **(a) Exclude** `agy` runners with a clear message (R38, R11) and list it as unsupported. Cost: none; `agy` users lose delegation to it until it ships ACP. This is the default until decided.
- **(b) A one-shot exec driver** without a terminal (the decision against a PTY forbids only the terminal): today's argv `agy --dangerously-skip-permissions --add-dir <repo> [--model] -p <brief>` (`src/exec/launch.ts:171`), done = process exit, report = final stdout, no questions, no resume, no permissions channel, usage `unknown`. It could also cover Cursor if its ACP argv stays unverified. Cost: about a day and a half of work, off the critical path.

Option (a) removes a supported executor, so it needs the maintainer's decision.

## 9. Governance

This spec is the written intent that amendment A1 requires of every slice. It depends on six proposed changes, proposed together as constitution amendment 0.30.0 and recorded in ADR 0036. None takes effect before the maintainer merges them.

| ID | Change | Used by |
|---|---|---|
| A1 | RUST-7 is replaced: ports are design-led, with explicit FIX and DROP lists. A drop list may not remove a SEC-* or API-5 control without its own amendment. | Every FIX and DROP in section 2 |
| A2 | P13 and ARCH-12: first-party adapters of four kinds may be compiled in behind traits. Policy adapters are never compiled in, and the host never supplies a permissive default for them. | Section 3.4, R28a |
| A3 | RUST-3 exception: the attempt wrapper and the login-shell probe are spawned with `posix_spawn`. | Section 3.5 |
| A4 | SEC-5 exception: the acceptance check authored by the delegating caller runs through `bash -c`. | R42 |
| A5 | The SQLite task-store ADR: the JSON task-file write-through ends at cutover; one-time import. | DROP12, section 3.3 |
| A6 | ADR 2026-10-28 (interactive default launch) is superseded for delegated attempts by structured agent drivers; its conversation and takeover parts stay until S5. | DROP13, section 3.6 |
