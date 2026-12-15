# Install, setup, service, update and desktop update (Rust build, step 3)

Date: 2026-12-10

Status: Proposed. Piece S4.S of the Rust build (step 3 of 7). The companion design [one-binary release](2026-12-10-one-binary-release-design.md) (S4.D) defines the artifacts this spec installs and updates. Intent first: this states what the Rust service does, not what TypeScript does; the [drop list](#8-drop-list) says where they differ. Nothing is in force until the maintainer merges it.

Method rules (amendment 0.30.0, proposed): spec first, black-box acceptance with the TypeScript core off (`PACER_CORE=off`), no parity tests as the merge gate, no rollback to a TypeScript release.

## 1. Scope

40 operations (slice S4 in `crates/server-ops/src/op_slices.json`) and the command-line verbs `install`, `uninstall`, `init`, `setup`, `doctor`, `integrations`, `update`, `service`, `desktop-update` move to Rust. After this step no part of installing, registering the service, connecting agents, checking setup, updating the binary or updating the desktop app needs TypeScript.

The desktop app (`desktop/src-tauri`, about 54,000 lines, including about 25,000 in its update code) is not rewritten. The service keeps the files and frames it reads (section 4). The desktop's own packaging changes at cutover (S8.4), described in the one-binary spec.

Planner adapter implementations are in scope here (S4.4); the trait is defined by step 2. Out of scope: the remote host and session operations (S5), `doctor.fix.delegate` (S1), the release pipeline scripts (S8, and S4.D for the layout), the host-app panel (retired).

## 2. Decisions

Accepted by the maintainer on 2026-12-09 as recommended. Numbers are those of the execution plan, section 9.

| # | Decision | Effect |
|---|---|---|
| B5 | Planner adapters are built with agent-connect | S4.3, S4.4 here; step 2 supplies the trait |
| B6 | Desktop update contract: keep only what the unchanged desktop helper reads; drop the rest | Section 4 |
| B7 | Running work does not block a desktop update. Only new launches are blocked; running agents continue across the restart | Section 5.2. The effect of replacing a signed bundle under running processes on macOS is UNVERIFIED |
| B13 | Signed checksums for self-update, verified in the binary | Section 5.1; the signing scheme is in the one-binary spec |
| B14 | No bootstrap path for services older than the last paired release; one documented manual update | Section 8 (D6); S4.17 |
| B16 | No final paired TypeScript release before cutover | The upgrade starts from the last released TypeScript pair (v0.22.0 at the time of writing, the newest tag; the S4.17 fixture records the exact tag). S4.17 |
| B18 | Operations retired from the client protocol: `desktop.reconcile.*`, `apps.*` (A2 retires the panel) | They answer a fixed refusal (section 3) |
| B19 | A leftover `pacer-core` after upgrade is deleted on first start, logged once | S4.17 |
| A2 | Orca panel and `apps.*` retired | No S4.15 |

## 3. Operations (40)

32 operations are built; 8 answer a fixed refusal: `not_allowed` with the message "retired in this version: <operation>". Their client-protocol entries stay for one release so older clients get a clear refusal instead of "unknown operation". The retirement is acknowledged under decision B18.

| Operation | What it does | Piece |
|---|---|---|
| `service.install` | Register the login service (launchd or systemd user) | S4.1 |
| `service.status` | Registered, running, healthy, pid, binary match | S4.1 |
| `service.work` | Running tasks and sessions with runner and host versions (no paths) | S4.10 |
| `service.handover` | Kept as a stable-shape answer: zero moved, plus the count of runners that finish on old code | S4.10 |
| `agent.detect` / `agent.preview` / `agent.connect` / `agent.undo` / `agent.disconnect` | Detect agent CLIs; show, apply and undo managed edits to their config | S4.3, S4.5 |
| `setup.check` / `setup.health` / `setup.init` / `setup.skip` | Checklist, start-up gate, create strategy and pick a planner, skip an optional step | S4.8 |
| `onboarding.try` / `onboarding.skip` | Scratch repo and a docs task through normal routing; record a skip | S4.8 |
| `doctor.run` | Diagnostics, no repairs | S4.9 |
| `update.check` | Release check | S4.6 |
| `update.apply` | Self-update as a job | S4.7 |
| `desktop.update.status` / `check` / `download` / `restart` / `cancel` / `configure` | Desktop update state machine | S4.11 |
| `desktop.update.adopt` / `adoptCancel` | Move the service registration to the app's bundled CLI | S4.13 |
| `desktop.capture.register` / `targets` / `request` / `claim` / `complete` / `result` | Window capture broker (in memory) | S4.14 |
| `desktop.reconcile.status` / `request` / `cancel` | Retired (B18): fixed refusal | S4.0 registers the refusals |
| `apps.list` / `add` / `update` / `open` / `remove` | Retired (A2, B18): fixed refusal | S4.0 registers the refusals |

`setup.skip` has no handler in the TypeScript ledger; its behaviour here is defined by this spec: record that an optional checklist step was skipped and emit the `setup` change event.

Failure rule for every operation: a refusal uses the established `CoreError` codes and names the fix; nothing is forwarded to TypeScript; an operation never reports success for work it skipped. Executor sessions (`PACER_ROLE=executor`) are refused for every operation that writes the install, service, agent configs or update state, and a delegated task cannot upgrade the service.

## 4. The desktop contract (B6)

The desktop app and its update helper are fixed. The service honours exactly these surfaces and drops everything else. Each piece (S4.10 to S4.14) begins by confirming its row against the desktop source; wire details in `desktop/src-tauri/src/ota/wire.rs` (1,368 lines) were not read when this spec was written.

| Surface | What the service must keep |
|---|---|
| HTTP operations the desktop calls | `client.register`, `client.heartbeat`, `desktop.capture.register|claim|complete`, `desktop.log`, `service.handover {wait_s}` |
| CLI verbs it runs | `service restart`, `service install`, `serve`, `open --print`, `--version`; it sets `PACER_BIN`, `PACER_HOME`, `PATH`. `--pacer-identity` stays with its exact JSON shape (`fixture`, `role`, `version`, `arch`, `bundleId`, `otaMode`, `appleTeamId`, `signingCertSha1`), which `desktop-sign.ts` reads |
| Files it reads or writes | `$PACER_HOME/owner.json` (`{schema:1, owner, executable, at}`, `at` integer seconds, 0600); `desktop-updates/admission.sqlite` (0600, link count 1, no symlinks, read-only snapshot by the helper); `desktop-updates/<installation>.json` (revision compare-and-swap, request receipts); `desktop-updates/native/` (written by the helper, read by the service); the `pacer` command link and `pacer.pre-app-<stamp>` backups; the service registration (the desktop also runs `launchctl` itself) |
| Native control socket | `/private/tmp/pacer-native-<uid>/<hash>.sock`: the hello, registered and prepared frames. The listener, peer proof and fd passing already exist in `crates/server/src/serve/native_*.rs` |
| Bundle layout | `Contents/Resources/pacer`, `pacer-update-helper`, `pacer-release.json`. `pacer-core` disappears at one binary; the desktop's checks of that file and of `cliLayout: "paired"` change in S8.4 |

Dropped because the helper does not read it: the pause and force fallback (already withdrawn), the reconciliation fence and assessment, the legacy bootstrap allowlist for 0.6.2 and 0.7.1 services, the paired-bootstrap shim, the Orca-work blocker, and the self-signed local signing path.

## 5. Design

### 5.1 Self-update (S4.6, S4.7)

Check (`update.check`, `pacer update --check`):

- Feeds: stable `latest.json`; nightly also reads `cli-nightly.json` and takes the newer. If one feed fails and the other answers, the answer is used and the warning names the failing feed. If both fail, the nightly feed's error is returned.
- One 3-second deadline across both feeds; 24 h cache `update-check.json`; opt-out by environment or typed strategy `update_check: false`. Strategy values come from the typed config, never a line-based reader.
- `https` only; redirects must stay `https` without user info. `file://` and loopback `http` are allowed for tests and local mirrors.
- A Homebrew, npm or desktop-bundled executable is reported as `managedBy` and `apply` refuses with the manager's own command.

Apply (`update.apply` job, `pacer update [--check] [--to] [--base] [--no-restart] [--no-reinstall]`), steps Download, Verify, Replace, Refresh integrations, Restart:

1. Fetch `manifest.json`, `SHA256SUMS` and `SHA256SUMS.sig`. Verify the detached Ed25519 signature of `SHA256SUMS` against a key compiled into the binary (B13); then require the manifest and `SHA256SUMS` to agree; then download the one binary and verify its hash and size. Any failure changes nothing. Signature scheme and key handling: one-binary spec, section 6.
2. Stage next to the real target, fsync, run `<staged> --version` and require the expected version, keep `<target>.bak` (hard link, else copy), rename over. A running process keeps its inode. Rust never re-signs a staged binary (D3).
3. Stamp `setup-health.required`, run `<new> integrations refresh --json`, then restart the service around running work.
4. The swap runs in a short-lived detached `pacer _update-apply` child, so a service restart during `update.apply` does not kill the job. Progress goes to the job store; a client sees the final state after reconnect.
5. Quarantine: after the swap, clear the `com.apple.quarantine` attribute on the replaced file or show it is not set (open defect 1198).

Trust note: the signature covers the checksum file, so a compromised release host cannot serve a modified binary to a Rust-to-Rust update. It does not protect the first hop: the last TypeScript updater and every `install.sh` install check hashes from the same origin only. The channel is bound too: the trusted comment is `pacer-release <version> <channel>`, naming the channel of the feed that offered the version. Stable releases are accepted on both channels; a nightly release is refused on the stable channel unless `--to` names it. Feeds are unsigned, so a feed that hides an update (a freeze) is accepted. `install.sh` stays hash-only (section 6, S4.16) and says so.

### 5.2 Desktop update, running work and admission (S4.10 to S4.13)

- One Rust API owns `admission.sqlite`: `begin_work`, `claim`, `finish`, `reserve`, `release`. Every launcher (tasks, sessions, terminals, workflow runs) takes a lease through it before it spawns anything. The table schema and file rules stay readable by the helper.
- A reservation blocks **new** launches and waits, up to a bound, for launches already in flight to finish or expire. It does not wait for running agents (B7): they run in `_attempt` wrappers that outlive a service restart and re-attach (S1.10).
- A crashed lease holder is reclaimed after a stated condition. A service crash during `waiting` or `installing` recovers the update record to a defined phase and never leaves a reservation held.
- Update state machine: phases and revision compare-and-swap in `desktop-updates/<installation>.json`; a restart request names the displayed version and revision, replays are idempotent, and permission expires with the verified desktop session. The service never replaces the app itself; the helper does, after the service authorises it over the native channel.
- Native channel (service side): peer uid, code requirement pinned to the Developer ID Team, process incarnation; fixture mode only behind the cargo feature `ota-fixture`, never in a build without it. The helper is spawned by the service process itself, so its `getppid()` equals the `bootstrap.service.pid` the service wrote, `bootstrap.executable` is the canonical `Contents/Resources/pacer`, and that CLI is signed with identifier `dev.pacer.cli` and the Team. With those three, the shipped helper skips its paired front-and-core parent proof and accepts a single process (read in `ota/helper.rs` and `helper_parent.rs`; the current broker already behaves this way).
- Adoption: one transaction that moves the registration to the bundle's CLI: confirmation names both executables, no launch in flight, write the new registration, swap the job, prove health and process identity, restore the old registration on failure. Takeover reclaim (ADR 0011) is the same transaction with a different precondition.
- `service.handover` no longer moves running work. It returns zero moved and counts runners started by older code that finish where they are.

UNVERIFIED (B7): whether replacing a signed app bundle leaves already-running agent processes valid under macOS code-signing rules. It needs a live check on a signed build. If it fails, the fallback is to wait for running work as today, which is a one-line policy change in S4.10.

### 5.3 Service registration (S4.0, S4.1)

- A launchd plist (`com.pacer.serve`, `RunAtLoad`, `KeepAlive`, log to `$PACER_HOME/logs/serve.log`) or a systemd user unit (`pacer-serve.service`, `Restart=always`), with `HOME`, `PATH`, `PACER_HOME`, `PACER_PORT`. `PATH` is built from detected agent CLIs plus the install directory; the fixed tool list is dropped.
- Restarting the service must not kill running agents or the update child (B7, section 5.1 step 4). The systemd unit sets `KillMode=process` (the default `control-group` would kill every process in the cgroup, and `setsid` does not escape a cgroup). The plist sets `ProcessType=Standard` (a `Background` job, which the old updater wrote, is throttled) and `AbandonProcessGroup`. `_attempt` wrappers and `_update-apply` start their own session and leave the job's process group.
- Install is a transaction: probe the existing job; refuse if another home or port owns it unless `--replace`; back up; write; activate; wait up to 10 s for "running and healthy"; on any failure restore the old file and the old job.
- Uninstall refuses a file without the pacer marker. Install refuses a development or worktree binary.
- When the service asks to reinstall its own registration it cannot boot itself out. It re-executes its binary as `pacer _service-reload` instead of running `/bin/sh -c`.
- All service-manager calls go through `trait ServiceManager` with `Launchd`, `SystemdUser` and a `Fake` that exists only under the cargo feature `test-seams`. Tests use a unique label (`com.pacer.test.<nonce>`) and never the real one.

### 5.4 Agent connect (S4.3 to S4.5)

- One typed transaction: plan (pure, from a `PlannerAdapter`), preview with a revision, consent bound to that revision, apply with a journal and per-file backups, record in `install-manifest.json`, store pre-connect snapshots (files 0600 in directories 0700, 2 MiB cap, 7-day retention), undo and disconnect from recorded actions.
- Editors for JSON, JSONC, TOML where needed and managed text blocks; unrelated content is preserved byte for byte. A file the user changed since the preview is `kept`, not overwritten.
- Crash recovery from `install-transaction.json`. An install lock prevents two writers.
- Existing `install-manifest.json`, `undo/` and journals written by TypeScript stay readable, because users upgrade in place.
- Planners (S4.4): claude-code, codex, cursor, opencode: skill, hooks, status line, optional MCP entry, per-account config directories (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`). Never reads or copies another tool's credentials (SEC-1); snapshots are never logged or returned by an operation.

### 5.5 Setup, doctor, ownership

- `setup.check`: checklist from status facts. `setup.health`: bounded doctor plus setup steps, last-pass fingerprint in `setup-health.json`, marker `setup-health.required` stamped by an update. `setup.init`: create a missing strategy and select a planner without connecting agents (probes local model servers). `onboarding.try`: scratch git repo under `$PACER_HOME/onboarding/`, commit a README, delegate a docs task through normal routing.
- Doctor: a `DoctorCheck` registry that any crate contributes to; this step owns the framework and the install, service, update, hook, notification and link checks. No repairs; one remedy per finding; a check that hangs is marked "unverified" at the run bound.
- Ownership (ADR 0021): `owner.json` is byte-compatible with the desktop's reader and writer. The CLI defers `update` and `service install|uninstall` when the desktop owns the installation (exit 2, "use the app"). `--release-ownership` restores the newest `pacer.pre-app-<stamp>` backup by atomic rename. `pacer uninstall --all` removes only recorded things.
- Development and test builds never act as an owner and never write the real `owner.json`, `/Applications/pacer.app` or `~/.local/bin/pacer`.

## 6. On-disk state

All formats stay readable (P4).

| Path | Format | Writer |
|---|---|---|
| `~/Library/LaunchAgents/com.pacer.serve.plist`, `~/.config/systemd/user/pacer-serve.service` | plist, unit | S4.1 |
| `$PACER_HOME/backups/service/` | plist copies | S4.1 |
| `$PACER_HOME/owner.json` | JSON, 0600 | S4.2 (CLI), desktop |
| `install-manifest.json`, `install-transaction.json`, `install-locks/`, `undo/<key>/` | JSON, files 0600, dirs 0700 | S4.3 |
| `update-check.json`, `cache/agent-detect-<sha>.json`, `cache/cli-help-*.json` | JSON | S4.5, S4.6 |
| `setup-health.json`, `setup-health.required`, `onboarding/` | JSON, marker, scratch repos | S4.8 |
| `desktop-updates/<installation>.json`, `admission.sqlite`, `native/` | record, SQLite, helper journals | S4.10, S4.11, helper |
| `~/.local/bin/pacer`, `pacer.bak`, `pacer.pre-app-<stamp>` | binary, link | S4.7, S4.2, desktop |
| Agent configs (`~/.claude/settings.json`, Codex config, Cursor MCP file, OpenCode config) | JSON, JSONC, TOML, text blocks | S4.3, S4.4 |

Atomic writes everywhere (temp file opened `wx`, fsync, rename; 0600 files, 0700 directories; SEC-7).

## 7. Security and test safety

Sensitive code: service registration, launchd and systemd calls, replacing the running binary, the native socket and peer proofs, `admission.sqlite` (a bug either blocks all launches or lets an update run under live work), edits to other tools' configs (SEC-1, SEC-7), the command link (ADR 0021's incident was a wrong link), and the first Rust-only release being installable by the last TypeScript updater with no way back.

Spawn sites: `launchctl`, `systemctl --user`, the reload re-exec, `<new> --version`, `<new> integrations refresh`, `git` for the scratch repo (with `core.hooksPath=/dev/null`), agent CLI calls (`claude mcp add|remove`, `--version`, `--help`), `lms ls`. Argv only; fixed timeouts (SEC-5).

How every path avoids the real install (AGENTS.md rule): `InstallRoots` resolved once from the environment; a Rust real-install guard (twin of `scripts/lib/real-install-guard.ts`) refuses real roots and the label `com.pacer.serve` unless `PACER_ALLOW_REAL_INSTALL=1`, walking symlinks and dangling links and ignoring case on macOS, and refuses when the running executable is under a worktree or `target/`. Tests use `HOME` and `PACER_HOME` in a temp directory, `PACER_INSTALL_DIR`, the `Fake` service manager, stub agent CLIs on `PATH`, feeds from `file://` or `127.0.0.1`, and the fixture bundle `dev.pacer.desktop.fixture`. Nothing here touches the login Keychain: replays of the old TypeScript updater run on Linux only, and macOS code-signing fixtures use a temporary keychain passed explicitly to `codesign`. Seams are compile-time features (`test-seams`, `ota-fixture`), never environment switches in a release build. A real-launchd scenario runs only on macOS live runs, with a unique label and a drop guard that boots the job out.

## 8. Drop list

None removes a SEC-* or API-5 control.

| # | Dropped | User-visible effect |
|---|---|---|
| D1 | `desktop.reconcile.*` (stubs saying "unavailable") | Refusal (B18) |
| D2 | Pause and force fallback for desktop updates | None; already withdrawn |
| D3 | Local self-signed identity and re-signing of a staged update | Users who have the local identity move from a local-certificate code identity to the release's; macOS may ask again for removable-volume access once. The macOS CLI asset signing is settled in S8.3 (open item in the one-binary spec) |
| D4 | Retired Orca plugin undo, the legacy guard-script check | Doctor no longer reports them |
| D5 | `/v2` setup mapping | None |
| D6 | Legacy bootstrap of services older than the last paired release; paired-bootstrap shim | Those users update once by hand (B14); the manual steps are in the release notes of the first Rust-only release |
| D7 | `pacer self-repair`, `PACER_NO_SELF_REPAIR`, the front door's download of `pacer-core` | None; there is no core to repair |
| D8 | Companion and native-plugin handling in update and install | New clients ignore the fields; the one-binary manifest omits them |
| D9 | Fixed tool list in the service `PATH` (including `bun`, `arkcli`) | `PATH` follows detected agent CLIs |
| D10 | Fixture and self-test commands in the production CLI; the fixture-by-directory-name guess | Behind cargo features only. `--pacer-identity` stays; `--pacer-component-descriptor` goes |
| D11 | Zod-text mimicry in Rust validators | One plain error format |
| D12 | SIGUSR2 handover protocol and survivor lease classes | `service.handover` is a stable-shape no-op |
| D13 | Strategy values read by regex (`update_check`, `update_channel`) | Flow-style YAML now honoured (issue 1097) |
| D14 | `apps.*`, the host-app panel, its Settings page | Refusal (A2, B18); the Settings entry is removed in S4.18 |

## 9. Pieces and acceptance

Sizes are agent-days; tier is builder / reviewer (m medium, L largest). Total 63.5. Every scenario runs through the real binary with `PACER_CORE=off` in a `crates/acceptance` sandbox. Detail and TypeScript to delete: the install and update inventory, section 6. S4.15 does not exist.

| Piece | What | Needs | Tier | Size |
|---|---|---|---|---|
| S4.S | This spec | B6, B7, B13, B14 | m / m | 1 |
| S4.D | [One-binary release design](2026-12-10-one-binary-release-design.md) | none | m / L | 1 |
| S4.0 | Install roots, real-install guard, service-manager seam, atomic file kit, refusals for retired operations | none | m / L | 3 |
| S4.2 | Owner record, handback, uninstall | S4.0 | m / L | 2.5 |
| S4.1 | Service registration and control | S4.0, S4.2, S1.3 | L / L | 4.5 |
| S4.3 | Agent-connect engine | S4.0, S1.2 | L / L | 4.5 |
| S4.4 | Planner adapters | S4.3 | m / L | 5 |
| S4.5 | `agent.*` operations and commands | S4.3, S4.4, C1 | m / m | 3 |
| S4.6 | Release feed and update check | S1.2, S1.3 | m / m | 2.5 |
| S4.7 | Binary self-update | S4.0, S4.1, S4.5, S4.6, S1.10, S1.J | L / L | 4.5 |
| S4.9 | Doctor | S4.1, S4.3, S1.5 | m / m | 3 |
| S4.8 | Setup, health gate, onboarding | S1.5, S1.8, S4.5, S4.9 | m / m | 3.5 |
| S4.10 | Reservation, running-work report, handover | S1.1, S1.4, S1.9a, S1.10, S1.L | L / L | 3.5 |
| S4.12 | Native helper channel, service side | S4.10 | L / L | 4 |
| S4.11 | Desktop update state machine | S4.10, S4.12, S1.13 | L / L | 5 |
| S4.13 | Desktop adoption and takeover, slim | S4.1, S4.2, S4.10 to S4.12 | L / L | 3.5 |
| S4.14 | Desktop capture | S5.3 | m / m | 1.5 |
| S4.16 | One-binary installer | S4.D | m / L | 2.5 |
| S4.17 | In-place upgrade from the last TypeScript release | S4.1, S4.3, S4.7, S4.10, S4.16 | L / L | 3 |
| S4.18 | Exit: gate zero for 40 operations; live validation on macOS and Linux | all | m / L | 2.5 |

### S4.0
1. Given a temp `HOME` and `PACER_HOME`, when any mutating call targets `~/.local/bin/pacer`, `/Applications/pacer.app`, `~/.pacer` or label `com.pacer.serve` through a symlink, a dangling symlink or different case, then it exits non-zero naming the rule and writes nothing.
2. Given a build without the `test-seams` feature and `PACER_TEST_SERVICE_ROOT` set, then it is ignored (the Fake is not compiled in).
3. Given plist input containing `& < > " '` or a unit value with `%`, `$`, newline, then the rendered file parses back to the same argv.
4. Given any of the 8 retired operations, then each answers the fixed refusal.

### S4.2
1. Given an `owner.json` written by the desktop fixture, when the CLI reads it, then it parses; given a CLI-written record, then the desktop reader tests accept it (shared fixture in `test/fixtures/`).
2. Given owner `desktop`, when `pacer update` or `pacer service install` runs, then exit 2 with "use the app" and nothing changes.
3. Given owner `desktop` and a `pacer.pre-app-*` backup, when `--release-ownership` runs, then the command link is the backup, the registration names it, and `owner.json` says `cli`; with no backup it refuses.
4. Given `uninstall --all` on a temp install, then recorded files, the registration and `$PACER_HOME` entries are removed and agent files restored; unrelated files stay.
5. Given no `owner.json` and a desktop consent file, then the desktop owner is written once (issue 680).

### S4.1
1. Given the Fake manager and no registration, when `pacer service install` runs, then a plist with the expected argv and environment exists in the temp `LaunchAgents` and `service status --json` reports installed, running, healthy.
2. Given a registration owned by another home or port, when install runs without `--replace`, then it fails with the conflict text and changes nothing; with `--replace` it succeeds.
3. Given bootstrap fails, or the service is not healthy within 10 s, then the old file and old job are restored, the exit is non-zero, and the error names the log path.
4. Given a file without the pacer marker, when uninstall runs, then it refuses.
5. Given a binary under `target/` or a worktree, when install runs without `PACER_BIN`, then it refuses.
6. Given install requested through the operation from inside the running service, then the reply returns, the service restarts under the new registration and status is healthy.
7. Given a Linux user unit with a unique name and a detached child running, when the unit restarts, then the child survives (`KillMode=process`).
8. Live on macOS with a unique label: bootstrap, status, restart and bootout work, and the drop guard removes the job even if the test panics.

### S4.3
1. Given a temp `HOME` with a Claude settings file holding user hooks, when preview then connect with the preview revision run, then only pacer's entries change and the user's entries are byte-identical.
2. Given a stale revision, then connect refuses and changes nothing.
3. Given a crash injected after the first file write, when the service restarts, then the journal rolls back and no partial edit remains.
4. Given connect then undo within 7 days, then every changed file returns to its pre-connect bytes; after 8 days undo refuses with the stated reason; a snapshot set over 2 MiB connects and reports "no undo" with the reason.
5. Given a TypeScript-written manifest and undo directory from a fixture, when `agent.undo` runs, then it restores correctly.
6. Given another process holds the install lock, then a conflict, not a partial write.

### S4.4
1. Given each agent's fixture config directory, when preview runs, then the change list matches golden files in `test/fixtures/` (create, update, unchanged, kept).
2. Given `--mcp`, then the MCP entry is added; `--no-mcp` removes only pacer's entry.
3. Given a user-edited pacer skill file, then update keeps it and doctor reports "you changed".
   Note (S4.4 build): the Rust planners keep the TypeScript behavior, which rewrites the pacer skill file on every connect and keeps only edited plugin skills. Acceptance 3 is not met for the pacer skill until a later change; "you changed" belongs to doctor (S4.8/S4.9).
4. Given an agent stub that rejects `mcp add`, then connect reports a note and leaves files consistent.
5. Given the tests run, then no file outside the temp `HOME` is read or written.

### S4.5
1. Given an executor session, when any `agent.connect|undo|disconnect` or install verb runs, then it is refused.
2. Given PATH stubs for claude and codex, when `agent.detect` runs twice, then the second call is cached and a changed `PATH` invalidates it.
3. Given a connected install and a newer binary, when `integrations refresh --json` runs, then rows are `current|refreshed|conflict|failed` and the exit code is 1 on any conflict or failed row, 0 otherwise.
4. Given the web app's order preview then connect with consent and revision, then the result carries undo information.

### S4.6
1. Given a `file://` feed with a newer stable, when `update.check` runs, then `available` is true and the cache is written; within 24 h without `force` no fetch happens.
2. Given nightly with a failing stable feed and a working nightly feed, then the nightly answers with a warning naming the failing feed (issue 1090).
3. Given flow-style strategy YAML with `update_check: false`, then the check is disabled.
4. Given a redirect to `http` or with user info, then the check fails closed.
5. Given a Homebrew-prefixed executable, then `managedBy` is reported and `apply` refuses.

### S4.7
1. Given a `file://` feed with a newer one-binary release and a temp install directory, when `pacer update` runs, then the binary is replaced, `.bak` holds the old one, the Fake manager saw a restart and `--version` reports the new version.
2. Given a bad or missing signature on `SHA256SUMS`, or a manifest that disagrees with `SHA256SUMS`, or a body with the wrong hash or size, then nothing changes and the old binary still runs.
3. Given the staged binary fails `--version` or reports another version, then nothing changes.
4. Given a kill between staging and rename, then the old binary is intact, a retry succeeds and no `.bak` is lost.
5. Given the service restarts during `update.apply`, then the job still finishes and a client sees the final state.
6. Given running attempts, when the service restarts after update, then they keep running and re-attach.
7. Given owner `desktop`, a Homebrew or npm install, or a delegated-task caller, then refused with the stated message.
8. Given the replaced file carries a quarantine attribute, then it is cleared.
9. Given a build without `test-seams`, when `SHA256SUMS.sig` was made with the test key, then it is rejected. A trusted comment with another version is rejected. A nightly release offered to a stable client is refused without `--to`. A nightly client accepts a newer stable release signed with channel `stable`.
10. Given `pacer update --to` a TypeScript-era version that has no `.sig`, then it fails (intended: no rollback).

### S4.9
1. Given a healthy sandbox, then `doctor.run` returns ok with no warnings and stores the report.
2. Given a missing registration, a stale hook file, a missing agent binary or a modified pacer skill, then each is a separate finding with its documented remedy.
3. Given a check that hangs, then the run finishes at the bound and marks it "unverified".
4. Given two runs, then no file changes except the report.

### S4.8
1. Given a fresh home, when `setup.check` runs, then executors, planner, first delegation and policy are `todo`; after `setup.init` the planner item is done.
2. Given `.required` present after a binary change, when `setup.health` runs with trigger `update`, then the gate runs within its bound, writes the fingerprint and clears the marker; an unchanged fingerprint may skip the full stage.
3. Given `onboarding.try` with a stub executor, then a scratch repo with a committed README exists, a docs task is queued through normal routing, and two concurrent calls give one "already starting" conflict; with no executor, "Add an executor first".
4. Given `setup.skip` or `onboarding.skip`, then the checklist shows it skipped and the `setup` change event fires.
5. Given an executor session, then `onboarding.try` is refused.

### S4.10
1. Given a reservation held by a transaction, when a task or session launch is attempted, then it is refused with the update reason and no process starts.
2. Given a launch that began before the reservation, then the reservation waits for its lease to finish or expire.
3. Given a holder killed with SIGKILL, then the stale lease is reclaimed after the stated condition and the table passes the helper's snapshot checks (0600, link count 1).
4. Given running wrappers and a service restart, then `service.work` lists them with versions and `service.handover` returns zero moved without error.
5. Given a running `_attempt` wrapper whose executable path no longer exists after a bundle swap, when the service restarts, then it still re-attaches; no path or identity check on the service side refuses it.
6. Given the old updater's restart, then `/health` (header `X-Pacer: 1`, body `{ok, pid}` with the manager's pid), `version.get` (`{pacer}`, Bearer token) and `service.handover {wait_s:60}` (`{pacer, tasks, sessions, handed_over, kept_on_previous_runner, summary, deferred?}`) answer in those shapes.
7. Given a TypeScript-written `admission.sqlite` fixture, then Rust reads it, and the desktop helper's reader test accepts a Rust-written file.

### S4.12
1. Given a peer with the wrong code requirement, wrong uid or a reused pid, then the hello is refused and logged once per reason per 5 minutes.
2. Given a helper stub replaying the frames of one successful and one failed update, then the service records `committed` and `rolled back`.
3. Given the helper closes the socket mid-handshake, then no reservation stays held.
4. Given a build without the `ota-fixture` feature, then no fixture lease or self-test command exists.
5. Given a helper stub spawned by the service, then its `getppid()` equals the `bootstrap.service.pid` the service wrote, and `bootstrap.executable` is the canonical `Contents/Resources/pacer`.
6. Live: the OTA fixture modes of the live harness pass against the Rust service in a sandbox.

### S4.11
1. Given a registered installation fixture and a feed with a newer version, when `check`, `download` and `restart` with the displayed revision run, then the record moves through the documented phases and the helper stub receives the install authorisation.
2. Given a stale revision or a replayed request id, then the call is rejected or replayed idempotently with no second effect.
3. Given running work, then `restart` blocks only new launches and never kills work; `cancel` before reservation returns to idle.
4. Given a service crash during `waiting` or `installing`, then on restart the record recovers to a defined phase and nothing stays reserved.
5. Given an older helper on the nightly channel, then status shows the "too old" text and no check is attempted.
6. Without a registered desktop, then the documented "unavailable" answer.

### S4.13
1. Given a CLI-owned registration, owner consent and no launch in flight, when `adopt` runs with the right confirmation paths, then the registration names the bundle CLI, `owner.json` says `desktop`, the service is healthy and running attempts are untouched.
2. Given a wrong confirmation path, then refused.
3. Given the new job fails to come up, then the old registration and job are restored and `owner.json` is unchanged.
4. Given `adoptCancel` before reservation, then nothing changes.
5. Given a crash mid-swap, then on restart the old or new registration is complete, never half.

### S4.14
Given a registered worker with two windows, when `request`, `claim`, upload and `result` run, then the result has PNG metadata and a fetchable image; an oversize (over 16 MiB or 16384 px) or non-PNG upload is rejected; a second claimant gets nothing; an expired credential must register again; a service restart drops pending requests with a clear status.

### S4.16
1. Given `PACER_RELEASE_BASE=file://<tmp feed>` and `PACER_INSTALL_DIR=<tmp>`, when `install.sh` runs, then one executable is installed and `--version` works; a bad hash, a missing asset or an `http://example.com` base fails with nothing installed.
2. Given a second run with a newer version, then the first is replaced atomically.
3. Given the nightly channel variable, then the newer of the two feeds is installed.
4. Given a leftover `pacer-core`, then the installer leaves it and nothing executes it.

### S4.17
The fixture records the exact last TypeScript tag (v0.22.0 today). The oldest desktop helper still offered the update is covered as well as the newest.
1. On Linux only: given a temp install built from the recorded fixture, when the old `pacer update` runs against a feed carrying the first Rust-only build, then the binary is replaced, the service restarts under the Fake manager and status is healthy. It is not run on a developer's Mac: the old updater calls `/usr/bin/security` and `codesign` by absolute path and would use the login Keychain's `pacer local code signing` identity if present.
2. Given leftover `pacer-core` and TypeScript state files, then the Rust binary deletes `pacer-core` on first start, logs it once, never executes it and loses no data (B19).
3. Given a task still running under a TypeScript `_run` runner at upgrade time, then it finishes and its result is recorded, or it is marked interrupted; `pacer-core` is not deleted while such a runner holds it. Detection: the task store has an attempt row in a running state with a TypeScript runner marker, or a live process whose executable is `pacer-core` that the service itself recorded; the delete is retried at the next start.
4. Given a desktop install with `owner.json` `desktop`, then the CLI defers and the desktop OTA fixture upgrade completes.
5. Given a macOS fixture binary re-signed with `codesign` and an identity in a temporary keychain passed explicitly with `--keychain`, and one signed otherwise, then the first Rust start works with either signature. The login Keychain is never touched and the old updater is not run for this.
6. Given the live OTA fixture with a helper built from the source of the shipped tag with the `ota-fixture` feature, when it swaps a paired old app for the first one-binary app, then the update commits. The production signed helper cannot drive the fixture bundle; its behaviour on a signed app stays UNVERIFIED until S8.9. Wire frames (`ota/wire.rs`) and any post-commit readiness step are the unread part.
7. Live on macOS and Linux with sandbox homes only: no real launchd label, no real install path.

### S4.18
Every scenario above passes with `PACER_CORE=off`; the per-area gate shows zero `stays_forwarded`, `proxy_forward`, `core_bridge_sync` and `exec_core` for the 40 operations; `src/update`, `src/install` (this area's part), `src/service`, `src/setup`, `src/desktop`, `src/apps` and `src/onboarding` are deleted or hold only records for other areas; the docs (`docs/install.md`, `docs/distribution.md`, `docs/desktop-updates.md`, ADR 0021 status) are updated; live validation (CT-11) evidence is recorded and unverified surfaces are named (the signed-bundle behaviour of B7 and the signed-desktop checks of issue 681).

## 10. Not verified

- The helper's frame set (`ota/wire.rs`) and whether `crates/server/src/serve/native_*.rs` already covers it.
- B7 on a signed macOS bundle (section 5.2).
- Exact formats of `install-manifest.json`, undo metadata and the Codex config edits (TOML or JSONC); S4.3 starts from fixtures of real TypeScript output.
- The body of the daily update-check loop in the TypeScript background worker.
