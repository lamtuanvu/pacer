# Desktop updates

Desktop OTA updates install one complete macOS release: the app, bundled service,
CLI and embedded UI. The first OTA-capable release must be installed manually.
Production publishing remains disabled until the signed native validation matrix
is accepted; an unsigned development build does not enable production OTA.

The disposable Apple Silicon harness has verified a complete upgrade and recovery
from failed candidate startup, helper crash, and interruption after installation.
Recovery checks include fresh desktop/service sign-in, data preservation, and
continued app/service operation after the recovery job retires. Deliberate
restoration failure also preserved recovery evidence and kept admission closed.
This is development evidence using disposable signatures. Developer
ID signing, notarization, Intel execution and reboot recovery still require release
validation. The native adapter does not yet advertise service adoption; its API
and interface remain capability-gated until native adoption validation passes.

## Connection failures

Connecting the desktop for updates does not require every pacer process to be
idle. The service's own process tree and enrolled lease trees (including
delegated `_run` / `_session` work) are covered. Short-lived same-path CLI
clients (status, hooks, `msg inbox`) do not refuse an install forever;
`reserveIdle` drains enrolled leases before binaries are replaced. Running
processes keep their old inode after a bundle replace and are not restarted by
the replace itself. Only an unrecognized foreign-path pacer binary blocks an
install. While an approved update waits for running tasks, Settings → Updates
shows **Waiting for work to finish** (for example, "Update will install when N
running tasks finish"), not that automatic updates are unavailable.

### Stale local admission leases

Admission prunes local leases whose process cannot still be that incarnation:

- Not remote and not Orca, and the lease `bootId` differs from the current boot →
  dead. Local processes, including detached children, never survive a reboot.
- The lease `runDir` path no longer exists → dead (local leases).
- Same boot, owner pid gone or reused, `runDir` unfinished → keep only when
  `runDir/child` or `runDir/pid` names a process still alive on that boot
  (identity via `pid+birth+bootId` from the live process). If no live child can
  be identified, the lease is dead.
- Remote and Orca leases still need positive completion evidence, as before.

If the desktop cannot verify its connection to the service (identity, registration
or signing), Settings → Updates reports **Automatic desktop updates are
unavailable**, with the reason when the native shell can provide it. Normal
service work may continue. A missing desktop update status does not mean that a
desktop update was checked or installed. Manual installation is a separate,
labelled fallback option.

CLI-installed services can lack the release identity and native channel required
by desktop updates. An explicit legacy-service bootstrap is being designed to
transfer a supported service safely; the connection diagnostic alone does not
perform that transfer or grant update authority.

### Desktop is newer than the running service

The desktop window loads its screens from the running service. If that service is
older, the desktop shows both live versions before opening those screens. Choose
**Continue current work** to use the older screens for now; new controls such as
Dispatcher appear only after the service itself runs the newer release. The
desktop checks the live service response, not just a CLI file on disk.

For a separately installed older service, finish running tasks and terminal
sessions before using that installation's update method. Its legacy updater may
restart the service immediately. The old **Settings → Updates** button does not
wait for active work. Update the CLI with its original installer (`pacer update`,
`brew upgrade pacer`, or `npm install -g @lamtuanvu/pacer@latest` as appropriate),
then run `pacer service restart` after work has finished. Quit and reopen the
desktop; confirm the running service version shown there matches the desktop
version. A CLI version shown by `pacer --version` alone does not prove that the
already-running service has restarted.

On macOS, when the running service is this desktop's own older service (the
launchd job runs this bundle's `Contents/Resources/pacer serve` for this pacer
home and port, and no update or maintenance journal, adoption or attached service
is in flight), the desktop restarts it onto the bundled binary with the bundled
CLI's `pacer service restart`, which hands running work over, then reconnects.
It tries once per pair of service and app versions per launch. If the restart
fails, or the desktop cannot prove it owns the service, it shows the
outdated-service page with the link to these instructions instead. The desktop
never restarts a foreign, attached or CLI-owned service, and on Linux it never
restarts the service unit itself.

### Service replaced by another build

If a previously consented desktop service runs from a build the app cannot
verify, the desktop offers **Use the app's service** before its normal version
check. The confirmation is a page bundled with the app, not the service's web
app. It shows both command paths, the version the other build reports, the
service label, port, data home and any work counts it can read. **Not now**
keeps the current service and is remembered for that executable identity. A
changed executable causes the choice to appear again. While the offer is open,
the desktop checks the service about every 30 seconds instead of continuously.

If you chose to keep your own command at Welcome, the launch is never
interrupted: that choice is offered only in **Settings → Updates**, which
reports that automatic updates are unavailable for a service the app cannot
verify and offers **Review service replacement**. The confirmation page, **Not
now** and the transaction below are the same; the service changes only when you
confirm it there. A committed replacement also records that you chose the app's
service, so the desktop stops running your own command for its own calls.

**Settings → Updates** explains that the service was replaced and offers
**Review service replacement**, which opens the same confirmation page, also
after **Not now**, and is the only way to reach the offer for a command you
kept at Welcome. Settings also notes when the terminal command and the
service run different builds.

Confirming stops the inspected service job, registers the signed CLI bundled
with the app and verifies the new service. Stopping waits, on awake time, for
that one job and its process to actually go away before anything else happens;
no other process is ever signalled. Settings and task data stay in the same
home; the original command file stays in place. The optional terminal
checkbox moves that file to a timestamped `pacer.pre-app-*` backup and links
`~/.local/bin/pacer` to the bundled CLI. If that step fails after the service
was replaced, a notification says so; move `~/.local/bin/pacer` aside and reopen
pacer, which offers to recreate the command. If the service changed after you
reviewed it, nothing is changed. **Use the app's service** is shown as
unavailable, and ignores clicks, for a second after the page appears or the
window regains focus.

If startup fails, the original registration and service are restored. A
separate recovery job finishes the restore even if the helper or the desktop
stops during the switch. If the helper stopped before that job was set up, the
desktop runs the recovery itself, once per desktop launch, but only when this
app started the transaction since the Mac last started up. Until the
transaction finishes, the desktop shows that
the service is being replaced and does not install, start or sign in to the
service. It then shows **Kept your current service** with the reason. **Continue
current service** also hides the offer for that build, like **Not now**.
**Review service replacement** opens the offer again for a new attempt, also for
a build you dismissed before; the service changes only if you confirm it. If
recovery cannot verify the original service, the desktop shows **Service
replacement needs attention** on every launch. It shows the same page when a
transaction record can't be read, when the recovery run in this launch left it
unfinished, or when another app copy or an earlier startup of the Mac began it.
Keep the transaction files under
`$PACER_HOME/desktop-updates/native/takeover/` and follow the recovery guidance
below. Older committed, restored or never-started transactions are removed once
a newer one exists; recovery-failed and unreadable ones are kept.

## Updating

Open **Settings → Updates** while the desktop is connected. Pacer checks daily
and downloads eligible updates automatically by default. Turn off automatic
downloads to choose when to download; **Check for updates** remains available.
After the complete package is verified, choose **Restart to update**.

### Updates never wait forever

Nothing keeps running through a desktop update. The installer deletes the replaced
app, and macOS can then no longer identify a process started from it, which fails
the installer's later checks. Instead, pacer stops work and resumes it. The grace
period is measured on awake time from the first waiting check:

- **First 2 minutes:** the update waits, and the screen lists what it waits for.
- **After 2 minutes:** pacer pauses each running task it waits for. It records the
  task in `state/desktop-update-paused.json`, then stops it. The update then waits
  only until the task's processes exit. Records of paused or ended tasks and runs
  of older attempts stop blocking. Orca-bound work stops blocking too, because its
  worker runs in Orca, not in the pacer app. Pacer also closes every open terminal.
  After the update each shell reopens in the folder it was opened in, with its title;
  programs running in it and its history are lost. Commands pacer itself started in a
  terminal, such as a sign-in, are not run again.
- **After 10 minutes:** nothing blocks the update.

The native helper accepts a reservation only beside survivor leases, so work it
no longer waits for is removed from the admission state. That happens only when
the reservation then succeeds.

Once no update is in flight, pacer retries each paused task that is stopped.
That applies whether the update committed, rolled back or was cancelled, even
when the desktop is not connected. The retry keeps the worktree and tells the
agent it was paused for an update. A task still finishing its stop is retried on
a later pass. A task you restarted yourself is left alone.

A waiting request whose version is already installed, for example after a
manual install, clears itself.

The waiting screen offers **Cancel update** until installation starts.
Cancelling retains the download and requires a new restart request. Quitting
the requesting desktop or restarting the machine also expires a waiting
request.

During installation, the managed service holds new work. The replacement desktop
and service must authenticate, read state successfully and complete desktop
sign-in before work resumes. Startup verification has a 120-second limit measured
while the computer is awake. The native helper continues recovery independently
of the app and service.

The CLI exposes the same service operations. Use the registered installation ID
and current revision from status; a restart additionally pins the offered version:

```sh
pacer desktop-update status --installation INSTALLATION_ID --json
pacer desktop-update check --installation INSTALLATION_ID
pacer desktop-update download --installation INSTALLATION_ID
pacer desktop-update restart --installation INSTALLATION_ID --version VERSION --revision REVISION
pacer desktop-update cancel --installation INSTALLATION_ID
pacer desktop-update configure --installation INSTALLATION_ID --auto-download off
```

A stale revision returns a conflict so another client's decision cannot be
overwritten. Keep `--request-id` unchanged when retrying an uncertain request;
reuse with different parameters is rejected. A running service and verified
desktop connection are required for actions. These commands are separate from
`pacer update`, which updates standalone CLI installations.

### Update channel

**Settings → Updates → Update channel** chooses **Stable** (the default) or
**Nightly**. Nightly builds are untested daily snapshots of main, signed with the
same updater key and versioned `<next-minor>-nightly.<YYYYMMDDHHmm>` (for example
`0.16.0-nightly.202611171700`). The choice is the `update_channel` setting, so
`pacer config set update_channel nightly` does the same thing, and it applies to the
standalone CLI too (see [Update checks](cli.md#update-checks)). Changing it asks
for a new check right away.

The service reads the setting on every check and passes it to the native helper.
Feed addresses are built into the app; the setting picks between them and never
supplies one. On stable, the helper reads only `stable.json`. On nightly it reads
`stable.json` and `nightly.json` and offers the newer release, so a stable release
that is newer than every nightly is still offered. If one feed can't be read, the
other is used.

Pacer never downgrades. Switching a nightly install back to stable offers nothing
until a stable release newer than the installed nightly ships; Settings says
"You'll move to the next stable release when it's newer than this nightly." Then
the update proceeds as usual.

## Ownership and compatibility

ADR 0021 records which one installation — the CLI or this app — owns the service, the
`pacer` command, updates and agent hooks, at `$PACER_HOME/owner.json`. The app becomes the
owner when you accept its Welcome/Consent screen, or when a service replacement (above)
commits; from then on `pacer update` and `pacer service install|uninstall` from the CLI
exit with a message to use **Settings** here instead, unless that CLI process is this app's
own bundled copy. `pacer update --release-ownership` or
`pacer service install --release-ownership` from a terminal hands the installation back to
the CLI — it restores the terminal command from its `pacer.pre-app-*` backup when one
exists, re-registers the service from the CLI, and records the CLI as owner; it refuses
while tasks or terminal sessions are running unless run with `--force`.

Pacer verifies the canonical app, signed executable identities, process
incarnations, service registration, data home and port. A matching process name
or listening port does not establish ownership. The destination must be writable
without administrator access. Permission failures never trigger elevation.

An attached external service keeps its own update method. A compatible desktop
update replaces only the app and reconnects to that same service. It does not
stop the external service or change its registration, CLI, hooks or data. Taking
ownership requires the separate explicit service-adoption flow; an unsupported
service cannot be adopted by force.

When **Use the desktop service** is available, its confirmation shows the current
and replacement service executables, registration label and port. The change
waits for active work, then switches the registration to the bundled CLI and
verifies the desktop's connection. It preserves the external CLI files and data.
**Cancel service change** is available while waiting. If startup fails, recovery
restores and verifies the original service registration. A completed transfer
shows the previous and resulting installation IDs.
When the external service uses launchd's `Background` process type, the managed
service registration uses `Standard`; recovery retains the exact original
registration bytes. This launch-mode change is still undergoing signed native
validation and does not make service adoption available in production.

For CLI adoption, first read status and confirm the two displayed paths:

```sh
pacer desktop-update adopt --installation INSTALLATION_ID --from-service CURRENT_EXECUTABLE --to-service DESKTOP_EXECUTABLE
pacer desktop-update adopt-cancel --installation INSTALLATION_ID
```

These paths confirm the inspected change; they cannot select another executable.
An explicit `--revision` for `adopt` uses the update revision; `adopt-cancel` uses
the separate service-change revision shown in status.

The initial supported baseline must implement admission and recovery. Known old
or conflicting pacer processes block maintenance when their work cannot be
accounted for. Process enumeration cannot reliably identify an arbitrarily
renamed legacy executable; do not run independent older binaries against the
same data home during maintenance. Stale local leases follow the prune rule in
[Stale local admission leases](#stale-local-admission-leases) so an unfinished
`runDir` from a previous boot cannot block install forever.

The bundled CLI refuses standalone self-replacement, including direct execution
from inside the app. Update the whole desktop package instead. Linux and Windows
OTA, remote host updates and automatic changes to npm/Homebrew installations are
outside this macOS feature.

## Recovery

When the desktop cannot verify the running service version, or detects an older
release, its bundled screen shows the observed releases and conservative manual
guidance. The version check does not establish installation ownership, active
work, or permission to reconcile the service. Identify the installation owner
and finish tasks and terminal sessions before any update or restart. A legacy
updater can restart immediately. For standalone installations use `pacer update`
and, if needed, `pacer service restart`; Homebrew uses `brew upgrade pacer`, and
npm uses `npm install -g @lamtuanvu/pacer@latest`. An external service remains
attached and its owner manages it. Continuing current work acknowledges the
observed release for this session; it does not authorize a service change.

If startup verification fails after installation begins, pacer restores the
previous complete package and managed registration, then verifies them before
reopening work admission. Settings, task history and credential references stay
in place; recovery does not replace the data directory with an old snapshot.
The failed candidate is excluded from automatic retry. Cancelling before
installation does not quarantine the candidate.

A successful release is not automatically rolled back after it begins accepting
work. If restoration cannot be verified, pacer reports recovery failure and
retains the journal and backup. Keep those files and the data home, quit the
desktop, and report the diagnostic information through the repository's issue
tracker. Do not delete the recovery directory or manually reopen the work gate.

Private recovery records live under `$PACER_HOME/desktop-updates/`. They include
process and installation authority and are not public API payloads. Avoid posting
these files wholesale; redact private paths and identifiers in a diagnostic
report. Update signatures and Apple code identity are checked before candidate
code executes. Production builds use a compiled trust key and signing team. Their native
transport library is signed with the same team and verified before loading;
runtime environment variables cannot redirect desktop update trust.
Release validation starts the signed helper's native runtime and updater plugin
before notarization, in addition to testing the CLI's native socket transport.

See [distribution](distribution.md#signed-macos-desktop-updates) for release
requirements, [live validation](testing/live-validation.md) for disposable
fixtures, and [the architecture decision](decisions/0001-desktop-ota.md) for
maintenance and recovery boundaries.
