# ADR 0036 — Rust by design: a clean build with one cutover

Date: 2026-12-09

Status: Proposed. In force only when the maintainer merges it. The maintainer accepted the direction on 2026-12-08 ("Yes, clean build") and made seven decisions that day, recorded in [decisions.md](../../.project/decisions.md). Constitution amendment 0.30.0 carries the rule changes below.

Source: [core loop design](../specs/2026-12-09-core-loop-design.md) (the first slice, which this ADR's method produced).

## Context

pacer's product logic is being rewritten from a TypeScript core to Rust ([ADR 2026-10-19](2026-10-19-plugin-host-and-rust-strangler.md), [ADR 0004](0004-rust-front-door-and-coexistence.md)). The direction is fixed. The method used so far is a strangler: port operation by operation, keep the TypeScript core running beside the Rust front door, and require the Rust behaviour to match TypeScript (RUST-7). Measured on `main` on 2026-12-08:

| Measure | Value |
|---|---|
| TypeScript core | 125,000 lines (23,000 when the port was decided) |
| Rust | 162,000 hand-written lines, plus 116,000 generated protocol-type lines |
| Operations fully owned by Rust | 74 of 301 |
| Operations split between Rust and TypeScript by input ("selective") | 162 |
| CLI commands native | 7 forms of about 73 |
| Background loops in Rust | 3 of about 18; none of the task loops |
| TypeScript that can be deleted today | 0 lines |
| Private bridge routes between the two runtimes | 63 |

Four causes:

1. **Wide, not deep.** 236 operations were touched and 74 finished. No part of the TypeScript core can be switched off, so no slice of work pays off.
2. **Parity as the goal.** RUST-7 makes TypeScript the specification, including its accidents. Reviews compare line by line, and "native" often means a Rust wrapper that calls back into TypeScript.
3. **A moving target.** `src/` received as many commits as `crates/` every week while the port ran.
4. **A tangled core.** The TypeScript `core` directory imports 37 directories and is imported by 40, so a port inherits the tangle instead of a design.

Writing Rust is not the slow part: the hand-written Rust above was produced in seven weeks. The slow part is keeping two runtimes correct together at every step, and shipping each step in a release beside a paired TypeScript core with a rollback.

## Decision

**Build the Rust product to completion on one branch (`rust/build`), against the existing `/v3` client protocol and the on-disk formats, and cut over once.** `pacer` becomes one Rust binary that does the product's job with no TypeScript process running.

### Six method rules

1. **Capability slices, depth first.** Work is organised by product capability, not by operation. A slice owns its operations for every input and caller, its CLI commands, its loops and its storage. One slice finishes before the next starts on the same code.
2. **Intent first, written down.** Each slice starts with a behaviour spec in `docs/specs/`: what the capability does, its protocol surface, its on-disk state, its failure behaviour, and a **drop list** of TypeScript behaviours deliberately not carried over, each with its user-visible effect. TypeScript is a reference to read, not a contract to match.
3. **Black-box acceptance.** A slice is accepted by tests that drive the real binary through the client protocol, the CLI and the files it writes, plus live validation (CT-11). The same tests can run against the TypeScript product to find differences; each is triaged once (keep, drop, bug) and recorded in the spec. Parity tests are a discovery tool, not a merge gate.
4. **Core-off is the gate.** A slice exits when its acceptance suite passes with the TypeScript core disabled, the TypeScript for it is deleted in the same change, and its bridge routes are gone. CI counts, per slice, the selective operations, bridge routes, commands that exec the core and loops still in TypeScript. They reach zero for the slice and never rise elsewhere.
5. **Freeze what is being rewritten.** When a slice starts, its TypeScript accepts only fixes for shipped defects. New behaviour for that capability is written in Rust. After the core-loop slice lands, no new capability starts in TypeScript.
6. **Design, then reuse.** Existing Rust is used where it fits the slice's design and removed where it does not. A crate with no runtime caller is not evidence of progress.

REPO-10 stays: one independent review per slice against its spec and acceptance suite.

### The slices

| Slice | Capability |
|---|---|
| S0 | Foundations for the method: the core-off switch, the per-slice gate, the black-box harness, the app no longer importing `src/`, the schema source moved to Rust, `/v2` removed |
| S1 | Core loop: config and strategy, usage and status, routing and classification, delegate and dispatch lifecycle, task store, queue drain, attempt runner, supervision, review, event pump |
| S2 | First-party adapters in Rust; the native plugin owner as the only owner |
| S3 | The CLI: every command native |
| S4 | Install, setup, doctor, uninstall, service, self-update and desktop update |
| S5 | Sessions, terminal and takeover; messaging; attention and notifications; remote hosts; machines and discovery; MCP |
| S6 | Workflows, assistant, canvas |
| S7 | The terminal dashboard (rewrite on the Rust view model, or retire; undecided) |
| S8 | Remove TypeScript: delete `src/`, `pacer-core`, the bridges and the parity suite; one-binary release |

S2, S3 and S4 may overlap S1's later half once S1's store and task lifecycle settle. S5 sub-slices are independent of each other. S6 waits for S1 and S2. No two slices write the same crate at once.

### One cutover, no rollback path

- No intermediate hybrid releases: no new selective operations, no new bridge routes. Releases from `main` during the build carry TypeScript defect fixes only.
- Acceptance is core-off on the whole product, then a period of daily use on a separate home, then one release that ships a single binary.
- **There is no rollback path to a TypeScript release.** The maintainer decided on 2026-12-08: "no rollback. go forward". The Rust store imports the TypeScript task files once at first start and never writes them again ([SQLite task-store ADR](2026-10-19-sqlite-task-store.md), amended by A5 below). `/v3` and the `$PACER_HOME` formats stay readable going forward (P4).

### Adapters behind traits

First-party usage readers, agent drivers (executor launch), the classifier and the notifier are Rust traits implemented in the binary (amendment A2). The subprocess plugin protocol stays for plugins that live outside this repository, served by the native plugin owner. Policy adapters are never compiled in, and the host never supplies a permissive default for them: with a policy plugin installed and no way to run it, closed mode fails closed and open mode warns (decided 2026-12-08). Compiled-in adapters are host code under the SEC rules and hold no plugin grants.

### Agent harnesses are driven over structured protocols

The maintainer decided on 2026-12-08: "use claude sdk, codex server, ACP for interacting with agent harness". Delegated attempts run through an `AgentDriver` over the Claude Code stream-json control protocol (what the Claude Agent SDK wraps), the Codex app-server, or the Agent Client Protocol (ACP). There is no terminal on the task path. Human attach and takeover become protocol client views (slice S5). A harness with none of the three protocols is excluded by default; the `agy` executor is the open case (undecided, recorded in decisions.md).

### Amendments

Constitution amendment 0.30.0 proposes:

- **A1** replaces RUST-7 with design-led ports and explicit FIX and DROP lists. A drop list may not remove a SEC-* or API-5 control without its own amendment.
- **A2** amends P13 and ARCH-12 for compiled-in first-party adapters, as above.
- **A3** adds a scoped RUST-3 exception for the gated `posix_spawn` attempt launch.
- **A4** adds a scoped SEC-5 exception for the acceptance check that the delegating caller authors.
- **A5** amends the SQLite task-store ADR: the JSON write-through of D3a ends at cutover; one-time import.
- **A6** supersedes [ADR 2026-10-28](2026-10-28-interactive-default-launch.md) (interactive default launch) for delegated attempts only, in favour of structured drivers. Its conversation and takeover parts stay until the sessions slice (S5) decides. The scoped SEC-1 exception for Claude folder-trust and MCP-answer pre-approval (`.claude.json`) is proposed withdrawn for delegated attempts only.

## Consequences

- A smaller, faster product: a ~26 MB Rust binary instead of today's 113 MB download, no Bun processes (the plugin children alone were recorded at ~59 MB each, up to seven), and one process start per command instead of two. The release-size and idle-memory figures are measured against the v0.22.0 baseline at S8.
- Behaviour may differ from the TypeScript product wherever a slice's spec says so. A user-visible difference is a listed FIX or DROP with an effect, never an accident. Reviews check the spec and acceptance suite, not line-by-line parity.
- Users of the TypeScript release cannot move back after cutover. The first-cutover home is the maintainer's own, tried on a separate home first.
- `main` takes TypeScript defect fixes only during the build, and `rust/build` merges `main` weekly. Urgent feature work in a frozen area waits or is written in Rust.
- The 162 selective operations each become fully native inside their slice. No new one is added.
- The schedule is judgement, not a commitment. The first measured number is how long S1 takes, and later slices are re-estimated from it.
- ARCH-15 and ARCH-16 (proposed, amendment 0.16.0) describe forwarding and coexistence with the TypeScript core. They apply only to capabilities whose slice has not started: once a slice starts, its capability is no longer forwarded or shared with the TypeScript core. This ADR does not otherwise change them.
- CT-11 and REPO-10 are unchanged. A slice that changes runtime behaviour passes live validation core-off before it is called done.

## What this supersedes

- **The strangler and parity approach.** The 2026-10-19 and 2026-10-20 definitions of milestones M2 ("forward table empty") and M3 are replaced by slices S1 to S8 and the core-off gate. The strangler ADRs ([2026-10-19](2026-10-19-plugin-host-and-rust-strangler.md), [2026-10-20](2026-10-20-rust-front-door-and-coexistence.md)) keep their plugin-host decisions; only their migration method is superseded.
- **The breadth-first ledger as the completion measure.** The M2 operation ledger (`docs/testing/m2-ledger.md`) stops measuring completion. It becomes the data of the per-slice gate and is deleted with the parity suite at S8.
- **The CT-11 library exception of 2026-11-01** ([decisions.md](../../.project/decisions.md), Exceptions). It let Rust library code with no runtime caller merge with its behaviour UNVERIFIED. Under rule 6 a crate with no runtime caller is not progress, and under rule 4 a slice is accepted only core-off. The exception stops applying to new work when this ADR is accepted.
- **RUST-7**, replaced by A1.
