# pacer Constitution

Status: Amendment 0.30.0 (Rust by design: RUST-7 replaced, compiled-in adapters, two scoped exceptions, two ADR changes) proposed; the maintainer accepted its direction on 2026-12-08; it is in force only when its PR is merged; amendment 0.28.0 (canvas frame and SEC-8 amendment) proposed; amendment 0.27.0 (revive the Orca panel) proposed; amendment 0.26.0 (product core values: V1–V3) proposed; amendment 0.25.0 (workflow frame: API-5b run grant and ADR 0011 run-participant changes) approved by the maintainer on 2026-11-20, adopted on merge; amendment 0.24.0 (release builds only; validation post-merge) proposed; amendment 0.23.0 (general tests on Linux, macOS-specific tests on macOS) proposed; amendment 0.22.0 (nightly update channel) proposed; amendment 0.21.0 (release from a pinned tag) proposed; amendment 0.20.0 (focused CI) proposed; amendment 0.19.0 (desktop UI delivery) proposed; amendment 0.17.0 (paired machines) proposed; amendment 0.16.0 (Rust front door and coexistence) proposed; amendment 0.15.0 (agent work routing) proposed; amendment 0.14.0 (scoped work delegation) proposed; amendment 0.13.0 (UI readiness procedure and preflight) proposed; amendment 0.12.0 (spacing ownership) proposed; amendment 0.11.0 (affected-area CI selection) proposed; amendment 0.10.0 (portable skills and mandatory project review) proposed; amendment 0.9.0 (compact UI density) proposed; amendment 0.8.0 (plugin system: P13–P15) proposed; amendment 0.7.0 (Rust crate structure and size rules) proposed; amendment 0.6.0 (automated releases) proposed; established rules remain in force. The maintainer adopts the amendment by merging its PR. Amendment 0.18.0 (Orca executor extraction) was adopted on 2026-10-31 by merging #523; amendment 0.5.0 on 2026-10-20 by merging #209; amendment 0.4.0 on 2026-10-19 by merging #193. | Version: 0.30.0 | Updated: 2026-12-09
Decision authority: the single maintainer, @lamtuanvu ([GOVERNANCE.md](../GOVERNANCE.md), [.github/CODEOWNERS](../.github/CODEOWNERS)). AI reviewers give advice; they do not approve.

## Purpose and scope

pacer routes and paces AI coding work across subscription budgets. A planner agent plans and reviews. pacer delegates execution to executor agents (Codex, OpenCode endpoints and others), tracks usage and pace per account, and supervises delegated runs. Delegated runs can execute locally, in Orca worktrees, on SSH remote hosts or on paired pacer machines. See [README.md](../README.md) and [docs/specs/2026-10-11-pacer-design.md](../docs/specs/2026-10-11-pacer-design.md).

In scope:
- The `pacer` CLI and the local service (`pacer serve`), with its HTTP, SSE, WebSocket, stdio JSON-RPC and MCP APIs.
- Usage readers, routing and pacing, task supervision, and remote runners.
- The thin clients: the web app and tray popover, the TUI, and the Tauri desktop shell. Orca remains a supported execution host (Orca worktrees and terminals), not a client surface.
- Planner hook and config installers, plus distribution through GitHub releases, npm and Homebrew.

Out of scope (established):
- Reading or copying the native credentials or Keychain entries of planner and executor tools ([docs/accounts.md](../docs/accounts.md)).
- Running free-form text in a shell from an API operation ([docs/protocol.md](../docs/protocol.md)).
- Installing pacer or Bun on remote hosts ([ADR remote-hosts-ssh](../docs/decisions/2026-10-15-remote-hosts-ssh.md)).
- Assuming a particular planner or host.

External constraints:
- The repository is public and licensed Apache-2.0.
- Runtimes are Bun ≥ 1.4.2 and the Rust toolchain pinned for `desktop/`.
- Supported platforms are macOS and Linux, on arm64 and x64.

## Core values

Proposed (amendment 0.26.0); adopted when the maintainer merges it. pacer aims to be a product people can rely on every day. These three values come first in deciding what to build, ship and fix. A change that works against one of them should say why. Until a rule adopts a value's commitments, reviewers report value findings as advisory, not blocking.

| ID | Value | What it commits pacer to |
|----|-------|--------------------------|
| V1 | **Efficient, and in control of the machine.** pacer is a lean engine that runs agents fast while keeping CPU, memory and disk use low. It takes a controlled share of the computer, so delegated work keeps flowing without thrashing the machine. | Measure the resource use of the service, of each task (its processes, worktree, logs and caches) and of the whole installation, and show it in each task's view and in an application-wide view. Keep configurable limits per task and per installation. The queue and dispatcher treat free machine capacity as a dispatch input: when headroom runs low, new work waits with a visible reason instead of starting. Reclaim what is safe automatically (orphaned processes, expired logs and caches, worktrees of settled tasks once their retention ends). Show what is reclaimable so the user can clean it up by hand. Never delete unreviewed work or uncommitted changes. Performance-sensitive changes bring before/after measurements; which paths count is part of OD-14. |
| V2 | **Dispatch is the core, and work never silently stalls.** pacer sends each task to the right executor, reliably and at the lowest token cost that does the job. | Every task in a non-terminal state has a visible reason (queued for budget, waiting for resources, running, waiting for an answer, waiting for review) and a liveness signal. When there is no progress within a bound, pacer acts: it nudges the executor, tells the caller, resumes or re-routes, and as a last resort fails the task with a reason. A task stuck forever, or running forever with neither the caller nor the executor told, is treated as a defect to fix. Service restarts, upgrades and crashes reattach to running work or settle it; they never orphan it. Dispatch weighs executor eligibility, budget, machine resources (V1) and token cost. It prefers resuming in place to starting over and the smallest capable model to a larger one, and it avoids blind retries that burn tokens. |
| V3 | **Seamless across machines.** Developers run work on several machines. pacer makes that one system, aiming at a developer who drives everything from a phone or tablet and delegates to laptops, desktops, servers and cloud VMs. | pacer (the host and its plugins, under P13 and SEC-11 to SEC-16) handles discovery, pairing, connectivity over LAN and WAN, reconnection and setup, with no manual port, tunnel or firewall work. A task behaves the same on every host: V1 resource accounting and V2 liveness apply per host and show in every client. A network drop delays work but never loses it. The task stays owned by the machine that runs it (amendment 0.17.0). Remote reach is authenticated and encrypted, as SEC-12 and SEC-13 require. V3 doesn't relax P5, P6 or SEC-11 to SEC-16; a new remote access path needs its own amendment. |

Security rules (P5, P6, SEC-*) are never traded for a value. Beyond them, when values conflict, no lost work (V1, V3) and no silent stall (V2) come first, then machine health (V1), then cross-machine reach (V3), then convenience. Plans, specs and reviews are encouraged to name the value a change serves and how its effect on the others was checked.

## Principles and boundaries

| ID | Agreement | Applies to | Evidence/source | Status |
|----|-----------|------------|-----------------|--------|
| P1 | `pacer serve` owns all work. Every surface (CLI, TUI, web/tray, desktop) is a thin client of the versioned API. A missing capability is first added to the core and exposed as an operation or event. | `src/`, `app/`, `desktop/` | [ADR clients-over-local-service](../docs/decisions/2026-10-16-clients-over-local-service.md) D1–D2 | Established |
| P2 | Operations must be safe with several clients at once. Concurrent conflicting changes return a `conflict` error. | `src/api/`, `src/serve/` | same ADR | Established |
| P3 | Neither the planner role nor the host is fixed. Nothing may hard-code Claude as the planner or Orca as the host. | all | same ADR; [ROADMAP.md](../ROADMAP.md) | Established |
| P4 | The protocol stays backward compatible. Additive fields need no version bump, and clients ignore unknown fields. Removing or renaming a field needs a major protocol bump, and the previous major is still served for one pacer minor release. | `src/api/`, `docs/protocol*.md` | [docs/protocol.md](../docs/protocol.md) | Established |
| P5 | Secrets are handled by reference. Native tool credentials are never read or copied. Endpoint keys never appear in config, logs, events or API results. | `src/endpoints/`, `src/usage/`, `src/remote/`, `src/install/` | [docs/accounts.md](../docs/accounts.md), [SECURITY.md](../SECURITY.md) | Established |
| P6 | The local service binds only to loopback and authenticates every request. Write requests also need Origin plus `X-Pacer-Client`. There is no CORS. | `src/serve/`, `app/`, `desktop/` | [ADR app-web-ui](../docs/decisions/2026-10-15-app-web-ui.md), [docs/protocol.md](../docs/protocol.md) | Established |
| P7 | Retired (0.5.0). Was: the Orca plugin panel only shows information. The Orca plugin is removed. **Proposed Orca panel revival (amendment 0.24.0):** an Orca panel plugin is built again, scoped to one `status` bar item and one sidebar `panelTab`, and `pacer plugin install`/`update`/`status`/`uninstall` are revived ([ADR revive-orca-panel](../docs/decisions/2026-11-19-revive-orca-panel.md)). | — | [ADR retire-orca-plugin](../docs/decisions/2026-10-20-retire-orca-plugin.md) | Retired (0.5.0) |
| P8 | `src/core` never imports the Orca execution adapter or `plugins/pacer-exec-orca`; Orca execution is reached through host-neutral executor interfaces. | `src/`, `plugins/` | `test/core-boundaries.test.ts`; [ADR 0018](../docs/decisions/0018-orca-terminal-worker-executor-extraction.md) | Established (0.18.0) |
| P9 | The repository is public. Agent working files stay under the untracked `.work/`. Tracked files hold no machine-specific paths and no personal emails. | all tracked files | [AGENTS.md](../AGENTS.md) | Established |
| P10 | Contributions are signed off under the DCO and use Conventional Commit PR titles. PRs are squash-merged. | all PRs | [CONTRIBUTING.md](../CONTRIBUTING.md), `.github/workflows/pr-title.yml` | Established |
| P11 | Generated artifacts (protocol docs, embedded app assets, design tokens) are committed fresh, and tests fail when they are stale. | `scripts/`, `src/app/assets.generated.ts`, `docs/protocol*.md` | CONTRIBUTING.md, `test/api-protocol-doc.test.ts` | Established |
| P12 | Durable architectural choices are recorded in `docs/decisions/`. | design changes | [GOVERNANCE.md](../GOVERNANCE.md) | Established |
| P13 | The host is minimal. Every capability a plugin could provide is a plugin against the versioned plugin protocol; bundled reference plugins are the open implementations, and the host never falls back to a built-in once an adapter is extracted. **Proposed Rust front-door addition (amendment 0.16.0):** From M1, the host entry point is a Rust binary; the TypeScript core runs as its child during M1/M2 until M2 completes ([ADR 0004](../docs/decisions/0004-rust-front-door-and-coexistence.md)). **Proposed first-party adapters (amendment 0.30.0):** usage readers, agent drivers, the classifier and the notifier may be compiled into the Rust host behind the traits that serve plugins; policy adapters never are ([ADR 0038](../docs/decisions/0038-rust-by-design-clean-build.md)). | `src/plugins/`, `plugins/`, adapters | [ADR plugin-host-and-rust-strangler](../docs/decisions/2026-10-19-plugin-host-and-rust-strangler.md) D1–D2 | Established |
| P14 | The plugin protocol is versioned under the same compatibility rule as the client protocol (P4) and generated from zod schemas with a freshness test (P11). | `src/plugins/protocol.ts`, `docs/plugin-protocol*.{md,json}` | same ADR | Established |
| P15 | The host never checks entitlements. A commercial plugin verifies its own license and reports status through `entitlement.report`; `tier` is informational. | `src/plugins/` | same ADR D3–D4 | Established |

## Scoped conventions and ownership

Canonical rule and reviewer index: [.project/context.md](context.md).
The maintainer owns every path (`* @lamtuanvu`). The dependency direction is: clients → API (`src/api`) → host core (`src/core`, `src/engine`, `src/tasks`, …) → plugin protocol (`src/plugins`) → plugins (`plugins/`, installed plugins). Adapters not yet extracted stay under the core until their sub-project moves them.

## Validation and review agreements

Established checks, run in CI on every PR and on pushes to `main` ([.github/workflows/ci.yml](../.github/workflows/ci.yml)):
- `bun run typecheck`, `bun run test` and `bun run build`, on ubuntu. Amendment 0.23.0 (proposed) runs only the macOS-specific tests on macOS.
- Amendment 0.4.0 adds `bun run ui:check` to the same CI job: every authored app TS/TSX/CSS subtree, including shell, terminal and tray, is checked without a violation baseline.
- Gitleaks over the full history.
- CodeQL for JS/TS.
- The Conventional Commit PR title check.

Established before a release:
- `release.yml` verifies that the tag matches `package.json` and smoke-tests every native binary. The full CI suite and the M1 gate against the built release artifacts run post-merge on `main` in CI, not on the release commit (amendment 0.24.0, proposed). Prepare release refuses to tag a commit unless a completed, successful post-merge CI push run on `main` exists for it with every required job green.
- Live tests on remote hosts need separate maintainer approval (ADR remote-hosts-ssh).

The maintainer's approval is the merge decision. Reviewers identify violations and evidence; they cannot approve a merge, grant an exception or accept an amendment.

**Amendment 0.4.0 — mandatory UI compliance and review evidence (adopted 2026-10-19 by merging #193):**

- A UI-affecting change (web/tray, TUI/status rendering or desktop presentation) must include an implementer compliance report against UI-1–UI-25, with applicable rule IDs, component/catalog and provenance changes, command results and evidence locations. Mark non-applicable rules with a reason.
- Independent UI/accessibility and QA reviewer reports are required evidence before the maintainer merges a UI-affecting change. They name the reviewed base/head and governance version, actual checks/evidence, unresolved findings with severity/remedy, and every **UNVERIFIED** surface or behavior. A checkbox or a statement that a review ran is not a report.
- UI-18 screenshots and CT-11 live evidence remain required for their applicable scopes. Missing reports, unresolved required-rule violations, FAIL or UNVERIFIED required behavior block a claim of completion and must be resolved before merge, unless the maintainer records a scoped, expiring exception in decisions.md. Reviewer recommendations remain advisory; required evidence and established-rule compliance are mandatory.
- CI enforces source/token/import checks and tests of negative fixtures. The PR's UI evidence contract is checked on pull requests with changed UI files; it requires compliance, UI and QA report references and reported verdicts. This checks the report manifest, not the truth of visual evidence: the maintainer examines the linked reports and actual artifacts before merging. CI cannot substitute for browser/native/live validation or human review.
- Draft PRs still require valid current-SHA reports, links and honest PASS/FAIL/UNVERIFIED summaries, while source checks and tests run normally. Passing draft CI does not certify completion. All three report verdicts must be PASS once the PR is ready for review; CI reruns on `ready_for_review` and `converted_to_draft`. Draft status never waives the before-merge evidence requirements above.

Other reviewers remain advisory. This amendment changes no remote branch protection and gives no bot approval authority.

**Amendment 0.5.0 — retire the Orca plugin (adopted 2026-10-20 by merging #209):**

- The Orca plugin (worker, panel, marketplace manifest, `orca-plugin` branch and tags) is removed. The Orca execution backend (`src/exec/orca`, Orca accounts) stays. See [ADR retire-orca-plugin](../docs/decisions/2026-10-20-retire-orca-plugin.md).
- Retired: P7, ARCH-6, UI-5, REL-4, REL-7 and CT-10. Their IDs stay reserved and are not reused.
- Narrowed: P8 and ARCH-4 keep only "`src/core` never imports `src/exec/orca`". P11 and CT-5 no longer cover plugin `dist/` or `plugin:build`. Client lists and Applies-to lines no longer name the Orca panel or `orca-plugin/**`.

**Amendment 0.6.0 — automated releases (proposed; adopted only by the maintainer merging this amendment PR):**

- REL-2 now describes the automated flow. The maintainer runs **Prepare release** on `main` (bump `auto`, `patch`, `minor` or `major`). It picks the version from Conventional Commit titles since the last tag, runs `release:prepare`, opens the `chore: release x.y.z` PR, dry-runs that branch and turns on auto-merge only after the dry run passes. When the PR merges, **Release tag** creates the annotated tag `vx.y.z` at the merge commit, which runs `release.yml`. The manual flow stays as a fallback.
- Running Prepare release is the maintainer's merge decision for that release PR. Auto-merge still waits for every required check, and only users with write access can dispatch the workflow. This gives no bot approval authority over any other PR.
- UI-24 does not apply to a PR whose UI-scoped changes are only version strings (`"version": "x.y.z"` and `APP_VERSION`). CI verifies every changed line of every UI-scoped file before exempting it; any other UI change in the same PR needs the full reports.
- Release writes use the repository secret `RELEASE_TOKEN`, a fine-grained token scoped to this repository (Contents, Pull requests and Workflows: read and write), because GitHub does not run workflows for `GITHUB_TOKEN` pushes. Tags are never moved, and a version whose tag exists is never re-tagged.

**Amendment 0.9.0 — compact UI density (proposed; adopted by maintainer merge):**

- UI-26 makes compact the desktop default for shared controls and recurring rows.
- The top-bar Delegate is the visual reference; buttons, dropdowns and inputs use shared density tokens. Settings retain shared form density; touch targets and multiline fields retain their useful size.
- Changes belong in shared DS primitives/tokens and layout spacing, with browser geometry and before/after evidence. Existing accessibility and review requirements remain in force.

**Amendment 0.12.0 — spacing ownership (proposed; adopted only by maintainer merge):**

- UI-27 assigns child spacing to shared layout gaps, eliminating compounded browser/child margins and inconsistent grouping of related rows.
- The existing 8px/12px/24px token scale expresses related/content/section spacing; DS owns disclosure geometry and responsive targets.
- Consumer CSS may not override shared layout spacing. Source checks and browser geometry regressions complement the existing UI-18, UI-24 and CT-11 evidence requirements.
- This amendment adds a rule; it grants no validation exception and changes no API or architecture boundary.

## Amendment 0.16.0 — Rust front door and coexistence

Proposed; adopted only by the maintainer merging this amendment PR.

- Extend P13 with the Rust entry point and supervised TypeScript child during M1/M2. Existing minimal-host and plugin constraints remain established; this addition does not claim unfinished plugin extraction is complete.
- Add ARCH-15 and ARCH-16 for public transport ownership, transparent forwarding and durable shared-state protocols. Existing ARCH-13 and ARCH-14 retain their plugin meanings.
- Record native listener transfer, Root-owned immutable helper spawning, paired packaging and the complete-app repair boundary in [ADR 0004](../docs/decisions/0004-rust-front-door-and-coexistence.md). Authenticated private IPC remains permitted; durable state retains the established file/lock and SQLite contracts.
- Adoption records the architecture, not M1 completion, crate publication, release approval or live validation success. CT-11 and all established security, protocol, UI, release and evidence requirements remain in force. Missing required behavior remains FAIL or UNVERIFIED until resolved or covered by a maintainer-recorded scoped exception.

## Workflow choice

No development workflow is mandated. Contributors may use Superpowers, SpecKit, dev-cycle, a custom workflow or direct work. Workflow artifacts follow AGENTS.md: plans and reviews go in `.work/`, specs in `docs/specs/`, ADRs in `docs/decisions/`.
Project context and the applicable rules travel with the chosen workflow's artifacts. This constitution does not require any pipeline.

## Amendment 0.10.0 — portable skills and completion review

Proposed for adoption by maintainer merge; the maintainer explicitly authorized
this setup and review loop for the current task on 2026-10-24.

Repository-local skills under `.agents/skills/` expose governance and project
review without a global installation. `AGENTS.md` references their paths for
agents without discovery; Claude adapters share the same source instructions.

REPO-10 requires independent review of every changed work product before delivery
as complete, resolution of confirmed blockers, affected revalidation and independent
review of fixes against final content. Review evidence lives under `.work/reviews/`
and is summarized in the result and PR. Missing review or unmet required behavior
is incomplete/UNVERIFIED. Specialist selection stays scoped; reviews do not grant
human approval. Existing UI and live validation gates remain unchanged. No new CI
check or remote branch protection is introduced by this amendment.

## Amendment 0.11.0 — affected-area CI

Proposed for adoption by maintainer merge; authorized for the current CI task by
the maintainer on 2026-10-24. The blanket CI list above is scoped by the affected
areas documented in [CI selection](../docs/testing/ci-selection.md). A shared
classifier selects Bun, Rust, e2e, UI evidence and CodeQL jobs. Unknown inputs or
unresolvable diffs select full validation. Required Test check names and their
UI/release evidence gates remain; failures in change detection fail those gates.
Full-history secret scanning and complete release validation remain unchanged.
Scheduled/manual CodeQL remains full; Rust build timings move to affected main
pushes. No branch protection setting or local CT-11 completion rule is relaxed.

## Amendment 0.20.0 — focused CI validation

Proposed; adopted only by the maintainer merging this amendment. Explicitly mapped
CI and workflow-only changes and explicitly mapped source modifications on PRs
run focused tests, typechecks and host artifact smoke checks, while scheduled and
manual CI run full validation. Source mappings retain their affected integration jobs. Unknown
or unresolvable changes select full validation. The Test check names, security
scans, readiness gates, release validation and local CT-11 requirements remain.
Pull requests run the general tests on Linux and, under amendment 0.23.0 (proposed),
the macOS-specific tests on macOS; macOS Rust work, the macOS install/sign-in/delegation
e2e and the Linux service survival check run on main pushes, schedule and manual
dispatch. Both required Test names still report on every PR.
See [CI selection](../docs/testing/ci-selection.md) for the current conservative
mapping and coverage tradeoffs.

## Amendment 0.13.0 — UI readiness procedure and preflight

Proposed for adoption by maintainer merge; authorized for the current task on
2026-10-24. The canonical UI-24 readiness procedure lives in
[rules/ui.md](rules/ui.md#ui-review-readiness-procedure). Governance/review skills
and the PR template link to it; AGENTS.md stays a lean entry point.

Agents preflight prepared/current PR metadata using the shared CI validator,
keep incomplete evidence in drafts, refresh actual reports after revision changes,
and confirm current-head readiness CI before completion. Local source-only
success is not evidence validation. The CLI is read-only and never rewrites
report SHAs or verdicts. Existing report, screenshot, live-validation and scoped
exception requirements remain; no CI or branch protection gate is relaxed.
Stale 0.4.0 proposal labels are corrected to its recorded adoption by #193.

## Amendment 0.14.0 — scoped work delegation

Proposed for adoption by maintainer merge; implementation for the current dispatcher task was explicitly authorized on 2026-10-25. API-5 permits an executor to create and manage child work only through a service-issued grant bound to its running task and attempt. The service derives parent identity and enforces subtree, repository, capability, depth, concurrency and lifetime constraints. A grant never authorizes global operations, self-review or free-form shell execution. Executor sessions without a valid grant remain unable to delegate. This amendment changes no other authentication or protocol compatibility rule.

## Amendment 0.15.0 — agent work routing

Proposed; adopted when the maintainer merges it. It adds REPO-11 to REPO-14 to [rules/repository.md](rules/repository.md#repo-11-to-repo-14-agent-work-routing): delegate execution through pacer as the mode requires, use the smallest capable model tier for work on the planner's side, record the choice in every brief and report, and keep executor state in a sandbox. The rules name no particular planner or vendor (P3). They don't relax REPO-10, CT-11, the UI evidence gates or the maintainer's merge authority.

## Amendment 0.17.0 — paired machines

Proposed; adopted only by the maintainer merging this amendment PR. It records the host side of execution on paired pacer machines, as described in the [machine peers spec](../docs/specs/2026-10-28-machine-peers-design.md), [ADR 0012](../docs/decisions/0012-machine-identity-and-paired-execution.md) and [ADR 0013](../docs/decisions/0013-lan-discovery-and-pairing-hand-over.md).

- The purpose-and-scope line adds paired pacer machines to local, Orca and SSH execution. A task runs on, and is owned by, the machine whose runner executes it.
- ARCH-7 narrows to SSH host runners. Execution on a paired machine is a second model next to it, in which the remote machine runs pacer.
- SEC-11 to SEC-16 are added to [rules/security.md](rules/security.md): presence-only discovery, plugin-owned peer listeners, tiered peer credentials, the one-hop rule, domain-separated signing and untrusted discovered values. Its "Applies to" line gains `src/plugins/**`, `src/identity/**`, `src/discovery/**` and `$PACER_HOME/identity/**`.

SEC-1, SEC-2, SEC-3 and SEC-6 are unchanged. SEC-3 governs the service's API listener; SEC-11 is the only non-loopback socket the open host opens. The amendment names no plugin; pairing is described as a host feature that plugins provide. It doesn't relax REPO-10, CT-11 or the maintainer's merge authority.

## Amendment 0.18.0 — Orca executor extraction

Adopted on 2026-10-31 by the maintainer merging #523. ARCH-4 and P8 name the plugin boundary after the Orca backend is extracted. `src/plugins/` may implement task-owned Orca capability and cleanup brokers; `src/core` may not import Orca-specific modules. The bundled `pacer-exec-orca` implements the existing #461 terminal-worker flow with pacer's composed unattended launch command and exact host-owned identity and closure checks. See [ADR 0018](../docs/decisions/0018-orca-terminal-worker-executor-extraction.md).

This amendment does not revive the retired Orca panel (P7 and ARCH-6), waive SEC-5 or CT-11, or claim extraction is complete before validation. It replaces the earlier `src/core` to `src/exec/orca` boundary.

## Amendment 0.19.0 — desktop UI delivery

Proposed; adopted only by the maintainer merging this amendment PR. D4 of the [clients ADR](../docs/decisions/2026-10-16-clients-over-local-service.md#amendment-desktop-ui-delivery-proposed-2026-11-01-constitution-0190) changes how the desktop app receives the shared UI: it ships the same `app/` source as a bundled build and reaches the service only through its Rust client, which forwards public API operations, events and terminal streams with app semantics. SEC-8 is replaced as proposed in [security rules](rules/security.md). Source: [persistent workbench design](../docs/specs/2026-10-31-persistent-workbench-design.md) sections 5 and 9.

This amendment does not change D1–D3 or D5–D7, ARCH-1, ARCH-2, ARCH-8, SEC-3 or SEC-4. It grants no exception and permits no generic proxy, second task store or desktop-only protocol.

## Amendment and exception policy

Amendments are made by a PR that edits this file or a rule file. Use a `docs:` title, bump the version here, and add an entry to [decisions.md](decisions.md). The maintainer accepts or rejects it. A proposed rule becomes established only when the maintainer accepts it. An exception to an established rule is recorded in decisions.md with its scope and expiry; a reviewer cannot grant one. Architectural decisions still get an ADR under `docs/decisions/`, and decisions.md links to it.
Decision history: [.project/decisions.md](decisions.md)

## Open decisions

See "Open decisions" in [decisions.md](decisions.md). In short:
- ADR file naming.
- Lint and format; Rust CI (required from milestone M1 of the plugin system).
- A target release for removing `/v2`.
- Which additional review evidence, beyond the proposed mandatory UI/QA evidence, should become required (OD-6).
- Cleanup of stale docs and ADRs.
- Core-value bounds, the WAN transport and remote (mobile) clients (OD-14 to OD-16, amendment 0.26.0).

## Amendment 0.21.0 — release from a pinned tag

Proposed; adopted only by the maintainer merging this amendment PR. It replaces amendment 0.6.0's release-PR flow.

- **Prepare release** pins one commit when it starts and releases exactly that commit. The version bump is a commit on top of it, or none when the pinned commit already carries an untagged version. That commit is tagged directly. No release PR has to merge before tagging, so later merges to `main` can't invalidate a release, and **Release tag** recovery is removed.
- `release.yml` on the tag is the only build and publish path. It requires CI's Linux full suite and macOS-specific suite (amendment 0.23.0, proposed) for the tagged commit (dispatching CI on the tag when none exists) and publishes from the tag.
- The version bump reaches `main` through a separate `chore: release x.y.z` bookkeeping PR. It's an ordinary PR under the usual required checks, and merging it doesn't re-tag anything.
- Unchanged from 0.6.0: `RELEASE_TOKEN` scope, tags are never moved, a tagged version is never re-tagged, and the UI-24 version-string exemption.

## Amendment 0.22.0 — nightly update channel

Proposed; adopted only by the maintainer merging this amendment PR. [ADR 0028](../docs/decisions/0028-nightly-update-channel.md) adds signed nightly prereleases of `main` and an installation-wide `update_channel` setting (`stable` or `nightly`). It extends ADR 0001's stable-only OTA scope to nightly prereleases.

- REL-5 is amended: nightly versions (`X.Y.Z-nightly.N`) use npm dist-tag `nightly`; other prereleases keep `next`.
- REL-9 is added (proposed): `nightly.yml` stamps a nightly version onto a commit that is never merged into `main`, from a `main` commit with CI's full suite green, and pushes an immutable tag that runs `release.yml`. Nightlies publish only GitHub prereleases, the `nightly` dist-tag and the nightly feeds. Nightlies older than 14 days are pruned, except the newest 3 and any version a feed references.
- Unchanged: REL-2's stable release flow and its never-moved tags, REL-3's both-architecture build and signing, and ADR 0001's compiled feed trust. Nightly feed URLs are compiled constants and the channel is an enum, so runtime input still cannot select a feed. No client downgrades when it leaves nightly.

## Amendment 0.23.0 — general tests on Linux, macOS-specific tests on macOS

Proposed; adopted only by the maintainer merging this amendment PR. The maintainer decided on 2026-11-18 that general tests run only on Linux and that macOS runs only macOS-specific tests, on pull requests and on `main` alike.

- CI splits the full Bun suite across duration-balanced Linux shards. One job runs the typecheck, UI policy check and build once per workflow. One macOS job runs the files that `scripts/ci/macos-tests.txt` marks `only` or `mixed`, whenever the full suite is selected, so macOS-specific tests now run on pull requests.
- `Test (ubuntu-latest)` and `Test (macos-latest)` stay the required check names. Each passes only when every selected job passed.
- REL-2 release publication requires the Linux full suite and the macOS-specific suite to have run and passed on the tagged commit.
- Accepted risk: a macOS-only regression in a general test is not caught by CI before a release, because general tests no longer run on macOS. A test that needs macOS coverage must be listed in the manifest; `test/ci-sharding.test.ts` fails when a file that checks for darwin is not.
- This amendment doesn't relax the security scans, DCO, release artifact checks, REPO-10, CT-11 or the maintainer's merge authority. See [CI selection](../docs/testing/ci-selection.md).

## Amendment 0.24.0 — release builds only; validation post-merge

Proposed; adopted only by the maintainer merging this amendment PR. The maintainer decided on 2026-11-19 that the release workflow only builds and publishes, and that validation runs post-merge on `main`, after v0.17.5 spent 39 of its 51 release minutes re-running CI on the release commit.

- `release.yml` drops the `ci-suite` job, the M1 gate against the built host release artifacts and the Rust plugin SDK testing-feature test. It keeps the tag/package.json verification and channel classification, the typecheck, both-architecture release builds with native smoke tests, checksums, provenance, and every publishing job (npm, Homebrew, crates, desktop, feeds).
- CI gains a post-merge job on push to `main` (ubuntu and macOS) that builds the host release pair exactly as the release build job does, builds the Rust fixture plugin and runs `bun run gate:m1 --release-dir "dist/release/$VERSION" --bun-suite skip`, uploading its log as an artifact. CI's Rust job still runs the SDK harness feature test.
- Every push to `main` runs the full CI selection (`scripts/ci/changes.py`), whatever paths it changed, so each `main` commit carries complete evidence for Prepare release; pull requests keep affected-area selection.
- Trade-off accepted: a release can only tag a `main` commit whose post-merge CI is green. Prepare release reads the pinned commit's post-merge CI result on `main` (`scripts/release/main-ci-evidence.ts`, read-only via the GitHub API — it never dispatches or re-runs CI) and refuses to tag unless a completed, successful push run on `main` exists for it with every required job green: all Linux test shards, the macOS-specific job, Rust, typecheck/build and the post-merge M1 gate; a missing, in-progress, failed or partial run fails with the run URL and the offending jobs, so a red or still-running `main` post-merge run blocks the release until `main` is fixed or finishes, and a path-filtered push run (docs-only or focused) needs a full CI pass first. `nightly.yml` still requires CI's full suite for the commit it stamps.
- This supersedes the release-validation bullets of amendments 0.21.0 and 0.23.0 and the 2026-11-13 decision in [decisions.md](decisions.md). It doesn't relax the security scans, DCO, release artifact checks (REL-3), REPO-10, CT-11 or the maintainer's merge authority.

## Amendment 0.26.0 — product core values

Proposed; adopted only by the maintainer merging this amendment PR. It adds the [Core values](#core-values) section (V1 to V3) and sets priorities for product work: efficient, resource-governed execution; reliable dispatch with no stuck or silent tasks; and seamless execution across machines over LAN and WAN.

- The values guide what gets built and how changes are reviewed. They create no CI check, and a rule doesn't become enforceable until a later amendment adds it with its own evidence (for example, a resource-limit rule or a stall bound).
- Open questions are recorded as OD-14 to OD-16 in [decisions.md](decisions.md): concrete resource and stall bounds, the WAN transport, and how remote clients such as phones reach the service under P6.
- This amendment doesn't change P1 to P15, the security rules, REPO-10, CT-11 or the maintainer's merge authority.

## Amendment 0.27.0 — revive the Orca panel

Proposed; adopted only by the maintainer merging this amendment PR. It answers the "Revisit when" clause of [ADR retire-orca-plugin](../docs/decisions/2026-10-20-retire-orca-plugin.md): Orca now has a plugin API that lets a panel act through the pacer API and reload itself. D1 — an Orca panel plugin is built again, scoped to one `status` bar item and one sidebar `panelTab`, with the worker an ordinary pacer v3 HTTP/SSE client and the panel rendered as a pacer-owned `"ui":"html"` page (pacer's own design tokens, not Orca's generic component styling), since `orca plugin check`'s render-check kit only supports `"ui":"components"` panels. D2 — `pacer plugin install`/`update`/`status`/`uninstall` are revived, and the desktop app's Settings › Apps adds the panel the same way, narrowing that ADR's D3 to: pacer may invoke the `orca` CLI to manage this plugin's own install/update/uninstall only, passing Orca's approval only after the person confirms it; it still never edits Orca's settings directly and never writes to or replaces the user's own `pacer` CLI binary, symlink or PATH entry. Rationale and full scope: [ADR revive-orca-panel](../docs/decisions/2026-11-19-revive-orca-panel.md) and the [Orca panel design](../docs/specs/2026-11-19-orca-panel-plugin-design.md).

This amendment does not change ARCH-6's recorded status (retired, 0.5.0) except for this one exception, and no other D-item of the 2026-10-20 ADR changes.

## Amendment 0.28.0 — canvas frame

Proposed; adopted only by the maintainer merging this amendment PR. The maintainer decided on 2026-12-06 that pacer owns a canvas frame in the core and that design is a bundled plugin ([ADR 0033](../docs/decisions/0033-canvas-frame.md), [design canvas design](../docs/specs/2026-12-06-design-canvas-design.md)).

- P13 and ARCH-12: the canvas frame (projects, boards, isolated preview, comment threads, delivery to agents, findings, and the `canvas.*` operations) stays in the host, because it needs first-party access to comments, attention and tasks and because preview isolation is a host security duty. Design knowledge (design system, checks, critique, skill, workflow) is the bundled `pacer-design` plugin. The core names no design kind.
- ADR 0016 is partly adopted: its plugin tool and command part is built. Its sandboxed web surface is not. ADR 0033 reverses the ADR 0016 spec row "Designer or role skills for agents: no new host contribution" with a new `agentSkill` contribution.
- SEC-8 is amended as proposed in [security rules](rules/security.md): the desktop CSP may frame only `http://127.0.0.1:*/canvas-preview/`, with no Tauri capability and no IPC for that frame.
- SEC-3 gains a proposed third access class for the preview route only: a per-project token in the URL path that reads that open project's board and asset files and never authorizes an operation (text in [security rules](rules/security.md)).
- This amendment doesn't otherwise change SEC-3, and doesn't change SEC-4, SEC-5, SEC-7, REPO-10, CT-11 or the maintainer's merge authority.

## Amendment 0.30.0 — Rust by design

Proposed; adopted only by the maintainer merging this amendment PR. The maintainer accepted the clean-build direction on 2026-12-08 and accepted A1 to A4 in direction; none is in force until this amendment is merged; A5 and A6 follow from two of his seven decisions that day ([decisions.md](decisions.md)). This PR is the maintainer's review of the exact text. The number 0.30.0 is the next free one: 0.29.0 is claimed by one open proposal (#1515). Rationale, method and the superseded strangler approach: [ADR 0038](../docs/decisions/0038-rust-by-design-clean-build.md). The first slice's intent: [core loop design](../docs/specs/2026-12-09-core-loop-design.md).

- **A1 — RUST-7 replaced** ([rules/rust.md](rules/rust.md)). The Rust product is built to written intent, not by parity. Each capability slice starts with a behaviour spec in `docs/specs/` that states its protocol surface, on-disk state, failure behaviour and a drop list of TypeScript behaviours deliberately not carried over, each with its user-visible effect. A drop list may not remove a SEC-* or API-5 control; that needs its own amendment. A Rust change may differ from TypeScript only where its spec says so. Black-box acceptance with the TypeScript core disabled is the merge gate; parity tests are discovery tools. `/v3` and the `$PACER_HOME` formats stay readable going forward (P4). TypeScript accepts only fixes for shipped defects in a capability whose slice has started.
- **A2 — P13 and ARCH-12: first-party adapters** ([rules/architecture.md](rules/architecture.md)). First-party adapters of four kinds may be compiled into the Rust host behind the same traits that serve plugins: usage readers, agent drivers (executor launch), the classifier and the notifier. Compiled-in adapters are host code, reviewed under the SEC-* rules; they hold no plugin grants and need none. Policy adapters (`policy.*`) are never compiled in, and the host never supplies a permissive default for them. The no-fallback rule applies per adapter: once a plugin provides an adapter, the host does not fall back to a built-in for it. Plugins from outside this repository use the versioned plugin protocol through the native plugin owner. Routing, strategy and the pacing engine stay in the host.
- **A3 — RUST-3 scoped exception** ([rules/rust.md](rules/rust.md); recorded in [decisions.md](decisions.md)). The attempt wrapper (`pacer _attempt`) and the login-shell probe are spawned with `posix_spawn` and `POSIX_SPAWN_SETSID` through `nix`, because `std::process::Command` cannot start a new session without `pre_exec`, which needs `unsafe` (RUST-1). Argument vectors only. The login probe runs `<shell> -l -i -c <constant script>`, which is SEC-5 compliant because the script is constant. The agent is started with `std::process::Command` and `process_group(0)` through the gated `pacer _attempt-exec`. Expiry: when std gains a safe setsid, or at review in 2027-06.
- **A4 — SEC-5 scoped exception for the acceptance check** ([rules/security.md](rules/security.md); recorded in [decisions.md](decisions.md)). A task's acceptance command is shell text authored by the delegating caller (a person, the planner, or a granted executor through `dispatch.child`). It is run as `bash -c <acceptance>` (optionally with `-o pipefail`), or `sh -c <acceptance>` only when bash is missing, with the text as a single argument vector element, never concatenated with other input. It runs in the task worktree with the executor environment minus secrets, including every `PACER_KEY_*`, with a 600 s timeout. No other API or plugin text is passed to a shell. API-5's ban on free-form shell text from an operation is unchanged.
- **A5 — SQLite task-store ADR** ([ADR 2026-10-19](../docs/decisions/2026-10-19-sqlite-task-store.md)). D3a's JSON write-through ends at the Rust cutover. The Rust store imports `tasks/*.json` and archived task JSON once, records the import, and never writes, renames or deletes those files. The ADR's procedure "move the database and WAL/SHM aside to rebuild SQLite from JSON" is withdrawn: after cutover the JSON copies are frozen, so a rebuild would return finished tasks to a runnable state. If the import record exists and the database is missing or empty, the store refuses to open and names an explicit recovery command, which marks unfinished tasks stopped and never dispatches. There is no rollback to a TypeScript release; "Migration and rollback" is replaced by forward migration only. The non-destructive import rule that the ADR records after a data-loss incident stays.
- **A6 — ADR 2026-10-28 superseded for delegated attempts** ([ADR 2026-10-28](../docs/decisions/2026-10-28-interactive-default-launch.md)). Delegated attempts are driven over structured agent protocols (Claude stream-json control, Codex app-server, ACP), not a terminal. ADR 2026-10-28 is superseded for delegated attempts only; its conversation and takeover parts stay until the sessions slice (S5) decides. `launch_mode` no longer selects a PTY for delegated attempts; human attach to a running task is a protocol client view (S5). The scoped SEC-1 exception for Claude folder-trust and MCP-answer pre-approval (parsing and rewriting the account's `.claude.json`, recorded in [decisions.md](decisions.md)) is proposed withdrawn for delegated attempts only, and stays for anything else until S5 decides.

This amendment doesn't relax P4, SEC-1 to SEC-16 (apart from the two scoped exceptions above), API-5, CT-11, REPO-10 or the maintainer's merge authority. It changes no ARCH-15 or ARCH-16 text; [ADR 0038](../docs/decisions/0038-rust-by-design-clean-build.md) records that they apply only to capabilities whose slice has not started. It ends the 2026-11-01 CT-11 library exception for new work on acceptance of the ADR.
