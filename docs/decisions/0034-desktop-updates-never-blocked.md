# ADR 0034 — Desktop updates are never blocked

Date: 2026-12-08

Status: Proposed. Accepted when the maintainer merges it. The maintainer decided the principle on 2026-12-08: nothing may stop the app from reaching the latest version.

Supersedes: the transaction, recovery, admission and native-identity decisions of [ADR 0001 (desktop OTA)](0001-desktop-ota.md), and [desktop update with running work](2026-11-25-desktop-update-with-running-work.md). [ADR 0021 (single installation owner)](0021-single-installation-owner.md) is unchanged.

Design: [desktop updates, never blocked](../specs/2026-12-08-desktop-updates-never-blocked-design.md).

## Context

ADR 0001 made a desktop update one recoverable transaction over the app bundle and the launchd service: an external helper, a journal, an admission reservation, a recovery job, native identity checks between app, helper and service, and automatic rollback. A code audit on 2026-12-08 found:

- Rollback cannot succeed for an app in `/Applications`. The restore step requires the app's parent folder to be owned by the user and not group-writable; `/Applications` is `root:admin 0775`. Tests only used a user-owned fixture folder.
- A failed rollback never releases its reservation. The app then refuses to register the service because the reservation is held, and only a running service could release it. The machine stays on "Recovery needs attention" with no action, and a manual reinstall does not clear it.
- The update unloads the service before it replaces the app, so any later failure leaves the service unloaded.
- Every update depends on a native identity handshake. When the service refuses it, updates are unavailable and nothing repairs it.
- The updater is about 31,000 lines of Rust and 9,100 lines of TypeScript. 14 of about 30 releases shipped an updater fix. Versions 0.21.1 to 0.21.4 were withdrawn.

The code that installs version N+1 is the code in version N. A defect in it cannot be fixed on the machines that have it. That code must therefore be small and must not change often.

Two facts make a small design possible. Each task and session already runs as a detached process that a restarted service picks up again, and `pacer service install` already registers the service, restarts it and hands running work over. The Tauri updater already downloads, checks the signature and swaps the bundle.

## Decisions

1. **An update has no preconditions.** The desktop app checks the feed, downloads the release, verifies its signature with the pinned updater key, replaces its own bundle and relaunches. It does not wait for work, reserve admission, talk to the service, or consult any state written by an earlier attempt. The only things that can stop an update are a failed download, a bad signature, or a bundle folder the user cannot write; each has a retry and a manual-download action.
2. **The installed version only swaps the bundle.** Everything after the relaunch runs from the new version, so it can be fixed by a later release.
3. **The app converges the service to itself on every launch and while it runs.** When the app is the installation owner (ADR 0021) and the service is not registered, not loaded, not answering, registered to another executable, or on another version, the app runs the bundled CLI's `service install`. That registers and restarts the service and hands running work over. This is the same step after an update, a crash, a manual install or a fresh install.
4. **No rollback, no journal, no recovery job.** A release that cannot start its service is fixed by installing another release, which the app can still do because of decision 1. The app's own failure screens always offer "Try again" and "Download the latest version".
5. **State from the old updater can never block.** On launch the app removes the old updater's recovery jobs and transaction folders. The service releases any admission reservation left by it. Neither is consulted first.
6. **The signature on the release is the trust boundary.** The native identity handshake, launch tickets, peer-credential checks and helper verification are removed from the update path. They defended against a process running as the same user, which can already edit `PACER_HOME` and the service registration.
7. **Running work is not a reason to wait.** The service restart after an update uses the existing handover. The app shows how many tasks are running and updates anyway when the user asks; automatic installs pick a moment with no running work but never wait longer than the user's request.
8. **Attached installs are unchanged.** When the CLI owns the installation the app updates only itself and never touches the service.
9. **Old versions reach the new updater through one bridge line.** Releases with the new updater keep the old helper and handshake only so that an old version's updater can install them. The new updater reads a new feed (`stable-2.json`, `nightly-2.json`). When the old machinery is deleted, the old feeds stay on the last bridge release.

## Consequences

- The updater on the critical path is a few hundred lines plus the stock plugin.
- A bad release is corrected by a newer release, not by restoring an older one. The previous bundle is not kept.
- A process running as the user can ask the app to update, as it can already replace the app. It cannot make the app install a release without a valid signature.
- If the bundle folder is not writable the app does not ask for administrator rights; it offers the download. This keeps ADR 0001's no-elevation choice.
- `desktop.update.*` operations stay in protocol 3 for compatibility and report that the desktop app manages updates. They are removed with the old machinery in a later major version.
- Machines already stuck on a failed old update need one manual install of a release with the new updater. After that the app repairs itself.

## Alternatives considered

- **Fix the audit's defects in place.** Rejected: each fix ships in the least fixable code, and the state space stays too large to test.
- **Keep rollback with a writable backup location.** Rejected: rollback is the path that failed in the field, it doubles the states, and decision 1 gives a simpler correction.
- **Wait for idle before updating.** Rejected by the maintainer: waiting blocks the update. Work already survives a service restart.
