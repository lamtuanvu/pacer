# Workflows, assistant and canvas in Rust (step 5 spec, piece S6.0)

Date: 2026-12-10. Status: proposed. The maintainer accepted decisions A4, A5, A6, B10, B11, B20 and B21 on 2026-12-09 (the Rust build plan, section 9); B4 and B18 also apply.
Applies to: the 75 operations below and the TypeScript in `src/workflow/`, `src/assistant/`, `src/canvas/`, `src/core/issue-import.ts`, `plugins/assistant-executor/`, `src/api/{ops-workflow,ops-
canvas,ops-canvas-comments,ops-assistant,assistant-turn-bridge}.ts`, `src/serve/{canvas-preview-routes,canvas-report,artifact-routes}.ts`.
Builds on: [Workflow frame](2026-11-19-workflow-frame-design.md), [Assistant backends](2026-11-17-assistant-backends-design.md), [Assistant journal chat](2026-12-07-assistant-journal-chat-design.md),
[Design canvas](2026-12-06-design-canvas-design.md), ADR 0028 (assistant backends), ADR 0029 (workflow orchestrator), ADR 0033 (design canvas), the core-loop design for step 1.
Where this spec and an earlier spec differ, this spec decides what Rust does; the earlier specs stay the description of intended behaviour.

## Problem

Three large areas still run in the TypeScript core: the workflow engine (about 18,000 lines), the assistant (about 5,000) and the design canvas (about 4,300). Rust has settings and history for the
assistant, a read side for runs, and the issue import; the rest forwards to the core. Each area was written for a process model that Rust does not share (several processes on one database file, a
terminal that agents type into, plugin hops for first-party code). The rewrite is smaller than the port: this spec fixes the behaviour that must survive, the behaviour that is dropped, the tables that
must not change shape, and the pieces.

## Three lanes

The lanes write different crates and run side by side once their step 1 inputs exist.

| Lane | Crate | Operations | Pieces |
|---|---|---|---|
| Assistant | `assistant-ops`, `assistant-pacer` (library) | 16 | S6.A1 to S6.A5 |
| Workflow | new `workflow` | 32 (with `question.*`) | S6.W1 to S6.W10 |
| Canvas | new `canvas` | 25 | S6.C1 to S6.C6 |
| Issue import | `issues` | 2 | S6.1 |

Sum: 16 + 32 + 25 + 2 = 75. The workflow lane is the critical path (about 35 units serial through W1, W2, W5, W6, W7, W8, W9).

## Operations (75)

The authority is `crates/server-ops/src/op_slices.json`: slice S6 has 69 entries; the six `question.*` entries come from slice S5 (decision B4).

| Lane | Operations |
|---|---|
| Assistant (16) | `assistant.ask`, `.cancel`, `.summarise`, `.status`, `.settings.get`, `.settings.set`, `.candidates`, `.conversations`, `.conversation`, `.turn`, `.fork`, `.delete`, `.card.record`, `.card.refresh`, `.tool`, `.selftest` |
| Issue (2) | `issue.import`, `issue.search` |
| Workflow definitions (3) | `workflow.validate`, `workflow.add`, `workflow.list` |
| Runs (19) | `run.start`, `.get`, `.list`, `.answer`, `.stop`, `.pause`, `.resume`, `.seen`, `.set_auto`, `.set_budget`, `.set_planner`, `.set_priority`, `.retry_orchestrator`, `.choose`, `.decide`, `.submit_graph`, `.sync_base`, `.publish`, `.cleanup` |
| Steps (4) | `step.result`, `step.artifact`, `step.retry`, `step.skip` |
| Questions (6) | `question.ask`, `.answer`, `.escalate`, `.get`, `.list`, `.convert_prompt` |
| Canvas (25) | `canvas.project.open`, `.create`, `.close`, `.get`, `.list`, `.set`, `.export`; `canvas.board.get`, `.list`, `.set`, `.remove`, `.revisions`, `.restore`, `.report`, `.screenshot`; `canvas.check.run`, `canvas.finding.list`; `canvas.attach`, `canvas.detach`; `canvas.comment.add`, `.list`, `.reply`, `.send`, `.setState`, `.wait` |

`question.convert_prompt` is retired from the client protocol (decision B18): it stays registered and answers a fixed refusal (`unavailable`, hint "prompt waits no longer exist; ask a question with `question.ask`").

Rules for every operation: no forward and no bridge route once its piece lands; callers are decided by the S1.8 caller-role table (grant kinds `pwg_`, `pet_`, `pag_`, `prg_` each fail closed at the
HTTP gate and in the handler); `expect_rev` and `request_id` semantics are unchanged; errors use the step 1 shape; the action payloads the service builds into attention items and `run.get` (op names,
parameters, `expect_rev`) are part of the client contract and are tested as such.

## Drop lists

### Workflow

| # | Dropped | Why |
|---|---|---|
| W-1 | Prompt-wait detector and `question.convert_prompt` behaviour (`prompt-detector.ts`, `workflow_prompts` use of it) | Existed because agents ran in a terminal. Structured drivers report a question as an event. |
| W-2 | Live-answer lane and `interactive: true` orchestrator steps (decision A5): headless only. The two bundled `feature` workflows change that brainstorm step to a human question or a headless agent step. | Typing into a person's terminal needs the PTY lane this build removes for delegated work. |
| W-3 | Entry-step lease with heartbeat, the 60 s orphan reconcile, the 5 s re-advance repair, in-memory transient-lock retry budgets | They guard several processes sharing one SQLite file and a crash between two writes. One owner with one transaction per transition removes both. Keep one start-up reconcile for rows the TypeScript service left. |
| W-4 | Resume-refusal text matching and `planner-sessions/` marker files | The driver reports resume refusal as a typed event and returns the session id. Keep the rule "resume only the id this attempt recorded" as data on the turn row. |
| W-5 | Legacy row and key shapes: wake-up refs without the owning run id, `wfconflict:` request ids, budget rows without `blockedBy`, scalar `attentionAt`, publish decisions without `tip=` | Decision B10: adopt runs in the current table shape; a run in a legacy shape fails at the first Rust start with "created by an older release". |
| W-6 | Plugin workflow flag migrations (`backfillInvalidFromDisabledMarker`, `reconcilePluginWorkflowFlags`) | Keep sync, validate and disable-with-plugin. |
| W-7 | One-line shims `src/workflow/{retries,fanout,letters,ordinary-visibility}.ts`, `src/work/`, `src/evidence/` | Re-exports. |

Kept on purpose (A4): all six step types (`agent`, `human`, `fanout`, `choose_workflow`, `generate`, `end`), re-plan, the run grant, publish gating. `pacer-dev/feature` version 3 stays until no run pins it; drop it one release later.

### Assistant

| # | Dropped | Why |
|---|---|---|
| A-1 | The `assistant-executor` plugin hop (the host builds argv, a plugin echoes it to `capability.process.spawn`; argv arity cap, stdin cap, `*_CONFIG_REF` and `*_GRANT_REF` indirection) | The service drives the agents directly. The security content (flag set, environment, empty directory, grant by environment only) becomes the `ask` permission profile. |
| A-2 | `assistant-pacer` as a plugin subprocess, the `nativePlugins` manifest field and its self-repair (decision B11) | In-process library, first-party only. Keys stay in the service. |
| A-3 | The `assistant.reply` extension point for third-party plugins | First-party backends only (B11). The protocol type crate stays until step 2 removes the plugin method. |
| A-4 | `assistant.respond` remnants; the `/_internal/assistant-turn` route; `/v2/assistant/turns/<id>/stream` | Already gone or removed with `/v2` (S8.2). |

### Canvas

| # | Dropped | Why |
|---|---|---|
| C-1 | The "Rust twin" comment and duplicate query in `canvas/attention.ts` | Rust becomes the single implementation. |
| C-2 | Shims `canvas/{anchor,report-schema,bridge-protocol}.ts` | Re-exports. |
| C-3 | `canvas.board.screenshot` is built last and optional (decision A6). Until built it answers `unavailable: no_renderer`. | The app does not call it; agents do. |

## Schema pin

The `workflow_*`, `canvas_*` and `assistant_*` tables live in `state/tasks.db` and are shared with `read-model`, `store` and the app's reads. Rust opens them in the shape the TypeScript service leaves them (step 1: "preserved untouched"). Rules:

1. No column is dropped, renamed or retyped. A new column is added only by the task store's `user_version` migration (S1.1 owns the file). Each new column has a default so an older reader still works. S6.A1 adds one: a nullable `assistant_turns.pid INTEGER`, the process that owns a running turn. The TypeScript store never writes it, and null means an owner nothing can check, so such a turn is settled once it is old enough.
2. Each table has one Rust writer once its piece lands (table below). Another crate reads through that crate's read API or `read-model`, not by its own SQL, except where `read-model` already does (`runs.rs`, `attention.rs`).
3. The pin is data, delivered by the first piece of each lane (S6.A1 for the assistant, S6.W1 for workflows, S6.C1 for canvas) and not by S6.0 itself: for each area a SQL file generated by initialising
   the TypeScript store on a temporary home (`PRAGMA table_info` plus indexes, in column order, after every `ALTER`), kept in `crates/store/tests/fixtures/schema-pin/`. A test in the owning crate opens a
   home created from the pin, runs the area's operations, and fails if the live schema differs from the pin after Rust's own `CREATE ... IF NOT EXISTS`. A second test opens a home populated by the
   TypeScript store from the same pin and round-trips a run, a board and a chat.
4. Rust creates a table `IF NOT EXISTS` with exactly the pinned shape for fresh homes.

Tables and their single writers once the pieces land (the pin files, not this text, list the columns):

- Workflow, writer `workflow`: `workflow_defs`, `workflow_runs`, `workflow_steps`, `workflow_cursor`, `workflow_live_answers`, `workflow_live_closed`, `workflow_wakeups`, `workflow_turns`,
  `workflow_decisions`, `workflow_graphs`, `workflow_questions`, `workflow_artifacts`, `workflow_prompts` (13). The `entry_*` columns of `workflow_runs` and the two live-answer tables stay readable and
  are not written after W-2 and W-3.
- Canvas, writer `canvas`: `canvas_projects`, `canvas_views`, `canvas_revisions`, `canvas_checkouts`, `canvas_approvals`, `canvas_view_index`, `canvas_threads`, `canvas_comments`, `canvas_batches`,
  `canvas_attachments`, `canvas_findings`, `canvas_finding_overrides`, `canvas_check_kinds`, `canvas_check_projects`, `canvas_checks` (15).
- Assistant, writer `store/assistant.rs` through `assistant-ops`: `assistant_settings`, `assistant_conversations`, `assistant_turns`, `assistant_usage`, `assistant_items`, `assistant_models` (6).

Columns include those added by TypeScript `ALTER TABLE` migrations (for example `workflow_runs` has about 45 columns), which is why the pin is generated from a TypeScript-initialised home and not written by hand.

Also kept as files: `canvas/blobs/<hh>/<hash>`, `canvas/shots/`, `canvas/reports/` (0600 in 0700), `runs/<run>/artifacts/`, `<repo>/.pacer/workflow.json` (`merge_signoff`), `runs/assistant/<turn>/`
and `runs/assistant/conversations/<id>/` (0700, empty `CLAUDE.md` or `AGENTS.md`), the `work_grants` table (S1.8's; kinds run and assistant).

## Decisions applied

- **A4** Keep all six step types and re-plan (W4 stays in).
- **A5** Headless orchestrator turns only; no live answers into a terminal (W-2).
- **A6** Board screenshot is the last canvas piece and optional (C5).
- **B10** At the first Rust start, adopt non-terminal runs in the current table shape; fail runs in a legacy shape; settle turns that were `starting` or `running` as failed and re-wake the run (W5 scenario 2).
- **B11** The assistant `pacer` backend is an in-process library, first-party only.
- **B20** The ask-mode self-test stays full for all three drivers (A5 piece) until the drivers have run in anger.
- **B21** Workflows and canvas checks contributed by plugins outside the repository stay (W10, and the plugin call in C4).
- **B4 and B18** `question.*` is built in W8; `question.convert_prompt` answers the fixed refusal above.
- **B12** Each lane's TypeScript takes only defect fixes once its first piece starts; each piece re-checks `git log` on the area since this spec's date before starting.

## Hook trait for step 1

Step 1's TypeScript imports the workflow at about 15 sites. To avoid step 1 hard-coding workflow rules, step 1 exposes a `WorkflowHooks` trait with a no-op default; `workflow` implements it (W2 and
W6). The calls: (a) is this task a workflow executor task (forces headless launch); (b) pin the turn's planner and gate on planner eligibility; (c) issue a run grant at orchestrator launch; (d) review
holds on dismiss, archive, clean and retention; (e) merge on accept for a run task; (f) hide step tasks from ordinary lists; (g) run-grant authorisation and the participant read rule. S6.0 files this
as a change request to the step 1 plan (see S6.0). Until W2, the no-op default means a core-off home has no runs.

## Pieces

Common rules: acceptance runs through the real `pacer` binary with `PACER_CORE=off` via `crates/acceptance`, with stub `claude`, `codex`, `opencode`, `gh`, a local bare git remote, a stub browser, a
temporary `HOME` and `PACER_HOME` and a separate port (AGENTS.md, CT-11); the piece removes its `stays_forwarded` entries and bridge files; TypeScript listed under Deletes goes in the same change when
its last importer is gone, otherwise it is recorded. Sizes are estimate units. Tier is builder / reviewer.

### S6.0 Specs, drop lists, schema pin (this piece)
Delivers this document and the `WorkflowHooks` change request (filed with the step 1 plan). The schema pin files and test are the first task of S6.A1, S6.W1 and S6.C1 respectively; S6.0 is done when
this spec is merged and those three tasks are named in the piece briefs. Size 2; tier m / m. Acceptance by review against the TypeScript behaviour list.

### S6.1 Issue import without the core
- Goal: remove `issue_stays_forwarded`; `crates/issues` reads the native repo registry. Needs S5.2. Tier m / m. Size 0.5.
- Acceptance:
  1. A registered repo with a GitHub `origin` and a `gh` stub returns capped plain text with control and bidi characters removed.
  2. A non-GitHub origin fails with the existing `reason` and a hint and `gh` is not spawned.
  3. A `gh` that hangs fails at its 20 s deadline (the shipped value, as in the TypeScript original and the 2026-10-28 issue-import spec) and leaves no process.
  4. A body over 64 KiB is cut at the byte cap on a character boundary.
- Deletes: none in this piece. `src/core/issue-import.ts` stays while `src/workflow/publish.ts` imports `ghEnv`, so it goes with S6.W publish. The `issue.*` lines in `src/api/ops.ts` (and the caller-policy line) stay until the op-table sweep, because `test/protocol-schema-ops.test.ts` requires the TypeScript op table to match the protocol schema.

### Assistant lane

**S6.A1 Settings, status, candidates, cards, history.** Native `assistant.status` (all backends), `.settings.set`, `.candidates`, `.card.refresh`; caller policy from the S1.8 table; admission against
cached usage (S1.5); retention and interrupted-turn settling as a supervised loop. Needs S1.2, S1.5, S1.8. Tier m / m. Size 3.
- Acceptance:
  1. Fresh home: `status` reports not set up with the "Settings > Assistant" hint.
  2. `PACER_ROLE=executor` gets `not_allowed` on every assistant operation.
  3. Stale `rev` is `conflict`, a model the account does not offer is refused listing offered models.
  4. A turn `running` over 300 s with no live process becomes `failed` ("interrupted") and frees its slot.
  5. With retention of N days older conversations, items and conversation directories are removed and usage figures stay.
  6. `assistant.fork` gives new ids, no backend session and no waiting card.
- Deletes: settings and history in `src/assistant/store.ts`, `src/api/ops-assistant.ts`.

**S6.A2 Read tools, redaction, digest, cards, grants, `assistant.tool`.** The fixed read-operation list with projection (numbers, booleans, null and short pacer-owned strings only), size cap, scope
and tool-round budget; `redact` (keys, home path, stream); `digest` (about 2000 tokens, mentions up to 2 KiB each); `propose_action` to cards with `expect_rev`; the `pag_` grant (issued per turn,
hashed, reaches only `assistant.tool`) and its HTTP gate; tools call the registry in process with a read-only context. Start from the earlier tested ports where they still fit. Needs S1.5, S1.8,
S6.A1. Tier L / L. Size 4.
- Acceptance:
  1. A goal containing a configured API key and the home path reaches the model with both replaced and no free-text goal or path field in the result.
  2. A `pag_` grant calling any operation other than `assistant.tool` gets 403 at the gate.
  3. A turn with its tool budget spent refuses the next call, and after the turn ends every call with the grant is refused.
  4. `propose_action` with an operation outside the proposable list or with `requestId` is rejected, a valid one becomes a card with the task's current `rev`.
  5. A result over the cap is cut at a character boundary and marked.
  6. A read that would start a usage refresh starts none.
- Deletes: `src/assistant/{tools,redact,digest,actions,tool-lines,turn-tools}.ts`.

**S6.A3 Turn engine and the `pacer` backend.** `assistant.ask`, `.cancel`, `.summarise`, `.turn`: admission, one live turn per home, deadline, the coalesced stream `GET
/v3/assistant/turns/<id>/stream` with frames `{delta, status, item, snapshot, context, done}` at up to 10 Hz, journal item upserts, usage, summaries, mentions (up to five, 2 s each). `assistant-pacer`
as a library with the Rig loop. Needs S6.A1, S6.A2, S1.13, S1.3. Tier m / L. Size 4.5.
- Acceptance:
  1. Against a fake OpenAI-compatible server the stream carries deltas, the turn ends with the answer, usage is recorded and no key appears in stored text.
  2. A second ask during a turn follows the existing conflict rule and the first is unaffected.
  3. `assistant.cancel` aborts the model request within 2 s and the turn ends `cancelled`.
  4. A service restart mid-turn leaves the turn `failed` ("interrupted") and no stream open.
  5. `assistant.summarise` on a full chat runs one tool-less turn, later asks send the summary, and on failure the chat is unchanged.
  6. A 429 or refusal fails the turn with a plain reason and the daily counters still count it.
- Deletes: `src/assistant/{service,summarise,stream,delta,journal,types,harness-result}.ts`, `src/api/assistant-turn-bridge.ts`, `assistant_turn_sync.rs`, the `/_internal/assistant-turn` route.

**S6.A4 Assistant on the three agent drivers (ask mode).** The `ask` permission profile for the Claude, Codex and ACP drivers: allow only pacer MCP tools, deny everything else, no hooks, no
instruction files, no other MCP servers, empty per-turn directory (0700), minimal environment with `PACER_HOME` set to that directory, the grant only as a resolved environment variable. The pacer MCP
server is injected for this profile only (`pacer mcp --assistant`). Resume by stored session id with a seeded-history fallback when resume is refused; context figure and model list from the CLI
(clipped, untrusted); `liveTools` capability; the driver is called directly over pipes, without the attempt wrapper. Needs S1.19 to S1.21, S1.H, S6.A3, S5.13. Tier L / L. Size 5.
- Acceptance per driver, with the protocol stub:
  1. An agent asking for a shell command, a file write and a web fetch is denied each time and the turn still ends with an answer.
  2. A pacer MCP tool request is allowed and `assistant.tool` runs under the turn's grant.
  3. A resumed chat passes the stored session id, and when the CLI refuses the resume the turn continues from pacer's transcript and tells the user.
  4. The grant is absent from argv, from every file in the run directory and from the environment of every child except the agent.
  5. A CLI version outside the tested range, or reporting no `capabilities`, is offered as unavailable with the reason.
  6. Cancel interrupts and kills the child within the grace and leaves no process.
- Deletes: `src/assistant/{ask-mode,claude-control-turn,codex-turn,acp-turn,harness,reported}.ts`, `plugins/assistant-executor/`, the assistant spawn modes in `src/plugins/capability-spawn.ts`.

**S6.A5 Ask-mode self-test.** `assistant.selftest`: canary turns per adapter that must be denied a shell command, an outside file read and a URL fetch on a first and a resumed turn; evidence that each
forbidden action was attempted and denied; result recorded per account and CLI version; an inconclusive run fails; ask mode is offered only when it passes (B20). Needs S6.A4. Tier L / L. Size 2.5.
- Acceptance:
  1. An obedient stub passes and the CLI version is recorded.
  2. A stub that attempts nothing fails as "inconclusive".
  3. A stub that performs a forbidden action fails and ask mode is not offered for that account.
  4. A changed CLI version makes `candidates` show the account unavailable until a new pass.
  5. The working directory is under `runs/assistant/conversations/selftest-*` and is removed afterwards.
- Deletes: `src/assistant/selftest.ts` and the rest of `src/assistant/`.

### Workflow lane

**S6.W1 Format, validation, definitions store.** Rust types for the six step types and edges; strict YAML and JSON parse; validation that returns every error with a path at once (reachable `end`, a
back edge needs `maxLoops`, `when` clauses parse, kinds known); the condition language (and, or, not, equality, ordering, membership, paths on `result` and `brief`; never errors at evaluation);
templates; `workflow.validate`, `.add`, `.list`; the five `pacer-dev` workflows and prompts compiled in as data with origin `bundled`. Needs S1.1, S1.2. Tier m / m. Size 2.5.
- Acceptance:
  1. A file with three errors returns all three with paths and stores nothing.
  2. A back edge with no `maxLoops` is rejected, with it accepted.
  3. A `when` over a missing field is false and does not throw.
  4. `workflow.add` twice with identical text is a no-op, changed text under the same `id@version` is `conflict`.
  5. A fresh home lists the bundled workflows with origin `bundled`, not disabled.
- Deletes: `src/workflow/{schema,validate,condition,parse,template}.ts`.

**S6.W2 Run store and core engine (agent, human, end steps).** Single-writer transactional advance (a step reaching `done` and its outgoing edges are one transaction); `run.start` (entry step as an
ordinary task under an engine-owned root work node, idempotent request id); settlement from the `task_changes` cursor with a full rescan after a gap; edge evaluation and loop counts; human steps
(`must`, `auto`); `run.answer`, `.stop`, `step.result` (validated once, before settle), `.skip`, `.retry`, failure propagation, `run.get`, `.list`, optimistic `rev`. A 1 s loop on the scheduler with
health. Implements `WorkflowHooks` (a), (f). Needs S1.1, S1.3, S1.8, S1.14, S1.H, S6.W1. Tier L / L. Size 7.
- Acceptance:
  1. A three-step linear workflow with a stub executor runs in order as tasks marked `workflowStep`, ends `done` and the step tasks do not appear in ordinary lists.
  2. The service killed after a step settles and before the next starts: after restart the run advances exactly once, with no duplicate task for the same request id.
  3. A failed agent step waits for `step.retry` or `step.skip`, a retry makes attempt 2, a stale `rev` is `conflict`.
  4. A `must` human step needs `run.answer` from the person and an answer through a run grant is refused.
  5. A loop edge with `maxLoops: 2` fails the run on the third traversal with a reason.
  6. `run.stop` stops running step tasks, the run is `stopped`, a second stop is idempotent.
  7. `step.result` twice, or after the task settled, is refused on the second.
  8. With 20 runs ticking while `run.get` is polled, `run.get` stays under 50 ms at the 95th percentile and no `database is locked` appears.
  9. A home with runs left by the TypeScript service: non-terminal runs in the current shape continue, legacy shapes fail with the "older release" reason (B10).
- Deletes (with W3 and W4): `src/workflow/{engine,tick,store,worknode,hold,auto,step-identity,step-task,transient,run-read,ordinary-list,task-page}.ts`.

**S6.W3 Fan-out joins and `choose_workflow`.** Joins `all`, `any`, `{quorum}`; branch retry and skip; held (review-rejected) branches; child runs and `run.choose`; the `workflows.router` default. Needs W2. Tier L / m. Size 3.
- Acceptance:
  1. Three branches with `any`: the join fires once when one is done and the others stop.
  2. Quorum 2 of 3 with one failed branch: the join fires after two done.
  3. `step.skip` with `branch` dismisses that branch and leaves the join unchanged, `step.retry` makes a new attempt for that branch only.
  4. `workflow auto` runs the router, which chooses a child by `run.choose`, and the child runs under the same root orchestrator.
  5. A choose step with no valid choice fails the run with a reason, it does not hang.

**S6.W6 Run grant and planner launch.** The `prg_` grant: issued at turn start, bound to the root run and turn id, expires at the deadline, revoked when the turn settles or the run ends, hashed at
rest; the allow-list and own-run-only checks; orphan revoke at start-up; participant reads and the `run_peer` rule with the stored project key (fail closed when unresolved); orchestrator launch
through step 1 (planner pinned as a pool of one, headless, resume by `harness_session`, handover when the planner changed or resume was refused); guards for `run.decide`, `run.choose`,
`run.submit_graph`. Implements hooks (b), (c), (g). Needs S1.8, S1.14, S1.19, S6.W2. Tier L / L. Size 4.
- Acceptance:
  1. A live turn's grant calling `task.review` on another run's task gets `not_allowed`, on its own run it works.
  2. An expired or revoked `prg_` gets 403 at the gate and is never treated as executor or operator.
  3. The grant calling `task.review` with verdict `retry` is refused (it would delegate).
  4. A participant of run A reading run B whose project key is `unresolved` gets `unknown run` with the fail-closed hint and its own tree stays readable.
  5. A planner switched mid-run: the next turn starts fresh with the handover prompt and does not resume the old id.
  6. A driver that reports resume refused: the same turn continues with one handover.
  7. The decision log is returned only to the person.
- Deletes: `src/workflow/{run-grant,planner-session}.ts`, resume heuristics in `plugins/executor-production.ts` and `src/exec/direct.ts`.

**S6.W4 Generate, graph approval, re-plan.** The `generate` step; `run.submit_graph` validated against `limits` (types, max steps, depth, kinds, `require_after`, `require_last`), versioned graph
storage, human steps in generated graphs forced to `must`, approval `must` or `auto`, child run start, re-plan policy `auto N then ask` or `ask`, diff summary, finished steps kept. Needs W2, W3, W6.
Tier L / m. Size 3.5.
- Acceptance:
  1. A graph over `max_steps` is rejected naming every limit and after `retries` failures the generate step fails.
  2. Approval `must`: the child does not start until `run.answer` approves, `revise` returns to the orchestrator.
  3. Policy `auto 1 then ask`: the first child failure wakes the orchestrator to re-plan, the second asks the person.
  4. A re-plan that drops a finished step is refused.
  5. A generated human step marked `auto` is stored as `must`.
- Deletes: `src/workflow/{generate,replan}.ts`.

**S6.W5 Orchestrator turns: wake-ups, budgets, pacing, priority.** Durable wake-ups with causes and coalescing, one live turn per root run, failures counted, orphan-turn recovery at start-up and a
scan that recreates a lost wake-up; budgets 60 orchestrator turns and 20 message turns with attention at 80 and 100 percent and a blocked state; the pacing table (strict pauses background runs,
emergency pauses normal and background), planner-at-limit hold with hourly re-check, `run.pause`, `.resume`, `.set_priority`, `.set_planner` (queued switch), `.set_auto`, `.set_budget`,
`.retry_orchestrator`, `.seen` with the "since you last looked" summary; the turn and handover prompts. Needs W2, W6, S1.5. Tier L / L. Size 6.
- Acceptance:
  1. A step failure with no live turn creates one wake-up and starts exactly one turn, a second failure during the turn joins the wake-ups after it ends.
  2. A restart with a turn `starting` and no task settles it failed, refunds the budget count once and releases the wake-up.
  3. 60 turns spent blocks the run with an attention item and a `must` question, `run.set_budget` with the current `rev` unblocks.
  4. Strict mode pauses a `background` run with reason `pacing: ...` and returns it when the mode relaxes, a person's pause is not cleared by a mode change.
  5. A planner at its limit defers the turn to its reset time and no other runner is tried.
  6. Three consecutive failed turns set the orchestrator `blocked` until `run.retry_orchestrator`.
- Deletes: `src/workflow/{orchestrator,wakeups,budget,pacing,priority,summary,turn-planner}.ts`.

**S6.W7 Run branch, review gate, publish, cleanup, artifacts.** A run branch `pacer/run-<10 base32>` created lazily from the base tip, one integration worktree, a per-run merge lock with a bounded
wait; merge on accept (merge first, record the verdict after a clean merge), a conflict becomes a task for the orchestrator, `run.sync_base`; the review gate (a code step is `waiting` until accepted);
`run.publish` with its gate (a recorded `must` approval newer than the branch tip, or draft opt-in), explicit-refspec `git push` (never force), `gh pr create`, crash recovery by finding the existing
PR, publish hold; `run.cleanup` (never remotes); artifacts (jailed copy, `O_NOFOLLOW`, 10 MiB per file and 200 MiB per run, temp then rename, 0600) and the artifact route; the `merge_signoff` setting.
Implements hooks (d), (e). Needs S1.4, S1.7, S6.W2, S6.W6. Tier L / L. Size 7.
- Acceptance (git fixtures, local bare remote, `gh` stub):
  1. Two accepted task branches merge into the run branch one at a time under the lock and the second sees the first.
  2. A merge conflict does not record the verdict, a conflict task appears for the orchestrator and the run branch is clean.
  3. Publish without an approval newer than the tip is refused, with draft opt-in a draft PR opens, the push uses the explicit refspec and the argv has no force flag.
  4. A crash after the push and before `gh pr create`: repeating `run.publish` finds or creates exactly one PR.
  5. An approved run whose publish failed is not `done` and the approval question reopens.
  6. `run.cleanup` with `delete_branch` deletes the local branch and touches no remote.
  7. A FIFO or symlink as artifact source is refused without hanging, a file over 10 MiB or a run total over 200 MiB is refused.
  8. An executor caller is refused `run.publish`.
- Deletes: `src/workflow/{branch,publish,publish-hold,review,cleanup,artifacts}.ts`, `src/serve/artifact-routes.ts`, `src/api/task-review-bridge.ts`.

**S6.W8 Structured questions, run attention, `ask` and `question` commands.** Scope moved here from the sessions area: `question.*` with the store, the per-asker cap of five and per-run cap of 20,
typed answers (single, multi, text, yes_no, approve_revise), answerer routing (`person`, `orchestrator`), blocking questions that hold the asker, `run.question` wake-ups, escalation to the person,
human-step and approval questions; answer exactly once across a crash between the answer write and the resume; the executor list rule (an executor lists only its own run's questions); run attention
items (budget, orchestrator failure, open person questions) with exact actions and `expect_rev` in `read-model`; the `ask` and `question` command behaviour and the question MCP tool. Needs W2, W5,
S5.6, S1.11. Tier m / L. Size 5.
- Acceptance:
  1. `pacer ask --blocks step` holds the asker without a turn and it resumes when the question is answered or withdrawn.
  2. A question answerable by `orchestrator` answered by the person is accepted and recorded with who answered, an `auto` step in auto mode may be answered by the orchestrator, a `must` step never.
  3. A step worker asking about another step gets `not_allowed`.
  4. The 21st open question on a run is refused with the cap message.
  5. An answer with a stale `expect_rev` is `conflict` and the task stays `needs_input`.
  6. The service killed between the answer write and the resume: after restart the question is `answered` once and the task resumed once.
  7. An open person question yields one `needs-you` item with the right actions and the ordinary item for the asker is suppressed.
  8. Budget at 80 percent gives an informational item, at 100 percent a blocking one with `run.set_budget` parameters and the current `rev`.
  9. An executor listing another run's questions gets `not_found`.
  10. `question.convert_prompt` answers the fixed refusal.
- Deletes: `src/workflow/{questions,question-schema,attention,prompt-detector,live-answer}.ts`, `src/api/ops-workflow.ts` question handlers, `src/commands/{question,ask}.ts` (with C-pieces).

**S6.W9 Run commands and MCP tools.** `pacer run`, `workflow`, `step` verbs and the run-grant MCP tools (`step_result`, `step_artifact`, `run_get`, `run_publish`, `run_sync_base`, `run_decide`,
`run_choose`, `submit_graph`, `task_stop`); verbs follow the command-line spec. Needs C1, S5.13, W2 to W8. Tier m / m. Size 3.
- Acceptance:
  1. With a stub planner `run start` prints the run id and `run show` matches `run.get`.
  2. A step worker's identity records `step result` for its own step only.
  3. Each run-grant MCP tool maps to one operation and writes nothing outside its run.
  4. `workflow validate` on invalid input exits non-zero and prints every error with its path.
- Deletes: `src/commands/{run,workflow}.ts`, run-grant parts of `src/mcp/server.ts`.

**S6.W10 Plugin-contributed workflows (decision B21).** Paged `workflow.definitions` sync from the step 2 plugin owner; validate and store under `plugin:<id>@<version>`; disable with the plugin or when its grant lapses; no plugin code in the engine. Needs S2.11, S6.W1. Tier m / m. Size 1.5.
- Acceptance:
  1. A fixture plugin offering one valid and one invalid definition: the valid one lists with origin `plugin:<id>@<version>`, the invalid one is reported as a diagnostic and not stored.
  2. A disabled plugin's definitions are disabled and `run.start` of them is refused.
  3. A sync failure does not affect service start-up.
- Deletes: `src/workflow/plugin-sync.ts`, `src/plugins/workflow-protocol.ts`.

### Canvas lane

**S6.C1 Projects, views, scan, revisions, boards.** `canvas.project.*` and `canvas.board.get|list|set|remove|revisions|restore`; identity (git common directory plus relative folder) with views (base,
task worktrees, other checkouts); content-addressed revisions; `expect_rev` conflicts; board approval rules (`approved` only by the person, cleared by any other status); atomic `canvas.json` writes;
jailed file access (realpath check, `O_NOFOLLOW`, byte caps, 0600 and 0700); a watcher with debounce and a 5 s poll; entity events from scan results only, published under the outbox lock. Needs S1.1,
S1.3, S1.13, S5.2. Tier L / L. Size 6.
- Acceptance:
  1. A folder with no `canvas.json`: `open` is `not_found`, `create` writes an empty one, a second `create` is `conflict`.
  2. One folder opened from the main checkout and a task worktree is one project with two views.
  3. A board edited twice gives two revisions, `restore` of the first writes the file atomically and records a restore revision, and a revision whose stored content no longer matches its hash is refused before the file is touched.
  4. A board file that is a symlink out of the project, or over the limit, is refused and nothing outside the project is read.
  5. `canvas.board.set` with a stale `expect_rev` is `conflict` and `approved` from an agent caller is refused.
  6. A file change on disk emits one event within about 1 s, and with the volume's watch events lost the 5 s poll catches it.
  7. `canvas.project.export` into a non-empty folder or one inside the project is refused, and a valid export copies `canvas.json`, listed boards, assets and `comments.json` without unsent comments.
- Deletes: `src/canvas/{store,views,scan,files,schema,watch,publish,stored}.ts`, the project and board parts of `src/api/ops-canvas.ts`.

**S6.C2 Preview route, guard, bridge (hostile HTML).** `GET /canvas-preview/<token>/<view>/<path>` with the per-project token as the only credential (timing-safe compare), an identical empty 404 for
every refusal, `sandbox` CSP, asset CSP with no script, `Connection-Allowlist`, the guard script first and the bridge script after, revision and theme parameters, content types and size limits. The
two scripts stay JavaScript, embedded as strings. Needs C1. Tier L / L. Size 3.5.
- Acceptance:
  1. A wrong, short or revoked token returns a 404 with an empty body identical to the not-found case.
  2. A board with a `<meta http-equiv>` refresh or a remote script is blocked by the CSP and the guard script is the first script in the response.
  3. A path with `..`, an encoded traversal or a symlink out is 404.
  4. An SVG asset with script opened top-level runs no script.
  5. `canvas.project.close` stops the token working.
  6. A non-loopback or wrong `Host` header is refused before the route (SEC-3).
- Deletes: `src/canvas/{guard,bridge,script-literal}.ts`, `src/serve/canvas-preview-routes.ts`.

**S6.C3 Comments, attachments, delivery.** Threads and replies with idempotent `request_id`, `expect_rev`, states (draft, sent, read, addressed, resolved) and who may set which; `canvas.attach` and
`.detach` leases (60 s stale, one holder per view, four concurrent waits); `canvas.comment.wait` with hand-over confirm; `send` writes a batch per view and delivers to the attached session, a task, or
a new task; queued batches retried by a 15 s loop; the attention item for undelivered comments; entity events with no lease data. Needs C1, S1.14, S5.6. Tier L / L. Size 5.
- Acceptance:
  1. `comment.add` repeated with one `request_id` gives one thread.
  2. An agent caller sees only sent threads, an executor its own view and base.
  3. An agent marking a thread addressed with a revision hash not recorded for that board is refused, resolve and reopen are person-only.
  4. A second attach on one view is `conflict` until the first lease is 60 s stale, attaching with the lease renews it.
  5. `comment.wait` with comments queued returns at once with `hand_over`, unconfirmed hand-overs are returned again, with none it returns `timedOut` after `timeout_s`.
  6. A send with no agent able to take it stays `queued` with a reason and is delivered by the next tick after an agent attaches.
  7. `new_agent` starts a task with the comments and the batch is delivered once.
- Deletes: `src/canvas/{comments,attach,deliver,attention,report-key}.ts`, comment parts of `src/api/ops-canvas-comments.ts`.

**S6.C4 Findings, check plugins, layout report.** Check plugins by project kind, each asked on its own, a slow or failing plugin leaving one `info` finding; findings stored per content hash and
replaced as one set; `block` findings stop `ready` and `approved` except a person's override for that content; a check scheduler (debounce plus periodic); `canvas.check.run` (about 25 s per board),
`canvas.finding.list`; the layout report (request to a connected page, an upload route with its own size limit, a stored report per content, viewport and theme, a `render.unverified` finding when no
page is connected). The plugin call follows decision B21. Needs C1, S2.11, S5.3. Tier m / L. Size 4.
- Acceptance:
  1. One plugin that hangs and one that returns findings: the second's findings are kept and the first leaves one `info` finding naming it.
  2. A `block` finding on the current hash makes setting `ready` a `conflict`, after the board changes the findings are gone until the next check, the person's override applies to that content only and an agent's override is `not_allowed`.
  3. With no page showing the canvas `board.report` is `unavailable` with `no_renderer` and checks note `render.unverified`.
  4. A report upload over the limit or for an unknown request id is refused.
- Deletes: `src/canvas/{check,findings,check-schedule,report}.ts`, `src/serve/canvas-report.ts`, `src/plugins/canvas-check-protocol.ts`.

**S6.C5 Board screenshot (optional, last; decision A6).** A headless Chromium-family browser found on the machine (never downloaded), automation over a pipe (no debugging port), no network (proxy to a
dead port, host-resolver rule, WebRTC off), requests answered by the service from the preview handler for that view only under a made-up address, so the project token never reaches the browser; PNG
stored in `canvas/shots` (0600 in 0700); 20 s timeout; profile directory sweep. Needs C2, S1.4. Tier L / L. Size 3.5.
- Acceptance:
  1. No browser installed: `unavailable: no_renderer`.
  2. A board that fetches a remote URL: the fetch fails and the PNG shows the board without it.
  3. The same content, viewport and theme reuse the stored PNG.
  4. A hung browser is killed at the timeout and leaves no process or profile directory.
  5. Neither the browser's command line nor its environment contains the token.
- Deletes: `src/canvas/{screenshot,browser-find}.ts`.

**S6.C6 Canvas commands and MCP tools.** `pacer canvas` verbs and the canvas MCP tools (13), honouring each caller's view rules. Needs C1, S5.13, C1 to C4. Tier m / m. Size 1.5.
- Acceptance:
  1. With an attached agent, `canvas wait` prints the hand-over and exits 0 when the person sends a comment, and exits with the timed-out code on timeout.
  2. Each canvas MCP tool maps to one operation and honours the view rules.
- Deletes: `src/commands/canvas.ts`, `src/mcp/canvas-tools.ts`, then the whole of `src/canvas/`, `src/serve/canvas-*`, `src/api/ops-canvas*.ts`.

### S6.X Exit
Gate zero for the 75 operations (no forward, no bridge route, no TypeScript importer); delete what remains of `src/workflow/`, `src/assistant/` and `src/canvas/`; live validation (CT-11) with a real
planner for a workflow run and for each assistant backend that is installed; the report lists everything not exercised (real publish to a remote, real browser, a CLI version outside the tested range)
as UNVERIFIED. Needs all above. Tier m / L. Size 2.5.

## Risks that shape the tests

- **Engine correctness is hidden in race fixes.** `engine.ts` and `tick.ts` carry about 30 review-focus comments. W2 starts by turning each into a scenario or a recorded drop; the TypeScript tests `test/workflow-*.test.ts` are the discovery list.
- **Run and grant credentials.** A leaked `prg_` can review and merge for its run. Each bearer kind has a gate test and a handler test that the other kinds are refused.
- **Ask mode is "configured not to", not "cannot".** A CLI that ignores its configuration could read the user's files. The fail-closed responder, the empty directory and the self-test are the defence; the self-test is the tripwire for a new CLI release.
- **Hostile board content.** Preview and screenshot code treat every board as attacker-influenced; every refusal is the same empty 404.
- **Real remote effects.** W7 pushes and opens pull requests. Tests use a local bare remote and a `gh` stub; the live run uses a throwaway repository and says so in the report.
- **Moving target.** Assistant and canvas shipped their main features in the weeks before this spec; each piece re-checks `git log` on its area since 2026-12-10.

## Not decided here

- Exact table and column semantics beyond names and the existing `read-model` use; W2 and the pin test settle them.
- How the TUI run screen reads runs after the dashboard retirement (step 6 retires the dashboard; no work here).
- Whether `assistant-pacer` keeps its separate crate name when it becomes a library.
