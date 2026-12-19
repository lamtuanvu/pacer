# Sessions, terminals, messaging, remote hosts and MCP in Rust (step 4 spec, piece S5.S)

Date: 2026-12-10. Status: proposed. The maintainer accepted decisions A3, B8 and B9 on 2026-12-09 (the Rust build plan, section 9).
Applies to: the 68 operations below, and the TypeScript in `src/session/`, `src/terminal/`, `src/messaging/`, `src/remote/`, `src/discovery/`, `src/clients/`, `src/identity/`, `src/attachments/`, `src/attention/`, `src/notify/`, `src/mcp/` and the CLI verbs that front them.
Builds on: ADR 0021 (single installation owner), ADR 0023 (session protocol), ADR 0032 (screen model), the core-loop design for step 1 (agent drivers, `resume_turn`, the process layer).

## Problem

These operations still run in the TypeScript core, behind the private bridge. Rust answers some of them (21 natively, 20 selectively); 27 are bridged and the rest are forwarded. The end state is Rust only, so each operation needs one Rust owner with no forward, no bridge route and no `PACER_CORE` branch. Much of the area was built for a design that no longer holds: delegated attempts typed into a terminal, report hooks, a remote terminal host, a second viewer protocol. This spec fixes what is kept, what is dropped, and how the work is cut into pieces that can each be reviewed and validated alone.

## Scope

In scope: machine identity, repos and repo messaging policy, client registry and client control, LAN discovery, terminals, interactive conversation sessions and attachments, takeover and attach, messaging and the broker, remote host management, the planner terminal, the MCP server, attention and notification decisions.

Out of scope: `question.*` (six operations, built in S6.W8; decision B4), remote attempts over SSH (decision A3), the link outbox and event stream (S1), plugin pairing and notifier adapters (S2), the desktop update path (S4), CLI verbs (step 6; this area only supplies the operations).

## Principles

1. **One owner.** Each operation has one Rust handler. No `stays_forwarded` predicate, no `core-bridge` file, no TypeScript fallback survives its piece.
2. **PTY only where a person is at the keyboard.** Terminals the user opens, conversation sessions, planner terminals and takeover sessions run in a PTY under the session host (decision B8). Everything delegated (message turns, answers, retries, steering) goes through the step 1 agent drivers and never types into a terminal.
3. **The session host outlives the service.** A terminal or conversation PTY is owned by `pacer _session`, not by the service process. A service restart must not kill it.
4. **Same binary on both ends.** No negotiation with old hosts or viewers. Old recordings stay readable.
5. **Untrusted input stays untrusted.** Discovered machine data, terminal output, file paths from clients and message bodies are sanitised or capped at the edge (SEC-5, SEC-7, SEC-11, SEC-16).
6. **Tests touch nothing real.** Stubs for agent CLIs, `ssh` and `security` on `PATH`; a temporary `HOME` and `PACER_HOME`; a separate port; no real Keychain, `~/.ssh`, agent configuration, LAN broadcast or remote host (AGENTS.md, CT-11).

## Operations (68)

The authority is `crates/server-ops/src/op_slices.json`: slice S5 has 74 entries; the six `question.*` entries move to S6.W8, leaving 68.

| Group | Operations | Piece |
|---|---|---|
| machine | `machine.get`, `machine.set`, `machine.rotate` | S5.1 |
| repos | `repo.list`, `repo.add`, `repo.remove`, `files.search` | S5.2 |
| repo messaging policy | `project.messaging.get`, `.set`, `.remove` | S5.2 |
| clients | `client.register`, `client.heartbeat`, `client.list` | S5.3 |
| client control | `client.control.enroll`, `.targets`, `.request`, `.result`, `.claim`, `.complete` | S5.3 |
| discovery | `discovery.set`, `.respond`, `.list`, `.network.get`, `.network.set` | S5.4 |
| terminals | `terminal.list`, `.create`, `.rename`, `.close` | S5.5 |
| messaging | `msg.send`, `.inbox`, `.log`, `.read`, `.confirm`, `.close`, `.wait`, `.policy`, `tree.status` | S5.6 |
| conversations | `session.create`, `.resume`, `.end`, `.prepare`, `.context`, `.file.read`, `.draft.create`, `.attachment.prepare` | S5.8 |
| agent sessions | `session.agent.create`, `.end`, `.retry`, `.resume`, `.list`, `.get` | S5.8 (drivers, not PTY) |
| takeover and attach | `task.attach`, `task.session`, `task.takeover`, `task.hand_back` | S5.9 |
| remote hosts | `host.suggest`, `.list`, `.get`, `.set`, `.add`, `.remove`, `.repo.map`, `.account.add`, `.check`, `.clean`, `.repo.setup`, `.terminal` | S5.10 |
| planner terminal | `strategy.build` | S5.11 |

By piece: 3 + 7 + 9 + 5 + 4 + 9 + 14 + 4 + 12 + 1 = 68 (S5.1, S5.2, S5.3, S5.4, S5.5, S5.6, S5.8, S5.9, S5.10, S5.11). Pieces with no operation of their own: S5.7 (broker loop), S5.13 and S5.14 (MCP server), S5.15 (attention and notifications), S5.16 (exit).

Rules for every operation:
- Callers: the existing caller-role table (S1.8) decides who may call it. A work grant, enforcement token or assistant grant that may not call an operation gets `not_allowed`, never a forward.
- Errors use the step 1 error shape. Text parity with Zod messages is not kept; the error `code` and the optimistic `rev` / `conflict` rules are.
- Optimistic `expect_rev` checks, idempotent `request_id` rules and consent literals (`consent: true`) stay exactly as the protocol documents them.

## Drop list

Each row is removed in the piece named, together with its tests. "Why" is the design reason, not size.

| # | Dropped | Why | Piece |
|---|---|---|---|
| 1 | Remote attempts (an agent run on an SSH host), the remote PTY session mode, the uploaded remote binary, remote recording and session-file mirroring, remote viewers, `socket-path` remote parts. Decision A3. | They conflict with structured drivers and write an executable on another machine. Host management stays. If remote hosts prove to be in real use, an SSH-spawned driver is a separate piece (about 6 days, not in the total). | S5.10 |
| 2 | Session protocol 1.0 and 1.1 (controller, take, force, release), and with them the `attach --control` and `--force` flags. Keep 1.2 (shared viewers), `--read-only` and `--replay`, and the recording format. | Same binary hosts and views; no rollback. | S5.5 |
| 3 | Report hooks, `PACER_REPORT_TOKEN` and the `pacer report` verb (retired in the command-line spec). Keep a `session-status.json` for conversations only. | Delegated work reports through the driver. | S5.8 |
| 4 | The takeover relaunch through `takeover.json` and the runner wait. Replaced by stop, then resume (S5.9). | The runner and the host must not poll a file to agree. | S5.9 |
| 5 | Live typing of messages and answers into a delegated task's terminal (`live.ts`, live answer lane). Decision A5. | Drivers carry the turn. Typing stays only for conversation sessions. | S5.6 |
| 6 | The Orca terminal target, `OrcaSessionHost`, legacy terminal app names, `agy` in takeover. | Orca is retired; one name per terminal. | S5.5, S5.9 |
| 7 | `CLAUDE_ENV_FILE` participant identity append. | Only the hook-launched session needed it; the driver passes identity by grant. Re-check against the Claude driver. | S5.6 |
| 8 | Zod-text error parity and the roughly six forward predicates built for it. | One error shape. | S5.2, S5.6, S5.8 |
| 9 | `sshAliases` compatibility wrapper; messages to "legacy tasks" with no origin; the legacy retry that keeps a question open. | Dead after the store import. | S5.10, S5.6 |
| 10 | The `/_internal/discovery/*` channel between the radio and the core. | Becomes an in-process call. | S5.4 |
| 11 | The 15 s broker and 10 s terminal timers in `serve/http.ts`; the `msg-broker` and per-task `msg-live-*` file locks. | The scheduler gives single flight. | S5.5, S5.7 |
| 12 | Planner terminals launched with permission-skipping flags. Decision B9. | The person is at the terminal; the agent's normal prompt applies. | S5.11 |

Not dropped on purpose: in-memory client control (state is lost on restart by design), the 1.2 shared viewer, the `pacer-machine-sig/v1` format.

## Decisions applied

- **A3** Remote attempts are dropped at cutover. Host management (list, check, setup, clean, terminal) stays and calls the host-runner trait owned by step 2.
- **B8** `session.create` and conversation sessions keep a PTY. `session.agent.*` (extra agent sessions attached to a task) run on the drivers, with a journal view in the app.
- **B9** `strategy.build` opens the planner CLI with its normal permission prompt. No `--dangerously-skip-permissions`, `--dangerously-bypass-approvals-and-sandbox` or force flags.
- **B4** `question.*` is built in S6.W8; the MCP `pacer_question` tool answers `unavailable` until then.
- **B12** TypeScript in this area takes only defect fixes once its first piece starts.

## Pieces

Each piece lands as one branch with its own review. Common rules: acceptance runs through the real `pacer` binary with `PACER_CORE=off` via `crates/acceptance`; the TypeScript listed is deleted in the same change when its last importer is gone, otherwise it is recorded; the operation's bridge file in `crates/core-bridge` is deleted; the per-piece gate shows zero forwards. Sizes are estimate units (build plus review). Tier is builder / reviewer; L is the largest.

### S5.1 Machine identity as the one signer
- Goal: `machine.*` native with no TypeScript reader; a public `sign(purpose, payload)` under `pacer-machine-sig/v1` (SEC-15) for step 2's plugin calls; Keychain through the `security` argv with no secret on a command line; file fallback mode 0600; install salt outside the home; audit log with rotation; staged key swap that recovers after a crash.
- Needs: nothing. Tier L / L. Size 2.
- Acceptance:
  1. Fresh home: two `machine.get` calls show the same name and public key; the key file is 0600 (or the `security` double holds the entry).
  2. `machine.rotate`: the public key changes, an audit line is appended, the old key no longer signs.
  3. Process killed between staging and swap: next start completes or rolls back, and `machine.get` answers.
  4. Home copied to another path: `machine.get` refuses with the copied-home message and does not use the old key.
  5. A name with control and bidi characters is stripped and cut to 64 characters.
  6. Two concurrent rotations move exactly one generation and lose no audit line.
  7. No secret value appears in the argv of any spawned process (checked with an argv-recording `security` stub).
- Deletes: `src/identity/*`, `src/commands/machine.ts`.

### S5.2 Repos, repo messaging policy, file search
- Goal: `repo.*`, `project.messaging.*`, `files.search` with no forward predicate. `repo.remove` asks a hold-check trait (S6 implements; with no workflow area, no holds). Absolute-path repo parameters resolve natively.
- Needs: S1.2. Tier m / m. Size 1.5.
- Acceptance:
  1. Two registered checkouts, one deleted from disk: `repo.list` prunes it after the throttle and shows branches for the other.
  2. `project.messaging.set` with an absolute path derives the repo key and writes `project-messaging.json` mode 0600 under its lock.
  3. A corrupt `project-messaging.json`: `project.messaging.get` returns `invalid` with the file named, not a forward.
  4. `files.search` with `..` or a symlink escape returns nothing outside the worktree.
  5. Two concurrent `repo.add` of one path leave one entry.
- Deletes: `src/core/repos.ts` (record while step 1 still imports it), `src/core/files-search.ts`, `src/messaging/project-policy.ts`.

### S5.3 Client registry and client control
- Goal: `client.*` native with leases (page 60 s, canvas 150 s) and notifier choice; a bounded in-memory control broker (workers capped, tokens from the OS random source, constant-time compare, prune on every call). `client.register capture:true` answers `unavailable` until the canvas area adds capture.
- Needs: nothing. Tier m / L. Size 2.
- Acceptance:
  1. A client past its lease is absent from `client.list`.
  2. `client.control.claim` with a wrong token fails `not_allowed` and the request stays pending.
  3. A claimed request never completed fails `client_timeout` after its deadline.
  4. The worker cap reached: the next enrol is `conflict`.
  5. After a service restart an old token is rejected.
  6. Under a work grant every `client.*` operation is refused, not forwarded.
- Deletes: `src/clients/*`, `src/api/{client.ts, client-control-bridge.ts, ops-client-control.ts}`, `client_control_sync.rs`.

### S5.4 Discovery
- Goal: `discovery.*` native over `discovery/state.json` (lock, `networksRev` check). Radio configuration and observations become in-process. `pair` calls a `PairingHandler` trait with a 10 s budget; with no handler it answers `unavailable` with a hint and leaves the prompt open. Superseded by M3 A5: `pacer serve` always installs a handler, so with no pairing plugin Pair answers `handedOver: false` and the prompt stays open. Discovered text is sanitised (SEC-16); the radio stays on the default-route interface and on-link sources only (SEC-11).
- Needs: S5.1, S1.3. Tier L / L. Size 2.5.
- Acceptance:
  1. Discovery off: no UDP socket is bound on port 5353. A home with no state file has discovery on (ADR 0013); test sandboxes set `PACER_DISCOVERY=off`, which runs no radio.
  2. On and network approved: a datagram injected through the test responder seam (below) appears in `discovery.list` with a sanitised name. No real multicast is used.
  3. A TXT value of 10 KB or with control characters is dropped or cut and never stored raw.
  4. `discovery.respond pair` with no pairing handler is `unavailable`; the prompt stays open. (Superseded by M3 A5: the service always has a handler, so with no pairing plugin the answer is `handedOver: false`.)
  5. Hand-corrupted state: the error names the file and the file is not overwritten. Deviation recorded at S5.4: `discovery.list` keeps TypeScript's behaviour and returns a `warning` naming the file (discovery reads as off) instead of an error, so the app can still show the recovery switch; every changing operation returns the conflict that names the file, and only `discovery.set` replaces it.
  6. Two simultaneous answers: the `networksRev` check makes the second `conflict`.
- Deletes: `src/discovery/*`, `src/api/ops-discovery.ts`, the `/_internal/discovery` channel.
- Real two-machine pairing is UNVERIFIED unless the maintainer supplies a second machine.

### S5.5 Terminals, session viewer, attach client
- Goal: `terminal.*` native (already). A 10 s liveness loop on the scheduler feeds events. The opener supports the built-in viewer, terminal presets (Ghostty, iTerm, Terminal, WezTerm, kitty, Alacritty, GNOME) and tmux, argv only, no Orca target. `pacer attach` (the native client in `session-host`) is wired into the CLI. Session protocol 1.2 only.
- Needs: S1.3, S1.4, S1.13, S1.L. Tier L / L. Size 3.5.
- Acceptance:
  1. A terminal whose shell exits shows closed in `terminal.list` within 10 s and one event is emitted.
  2. Output containing a secret from `secrets/*.key` is masked in `pacer attach --replay`.
  3. A viewer socket path of 104 bytes or more falls back to the short path in a 0700 directory and still attaches.
  4. The service killed with a terminal open: after restart the host process is alive and `terminal.list` shows it running.
  5. Two viewers and one input stream: input follows the 1.2 shared rule and no frame is corrupted.
  6. `task.attach` with target `terminal` on a headless host returns `opened:false` with a copyable `pacer attach <id>`.
  7. A template with `;` or `$(...)` runs no shell (argv split only).
- Deletes: `src/terminal/*`, `src/session/{framing,protocol,recording,screen,plain,socket-path,targets}.ts`, `terminalTimer`.

### S5.6 Messaging: store, sends, reads, turns
- Goal: `msg.*` and `tree.status` native for every caller. A send writes the row, then calls the step 1 turn starter in process: `resume_turn` for a finished task, driver `send_turn` for a running delegated task, session typing only for a conversation session. The message tables belong to the task store (single schema owner) with the unique `(sender, request_id)` index and fingerprint check. Participant identity comes from grants. Run-end reports use a supervisor hook.
- Needs: S1.1, S1.11, S1.19 to S1.21, S1.H. Tier L / L. Size 4.5.
- Acceptance:
  1. A send to a done task queues it with a resumed harness session; the message is `delivered` once the turn starts.
  2. The same `request_id` and body twice: one row, the first result returned; a different body is `conflict`.
  3. A send to a running delegated task with a Codex stub: the stub receives a steer turn; the message is delivered.
  4. Service killed between insert and turn start: after restart the message is delivered once, not twice.
  5. A child whose run ends before reading: the parent gets a not-delivered report and the messages stay pending.
  6. A caller with an enforcement token gets `not_allowed`.
  7. `msg.wait` at its 3000 s cap returns promptly with `unavailable` when the service shuts down.
  8. A message to a conversation session is typed once into its PTY and is `delivered`; a second identical `request_id` types nothing.
  9. A message to a task under takeover (PTY `driving`, S5.9) is queued as pending and not typed; after `task.hand_back` it is delivered by `resume_turn` once.
- Deletes: `src/messaging/{store,send,turns,participants,hooks,identity,caller-reach,closed,planner-hold,publish,run-route,types,policy,live}.ts`, `src/api/{ops-msg,msg-bridge}.ts`, `msg_write_sync.rs`.

### S5.7 Messaging broker and liveness
- Goal: a 15 s scheduler loop that finds stalled recipients, nudges once with backoff, escalates to the parent or the person, honours per-project liveness limits and the Stop-hook block count, and never nudges an exhausted or blocked account. Single flight comes from the scheduler.
- Needs: S5.6, S1.3, S1.5, S1.6. Tier L / L. Size 3.
- Acceptance:
  1. A child with no progress for the limit gets one nudge and a recorded stall; a tick inside the backoff sends none.
  2. A child on an exhausted account escalates to the parent and receives no nudge.
  3. A tick that outlasts the interval does not start a second concurrent tick.
  4. A panic on a bad row: the loop restarts after backoff, health shows the restart, other loops continue.
  5. A Stop hook blocks the same pending set `messaging.hooks.stop_release_after` times (default 2), then allows the next stop and an escalation is recorded; run with the default and with a configured value of 3.
- Deletes: `src/messaging/{broker,liveness,liveness-store}.ts`, `brokerTimer`.

### S5.8 Conversation sessions, attachments, agent sessions
- Goal: `session.*` native. A conversation is a task with `interactionMode=conversation` whose agent CLI runs in a PTY under the session host (B8). No `PACER_*` authority reaches the child environment. Attachments: drafts, size and count caps, hashed names, mode 0600. Conversation status through `session-status.json` only. `session.agent.*` start through the step 1 drivers.
- Needs: S1.1, S1.2, S1.4, S1.L, S5.5, S1.19 to S1.21, S1.H (and S1.11 for `session.agent.retry` through `resume_turn`). Tier L / L. Size 4.5 (3.5 plus 1 for the app panel change and the docs rewrite; the plan total is raised by 1).
- Acceptance:
  1. With a Claude stub CLI, `session.create` starts a PTY session in the repo worktree; `task.session` shows it and a viewer sees the first output.
  2. An executor session or a work grant gets `not_allowed` from `session.create`.
  3. `session.end` with a stale `expect_rev` is `conflict` and the session continues.
  4. A 33 KB request is written to `prompt.md` (0600) and the CLI is told to read it.
  5. An attachment over the cap, or a path that escapes the workspace, is refused and no file is written.
  6. Service killed while the session runs: the session stays attachable; `session.resume` after exit resumes the native agent session id.
  7. `session.file.read` through a symlink out of the worktree is refused.
  8. `session.agent.create` with a stub driver runs without a PTY and its journal is readable through `session.agent.get`.
  9. `session.agent.create` twice with the same `request_id` returns the same session; with different details it is refused.
  10. `session.agent.list` shows the task's sessions with their states; `session.agent.end` stops one and leaves the others and the primary attempt running.
  11. `session.agent.retry` after a failed session starts a new attempt through the driver with the same brief; `session.agent.resume` after an end resumes the recorded harness session, and refuses when none was recorded.
  12. A second agent session in a task whose worktree the primary attempt uses follows the admission and path reservation rules that exist today: a session that would write the same paths as a live one is refused with `conflict` naming it.
  13. Typing: a message to a conversation session is typed once into its PTY (see S5.6).
- User-visible consequence (decision B8): an extra agent session is today an interactive agent a person types into, with its own recording and reconnect address (`docs/interactive-sessions.md`, "Several agents in one task"). On drivers it becomes a journal view: the person reads, sends a turn, answers and interrupts, but does not type into a terminal. Owners: the app change to the task agent panel and the new-agent form belongs to this piece's app part (reviewed by the UI reviewer); `docs/interactive-sessions.md` is rewritten in this piece; a CHANGELOG line is required (REPO-7). The maintainer confirms once that journal-only is intended; if not, decision B8 is reopened for `session.agent.*` and S5.8 drops its driver dependency.
- Deletes: `src/session/*` not listed under S5.5 or S5.9, `src/attachments/*`, `src/api/{ops-session,session-lifecycle-bridge,ops-agent-sessions}.ts`.

### S5.9 Takeover, hand back, attach, session info
- Goal: `task.takeover` stops the running structured attempt through the driver, then starts the harness CLI interactively in a PTY with the recorded harness session id (`--resume`, `resume`, `--session`) in the task worktree, with S5.8's environment rules. `task.hand_back` ends the PTY and queues `resume_turn` so the runner verifies the work. `task.attach` and `task.session` use the new model; a delegated task without a PTY shows the driver journal view. Refusals stay: not running, remote run, no session id, already interactive, harness without a resume command.
- Needs: S1.4, S1.11, S1.19 to S1.21, S5.5, S5.8. Tier L / L. Size 3.5.
- Acceptance:
  1. A running Claude stub task with a recorded session id: takeover stops the attempt, starts a PTY with the resume argv, and `task.session` shows `driving`.
  2. A harness that reports no session id: `conflict` with the "needs the agent's session id" message; the attempt keeps running.
  3. `task.hand_back` ends the PTY and queues a resumed turn; a second `hand_back` is `conflict`.
  4. Service killed after stop and before PTY start: after restart the task is not left running with no process; it settles `partial` with a reason, or the takeover completes.
  5. A remote task is refused.
  6. Two simultaneous takeovers: one wins, the other is `conflict`.
- Deletes: `src/session/{takeover,attach,reports,agent-reporting}.ts`, hook scripts, `OrcaSessionHost`.
- UNVERIFIED until real harness CLIs are run (the core-loop design lists takeover as unverified).

### S5.10 Remote host management
- Goal: `host.*` native: list, get and set compose their state natively; add, remove, map and account edits go through the strategy editor (S1.2). `host.check`, `host.repo.setup`, `host.clean` and `host.terminal` call the host-runner trait of step 2, which owns the `ssh` argv (fixed options, `--`, `bash -lc` with a fixed script). The fixed script catalogue is data; user text travels only on stdin. Jobs with steps run on the step 1 job engine. One-use grants become in-process capability handles. `host.suggest` reads aliases only.
- Needs: S1.2, S1.4, S1.13, S1.J, S2.10. Tier L / L. Size 4.5.
- Acceptance (an `ssh` stub on `PATH` records argv and stdin):
  1. `host.check` runs the fixed option set once per probe, with `--` before the alias and no user text in argv.
  2. Stub exits 255: `ok:false`, `unreachable`, other checks marked skipped.
  3. `host.repo.setup` without `consent:true` is `invalid_input` and the stub saw no call.
  4. A repo with no `user.name` or `user.email`: refused before any ssh call.
  5. An unmapped repo key: `invalid_input`.
  6. `host.clean --dry-run` lists worktrees and the stub saw no write; a real clean keeps worktrees whose result is not transferred.
  7. `host.remove` of a host a runner references is `conflict` naming the runner.
  8. An alias with shell characters (rule `^[a-z0-9][a-z0-9-]*$`) is refused.
  9. `host.terminal` on a headless host returns the copyable `ssh <alias>` command.
- Deletes: `src/remote/{hosts,scripts,ssh-config,ssh,eligibility}.ts` plus all drop-list row 1 files not still imported by step 1 (record those), `host_read_sync.rs`, `host_mut_sync.rs`.

### S5.11 Planner terminal (`strategy.build`)
- Goal: build the prompt (brief up to 2000 characters, base strategy YAML, live status text); write `link/sessions/<id>.md` and `.json` (0600, atomic, 7-day prune, idempotent on request id, refuses reuse with different details); open the planner CLI through the S5.5 opener with its normal permission prompt (B9). A table of planner argv per harness. No driver: a person drives the terminal.
- Needs: S1.2, S1.5, S5.5. Tier m / m. Size 1.
- Acceptance:
  1. The same request id and brief twice: one prompt file and one terminal.
  2. The same request id with another brief is refused.
  3. A brief over 2000 characters is `invalid_input`.
  4. An unlisted agent is refused with the planner list.
  5. A headless host returns the copyable command and opens nothing.
  6. The argv of every planner contains none of the permission-skipping flags.
- Deletes: `src/strategy/launcher.ts`, the strategy part of `setup-bridge.ts`.

### S5.13 MCP server, core tools
- Goal: `pacer mcp` in the one binary: stdio transport, planner surface, in-process calls into the operation registry as the owner (an MCP connection is one client with its own driving lease, label `mcp/stdio`). Reuse `crates/mcp` (catalog, validation, envelopes). With `PACER_ROLE=orchestrator` and no run grant only `run_grant_required` is listed. Tool-to-operation map:

| Tools | Operations |
|---|---|
| `budget_status`, `dispatch_preview`, `route` | status read, `dispatch.preview`, `route.*` |
| `delegate` | `task.delegate` (planner) or `dispatch.child` (work grant) |
| `task_status`, `task_wait`, `task_send`, `task_answer`, `task_stop`, `task_review`, `task_request_review` | the matching `task.*` |
| `work_retry`, `work_answer`, `work_tree`, `work_events` | `dispatch.retry`, `.answer`, `.tree`, `.events` |
| `msg_*`, `tree_status` | the matching `msg.*`, `tree.status` |
| `report_limit`, `guard_feedback` | `account.report_limit`, `dispatch.enforcement.*` |
| `strategy_*` | `strategy.list`, `.show`, `.preview`, `.save`, `.use` |
| `pacer_question` | `unavailable` until S6.W8 |
| `step_*`, `run_*`, `canvas_*`, plugin tools, assistant surface | added by S6.W9, S6.C6, step 2 and S6.A4 |

Tools whose operation does not exist yet answer `unavailable` per tool and are not listed until they work.
- Needs: step 1 operations, S5.6. Tier L / L. Size 3.
- Acceptance:
  1. No grant: `tools/list` returns the planner catalog and each input schema equals `catalog.json`.
  2. `PACER_ROLE=orchestrator` and no run grant: only `run_grant_required` is listed and calling it is `isError`.
  3. A work grant calling `msg_send` outside its subtree gets `not_allowed` and nothing is written.
  4. Unknown keys are stripped; a wrong type returns an MCP error, not a crash.
  5. Two connections calling `task_send` on one task: the second within the lease is `conflict` unless forced.
  6. Stdin closed mid-call: the call is cancelled and the process exits 0.
- Deletes: `src/mcp/*` (except what S6 and step 2 still import, recorded), the `mcp` case in `src/cli.ts`.

### S5.14 MCP grant surfaces
- Goal: work-grant and run-grant modes over the authenticated service connection, never owner calls; per-tool authorisation is the operation's own rule (one source); run tools answer `unavailable` until S6.W9.
- Needs: S5.13, step 1 grants. Tier L / L. Size 2.
- Acceptance:
  1. A work grant for task A: `task_status` on A's child returns; on a sibling tree it is `not_allowed`.
  2. An expired grant: every tool is `not_allowed` with a refresh hint.
  3. A run grant: `run_publish` with the gate closed returns the gate's refusal unchanged (once S6 exists; until then `unavailable`).
  4. A grant token in the environment never appears in logs or tool results.
- Deletes: grant parts of `src/mcp/server.ts`.

### S5.15 Attention and notification decisions
- Goal: attention rules as a pure Rust module (`read-model` already has `attention.rs`); snooze and dismiss store; a notification decision with a 30-minute cooldown ledger; delivery targets from S5.3 and notifier adapters from step 2.
- Needs: S1.13, S5.3, S2.4. Tier m / m. Size 1.5.
- Acceptance:
  1. A task needing input: one notification goes to the active notifier client and the ledger records it; the next tick within 30 minutes sends none.
  2. A caller gone for 30 minutes and a finished task: the item is raised for the person.
  3. An item snoozed one hour stays hidden at 59 minutes and returns after 61.
  4. A ledger with bad JSON is restarted once with a log line and the pump keeps running.
- Deletes: `src/attention/*`, `src/notify/decide.ts`.

### S5.16 Exit
- Goal: delete what remains of the area and its bridge routes; gate zero (every one of the 68 operations has no forward and no bridge route, checked by `scripts/gate`-style counting); live validation (CT-11) for terminals, MCP with a real planner CLI, discovery on a test link; the report.
- Needs: all above. Tier m / L. Size 1.
- Acceptance: gate rows for S5 are zero; the live-validation report lists each surface as verified or UNVERIFIED. Takeover with real harness CLIs, real remote hosts and two-machine discovery are UNVERIFIED unless the maintainer provides them.

## Test seams

Several scenarios need a crash at a point, a clock or an injected network source. These exist in test builds only (the `test-seams` cargo feature, as for the scripted fake driver, decision T2) and are named by environment variable; a release binary ignores them: `PACER_TEST_FAILPOINT=<name>` (the process exits at a named point: `identity.rotate.staged`, `msg.send.inserted`, `takeover.stopped`), `PACER_TEST_CLOCK` (an offset clock for snooze, cooldown, lease and backoff times), `PACER_TEST_TICK_MS` (loop interval override), and `PACER_TEST_MDNS_INJECT=<socket path>` (a Unix socket whose datagrams the radio treats as received packets, so no multicast is used). Builders name seams after these, not their own.

## Order

Wave 1 (parallel, independent of step 1 beyond the foundation): S5.1, S5.2, S5.3, S5.4, S5.5; S5.11 after S5.5. Wave 2 (needs the task store, `resume_turn`, drivers): S5.6 then S5.7; S5.8 then S5.9; S5.10 (needs the host-runner trait). Wave 3: S5.13, S5.14, S5.15, S5.16. The longest chain inside this area is S5.5, S5.8, S5.9 (about 10.5 units after drivers exist).

## Security review points (L tier pieces)

- Spawn sites: the `ssh` argv (one place after S5.10), the PTY host and its environment, the terminal opener templates (argv only; AppleScript string escaping), `security` calls.
- Sockets and files: session host sockets 0600 under 0700 directories with the `lstat` owner and mode check on the short fallback path; atomic writes for `state/clients.json`, `discovery/state.json`, `project-messaging.json` and the terminal registry (SEC-7).
- Recordings mask `PACER_KEY_*` and `secrets/*.key` values of eight characters or more; shorter values are not masked. Say so in the user documentation.
- Messaging delivery is at-least-once with an idempotent index; the unique index and fingerprint check are the only guard against a duplicate turn and must have a test (S5.6 scenarios 2 and 4).
- A broker bug that nudges an exhausted account spends money; S5.7 scenario 2 is blocking.

## Not decided here

- Whether an SSH-spawned driver is wanted for remote attempts (decision A3 can be reopened if remote hosts are in real use).
- The exact `scripts/gate` counting commands for the per-piece zero-forward check; S5.16 names them.
- Session protocol 1.2 details beyond what ADR 0023 states; S5.5 may only remove 1.0 and 1.1.
