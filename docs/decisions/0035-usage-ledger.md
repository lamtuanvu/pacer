# ADR 0035 — Usage readings live in one ledger, once per owner

Date: 2026-12-08

Status: Accepted. The maintainer approved the design on 2026-12-08.

Source: [usage ledger design](../specs/2026-12-08-usage-ledger-design.md).

## Context

[ADR 0030](0030-account-usage-single-owner.md) gave usage state one producer and one presentation function. It did not say where a reading is kept or whose it is. Readings were kept per configured account in several places: a Claude cache file per account, a remote Codex cache, and a usage store keyed by evidence identity. That had five effects.

- A Claude Code session in a folder pacer did not know wrote the default account's file, so one login's figures appeared under another account.
- Two accounts on the same login kept two copies that drifted apart.
- A failed read marked the last good reading stale, and a later save gave an old reading a new time.
- A window could be listed twice, once from each copy.
- The screen offered "refresh" for Claude, which has no refresh: only Claude Code reports its limits, and pacer must not call the provider or read credentials (SEC-1).

A reading on the maintainer's machine was shown as 13 days old with no way to tell why.

## Decisions

1. **A reading belongs to an owner, not to an account.** The owner is the signed-in login for Claude, the folder for Codex (qualified by host for a remote folder), and the account with its cap for metered spend. An account shows the reading of the owner it resolves to. Two accounts on one login show the same reading.
2. **One file per owner.** `usage/<agent>/<owner-id>.json` under the pacer home, written atomically with mode 0600 (SEC-7). The owner id is a keyed hash, so the file name reveals no login.
3. **The newest capture wins.** A write older than the stored reading changes nothing, and a capture time in the future is rejected. Nothing stores "stale" or an error with a reading.
4. **Each window keeps its own capture time.** When a report omits a window, the stored window is carried with its earlier time while that time is inside the freshness cap, or while the window is exhausted and has not reset.
5. **pacer reads only what each agent already reports or writes.** Claude Code hands its limits to the status line and prints them in a run's event stream. Codex writes them in its session logs. A plan command and measured spend are asked at most once a minute. pacer makes no provider call for Claude and reads no credential. From Claude's own files it reads two id fields that name the login.
6. **Freshness follows from capture and reset times only.** A read error is reported next to the reading and never ages it or makes eligibility uncertain. An account with no reading is `unknown`, not `historical`.
7. **Measured figures are not persisted as evidence.** The evidence store keeps limit marks, availability and spending. Measured windows come from the ledger each time, so there is one copy.
8. **A reading stays with its owner.** Removing an account does not delete it. A ledger file no account in any strategy reads is deleted a week after its last capture.
9. **Screens say who reported a figure and when.** An old figure reads "Last reported 13d ago". A refresh control is shown only where a source can be asked again.

This replaces decision 6 of ADR 0030 ("The core owns the usage cache", keyed by evidence identity). Decisions 1 to 5, 7 and 8 of ADR 0030 stay in force.

## Consequences

The Claude cache files (`cache/claude-rate-limits*.json`), the remote Codex cache (`cache/remote-usage/`) and the usage store (`state/usage/`) are no longer written or read. The service deletes them at start. No data is migrated, because the default Claude file cannot be trusted to belong to the default login. Each account shows "No usage figure" until its first report, and routing treats that as it treats any unknown budget.

A login nobody is using stops updating. The screen states that as "Last reported Nd ago", and routing ignores a figure older than the cap. The explicit "Check usage" action for a Claude account remains: it runs a small Claude Code task with consent, and the task's event stream files the reading.

A session that runs with a token in its environment cannot be tied to a login, so it files under an owner of its own and updates no account.

The bundled `pacer-usage` plugin keeps its Claude parser and its read scopes for the old files. The host no longer asks it for Claude usage and grants it no Claude file. Removing the parser and the scopes changes the plugin's manifest and is left to a later plugin release.

Collection for Codex, a plan command and metered spend keeps a one-minute memo, so a burst of status computations asks each source once. The design listed the memo for removal; it stays because it bounds provider commands and holds no reading that a screen shows.

`account.list` reports, under `diagnostics.owner`, whether a reading is filed under a login, a folder or an account and whether another account shares it. It never reports the owner id.
