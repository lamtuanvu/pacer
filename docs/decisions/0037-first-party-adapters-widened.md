# ADR 0037 — Compiled-in endpoints, planners and the SSH host runner

Date: 2026-12-10

Status: Proposed. In force only when the maintainer merges it. Nothing in this proposal is adopted by being written, reviewed or referenced from a spec. It extends amendment 0.30.0 (proposed, ADR 0036), so it is meant to be merged after that amendment, or folded into it.

Source: [plugins, accounts and first-party adapters design](../specs/2026-12-10-plugins-accounts-adapters-design.md); the maintainer's decisions B1 (reduced extension points) and B5 (planner adapters built with agent-connect), accepted on 2026-12-09.

## Context

Amendment 0.30.0, A2 lets four kinds of first-party adapter be compiled into the Rust host: usage readers, agent drivers, the classifier and the notifier. The Rust build also compiles in three more, because the plugin processes that provide them today have no user other than pacer itself:

| Kind | What it is | Why it is not a plugin any more |
|---|---|---|
| Endpoint adapter | Key store, endpoint state, the OpenCode config render, model discovery, the endpoint test task | Only the first-party endpoint plugin used the endpoint point. Keys must reach the agent as `PACER_KEY_<NAME>` through the host's process layer (SEC-2) |
| Planner adapters | Installing and removing pacer's MCP entry, skills and hooks in four agent CLIs' own configuration | Only `agent.*` and setup call them. They write other tools' files under the agent-connect transaction (SEC-1, SEC-7) |
| SSH host runner | Fixed remote scripts, probe, upload, stream, fetch over `ssh` | Only remote hosts use it. It is a spawn site under SEC-5 and SEC-6 |

Without the widening, A2 would make these three compiled-in kinds a breach of ARCH-12 and P13 as amended.

## Decision

Proposed amendment 0.31.0 (the next free number after 0.30.0). Text to add to the constitution as a new amendment section, and to the rule rows below:

> **Amendment 0.31.0 — three more first-party adapter kinds.** Proposed; adopted only by the maintainer merging this amendment PR. It changes amendment 0.30.0, A2, and nothing else in it.
>
> - **X1 — A2 widened** ([rules/architecture.md](rules/architecture.md)). The first-party adapter kinds named in A2 gain three: endpoint adapters, planner adapters and the SSH host runner. They may be compiled into the Rust host behind the same traits that serve plugins. The A2 conditions apply to them unchanged: they are host code reviewed under the SEC-* rules, they hold no plugin grants, and the no-fallback rule applies per adapter.
> - **X2 — what the plugin protocol offers.** For these three kinds, and for executor, remote caller and agent-session adapters, which are already compiled in or replaced by drivers, a plugin from outside this repository cannot provide the adapter. The host refuses a manifest that declares one of those extension points at load, with a message naming it. The same refusal covers the assistant and diagnostic points and the capabilities run, remote, worktree, orca, duplex, hosts and bundle (decisions B1 and B11). The protocol schema is not changed and no protocol major is needed (ARCH-14). **The maintainer is asked to confirm this reading of ARCH-14:** points and capabilities that are valid under protocol 1.13.0 are refused at load rather than removed from the schema.
> - **X3 — extra review duties.** An endpoint adapter change is reviewed under SEC-2 (keys), SEC-5 (spawn) and SEC-7 (modes). A planner adapter change is reviewed under SEC-1 (never read or copy another tool's credentials) and SEC-7, and its tests run in a temporary `HOME`. An SSH host runner change is reviewed under SEC-5 and SEC-6, and a live remote test still needs the maintainer's separate approval.
> - **Unchanged.** Policy (`policy.*`) adapters are never compiled in and the host never supplies a permissive default for them. P4, SEC-1 to SEC-16, API-5, CT-11, REPO-10 and the maintainer's merge authority are not relaxed. Routing, strategy and the pacing engine stay in the host.

### Rule row edits (for the amendment PR)

| File | Change |
|---|---|
| `.project/rules/architecture.md`, ARCH-12 | After the 0.30.0 sentence, add: "**Proposed (amendment 0.31.0, X1):** endpoint adapters, planner adapters and the SSH host runner join the kinds that may be compiled in. Outside plugins cannot provide them; the host refuses such a manifest at load." |
| `.project/constitution.md`, P13 | In the 0.30.0 sentence, replace "usage readers, agent drivers, the classifier and the notifier" with "usage readers, agent drivers, the classifier, the notifier, endpoint adapters, planner adapters and the SSH host runner". Add the amendment 0.31.0 section and bump the status line and version to 0.31.0 |
| `.project/decisions.md` | Add a log row (below) |
| `.project/rules/security.md` | No text change. SEC-1, SEC-2, SEC-5, SEC-6 and SEC-7 are cited by X3 |

### Decisions log row (for `.project/decisions.md`)

| Date | Decision | Rules affected | Decided by | Source |
|---|---|---|---|---|
| 2026-12-10 | Proposed amendment 0.31.0 with ADR 0037: widens amendment 0.30.0 A2 so endpoint adapters, planner adapters and the SSH host runner may be compiled into the Rust host; outside plugins cannot provide them (refused at manifest load, no protocol major). Policy adapters are still never compiled in | P13; ARCH-12; amendment 0.30.0 A2 | @lamtuanvu (decisions B1 and B5 accepted 2026-12-09; adoption on merge) | [ADR 0037](0037-first-party-adapters-widened.md); [adapters design](../specs/2026-12-10-plugins-accounts-adapters-design.md) |

## Alternatives rejected

- **Keep the three as bundled plugins.** Needs the plugin owner, the Core bridge and a Bun or Rust child process for code only pacer calls. It keeps the heaviest capabilities (run, remote, worktree, hosts) alive for no outside user.
- **Open the protocol points to outside plugins.** An outside endpoint, planner or host-runner plugin would hold keys, edit other tools' files or reach remote machines under grants only. That is the risk A2 limits for first-party code and is not wanted for third-party code.
- **Remove the extension points from the schema.** Needs a protocol major under ARCH-14. Refusal at load gets the same effect without a bump.

## Consequences

- S2.1, S2.10 and S4.4 may not merge code that compiles in these kinds before this proposal is merged (or folded into amendment 0.30.0).
- `plugin.list` shows these adapters as read-only built-in rows (decision B3). A person cannot disable them.
- A feature that an outside author wants in these three areas is an issue against pacer, not a plugin.
- Rolling back is a new amendment; there is no TypeScript release to return to (amendment 0.30.0).
