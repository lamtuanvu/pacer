# Desktop updates, never blocked

Date: 2026-12-08

Status: Proposed with [ADR 0034](../decisions/0034-desktop-updates-never-blocked.md). It replaces the transaction sections of the [desktop OTA design](2026-10-19-desktop-ota-design.md) and the [update with running work design](2026-10-29-desktop-update-with-running-work-design.md).

## Goal

A macOS desktop install always reaches the latest release. No earlier failure, running task, service state or leftover file can prevent it. When a step fails, the app says what failed and offers a retry and a manual download.

## The four parts

### 1. Update: swap the bundle and relaunch

Runs inside the desktop app, in `desktop/src-tauri/src/app_update.rs`.

1. **Check.** Fetch the channel's feed (`stable-2.json` or `nightly-2.json`) with the Tauri updater. The feed is the Tauri static format. A check runs at launch, every six hours, and when the user asks.
2. **Download and verify.** The updater downloads the `.app.tar.gz` and verifies its signature against the updater public key compiled into the app. A release with a bad signature is never unpacked.
3. **Install.** The updater replaces the app bundle (an atomic swap on APFS).
4. **Relaunch.** The app restarts itself from the same path.

A download that receives no bytes for 60 seconds, or runs for 30 minutes, fails as unreachable. An install requested while a check is running is recorded and honored.

The install action needs no service, so the app's service-failure pages offer it next to "Download the latest version".

State is held in memory only: `idle`, `checking`, `upToDate`, `available`, `downloading` (with progress), `installing`, `failed`. Nothing is written to `PACER_HOME`. A relaunch starts again from `idle`.

Failures and what the user gets in Settings (the service failure pages offer "Install the latest version" as the retry):

| Failure | Shown | Actions |
| --- | --- | --- |
| Feed or download unreachable | "Couldn't reach the update server" | Try again; Download the latest version |
| Signature or package invalid | "The download didn't pass its signature check" | Try again; Download the latest version |
| Bundle folder not writable | "pacer can't replace itself in this folder" | Download the latest version |
| Anything else | The error text | Try again; Download the latest version |

"Download the latest version" opens the release's `.dmg` page in the browser. The app never asks for administrator rights.

Automatic behavior: with "Install updates automatically" on (default), a found update installs when the window is not in use. Otherwise the app shows "Update available" and the user can install at any time. Running work is paused and resumed (part 4), so it is never a reason to wait. A manual install is never refused.

### 2. Service: converge to this app

Runs in the app's lifecycle loop, `desktop/src-tauri/src/service_sync.rs`, when the installation owner is the desktop app ([ADR 0021](../decisions/0021-single-installation-owner.md)).

The app compares the service with itself:

| Observation | Action |
| --- | --- |
| Registration file missing, or it runs another executable | `service install` |
| Job not loaded | `service install` |
| Loaded but not answering for 30 s | `service install` |
| Answers health but refuses sign-in for 30 s | `service install`, backed off (below) |
| Answering, version differs from the app | `service install` |
| Answering, same version | nothing |

`service install` is the bundled CLI's existing command: it writes the registration, reloads the job and waits for health. The new service then resumes paused work (part 4). It is idempotent. The app runs it at most once every 20 s and backs off to 5 min after three failures; the failure text goes to the service failure page, which offers "Install the latest version" and "Download the latest version" (the sign-in page also has "Try again").

A reinstall restarts running agents, so reinstalls for a refused sign-in wait 5, then 15, then 30 minutes each. A successful sign-in resets the wait, and "Try again" clears it.

Nothing else gates this step: no update journal, reservation, identity handshake or maintenance flag. When the owner is the CLI or another pacer home, the app does not touch the service, as today.

### 3. Leftovers from the old updater

On every launch, before part 2, the app:

- unloads and deletes the old updater's recovery jobs and plists, only for installation ids found under this `PACER_HOME`; takeover recovery jobs are never touched;
- deletes `PACER_HOME/desktop-updates/native` and the per-installation record;
- never reads their contents to decide anything.

If an old updater's transaction is in flight (the app was started by the old helper with a launch ticket), the cleanup waits until that helper exits or ten minutes pass (three if the helper was already gone at startup). While the helper lives (it is still the app's parent) it may still roll the bundle back, so every maintenance-end decision, including connection maintenance and an install's wait, treats it as alive, never longer than ten minutes after the launch. Maintenance set by an old service's native connection ends on `resume`, when that connection drops, or after three minutes (ten while the connection stays open and the service's snapshot still shows its update transaction). While an adoption plan is held (by the shell, or still only by the connection that received the `adoption-reconnect` frame) the limit is ten minutes, and a drop does not end it. The clock starts with the episode's first `maintenance` and restarts only when a recovery reconnect is accepted. Ending maintenance never discards the connection, so session end can still move its plan into the shell. Each maintenance episode has a generation, so an old timer never ends a newer one. An install and its relaunch share one such deadline; at the deadline maintenance ends, so the relaunch runs. Once the bundle is swapped the relaunch is committed: a later `maintenance` frame is ignored. Leftover cleanup skips an installation whose journal is not terminal (or is missing) while its files changed within ten minutes; after that it is deleted, even if its recovery job still runs. This is the only case where the bridge keeps old behavior: the new app still answers the old helper's readiness check so the old version's update commits.

The service, on start, releases any desktop-update admission reservation and resets a non-idle update record to idle.

The "Recovery needs attention" page is removed.

### 4. Running work: pause, update, resume

Every agent pacer runs can resume a session in a folder, and pacer already records each task's session id and worktree and has a resume launcher per agent (`src/exec/launch.ts`, the path `pacer msg send` uses). The update uses that and nothing else. It does not hand live processes from one service to another.

1. **Pause.** Before the swap the app asks the service to pause. For each running task and interactive session the service marks it `paused for update` and stops its agent. The session id and worktree are already on record.
2. **Update.** Parts 1 and 2.
3. **Resume.** The new service starts each paused task again with the agent's own resume command, in the same session and worktree, with the note "pacer was updated; continue where you left off". A resume is not a retry: it does not count against the attempt limit and does not start a fresh prompt.

Two rules keep this from blocking:

- **The pause has a time limit.** The app waits at most 15 seconds for the service to report that work is paused, then updates anyway. An agent that was still running is stopped when the service restarts; its session is on disk, so it is resumed like the rest.
- **One rule on service start.** A task or session that should be running and has no live agent is resumed from its recorded session. This is the same code after an update, a service crash or a reboot, and it works when the old service was already dead and could not pause anything.

| Agent | Resume |
| --- | --- |
| Claude Code, Codex, Cursor, Grok, OpenCode | Native session resume |
| Antigravity | No headless resume today: the conversation is replayed into a fresh session, as `pacer msg send` does |
| Runners on a remote host | Run on that host and are not stopped by a local update; the new service reattaches its view of them (to verify) |

Workflow runs are a set of tasks plus an orchestrator turn. Their tasks pause and resume as above; the orchestrator resumes its stored session on its next turn, as it does today.

A session that cannot be resumed (the agent reports the session is gone) fails the task with that reason and a "Retry" action. It is never silently restarted from the top.

This replaces the 2026-12-06 pause, which stopped tasks and retried them with a fresh prompt.

## What the user sees

- Settings › Updates on the desktop shows the app version, the update state and one primary action ("Check now", "Install 1.2.3", "Try again"), the automatic-install switch, the channel, and a "Download the latest version" link. With running work it adds "2 tasks pause and resume after the update."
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

- Unit: the update state machine with a fake updater; the service-sync decision table; cleanup on a temp home; pause marks and the resume-on-start rule.
- Live (fixture bundle, sandbox home, own launchd label): build A and B; update A to B through the app; repeat with the service unloaded, the service killed, a running task, a stuck old reservation and `RecoveryFailed` journal, a corrupted download, and a read-only app folder. Each run ends on B with a healthy service, or with the documented failure screen and a working retry.
- Running work: for each agent with native resume, start a task, update mid-run, and confirm the same session continues in the same worktree and the attempt count is unchanged. Repeat with the service killed instead of paused, and with an interactive session.
- An old-version update into the bridge build, to prove the old updater can install it.

## Not in scope

Linux and Windows desktop updates, the CLI's own `pacer update`, and Homebrew.
