# pacer context index

Updated: 2026-12-04. The entry point for agents and contributors. Load this file and [constitution.md](constitution.md), then only the rules and reviewers that match the paths your change touches.

## Purpose

pacer paces AI coding work across subscription budgets. A planner plans and reviews, while executors do the execution under supervision. The product's core values (proposed, amendment 0.26.0) are V1 efficient, resource-governed execution; V2 reliable dispatch with no stuck or silent tasks; and V3 seamless execution across machines, all defined in [constitution.md](constitution.md#core-values). Background: [README.md](../README.md), [ROADMAP.md](../ROADMAP.md) and [docs/README.md](../docs/README.md).

## Architecture map

| Path | Component |
|------|-----------|
| `src/cli.ts`, `src/commands/` | CLI dispatcher and subcommands. Compiled into the bun CLI `dist/pacer-core`; the Rust front door `dist/pacer` execs it when a command is not yet native. |
| `src/api/` | Versioned protocol (`protocol.ts`, now 3.0.0), operation registry (`ops.ts`), HTTP and stdio JSON-RPC transports, read model |
| `src/serve/`, `src/service/` | The local service: HTTP/SSE/WebSocket, app auth and panel. Installed under launchd or as a systemd user unit. |
| `src/core/`, `src/engine/`, `src/tasks/`, `src/strategy/`, `src/config/` | Domain core: ranking, slots, verdicts, tasks, strategy and config. `CoreError` lives in `packages/protocol-schema/src/errors.ts` (re-exported from `src/core/errors.ts`). |
| `src/usage/` | Usage ledger (one reading per owner, ADR 0035), owners, collection from Codex logs, plan commands and metered spend, auth/exhausted marks; Codex, plan and metered parsers live in `plugins/pacer-usage/` |
| `src/attention/`, `src/activity/`, `src/notify/`, `src/jobs/` | Attention, activity log (JSONL, mode 0600), notifications (host policy/ledger, notifier plugin delivery), jobs |
| `src/exec/`, `src/supervisor/`, `src/remote/`, `src/session/` | Execution backends (direct, Orca), supervised runs and worktrees, SSH remote hosts, PTY live sessions |
| `src/endpoints/`, `src/install/`, `src/mcp/`, `src/update/` | Endpoint account/key/state adapters (vendor behavior lives in `plugins/pacer-endpoints/`), planner hook installers, MCP server, self-update |
| `src/dashboard/`, `src/render/`, `src/view-model/` | TUI, status line and tables, shared view vocabulary |
| `src/canvas/` | Canvas frame (proposed, [ADR 0033](../docs/decisions/0033-canvas-frame.md)): projects, boards, revisions, isolated preview, comment threads and `canvas.*` operations. Design knowledge lives in the `pacer-design` plugin, not here. |
| `src/plugins/` | Plugin host: protocol schemas, manifest, registry and lifecycle, stdio subprocess transport, capability broker, `pacer plugin run` |
| `plugins/` | Bundled reference plugins (`plugins/bundled.ts`), compiled into the binary |
| `packages/plugin-sdk/` | `@pacer/plugin`, the plugin-side runtime (bun workspace) |
| `packages/protocol-schema/` | `@pacer/protocol-schema`, the wire schemas (plugin protocol, errors, usage, shared values); imports zod only. `src/` keeps one-line re-export shims |
| `conformance/` | Host-neutral plugin conformance suite and fixture plugins; run by `test/plugin-conformance.test.ts` |
| `src/link/` | Outbox, pump and event publication; ported in M3 B1 and deleted with `src/` in M3 D3 |
| `app/` | Preact web UI and tray popover served at `/app/`, with its design system in `app/src/ds/`. The bundle manifest is tracked in `app/assets.generated.json` and embedded by the Rust build; `src/app/assets.generated.ts` is a generated shim over it. |
| `app/src/screens/canvas/` | The canvas screen (proposed, ADR 0033): live boards, pinned comments, findings and revisions. First-party app code. |
| `desktop/` | Tauri v2 macOS shell that loads the service's `/app/` |
| `npm/launcher/` | npm launcher that picks the platform package |
| `scripts/` | Release, e2e, QA, brand and design-system sync scripts |
| `test/` | Flat `bun:test` suite (`<area>-<topic>.test.ts`), `fixtures/`, `__snapshots__/`; `test/setup.ts` isolates `HOME`/`PACER_HOME` |
| `crates/foundation` | `pacer-foundation`: ctx, file rules, lock, `CoreError`, op registry types |
| `crates/js-json` | `pacer-js-json`: JavaScript JSON semantics: `JSON.parse` acceptance (exact `WireReply` documents and the quoted serde Value form), `JSON.stringify` bytes and JS value helpers; layer 1 |
| `crates/screen` | `pacer-screen`: the native terminal screen (xterm.js 6 compatible parser, buffers, reflow, UnicodeV6 widths, replay serializer), measured by `scripts/replay-gate`; no dependencies; layer 2, target ≤ 5,000 LOC ([ADR 0032](../docs/decisions/0032-native-terminal-screen.md)) |
| `crates/models` | `pacer-models`: runner model listings and the `runner.set` model check (OpenCode listing cache, endpoint connection models, closest-model suggestions); OpenCode discovery lands here in M2 wave 4; layer 4 |
| `crates/dispatch` | `pacer-dispatch`: the dispatch decision library (model inventory, candidates, decision hash, tier choice, ladder engine, read-only task store view, status-cache observations, learned fit, reason codes and the route explanation builders); library only, used by `pacer-dispatch-ops`; layer 6 |
| `crates/routing` | `pacer-routing`: routing (rules classifier and `Classifier` seam, tool needs, machine guard and capacity, project policy errors, host-runner and driver exclusions, enforcement exclusions, typed ranking and `route`); library only, used by `pacer-dispatch-ops` and `pacer-task-ops`; layer 6 |
| `crates/runner` | `pacer-runner`: the attempt of a reserved task (launch, tracking, terminal runs, answers, settlement, supervision and recovery) and the `DrainHost` and `Launcher` seams; library only, used by `pacer-drain`, `pacer-server` and the operation crates; layer 7 |
| `crates/drain` | `pacer-drain`: queue drain and reservation (route admission, policy hook, managed resolves, slot reservation); library only, used by `pacer-server`; layer 8 |
| `crates/status` | `pacer-status`: live status for the native cutover (evidence reconcile/merge, freshness, usage reads and refresh, activity profile and service status cache); library only; layer 6 |
| `crates/usage-ledger` | `pacer-usage-ledger`: the usage ledger (ADR 0035): per-owner files under `$PACER_HOME/usage`, write rules, owner ids, account owners, `readAccountLedger`, Claude window parser and start-up lifecycle; layer 5 |
| `crates/client-control-protocol` | `pacer-client-control-protocol`: generated agent discovery and connected-page control types, split under CRATE-3 |
| `crates/desktop-protocol` | `pacer-desktop-protocol`: generated desktop capture and update operation types, split under CRATE-3 |
| `crates/limits-protocol` | `pacer-limits-protocol`: generated limits operation types, split under CRATE-3 |
| `crates/discovery-protocol` | `pacer-discovery-protocol`: generated LAN discovery (`discovery.*`) operation types, split under CRATE-3 |
| `crates/messaging-protocol` | `pacer-messaging-protocol`: generated messaging (`msg.*`) and `tree.status` operation types, split under CRATE-3 |
| `crates/plugin-ops-protocol` | `pacer-plugin-ops-protocol`: generated `plugin.*` client operation types, split under CRATE-3 |
| `crates/session-protocol` | `pacer-session-protocol`: generated interactive-session operation types, split from the client schema under CRATE-3 |
| `crates/terminal-protocol` | `pacer-terminal-protocol`: generated terminal and host-terminal operation types, split from the client schema under CRATE-3 |
| `crates/task-protocol` | `pacer-task-protocol`: generated task operation types (`task.*` ops), split from the client schema under CRATE-3 |
| `crates/assistant-protocol` | `pacer-assistant-protocol`: generated assistant operation types, split from the client schema under CRATE-3 |
| `crates/mdns` | `pacer-mdns`: the LAN discovery radio's mDNS responder and browser for `_pacer._udp.local.`, IPv4 on one interface, on-link traffic only (SEC-11) |
| `crates/runtime` | `pacer-runtime`: the service's one supervised scheduler for background loops (single-flight ticks on the blocking pool with deadlines, restart backoff, per-loop health in `/health`, `service.status` and `state/background-worker.json`, phased shutdown, the `run/runtime.lock` lease); only `pacer serve` builds one; layer 8 |
| `crates/read-model` | `pacer-read-model`: snapshot composition, task/message/discovery reads, status/context caches and SSE replay semantics; library only until native cutover |
| `crates/server-ops` | `pacer-server-ops`: native operation dispatch for the HTTP and stdio doors; layer 11 |
| `crates/core-stdio` | `pacer-core-stdio`: stdio JSON-RPC door, supervised TypeScript core child, plugin line, secrets and HttpIpc; layer 12. Deleted at S8.1 with `pacer-core-bridge` |
| `crates/server` | `pacer-server`: HTTP, SSE, WebSocket, MCP and embedded app assets; layer 13 |
| `crates/cli` | `pacer-cli`: argv dispatch, core exec, status line, self-repair |
| `crates/pacer` | `pacer`: the binary, start-up and dispatch only |
| `crates/plugin-ops` | `pacer-plugin-ops`: native plugin list/diagnostic/UI-list/settings reads over the `pacer-js-json` codec; layer 5, target ≤ 5,000 LOC ([ADR 0020](../docs/decisions/0020-native-plugin-read-operations-crate.md)) |
| `crates/plugin-capabilities` | `pacer-plugin-capabilities`: native capability brokers for plugin calls (broker, transfers, native read/process/HTTP/bundle/duplex/hosts/worktree/run/remote/Orca effects) over `pacer-plugin-host`'s call authority; layer 5, budget ≤ 7,500 LOC ([ADR 0026](../docs/decisions/0026-native-plugin-capability-crate.md)) |
| `crates/sessions` | `pacer-sessions`: session framing, protocol negotiation, viewer/delivery controller, recording reader/writer, run reads, reports, secrets and terminal launchers; layer 3, budget ≤ 5,000 LOC, no heavy deps |
| `crates/session-host` | `pacer-session-host`: PTY child process spawning (`portable-pty`), async viewer socket hub (`ViewerHub` parity), socket paths, `pipe_session`, and supervised run directory lifecycle (`start_run`, `stop_run`); layer 5, budget ≤ 2,500 LOC |
| `crates/interactive` | `pacer-interactive`: how an agent runs in a terminal (arguments, probe and session identity, reporting hooks, folder trust, run end, live answers); library for `pacer-runner` and `pacer-task-ops`; layer 6, budget ≤ 2,000 LOC |
| `crates/plugin-sdk` | `pacer-plugin`: Rust plugin SDK |
| `crates/fixtures` | `pacer-fixtures`: Rust conformance fixture plugins |
| `crates/plugin-policy-protocol` | `pacer-plugin-policy-protocol`: generated policy/task-read/event contracts, CRATE-3 area split; standalone and unpublished until SDK adoption |
| `crates/plugin-assistant-protocol` | `pacer-plugin-assistant-protocol`: generated `assistant.reply` and `capability.assistant.tool` plugin types, CRATE-3 area split ([ADR 0028](../docs/decisions/0028-assistant-backends.md)) |
| `crates/plugin-workflow-protocol` | `pacer-plugin-workflow-protocol`: generated `workflow.definitions` plugin types, CRATE-3 area split |
| `crates/plugin-contribution-protocol` | `pacer-plugin-contribution-protocol`: generated `mcpTool.call`, `command.run`, `canvas.check` and `capability.fs.tree.*` plugin types (protocol 1.13.0), CRATE-3 area split |
| `crates/plugin-hosts-protocol` | `pacer-plugin-hosts-protocol`: generated `hostRunner.*` and `capability.hosts.*` plugin types, CRATE-3 area split ([ADR 0016](../docs/decisions/0016-plugin-hosts-protocol-area.md)) |
| `crates/plugin-exec-protocol` | `pacer-plugin-exec-protocol`: generated `executor.*` and `capability.process.*` plugin types, CRATE-3 area split ([ADR 0017](../docs/decisions/0017-plugin-exec-protocol-area.md)) |

Dependency direction: clients → `src/api` → core → adapters. Source: [ADR clients-over-local-service](../docs/decisions/2026-10-16-clients-over-local-service.md).

## Sources of truth

- Constitution: [.project/constitution.md](constitution.md). Decisions and exceptions: [.project/decisions.md](decisions.md).
- Governance and ownership: [GOVERNANCE.md](../GOVERNANCE.md), [.github/CODEOWNERS](../.github/CODEOWNERS).
- Contribution, DCO and release: [CONTRIBUTING.md](../CONTRIBUTING.md), [.github/pull_request_template.md](../.github/pull_request_template.md), [docs/distribution.md](../docs/distribution.md).
- Agent working documents: [AGENTS.md](../AGENTS.md).
- ADRs: [docs/decisions/](../docs/decisions/). Design specs: [docs/specs/](../docs/specs/).
- Protocol: [docs/protocol.md](../docs/protocol.md) (v3, the only protocol served). Generated by `cargo xtask docs` from `docs/templates/` and `crates/server-ops/src/op_catalog.json`.
- Plugin protocol: [docs/plugin-protocol.md](../docs/plugin-protocol.md), generated by `cargo xtask docs` from `docs/templates/` and `docs/plugin-protocol.schema.json`.
- Security: [SECURITY.md](../SECURITY.md), [docs/accounts.md](../docs/accounts.md). Manual testing: [docs/testing/](../docs/testing/).

## Portable skills and completion review

Read `.agents/skills/project-governance/SKILL.md` when starting/resuming work and
`.agents/skills/project-review/SKILL.md` before delivery. Claude adapters under
`.claude/skills/` reference these shared files. No global install is required;
agents without skill discovery follow the paths in `AGENTS.md`.

REPO-10 (amendment 0.10.0, pending maintainer merge; authorized for this setup task)
requires independent scoped review, fixes and final-content re-review. The reviewer
index selects specialist criteria; it does not waive the general review gate.
Recommendations and merge approval remain distinct from required evidence.

Agent work routing: REPO-11 to REPO-14 in [rules/repository.md](rules/repository.md#repo-11-to-repo-14-agent-work-routing) (amendment 0.15.0, pending maintainer merge).

CI job selection: [docs/testing/ci-selection.md](../docs/testing/ci-selection.md), amendment 0.11.0 (pending maintainer merge). Local validation rules remain applicable.

## Commands

These come from the configuration listed in Source. None were run while this index was written.

| Purpose | Command | Source |
|---------|---------|--------|
| Install | `bun install --frozen-lockfile` | CONTRIBUTING.md, ci.yml |
| Typecheck | `bun run typecheck` (`tsc --noEmit && tsc -p app`) | package.json |
| Test | `bun run test` (pins `TZ=Asia/Ho_Chi_Minh`; plain `bun test` gives unreliable date results) | package.json, CONTRIBUTING.md |
| UI policy and PR evidence | `bun run ui:check` | scripts/ui-check.ts; ci.yml |
| Local PR evidence preflight | `bun run ui:ready --pr <number> --ready` (or `--event <path>`) | [UI readiness procedure](rules/ui.md#ui-review-readiness-procedure); scripts/ui-ready.ts |
| Build binary | `bun run build` | package.json |
| Rebuild generated assets | `bun run app:build`, `cargo xtask gen`, `cargo xtask docs`, `cargo xtask ts-types --out packages/view-model/src/wire/protocol.generated.ts` | package.json, CONTRIBUTING.md |
| Plugin protocol docs | `cargo xtask docs` | CONTRIBUTING.md |
| Release | `bun run release:prepare <x.y.z>` → PR `chore: release x.y.z` → dry-run dispatch → tag `v<x.y.z>` | CONTRIBUTING.md |
| Desktop | `cargo test --offline`; `bunx tauri build --no-sign` (in `desktop/`) | desktop/README.md |
| Rust build | `cargo build --workspace` | ci.yml, CONTRIBUTING.md |
| Rust test | `cargo test --workspace --locked` (also in the rust CI job) | ci.yml, CONTRIBUTING.md |
| Generate Rust code | `cargo xtask gen` (`cargo xtask gen --check` verifies it is fresh) | ci.yml, rules/rust.md |
| Crate sizes | `cargo xtask loc` (`cargo xtask loc --check` in CI) | ci.yml, rules/rust-crates.md |
| Crate layers and heavy deps | `cargo xtask deps` | ci.yml, rules/rust-crates.md |
| Live validation | `bun run live up`, then drive the surfaces, `bun run live report`, `bun run live down --keep` | docs/testing/live-validation.md |

There is no lint or format command; `.editorconfig` is the only style config.

## Rule index

| Aspect | Applies to | Canonical rules/source | Status |
|--------|------------|------------------------|--------|
| Architecture | `src/plugins/**`, `plugins/**`, `src/**`, `app/**`, `desktop/**`; any new capability or surface | [rules/architecture.md](rules/architecture.md) | Established, plus proposals |
| API & protocol compatibility | `src/api/**`, `src/serve/**`, `src/mcp/**`, `docs/protocol*.md`, any client reading the API | [rules/api-protocol.md](rules/api-protocol.md) | Established |
| Security & secrets | `src/serve/**`, `src/endpoints/**`, `src/remote/**`, `src/exec/**`, `src/supervisor/**`, `src/session/**`, `src/install/**`, `src/update/**`, `desktop/**`, CI workflows, `src/plugins/**`, `src/identity/**`, `src/discovery/**` | [rules/security.md](rules/security.md) | Established, plus proposals |
| TypeScript & testing | `src/**`, `app/**`, `test/**`, `scripts/**` | [rules/code-and-testing.md](rules/code-and-testing.md) | Established, plus proposals |
| UI & accessibility | `app/**`, `src/dashboard/**`, `src/render/**`, `desktop/**` | [rules/ui.md](rules/ui.md) (visual craft UI-8–18; shared foundation/evidence UI-19–25; compact density UI-26; spacing ownership UI-27) | Established (spec), plus proposals |
| Release & distribution | `package.json` version, `CHANGELOG.md`, `scripts/release*`, `.github/workflows/release.yml`, `.github/workflows/nightly.yml`, `npm/**`, `desktop/` versions | [rules/release.md](rules/release.md) | Established |
| Repository hygiene & docs | all tracked files, commits, PRs, `docs/**` | [rules/repository.md](rules/repository.md) | Established, plus proposals |
| Rust crate structure & size | `Cargo.toml`, `crates/**`, `plugins-rs/**`, `xtask/**` | [rules/rust-crates.md](rules/rust-crates.md) (CRATE-1 to CRATE-11) | Established |

## Reviewer index

The human approver for every merge is @lamtuanvu. Adopted amendment 0.4.0 requires UI/accessibility and QA evidence for UI-affecting changes. Amendment 0.10.0 adds the general REPO-10 review gate on maintainer merge; it is authorized for the current setup task. The roles below identify specialist criteria. Recommendations remain advisory, while review execution and established-rule compliance follow the applicable evidence gates. Reviewers cannot grant approval or exceptions.

| Reviewer | Triggers | Definition | Role and gate |
|----------|----------|------------|---------------|
| Architecture | New surface or capability; changes across `src/api` ↔ core ↔ clients; new ADR; a new Rust crate, a crate dependency, or a crate past 8,000 LOC (CRATE-1) | [reviewers/architecture.md](reviewers/architecture.md) | Advisory |
| Protocol compatibility | `src/api/**`, `src/serve/**`, `docs/protocol*.md`, client API reads | [reviewers/protocol-compat.md](reviewers/protocol-compat.md) | Advisory |
| Security | Paths in the security rule; new subprocess, network, file-permission or secret handling | [reviewers/security.md](reviewers/security.md) | Advisory |
| QA & tests | Any behavior change in `src/`, `app/` or `desktop/` | [reviewers/qa.md](reviewers/qa.md) | Advisory; UI-affecting changes require a report under amendment 0.4.0 |
| UI & accessibility | `app/**`, TUI rendering, desktop shell | [reviewers/ui-accessibility.md](reviewers/ui-accessibility.md) | Required UI evidence report under amendment 0.4.0; human approves merge |
| Release | Version bumps, CHANGELOG, release scripts and workflows, distribution packages | [reviewers/release.md](reviewers/release.md) | Advisory |

Docs-only changes need just the repository rule, plus the protocol reviewer when `docs/protocol*.md` changes.

Plugin policy admission and task mutation locks: [decision](../docs/decisions/0015-policy-admission-and-task-mutation-locks.md).
