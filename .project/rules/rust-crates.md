# Rust crate structure and size rules

Applies to: the Cargo workspace (`Cargo.toml`, `crates/**`, `plugins-rs/**`, `xtask/**`). Covers any change that adds a crate, adds a dependency to a crate, moves code between crates or grows a crate.
Out of scope: `desktop/src-tauri` while it stays outside the workspace. Test code (`tests/` directories, `tests.rs` files) is excluded from the size budgets but not from the dependency rules.
Owner: @lamtuanvu
Canonical sources: [Rust host migration spec](../../docs/specs/2026-10-20-rust-host-migration-design.md) §1.1 and §2.3, `cargo xtask loc`, `cargo xtask deps`, `xtask/crates.toml`

Why these rules exist: rustc compiles each crate as one unit. Type and borrow checking of a crate run mostly on one thread, and editing any file rebuilds the whole crate and every crate that depends on it. One large crate that everyone edits turns every change into a long rebuild. Small crates arranged in layers rebuild only what changed, and independent crates build in parallel.

## Terms

- **LOC**: hand-written lines in `src/**/*.rs` that are neither blank nor comment-only. Excludes `src/**/tests/**`, files named `tests.rs`, and generated files (header `// @generated`). Measured by `cargo xtask loc`.
- **Layer**: the position of a crate in `xtask/crates.toml`. A crate may depend only on crates in lower layers.
- **Heavy dependency**: an external crate that dominates build time or pulls a large tree. The list lives in `xtask/crates.toml` (`[heavy]`) and starts with: `wasmtime`, `axum`, `hyper`, `rmcp`, `reqwest`, `ratatui`, `crossterm`, `clap`, `portable-pty`, `vt100`, `typify`, `syn`.

## Rules

| ID | Rule or convention | Status | Rationale/source | Verification |
|----|--------------------|--------|------------------|--------------|
| CRATE-1 | Size budget per crate (LOC): target **≤ 5,000**; above **8,000** the PR states why and names the split, or schedules it in the current milestone's plans; above **12,000** the crate is split before the PR merges, unless an exception is recorded in decisions.md with an expiry. | Established | Incremental rebuild time grows with crate size | `cargo xtask loc --check` in CI (fails above 12,000; warns above 8,000) |
| CRATE-2 | Foundation crates stay small and stable: `pacer-foundation` ≤ 2,000 LOC and depends only on `pacer-client-protocol`, `serde`, `serde_json`, `thiserror` (plus `tokio` behind a non-default feature). A PR that changes its public API says so in the description, because it rebuilds the workspace. | Established | Bottom of the graph: every change rebuilds everything | `cargo xtask deps`; review |
| CRATE-3 | Generated code lives only in generated crates (`pacer-client-protocol`, `pacer-plugin-protocol`, and protocol-area splits), one per protocol. They contain no hand-written logic beyond `lib.rs` re-exports and version constants. Each generated crate stays ≤ 10,000 generated lines; past that, split by protocol area. | Established | Derive-heavy code is slow to compile; isolating it means it rebuilds only on schema change | `cargo xtask gen --check`; `cargo xtask loc` reports generated lines separately |
| CRATE-4 | Dependencies point down the layers in `xtask/crates.toml` only. No cycles. Nothing depends on `pacer` (the binary), `pacer-cli`, `pacer-server` or `pacer-tui`. Domain crates never depend on transport, CLI or TUI crates. Plugin crates (`plugins-rs/*`) depend on `pacer-plugin` and small external crates only, never on host crates. | Established | Layering keeps rebuilds local and boundaries reviewable (ARCH-12, RUST-6) | `cargo xtask deps` in CI |
| CRATE-5 | Each heavy dependency is allowed only in the crates listed for it in `xtask/crates.toml`. Adding a heavy dependency to another crate, or adding a crate to `[heavy]`, needs the build-timings evidence in CRATE-9. | Established | One heavy dependency in a low crate slows every build above it | `cargo xtask deps` |
| CRATE-6 | Optional heavy subsystems sit behind cargo features that are off for `cargo build` and `cargo test` at the workspace root and on in release builds. The first is `wasm` (pulls `pacer-wasm-host` and wasmtime). | Established | The inner loop should not compile what it does not test | `cargo xtask deps` checks default features; release script enables them |
| CRATE-7 | The binary crate `pacer` is ≤ 500 LOC: argument dispatch and start-up only. | Established | The binary rebuilds on every change below it; keep it trivial to link | `cargo xtask loc --check` |
| CRATE-8 | One domain per crate, named `pacer-<domain>` in a folder `crates/<domain>/`. No grab-bag crates (`utils`, `common`, `misc`, `shared`). Shared helpers go into the lowest crate whose domain they belong to, or into `pacer-foundation` when every domain needs them and CRATE-2 still holds. Splits follow domain seams, not file count. | Established | Grab-bag crates become the bottom of the graph and the biggest rebuild | Review |
| CRATE-9 | CI records `cargo build --timings` for a clean dev build and an incremental rebuild after touching one leaf domain crate (`pacer-lifecycle` from M2; `pacer-server` before that), and uploads the HTML report. A PR that adds a crate or a heavy dependency, or changes workspace profiles, attaches the before and after numbers. | Established | Build cost is measured, not guessed | CI artifact; review |
| CRATE-10 | Dev profile settings are fixed in the workspace `Cargo.toml` (`debug = "line-tables-only"`, `split-debuginfo = "unpacked"` on macOS, `incremental = true`) and change only with CRATE-9 evidence. | Established | Debug info and linking dominate dev build time | Review |
| CRATE-11 | Inline `#[cfg(test)] mod tests` blocks are kept short (≤ 150 lines); larger unit suites move to a `tests.rs` file beside the module or to the crate's `tests/` directory. | Established | Keeps LOC honest and source files readable | Review |

## Planned crates and budgets

Layers from bottom (0) to top. Budgets are the planned size at the end of M3; CRATE-1 applies to all of them.

| Layer | Crate (folder) | Domain | Planned LOC | Heavy deps allowed |
|---|---|---|---|---|
| 0 | `pacer-client-protocol` (`crates/client-protocol`) | Generated client-protocol types | 4,000–7,000 generated | none at runtime (`typify` and `syn` only in `xtask`) |
| 0 | `pacer-desktop-protocol` (`crates/desktop-protocol`) | Generated desktop capture and update operation types from the client schema; CRATE-3 area split | ≤ 10,000 generated | none at runtime |
| 0 | `pacer-dispatch-protocol` (`crates/dispatch-protocol`) | Generated dispatch operation types from the client schema; CRATE-3 area split | ≤ 10,000 generated | none at runtime |
| 0 | `pacer-limits-protocol` (`crates/limits-protocol`) | Generated limits operation types from the client schema, and the usage freshness constants generated from `src/usage/freshness.constants.json` (ADR 0030); CRATE-3 area split | ≤ 10,000 generated | none at runtime |
| 0 | `pacer-discovery-protocol` (`crates/discovery-protocol`) | Generated LAN discovery operation types from the client schema; CRATE-3 area split | ≤ 10,000 generated | none at runtime |
| 0 | `pacer-messaging-protocol` (`crates/messaging-protocol`) | Generated messaging (`msg.*`) and `tree.status` operation types from the client schema; CRATE-3 area split | ≤ 10,000 generated | none at runtime |
| 0 | `pacer-plugin-ops-protocol` (`crates/plugin-ops-protocol`) | Generated plugin operation types (`plugin.*` client ops) from the client schema; CRATE-3 area split | ≤ 10,000 generated | none at runtime |
| 0 | `pacer-session-protocol` (`crates/session-protocol`) | Generated interactive-session operation types from the client schema; CRATE-3 area split | ≤ 10,000 generated | none at runtime |
| 0 | `pacer-terminal-protocol` (`crates/terminal-protocol`) | Generated terminal and host-terminal operation types from the client schema; CRATE-3 area split | ≤ 10,000 generated | none at runtime |
| 0 | `pacer-task-protocol` (`crates/task-protocol`) | Generated task operation types (`task.*` client ops) from the client schema; CRATE-3 area split | ≤ 10,000 generated | none at runtime |
| 0 | `pacer-plugin-decision-protocol` (`crates/plugin-decision-protocol`) | Generated plugin `decision.*` method types from the plugin schema; CRATE-3 area split; re-exported through `pacer_plugin::types` | ≤ 10,000 generated | none |
| 0 | `pacer-plugin-agent-session-protocol` (`crates/plugin-agent-session-protocol`) | Generated plugin `agentSession.*` method types from the plugin schema; CRATE-3 area split; re-exported through `pacer_plugin::types` | ≤ 10,000 generated | none |
| 0 | `pacer-canvas-protocol` (`crates/canvas-protocol`) | Generated design canvas operation types (`canvas.*` client ops) from the client schema; CRATE-3 area split | ≤ 10,000 generated | none at runtime |
| 0 | `pacer-assistant-protocol` (`crates/assistant-protocol`) | Generated assistant operation types from the client schema; CRATE-3 area split | ≤ 10,000 generated | none at runtime |
| 0 | `pacer-plugin-protocol` (`crates/plugin-protocol`) | Generated plugin-protocol types (manifest, handshake, observation, UI, diagnostic, capability); entry crate of the plugin protocol, whose definitions win name clashes in `pacer_plugin::types` | ≤ 10,000 generated | none |
| 0 | `pacer-plugin-install-protocol` (`crates/plugin-install-protocol`) | Generated plugin `planner.*` and `capability.planner.*` method types from the plugin schema; CRATE-3 area split; re-exported through `pacer_plugin::types` | ≤ 10,000 generated | none |
| 0 | `pacer-plugin-hosts-protocol` (`crates/plugin-hosts-protocol`) | Generated plugin `hostRunner.*` and `capability.hosts.*` method types from the plugin schema; CRATE-3 area split; re-exported through `pacer_plugin::types` | ≤ 10,000 generated | none |
| 0 | `pacer-plugin-assistant-protocol` (`crates/plugin-assistant-protocol`) | Generated plugin `assistant.reply` and `capability.assistant.tool` method types from the plugin schema; CRATE-3 area split; re-exported through `pacer_plugin::types` | ≤ 10,000 generated | none |
| 0 | `pacer-plugin-workflow-protocol` (`crates/plugin-workflow-protocol`) | Generated plugin `workflow.definitions` method types from the plugin schema; CRATE-3 area split; re-exported through `pacer_plugin::types` | ≤ 10,000 generated | none |
| 0 | `pacer-plugin-contribution-protocol` (`crates/plugin-contribution-protocol`) | Generated plugin `mcpTool.call`, `command.run`, `canvas.check` and `capability.fs.tree.*` method types from the plugin schema; CRATE-3 area split; re-exported through `pacer_plugin::types` | ≤ 10,000 generated | none |
| 0 | `pacer-plugin-exec-protocol` (`crates/plugin-exec-protocol`) | Generated plugin `executor.*` and `capability.process.*` method types from the plugin schema; CRATE-3 area split; re-exported through `pacer_plugin::types` | ≤ 10,000 generated | none |
| 0 | `pacer-plugin-policy-protocol` (`crates/plugin-policy-protocol`) | Generated plugin `policy.*` and read-only observation capability (`capability.tasks.*`, `capability.events.*`) types from the plugin schema; CRATE-3 area split; standalone, unpublished | ≤ 10,000 generated | none |
| 1 | `pacer-foundation` (`crates/foundation`) | Ctx, file rules, lock, `CoreError`, op registry types | 1,000–1,500 | none |
| 1 | `pacer-js-json` (`crates/js-json`) | JavaScript JSON semantics: `JSON.parse` acceptance (exact `WireReply` documents and the quoted serde Value form with lone surrogates and signed Infinity), `JSON.stringify` bytes, ECMAScript number text and JS value helpers | ≤ 2,000 | none |
| 2 | `pacer-screen` (`crates/screen`) | Native terminal screen: an xterm.js 6 compatible VT500 parser, buffers with scrollback and reflow, UnicodeV6 widths and the replay serializer, gated by `scripts/replay-gate` ([ADR 0032](../../docs/decisions/0032-native-terminal-screen.md)) | ≤ 5,000 | none |
| 2 | `pacer-store` (`crates/store`) | Task store, activity log, outbox and events | 2,000–2,500 | none |
| 3 | `pacer-config` (`crates/config`) | Strategy, YAML editor, config areas (publishes config changes through `pacer-store`) | 3,000–3,800 | none |
| 2 | `pacer-discovery-ops` (`crates/discovery-ops`) | Native LAN discovery write operation handlers (`discovery.set`, `discovery.respond`) | ≤ 800 | none |
| 2 | `pacer-desktop-capture` (`crates/desktop-capture`) | Desktop capture broker (S4.14): bounded in-memory workers and requests, renewal proofs, PNG and metadata validation, and the Zod-order `desktop.capture.*` params; the `desktop.capture.*` handlers are in `pacer-machine-ops`, the image route in `pacer-server` | ≤ 2,000 | none |
| 3 | `pacer-machine-ops` (`crates/machine-ops`) | Machine identity store, key rotation and the native `machine.*` operation handlers | ≤ 1,500 | none |
| 3 | `pacer-desktop-native` (`crates/desktop-native`) | Native desktop helper channel, service side (S4.12): the helper pipe wire (bootstrap, adapter commands and frames, install authorisation, hand-off), helper staging and spawn with peer checks, private journal record reads, and the native control socket handshake and request framing; update semantics come from S4.11 through its `Authority` seam | ≤ 5,000 | none |
| 3 | `pacer-sessions` (`crates/sessions`) | Session framing, protocol negotiation, viewer/delivery controller, recording reader/writer, run reads, reports, secrets and terminal openers (`pacer-screen` in layer 2; PTY spawning in `pacer-session-host` in layer 5) | ≤ 5,000 | none |
| 4 | `pacer-plugin-host` (`crates/plugin-host`) | Plugin registry, frame codec, call authority, credentials, host leases, manifests, policy, observations, pairing and native writes ([ADR 0026](../../docs/decisions/0026-native-plugin-capability-crate.md)) | ≤ 6,000 | none |
| 4 | `pacer-endpoints` (`crates/endpoints`) | Endpoint store: keys (Keychain behind a trait, file, env), endpoint state, the OpenCode config render under a single-writer lock, the launch environment, redaction list; model discovery, the public catalog fetch and the local-server probes over one bounded HTTP door (S2.6); the planner adapter trait module | ≤ 2,500 | none |
| 4 | `pacer-repos` (`crates/repos`) | Repository registry: `repos.json` and linked-checkout aliases, the per-process path probe, branch reads, git identity and registration of absolute checkout paths | ≤ 1,500 | none |
| 4 | `pacer-models` (`crates/models`) | Runner model listings (`src/models/available.ts`): the OpenCode listing cache, endpoint connection models, closest-model suggestions and the `runner.set` model check; OpenCode model discovery from M2 wave 4 | ≤ 1,500 | none |
| 4 | `pacer-messaging-ops` (`crates/messaging-ops`) | Native project messaging operation handlers (`msg.inbox`, `msg.log`, `msg.read`, `msg.policy`, `tree.status`, and the writes `msg.send`, `msg.confirm`, `msg.close`, `msg.wait` with their Core effects bridge) over the message store, strategy and project messaging documents | ≤ 2,000 | none |
| 5 | `pacer-plugin-ops` (`crates/plugin-ops`) | Plugin read operations and settings reads over the `pacer-js-json` quoted codec | ≤ 5,000 | none |
| 5 | `pacer-plugin-capabilities` (`crates/plugin-capabilities`) | Native capability brokers for plugin calls: the capability broker, transfers and the native read, process, HTTP, bundle, duplex, hosts, worktree, run, remote and Orca effects ([ADR 0026](../../docs/decisions/0026-native-plugin-capability-crate.md)) | ≤ 7,500 | `reqwest` |
| 5 | `pacer-engine` (`crates/engine`) | Pacing, usage broker, status | 1,500–2,000 | none |
| 5 | `pacer-install` (`crates/install`) | Setup, onboarding, agent-op admission, accounts, Orca panel installer, executor guard; the real-install gate (`engine_guard`, `installed_identity`) that agent-connect writes through | 4,000–5,000 | none |
| 5 | `pacer-session-host` (`crates/session-host`) | PTY child spawning, async viewer socket hub, socket paths, pipe transport, and supervised run directory lifecycle | ≤ 2,500 | `portable-pty` |
| 5 | `pacer-wasm-host` (`crates/wasm-host`) | Wasm component transport (feature `wasm`) | 800–1,200 | `wasmtime` |
| 6 | `pacer-lifecycle` (`crates/lifecycle`) | Delegation, runner, supervision, attention, jobs, clients, pump | 3,500–4,500 | none |
| 6 | `pacer-dispatch` (`crates/dispatch`) | Dispatch decision library (`src/dispatch/*.ts`): model inventory, candidates, the decision hash, tier choice, the ladder engine, the read-only task store view and the status-cache observation adapter; learned fit, reasons and the explanation builder from M2 wave 4. Library only: no operation handlers | ≤ 3,000 | none |
| 6 | `pacer-routing` (`crates/routing`) | Routing library (`src/classify/*`, `src/engine/{machine,slots}.ts`, `src/core/{routing,project-policy}.ts`): rules classifier and its `Classifier` seam, the `ollama` and hosted classifier adapters over blocking `ureq` (S2.3), tool needs, machine guard, capacity, project policy, host-runner and driver exclusions, enforcement exclusions, typed ranking and `route`. Library only: no operation handlers | ≤ 3,500 | none |
| 6 | `pacer-plugin-runtime` (`crates/plugin-runtime`) | Plugin child transport, native process owner, reverse bridge and capability sessions | ≤ 4,500 | none |
| 6 | `pacer-account-ops` (`crates/account-ops`) | Native account operation handlers: `account.remove` and managed endpoint `account.add`, `account.edit` and `account.adopt` without key writes or test tasks, with their strategy, endpoint state and evidence writes; the `account.usage.check`, `account.models` and `account.test` refusals | ≤ 2,000 | none |
| 6 | `pacer-status` (`crates/status`) | Live status: evidence and usage stores, account inputs, activity profile, login PATH cache, usage reads and refresh, computeStatus, service status cache | ≤ 3,500 | none |
| 6 | `pacer-update` (`crates/update`) | Update, release manifest, service install (native today: `update.check` over `ureq` and `service.status`) | 1,500 | none (`ureq`, as in `pacer-cli`) |
| 6 | `pacer-agent-connect` (`crates/agent-connect`) | Agent-connect engine (S4.3): managed edits (JSON, JSONC, TOML, text blocks), the connect transaction with journal and recovery, install lock, private undo snapshots, the native `agent.preview`, `agent.connect`, `agent.undo` and `agent.disconnect` effects over compiled-in planners | ≤ 4,500 | none |
| 7 | `pacer-plugin-registry` (`crates/plugin-registry`) | Registry and lifecycle of plugins from outside this repository (S2.11): discovery under `$PACER_HOME/plugins`, strict manifest validation and SEC-7 mode checks, grants from the strategy `plugins:` section, start behind the S1.4 gate, handshake, calls with deadlines and cancel, crash window and backoff, the native `plugin.*` operation runtime that needs no TypeScript core; the capability brokers of outside plugins (S2.12: call seals, scoped fs, process and HTTP, chunked results); policy plugins (S2.13: the hook the admission gate runs, redaction by `policy-hmac.key`, `tasks.read` and `events.subscribe` for policy plugins); seams for tools and UI (S2.14) | ≤ 3,500 | none |
| 7 | `pacer-planners` (`crates/planners`) | Agent planners (S4.4) on the S4.3 engine: Claude Code, Codex, Cursor and OpenCode config edits, the pacer skill and plugin skills, MCP entry through the agent CLI, strategy account folders as targets, native `agent.detect` with its hour cache, the install, uninstall and refresh library (`pacer integrations refresh`), the plugin-skill chooser behind a `SkillSources` seam, `agent.check` | ≤ 3,000 | `toml` |
| 7 | `pacer-doctor` (`crates/doctor`) | Doctor (S4.9): the `DoctorCheck` registry and bounded runner, the report store, the install, service, owner, hook, notification, link, host-socket and removable-volume checks, native `doctor.run` and `pacer doctor [--json]`; read-only, one remedy per finding | ≤ 2,500 | none |
| 7 | `pacer-runner` (`crates/runner`) | Queue drain and reservation (S1.9a): the drain loop over admission and the work lease, route admission, policy hook, atomic slot reservation with write-ahead run state; the `DrainHost` and `Launcher` seams that higher layers implement. Library only | ≤ 3,000 | none |
| 7 | `pacer-read-model` (`crates/read-model`) | Snapshot and view model | 1,300–1,600 | none |
| 7 | `pacer-events` (`crates/events`) | The task pump and its ledger, the publish journal and its recovery, alerts, the `Notifier` trait, pause expiry and the stalled and live-attempt phase events; the store keeps the outbox and `publish` | ≤ 3,000 | none |
| 7 | `pacer-desktop-update` (`crates/desktop-update`) | Native desktop update state machine (S4.11): the persisted update record and its policy, the installation-keyed runtime (check, download, restart reservation, helper hand-off, install, recovery), the native transaction records, installation inspection, the production native authority behind the desktop channel and `desktop.update.*`; no service adoption (S4.13) | ≤ 5,000 | none |
| 7 | `pacer-config-ops` (`crates/config-ops`) | Native config and host operation handlers (strategy, strategy preview, routing, runners, notifications, host reads and edits, OpenCode executor setup and candidates, setup init, strategy build over the setup effects bridge, `limits.refresh` for accounts without a refresh source) | ≤ 4,000 | none |
| 7 | `pacer-session-ops` (`crates/session-ops`) | Native interactive-session operation handlers: session lifecycle admission, draft, open, takeover and info, `session.file.read`, `session.agent.list` and `session.agent.get`, terminal registry and terminal operations | ≤ 6,000 | none |
| 7 | `pacer-dispatch-ops` (`crates/dispatch-ops`) | Native dispatch work-graph and analytics operation handlers (`dispatch.config.get`, `dispatch.tree`, `dispatch.list`, `dispatch.events`, `dispatch.dependencies*`, `dispatch.analytics`, `dispatch.learning.reset`, `insights.summary`, `dispatch.models`, `dispatch.refresh`, `dispatch.enforcement.consent`) | ≤ 3,000 | none |
| 7 | `pacer-issues` (`crates/issues`) | Native GitHub issue reads for registered repositories (`issue.import`, `issue.search`) through the user's `gh` login: origin-remote identity, the allowlisted `gh` environment, deadlines, output caps, concurrency and the search cache, and plain-text cleaning of untrusted issue content | ≤ 1,200 | none |
| 8 | `pacer-setup` (`crates/setup`) | Setup checklist and health gate, native setup facts and onboarding scratch repository (S4.8); setup.init retains the config-ops implementation | ≤ 3,500 | none |
| 8 | `pacer-assistant-ops` (`crates/assistant-ops`) | Native assistant settings and history operation handlers (`assistant.status`, `assistant.settings.*`, `assistant.candidates`, `assistant.conversations`, `assistant.conversation`, `assistant.turn`, `assistant.delete`, `assistant.card.*`) | ≤ 1,000 | none |
| 8 | `pacer-runtime` (`crates/runtime`) | The service's one supervised scheduler: the `Loop` contract, single-flight ticks on the blocking pool with deadlines, restart backoff, per-loop health, phased shutdown, the `run/runtime.lock` lease and file-lock keep-alives; S1 loops register with it from `pacer-server` | ≤ 1,500 | none |
| 8 | `pacer-task-ops` (`crates/task-ops`) | Native task, session, snapshot and shared job operation handlers (reads, list, detail, review, stop, dismiss, diff, wait, `job.*`) | ≤ 2,500 | none |
| 8 | `pacer-tui` (`crates/tui`) | Dashboard (an API client: ARCH-1) | 1,000–1,200 | `ratatui`, `crossterm` |
| 8 | `pacer-bundled` (`crates/bundled`) | Table of bundled plugins (manifest text and entry function), from M3 plan 1 | ≤ 300 | none (depends on `plugins-rs/*`) |
| 9 | `pacer-server` (`crates/server`) | Op registry assembly, HTTP, SSE, WebSocket, stdio, MCP, bridge, embedded app assets | 2,000–2,500 | `axum`, `hyper`, `rmcp` |
| 10 | `pacer-cli` (`crates/cli`) | Commands, renderers, status line, core exec and self-repair (M1–M2) | 3,000–3,500 | `clap` |
| 11 | `pacer` (`crates/pacer`) | Binary | ≤ 500 | none |
| SDK | `pacer-plugin` (`crates/plugin-sdk`) | Rust plugin SDK; features `testing`, `install`, `exec`, `wasm`; depends on the plugin protocol crates (`pacer-plugin-protocol`, `pacer-plugin-decision-protocol`, `pacer-plugin-agent-session-protocol`) only; `pacer_plugin::types` re-exports all three | 1,200 core, 3,500–4,000 with features | `wit-bindgen` (feature `wasm`) |
| SDK | `pacer-fixtures` (`crates/fixtures`) | Conformance fixture plugins | 300–400 | none |
| Plugins | `plugins-rs/<id>` | One bundled plugin each | 100–2,500 each | per plugin, listed in `xtask/crates.toml` |
| Tool | `xtask` | Generation, `loc`, `deps`, goldens | 600–900 | `typify`, `syn` |

`pacer-tui` is a client of the API (ARCH-1, ARCH-8) and depends on `pacer-client-protocol`, not on domain crates. Each domain crate exports its native operations (`pub fn ops() -> &'static [NativeOp]`); `pacer-server` assembles the registry. The plugin host never depends on plugin crates: the binary passes the `pacer-bundled` table to it at start-up, so editing a bundled plugin rebuilds only that plugin, `pacer-bundled`, `pacer-cli` and the binary.

## Implementer checklist

- Run `cargo xtask loc` before opening a PR that adds code; if a crate crosses 8,000, write the split plan or justification in the PR.
- Put new code in the lowest crate whose domain owns it. If none fits, propose a new `pacer-<domain>` crate in the plan, with its layer and budget, and add it to `xtask/crates.toml` in the same PR.
- Never add a heavy dependency outside its allowed crates; never add a dependency that points up a layer.
- Keep `pacer-foundation` and the binary small; move logic up, not down.

## Reviewer checklist

- `cargo xtask loc --check` and `cargo xtask deps` passed in CI; read the warnings.
- New crate: name, folder, layer and budget recorded in `xtask/crates.toml` and in the table above; domain is single and clear (CRATE-8).
- New or moved heavy dependency: CRATE-9 timings attached.
- Foundation API change: called out in the description (CRATE-2).

Relevant reviewers: [architecture](../reviewers/architecture.md), [release](../reviewers/release.md) (profiles and release features)
Exceptions and open decisions: none.
