# Usage ledger: one file per login, read directly

Date: 2026-12-08

Status: Approved by the maintainer on 2026-12-08 and built. The decision record is [ADR 0035](../decisions/0035-usage-ledger.md).

Supersedes decision 6 of [ADR 0030](../decisions/0030-account-usage-single-owner.md) (the core-owned usage cache keyed by evidence identity) and the input side of the [account usage single owner design](2026-11-20-account-usage-single-owner-design.md). The `UsageState` record, `usageView` and the cross-surface agreement test from ADR 0030 stay.

## Problem

pacer routes work by how much of each subscription is left. On 2026-12-08 the numbers it routed on were wrong in ways no parser fix can repair.

Audit of `main` at 0.22.0 against a running service:

1. **A reading is owned by a folder, not a login.** The Claude Code status line saves limits per `CLAUDE_CONFIG_DIR`. A folder pacer does not know is filed under the default account with a warning. A session signed in to a second Claude login in an unknown folder overwrote the default account's figures, and every surface showed them as fresh and correct.
2. **Each reading is copied five times.** Capture file → reader plugin subprocess (10 s timeout) → in-process memo (60 s) → `state/usage/<identity>.json` → evidence facts in `state/evidence/<identity>.json` → status. Every copy has its own staleness rule.
3. **A failed read ages good data.** Under load the subprocess that reads a 218-byte local file timed out. `account.list` then reported a 54-second-old reading as `historical` with eligibility `uncertain: refresh_failed`, while the snapshot called an earlier copy `fresh`.
4. **One window becomes several rows.** Evidence facts are identified by their content, including the `stale` flag, and budget facts have no expiry. The same weekly window is stored two or three times and the popover lists each copy.
5. **Old readings are re-saved as new.** A 38-day-old reading is rewritten every cycle with a current `savedAt`, so the 7-day prune never removes it.
6. **Refresh is offered where nothing can refresh.** For Claude the refresh button re-reads the same file. It cannot produce a newer figure.
7. **Temp files leak.** Dozens of `*.tmp` files sit in `state/`, `state/usage/` and `state/evidence/`.

The design that produced this is "collect whatever passes by, then reconcile copies". The redesign removes the copies.

## What the user asked for

- A complete redesign of usage limits for every agent.
- No calls to providers. Read only what each agent's own program already holds or writes.
- Simple. The Claude Code status line already captures the numbers; keep that and stop complicating what comes after it.

## Goals

1. A reading belongs to the login that produced it. It can never appear under another account.
2. One stored copy per login. Every surface and the router read that copy.
3. Freshness is a function of capture time and nothing else. A read error never changes it.
4. An agent with no figure says so. No surface invents a percent or offers a refresh that cannot work.
5. The same rules for every agent kind, so a new agent needs one writer and no new pipeline.

## Non-goals

- Calling a provider's usage endpoint with a stored login. Rejected: outside the provider's terms for subscription logins, undocumented, and it would need SEC-1 changed.
- Scheduled paid probe turns. The existing explicit "Check usage" turn stays as a user action only.
- Changing eligibility rules, pacing, routing order or the `UsageState` wire shape.
- Changing how limits learned from failed runs (limit marks) are recorded.

## Anti-goals

- A second persisted copy of any quota window, anywhere, for any reason.
- A fallback that files a reading under some account when its owner is unknown.
- A background process that must be healthy for a correct figure to be shown.

## Approaches considered

| Approach | Trade-off | Outcome |
|---|---|---|
| A. Ask each provider directly with the login on the machine | Always current, no session needed. Breaks the provider's terms for Claude subscription logins, depends on undocumented endpoints, needs SEC-1 changed | Rejected by the maintainer after review |
| B. Ask through each agent's own CLI on a timer | No token handling. Free for Codex, but costs a paid turn for Claude and nothing exists for Cursor | Rejected as the default: spends quota to measure quota |
| C. Read only what each agent already reports or writes, store it once per login, read it directly | No calls, no quota, smallest design. A login nobody is using stops updating, and the screen says so | **Chosen** |

## Design

### 1. The ledger

One JSON file per owner under the pacer home:

```
$PACER_HOME/usage/<agent-kind>/<owner-id>.json
```

```json
{
  "schema": 1,
  "agent": "claude",
  "owner": { "kind": "login", "id": "<opaque id>" },
  "capturedAt": 1796717438.013,
  "source": "status-line",
  "windows": [
    { "name": "weekly", "usedPct": 29, "resetsAt": 1797015600, "lengthS": 604800 },
    { "name": "5h", "usedPct": 25, "resetsAt": 1796731800, "lengthS": 18000 }
  ],
  "spendUsd": null
}
```

Rules:

- **Newest capture wins.** A writer reads the file, and writes only if its `capturedAt` is newer. A reading with a future `capturedAt` is rejected. There is no lock: the rename is atomic, so the file is always one complete reading. Two writers racing within the same instant may leave the slightly older of two near-identical readings, which the next refresh replaces.
- **pacer's window names.** Writers map provider names to the names the rest of pacer uses (`weekly`, `5h`, and so on) and supply `lengthS`. The ledger never holds a provider's raw field names.
- **A reading replaces the windows it reports.** Windows are keyed by `name`; a name appears once. A window the new reading omits stays, with a `capturedAt` of its own, only while it still says something: it is inside its freshness cap, or it was exhausted and has not reset. Sources report different sets (Claude Code's task stream reports the week only), and a weekly-only reading must not erase a five-hour limit a session reported minutes ago. A window whose reset has passed is dropped by the next write.
- **Atomic, private, tidy.** Written with a temp file opened `wx` and renamed (SEC-7), mode 0600 in a 0700 directory. The temp file is removed in a `finally`. Service start sweeps leftover `*.tmp` files in the ledger directory.
- **Write throttle.** An unchanged reading is rewritten at most once every 30 s, so a busy status line does not churn the disk but `capturedAt` still advances.
- **No error, no staleness flag, no history in the file.** The file holds the last good reading and nothing else.

The ledger replaces `cache/claude-rate-limits*.json`, `state/usage/*.json`, `cache/remote-usage/*.json`, the in-process memo, request coalescing and read timeout in `src/usage/index.ts`, and the persisted `quota_observed` facts in `state/evidence/*.json`.

A reading belongs to its owner, not to an account, so removing an account does not delete it: another account or another strategy may read the same login. A file no configured account in any strategy under the pacer home reads (an unlinked login, the owner of a removed account) is deleted once its reading is older than 7 days. An account removed and added again still ignores readings from before its removal when deciding eligibility, as the evidence lifetime boundary of ADR 0030 requires; the deprecated raw reading in diagnostics may still show them until a new one is reported.

### 2. Who owns a reading

| Agent kind | Owner | How the owner is found | Why |
|---|---|---|---|
| Claude Code | `login` | `oauthAccount.accountUuid` and `organizationUuid` from the `.claude.json` of the session's config folder, hashed together | The status line input has no account field. Claude Code writes who is signed in to that file. Limits belong to the login, not the folder |
| Codex | `folder` | The resolved `CODEX_HOME` | Limits are read from session logs inside that folder. Finding the login would mean reading `auth.json`, which holds tokens (SEC-1) |
| Endpoint with a plan command (BytePlus) | `account` | The pacer account name | The reading comes from that account's own configured command |
| Metered endpoint | `account` | The pacer account name | Spend is measured per configured account |
| Cursor, Antigravity, other reactive or unmetered | none | n/a | Nothing on disk reports a limit. No ledger file is written |

When Claude Code has recorded no login in a folder (a token-only setup, or nobody signed in), the folder itself is the owner. A folder owner belongs to that one folder, so its reading still cannot reach an account in another folder, and the account keeps a figure instead of losing it.

Only the two id fields are read from `.claude.json`. No token, email or name is read or stored; the hash is opaque. This needs the security reviewer to confirm it is inside SEC-1.

A Codex folder that is signed in to a different login later keeps its ledger file. The newest log entry replaces it on the next Codex run. This is a known limit of the `folder` owner.

Remote hosts add the host alias to the owner id, so a remote folder never shares a file with a local one. An account that runs both locally and on hosts resolves to several owner files and uses the one with the newest capture. Nothing is merged and no second reading is kept beside it.

The login id is resolved on each status-line run. If reading `.claude.json` on every refresh proves too slow, the builder may keep a small folder-to-owner file keyed by that file's modification time.

### 3. Who writes

| Writer | When | Notes |
|---|---|---|
| Claude Code status line (`pacer statusline`) | Every status line refresh of any Claude Code session | Already installed. Changes: resolve the owner from the session's config folder, write the ledger. A session whose owner no account shares writes its own file; it is never filed under another account |
| Claude stream capture | When a pacer-run Claude task emits a rate-limit event | Existing parser. Owner resolved from the task's account folder the same way |
| Codex session logs | The service's usage loop, and after each Codex run | Existing parser and cursor store. Writes the newest observation only; older log entries are not kept as alternatives |
| Codex on a remote host | After a host check or remote run | Existing SSH read. Writes the same ledger shape under the host-qualified owner |
| Plan command (BytePlus `arkcli`) | The service's usage loop, at most every 15 minutes | The provider's own CLI is the only source. A failed command writes nothing |
| Metered spend (`opencode stats`) | The service's usage loop | Reads OpenCode's local database through its CLI. Writes `spendUsd`, no windows |
| Explicit "Check usage" | Only when the user presses it | Existing paid Claude turn and Codex app-server read. Results go through the same writers |

Collection for Codex, the plan command and metered spend is also triggered by a status computation, at most once a minute per source, so a one-shot CLI process sees current figures without a running service. Collection and display stay separate: what is shown always comes from the ledger, and a collection that fails adds an error beside the reading and changes nothing else. Two cases are shown without being filed: a source reading that carries no time (a log line without a timestamp) is shown as a reading of unknown age, and a read-only context (a strategy preview) shows what the source just said.

What a source says about the account itself (not signed in, no subscription, credits) is recorded with the time it was said: with the reading when both come from the same collection, otherwise as an observation of its own, so an account that has just lost its subscription is excluded at once.

Codex can return several samples from its logs. The newest is the reading; older ones are filed first, so a window only they carry follows the rule for omitted windows. Two different samples with the same timestamp no longer raise an evidence conflict: the ledger keeps one.

Writers are the only code that parses provider data. They run in the process that has the data; none is a prerequisite for reading. The status-line and stream writers exist only in TypeScript today (`src/install/statusline.ts`, `src/usage/claude.ts`; the Rust status line only renders) and stay there. The Codex writer owns the log cursor store (`state/codex-cursors.json`) that the usage broker builds today. The paid "Check usage" turn (`src/usage/claude-probe.ts`) writes through the stream writer.

### 4. Who reads

One function, `readLedger(agentKind, ownerId)`, in TypeScript (the Rust side receives usage records from the TypeScript status computation and does not read usage files). It reads and validates one file in-process. There is no subprocess, timeout, memo or lock on the read path. A missing or invalid file is "no reading".

An account resolves its owner at read time:

- A Claude account resolves its config folder (default, configured `home`, or Orca account home), reads the login id from that folder's `.claude.json`, and reads that login's ledger file.
- Two accounts on the same login share one file and show the same figure.
- A Claude account whose folder has no recorded login reads that folder's own file (section 2). After a sign-out it shows no reading, never the previous login's.
- A login that reports usage but belongs to no account is listed in diagnostics as an unlinked login. It is not shown as an account and does not affect routing. Offering to add it as an account is a follow-up.

The status computation stays the only producer of `UsageState` (ADR 0030 decision 1). Its input changes from "reading plus stored evidence" to "the ledger reading".

The evidence store today holds two different things in its `budget` list, and they are split:

- **Measured windows** (`quota_observed` facts made from a reading) are no longer stored. They are derived from the ledger reading on each computation.
- **Limit marks** (`limit` facts from failed runs and configuration, written by `recordExecutionEvidence`) stay stored exactly as today, with availability, authentication and spending facts.

The rule that a newer healthy measurement clears a limit mark survives. It runs in the status computation with the ledger reading as the measurement. Availability facts whose deadline comes from a window's deadline take it from the ledger reading.

The evidence `revision` is the optimistic check for task eligibility, and today a new reading advances it. The stored evidence keeps a digest of the last measured windows seen (not the windows), so a new reading still advances the revision.

The executor guard, which decides exhaustion without a status computation, reads the measured windows from the ledger the same way.

A record with no reading has freshness `unknown`, not `historical`, whether or not a note says why nothing was reported. A reading failure no longer makes eligibility `uncertain: refresh_failed`.

### 5. Freshness

One rule, from capture time:

| State | Condition | Screen wording |
|---|---|---|
| Fresh | Age under the cap for the window (2 h for windows of 6 h or less, 24 h for longer; existing constants) | "Updated 3m ago" |
| Old | Age at or over the cap | "Last reported 3d ago" |
| Reset due | `resetsAt` has passed | "reset due" for that window; its percent is not used for routing |
| None | No ledger file | "No usage figure" |

A reading failure is reported next to the reading (`error` on `UsageState`) and never changes its state. `stale` is no longer stored anywhere and is no longer an input: `markFreshness` today also takes a stored `stale` flag, and that input is removed. The state is computed from `capturedAt` and `resetsAt` only.

The constants stay in `src/usage/freshness.constants.json` and keep generating the Rust constants (RUST-5). `usageMemoS` and `evidencePruneAfterS` lose their usage callers.

### 6. Screens

All surfaces keep using `usageView` (ADR 0030 decision 7). Changes:

- Each window is listed once.
- "Reading 13d old · refresh" becomes "Last reported 13d ago". The word "refresh" appears only where a refresh action exists.
- The refresh control in the Usage popover acts on sources that have a command (Codex, plan command, metered). For Claude the row states its source instead: "Reported by Claude Code sessions".
- An account that shares a login with another account says so in its detail row.
- The status line warning "unknown CLAUDE_CONFIG_DIR; using the default Claude account" is removed with the behaviour it described.

```
Usage
claude-code      29% · Updated 1m ago
  week  ▓▓▓░░░░░░░  29%  resets Fri 14:00
  5 h   ▓▓░░░░░░░░  25%  resets 17:30
  Reported by Claude Code sessions
claude1          No usage figure · Last reported 38d ago
  Reported by Claude Code sessions
codex            100% · Updated 9s ago
  week  ▓▓▓▓▓▓▓▓▓▓ 100%  Out of quota · resets Thu 14:57
  Codex session logs
cursor           No usage figure
  Limits learned from failed runs
```

Wording and layout are subject to the UI rules and the design canvas; the sketch shows content only.

### 7. Operations and protocol

- `UsageState` keeps its shape. `usageReading` stays deprecated as planned.
- `account.list` diagnostics gain the owner kind, whether the owner is shared, and the list of unlinked logins. This is an additive change.
- `limits.refresh` returns `unsupported` for sources with no refresh action, as today, and the app no longer offers it for them.
- The `usage.read` plugin method is no longer called by the host for Claude and Codex readings. Whether the bundled `pacer-usage` plugin keeps its parsers as a library used by the writers, or the parsers move into `src/usage/`, is left to the builder; the plugin protocol itself does not change in this work.

### 8. Removal

Deleted once the ledger is the only source:

- `src/usage/store.ts`, `src/usage/cache.ts` (for usage readings), the memo and `cachedBase` in `src/usage/index.ts`.
- `claudeCachePaths` and the `~/.claude/state/budget/claude.json` fallback.
- `alternatives` as something the host stores or merges, and the merge of local and remote Codex readings across two caches. If the parsers stay in the plugin, its reply may still carry the field and the host ignores it.
- Persisted `quota_observed` facts and their conflict tracking in `src/engine/evidence.ts`, with the Rust twins (`crates/engine`, `crates/account-ops/src/evidence.rs`, `crates/config/src/evidence.rs`, `crates/read-model/src/capacity.rs`). Limit marks are not removed.
- `deleteUsageStore`, `configuredUsageIdentities` and the orphan prune, replaced by the removal rules in section 1.
- `claudeCacheFile` and its callers in the stream capture, the paid probe and the usage broker, repointed to the ledger writer.
- The folder-to-account lookup and the default-account fallback in `src/install/statusline.ts`.

### 9. Migration

No data is migrated. On first start of the new version the old files listed in section 1 are deleted, because today's default Claude file cannot be trusted to belong to the default login. Each account shows "No usage figure" until its first report: seconds for a login with an open Claude Code session, the next loop for Codex.

Routing during that gap treats a missing figure as it does today (`budget_expired_or_unknown`).

## Constraints

- SEC-1: no native credential or Keychain read. Section 2 is the only new read of an agent's own files and is limited to two id fields.
- SEC-7 for every ledger write.
- ADR 0030 decisions 1, 2, 3, 4, 5, 7 and 8 remain in force. Decision 6 is replaced by section 1.
- Every TypeScript rule here has a Rust twin where one exists today (`crates/engine`, `crates/read-model`, `crates/cli` status line, `crates/tui`). Parity is tested, including with the native front door enabled.
- No tracked file contains machine paths or account ids. Fixtures use temp homes and synthetic ids.
- Development and live validation never touch the maintainer's real pacer home.

## Tests that must exist

1. Two Claude config folders signed in to different logins: each account shows only its own figures, in either write order.
2. A Claude session in a folder no account uses, signed in to a login an account does use: the account updates.
3. A Claude session whose login belongs to no account: no account changes; diagnostics list one unlinked login.
4. An older capture arriving after a newer one does not replace it.
5. A source that fails to answer leaves the last reading and its freshness unchanged and reports the error separately. A ledger file that cannot be understood is no reading (`unknown`), never an old one.
6. A window never appears twice in `UsageState.windows`, for any sequence of writes.
7. A 38-day-old reading is `old`, is not rewritten, and is not used for routing.
8. The ADR 0030 cross-surface agreement test passes with the ledger as the only source.
9. Concurrent status-line writers leave one valid file and no temp files.
10. Live validation (CT-11): a real Claude Code session and a real Codex run each update the app, tray, TUI, status line and hook text within one refresh.

## Delivery

Three pull requests, each leaving `main` working:

1. **Ledger and owners.** Ledger read and write, owner resolution, status-line and stream writers, Codex and command writers. Readers still use the old path; a test compares both.
2. **Switch readers.** Status computation, `account.list`, Rust twins and `usageView` wording read the ledger. Old files are deleted on start.
3. **Remove.** Everything in section 8, the ADR, and the documentation.

## Left to the builder

- The exact hash and file naming of owner ids.
- Where the parsers live (section 7).
- How the service usage loop schedules the Codex, plan-command and metered writers.
- How the eligibility check notices a new reading (section 4).
- Whether owner resolution is cached (section 2).
- Updating documents that name the old paths (`docs/testing/m2-ledger.md`, the 2026-11-20 spec's appendix).
- The diagnostics field names.

## Risks

| Risk | Handling |
|---|---|
| Claude Code moves or renames the login fields in `.claude.json` | The reading is dropped, the account shows "No usage figure", and diagnostics name the cause. Nothing is misattributed |
| A login nobody uses shows an old figure for days | Stated on screen as "Last reported Nd ago". Routing ignores it past the cap. The explicit "Check usage" action remains |
| The gap after migration leaves accounts without a figure | Short for active logins; routing already handles unknown budgets |
| Eligibility relied on persisted budget facts in a way the audit missed | PR 1 runs both paths and compares them before PR 2 switches |
