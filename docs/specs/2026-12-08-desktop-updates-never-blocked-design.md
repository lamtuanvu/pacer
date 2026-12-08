# Desktop updates, never blocked

Date: 2026-12-08

Status: Proposed with [ADR 0034](../decisions/0034-desktop-updates-never-blocked.md). It replaces the transaction sections of the [desktop OTA design](2026-10-19-desktop-ota-design.md) and the [update with running work design](2026-10-29-desktop-update-with-running-work-design.md).

## Goal

A macOS desktop install always reaches the latest release. No earlier failure, running task, service state or leftover file can prevent it. When a step fails, the app says what failed and offers a retry and a manual download.

## The three parts

### 1. Update: swap the bundle and relaunch

Runs inside the desktop app, in `desktop/src-tauri/src/app_update.rs`.

1. **Check.** Fetch the channel's feed (`stable-2.json` or `nightly-2.json`) with the Tauri updater. The feed is the Tauri static format. A check runs at launch, every six hours, and when the user asks.
2. **Download and verify.** The updater downloads the `.app.tar.gz` and verifies its signature against the updater public key compiled into the app. A release with a bad signature is never unpacked.
3. **Install.** The updater replaces the app bundle (an atomic swap on APFS).
4. **Relaunch.** The app restarts itself from the same path.

State is held in memory only: `idle`, `checking`, `upToDate`, `available`, `downloading` (with progress), `installing`, `failed`. Nothing is written to `PACER_HOME`. A relaunch starts again from `idle`.

Failures and what the user gets:

| Failure | Shown | Actions |
| --- | --- | --- |
| Feed or download unreachable | "Couldn't reach the update server" | Try again; Download the latest version |
| Signature or package invalid | "The download didn't pass its signature check" | Try again; Download the latest version |
| Bundle folder not writable | "pacer can't replace itself in this folder" | Download the latest version |
| Anything else | The error text | Try again; Download the latest version |

"Download the latest version" opens the release's `.dmg` page in the browser. The app never asks for administrator rights.

Automatic behavior: with "Install updates automatically" on (default), a found update installs when no task or session is running. If work is running the app shows "Update ready" and the user can install at any time; running work is not stopped (part 2). Automatic install is a convenience; a manual install is never refused.

### 2. Service: converge to this app

Runs in the app's lifecycle loop, `desktop/src-tauri/src/service_sync.rs`, when the installation owner is the desktop app ([ADR 0021](../decisions/0021-single-installation-owner.md)).

The app compares the service with itself:

| Observation | Action |
| --- | --- |
| Registration file missing, or it runs another executable | `service install` |
| Job not loaded | `service install` |
| Loaded but not answering for 30 s | `service install` |
| Answering, version differs from the app | `service install` |
| Answering, same version | nothing |

`service install` is the bundled CLI's existing command: it writes the registration, reloads the job, waits for health and asks the new service to hand running work over. It is idempotent. The app runs it at most once every 20 s and backs off to 5 min after three failures; the failure text goes to the diagnostics page with "Try again".

Nothing else gates this step: no update journal, reservation, identity handshake or maintenance flag. When the owner is the CLI or another pacer home, the app does not touch the service, as today.

### 3. Leftovers from the old updater

On every launch, before part 2, the app:

- unloads and deletes launchd jobs and plists whose label starts with the old updater's recovery prefix for this installation;
- deletes `PACER_HOME/desktop-updates/native` and the per-installation record;
- never reads their contents to decide anything.

If an old updater's transaction is in flight (the app was started by the old helper with a launch ticket), the cleanup waits until that helper exits or three minutes pass. This is the only case where the bridge keeps old behavior: the new app still answers the old helper's readiness check so the old version's update commits.

The service, on start, releases any desktop-update admission reservation and resets a non-idle update record to idle.

The "Recovery needs attention" page is removed.

## What the user sees

- Settings › Updates on the desktop shows the app version, the update state and one primary action ("Check now", "Install 1.2.3", "Try again"), the automatic-install switch, the channel, and a "Download the latest version" link. With running work it adds "2 tasks keep running through the update."
- The shell's update notice and the tray use the same state.
- The service row shows the service version; it follows the app.

## Service API

`desktop.update.status` keeps its shape and reports phase `idle` with no actions and a hint that the app manages updates. `check`, `download`, `restart`, `cancel` and `configure` return `not_allowed` with the same hint. `adopt` and `adoptCancel` are unchanged. The snapshot's `desktopUpdates` entry stays for older clients. These operations are removed together with the old machinery.

## Release

The release publishes `stable-2.json` and `nightly-2.json` next to the existing feeds on the `desktop-updates` branch, in the Tauri static format, from the same artifacts and signatures. Bridge releases publish both. When the old machinery is deleted, the old feeds stop advancing.

## Phases

1. **Bridge (this change).** New update path, service sync, cleanup, UI, feeds. The old helper, journals and handshake stay in the build but nothing in the new paths calls them; they exist so an old version's updater can install this release.
2. **Removal.** Delete `desktop/src-tauri/src/ota` except what packaging needs, the helper binary, `src/update/desktop` and the `desktop.update.*` operations (next major protocol), and return to the unpatched updater plugin.

## Testing

- Unit: the update state machine with a fake updater; the service-sync decision table; cleanup on a temp home.
- Live (fixture bundle, sandbox home, own launchd label): build A and B; update A to B through the app; repeat with the service unloaded, the service killed, a running task, a stuck old reservation and `RecoveryFailed` journal, a corrupted download, and a read-only app folder. Each run ends on B with a healthy service, or with the documented failure screen and a working retry.
- An old-version update into the bridge build, to prove the old updater can install it.

## Not in scope

Linux and Windows desktop updates, the CLI's own `pacer update`, and Homebrew.
