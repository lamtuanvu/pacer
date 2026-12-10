# The app takes over the service with its normal service sync

Date: 2026-12-09

Status: Proposed. Accepted when the maintainer merges it.

Context: [ADR 0034](0034-desktop-updates-never-blocked.md), [ADR 0021](0021-single-installation-owner.md), [ADR 0011](0011-desktop-service-takeover-reclaim.md), [desktop updates](../desktop-updates.md).

ADR 0034 replaced the desktop update path with the app's own updater and kept the old machinery for one bridge release (0.23.x) so that 0.22.x could update into it. Deleting that machinery is blocked by two flows that still run on it:

- **Takeover** (ADR 0011, and "Use the app's service" under ADR 0021): moving a service registered to another executable (a CLI install, Homebrew, a local build) to the app's bundled CLI. It runs in the old update helper as a separate native transaction, with its own journal, a recovery job, parent verification of the signed app and a restore proof. The helper, `ota/takeover/` and most of `ota/` (registration control, trust, platform, journal, wire) exist for it.
- **Adoption** (`desktop.update.adopt` / `adoptCancel`): handing a release-signed service to the app through the old native connection, also a journaled transaction with recovery.
- **Own-link repair** (ADR 0021): rewriting a desktop owner's registration that still names the terminal link, with a restore if the rewrite fails.

All three do what ADR 0034 decision 3 already does on every launch: register the service to the app's bundled CLI. They differ only in asking first and in carrying a rollback.

## Decision

**Taking over the service is a change of the recorded owner. The app's service sync does the rest.**

1. **One step.** When the user chooses **Use the app's service** (Welcome/Consent, or later from Settings), the app writes `owner.json` (`owner: desktop`, with the consent time) and, if the terminal command is not already the app's, moves it to a `pacer.pre-app-<stamp>` backup and links the bundled CLI. That is the whole takeover.
2. **The service follows the owner.** Because the app now owns the installation, ADR 0034 service sync sees a service registered to another executable and runs the bundled `pacer service install`. Nothing else registers, stops or restores a service.
3. **Running work is paused and resumed, as for an update.** Before that `service install` the app calls `work.pause` on the running service. If the old service does not have `work.pause` (an older or foreign build), the step continues anyway. The new service resumes tasks that should be running and have no live agent (ADR 0034 decision 7), so an interrupted task resumes the same way as after a crash. The confirmation says that work may be interrupted.
4. **No helper, journal, recovery job or rollback.** A takeover that leaves the service unable to start is handled like any service failure: the failure page offers **Try again**, **Install the latest version** and **Download the latest version**. The old executable is never run, deleted or overwritten by the app; its command stays in the backup.
5. **Adoption is retired.** A CLI-owned service moves to the app through the same choice as any other service. `desktop.update.adopt` and `adoptCancel` return `not_allowed` with the hint to use **Use the app's service**, like the other `desktop.update.*` operations, until the next major removes them.
6. **Own-link repair needs no separate flow.** The app's own installs register the bundle path of its CLI. A registration through the terminal link counts as the app's while the link resolves to that CLI; once it resolves elsewhere, it is "registered to another executable" and service sync converges it.
7. **Declining and handing back are unchanged.** **Keep mine** records the CLI as owner; the app then runs attached and never touches the service (ADR 0034 decision 8). `pacer --release-ownership` and uninstalling the app still hand the installation back from the `pacer.pre-app-*` backup.
8. **A replaced service offers the choice again; it is never moved silently.** When no owner is recorded, or the CLI is the owner, and the registered service is not the app's, Settings shows **Use the app's service**. When the app is the recorded owner, service sync converges without asking: the consent already covers it (ADR 0021).

## What is deleted

With this, the remaining old machinery has no user: the update helper binary, `ota/` (including `takeover/`, adoption, recovery authority, journals, trust and wire), the takeover and adoption shell pages and their tokens, `update_journal.rs`, the native update connection and maintenance bridge in the app, and on the service side `src/update/desktop/` apart from the admission store, process identity and bundle identity, which move to `src/tasks/` and `src/install/` because pause/resume, sessions and hand-back use them. Release stops writing `stable.json` / `nightly.json`; they stay on the last release that still carries the old machinery (0.24.0), which is how any 0.22.x app still reaches the new updater. Launch cleanup also removes leftover takeover recovery jobs and `desktop-updates/native/takeover/` once no takeover can be in flight, that is from the first release without the helper.

## Consequences

- Takeover, adoption and owner repair become one code path that already runs on every launch and is already live-validated. Thousands of lines of transaction, recovery and restore logic go away.
- A takeover can interrupt running work in a service too old to pause it. Those tasks resume as after a crash. The user is told before confirming.
- There is no automatic restore of the previous registration. The previous command is kept as a backup, and hand-back restores it.
- Supersedes ADR 0011 and the takeover and adoption parts of ADR 0001 and ADR 0021. ADR 0021's owner record, consent, CLI deference and invariants stand.

## Alternatives considered

- **Keep the helper for takeover only, delete the update parts.** About half the old code stays (registration control, journal, trust, platform, wire), with two security models for one job.
- **Rewrite the takeover transaction inside the app, keeping journal and rollback.** Keeps the complexity that ADR 0034 removed from updates, for a rarer flow.
