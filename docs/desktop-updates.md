# Desktop updates

The macOS desktop app updates itself. One release holds the app, the background
service, the CLI and the UI. The app replaces itself and then makes the service
match. Nothing has to finish or be healthy first: running tasks, the state of the
service and an earlier failed update do not stop it
([ADR 0034](decisions/0034-desktop-updates-never-blocked.md)).

Versions up to 0.22.x use the previous updater, which waits for open work and can
roll back. They update to the last 0.23.x release, which has the app's own updater,
and continue from there. If one of them is stuck, see
[Stuck on a failed update from an old version](#stuck-on-a-failed-update-from-an-old-version).

## Updating

The app checks for a new version shortly after it starts and then every six
hours. **Settings → Updates** shows the installed version, the state of the
update, the service version and **Check for updates**.

When a version is available, choose **Install** *version* in Settings or on the
notice. The app then:

1. downloads the package and checks its signature against the update key built
   into the app;
2. asks the service to pause running work, for at most 15 seconds;
3. replaces `pacer.app` and relaunches on the same page;
4. restarts the service on the new version, which resumes the paused work.

An install you ask for is never refused. One asked for while a background check
is running is not dropped: it installs what that check finds.

A release is installed only if its signature also names its version, so a feed
cannot offer an older package under a newer version number.

Settings and the tray take the update state from the app itself, not from the
service. The relaunch keeps a custom `PACER_HOME` or `PACER_PORT`.

The tray popover keeps showing an available update after the service stops
answering. A popover opened before the app first reached the service shows the
service page, with the same update actions as the window on the pages that have
them. The menu-bar item marks an update only while it is showing the service's
status.

### When the service is not working

The update needs no service. The pages the app shows when it cannot start, reach,
sign in to or use the service, the service belongs to another installation or the
command-line tool is missing offer **Install the latest version**
and **Download the latest version**. Install the latest version is also the retry
after a failed update. Only the download is offered while a download or install
is already running and when the app cannot replace itself. The setup, permission
and **Use the app's service** pages do not have them.
**Try again** for the service itself is on the sign-in page.

When the app owns the installation and `pacer service install` fails, it checks
for a newer release at once, at most once every five minutes, instead of waiting
for the next scheduled check. A release found this way follows the automatic
install setting.

### Running tasks

Running tasks and agent sessions are paused before the app is replaced and
resumed by the new service with the agent's own session resume, in the same
session and worktree. A resume is not a retry and does not count against the
task's attempt limit. If the pause does not finish in time, the update goes ahead
and the new service resumes whatever has no live agent. The same happens after a
service crash or a reboot.

Antigravity has no headless session resume, so its conversation is replayed into
a new session. A session that the agent reports as gone fails the task with that
reason; retry it from the task.

When the CLI owns the installation, an app update does not restart the service,
so nothing is paused.

### Automatic installs

**Install updates automatically** in **Settings → Updates** is on by default. A
found update installs when the app window is not in use (hidden, or not the
focused window). While you are using the window, the app shows **Update available**
and looks again every few minutes. Turn the switch off to install only when you
ask.

### Update channel

**Settings → Updates → Update channel** chooses **Stable** (the default) or
**Nightly**. Nightly builds are untested snapshots of main, signed with the same
update key and versioned `<next-minor>-nightly.<YYYYMMDDHHmm>`. Changing the
channel starts a new check.

The choice is the `update_channel` setting, so
`pacer config set update_channel nightly` does the same thing, and it applies to
the standalone CLI too (see [Update checks](cli.md#update-checks)). Automatic
installs are a setting of the app alone.

On Nightly the app offers the newer of the stable and nightly releases. Pacer
never downgrades: after switching back to Stable, nothing is offered until a
stable release newer than the installed nightly ships.

### When an update fails

A failed update leaves the installed app in place. A download that receives
nothing for 60 seconds, or is still running after 30 minutes, fails like an
unreachable server. Each failure offers
**Download the latest version**, which opens the release page; install the
`.dmg` over the old app as for a [new install](../README.md#macos-desktop-app).

| Message | Meaning and what to do |
| --- | --- |
| "pacer couldn't reach the update server." | The feed or the download could not be fetched. Check the connection, then **Try again**. |
| "The download didn't pass its signature check, so it was not installed." | The package was damaged or not signed with pacer's key. **Try again**; if it repeats, download the latest version and report it. |
| "pacer can't replace itself in the folder it is installed in." | Your user cannot write to that folder. Install the downloaded `.dmg` by hand, or move the app to a folder you can write to. Pacer never asks for administrator rights. |
| "The update couldn't finish." | Anything else. **Try again**, or download the latest version. The app log has the error. |

**Move pacer to Applications** means the app cannot replace itself where it runs:
it was opened from the folder it was downloaded to (macOS runs a read-only copy),
or it is on a read-only disk. Only the download is offered. Move `pacer.app` to
Applications and open it again.

**Updates unavailable** means this is a development build without an update key.

### Stuck on a failed update from an old version

An old version can stay on **Recovery needs attention**, or keep refusing to
update or to start the service. To recover:

1. Quit pacer.
2. Download the latest `.dmg` from
   [GitHub Releases](https://github.com/lamtuanvu/pacer/releases/latest) and drag
   `pacer.app` over the old one.
3. Leave `~/.pacer` (or your `PACER_HOME`) as it is. It holds your settings and
   tasks.
4. Open the app. It removes the old updater's leftover files and background jobs
   and registers the service again.

Releases after the 0.23.x bridge line no longer carry the previous updater. An old
version's updater reads the first-generation feeds (`stable.json`, `nightly.json`),
which stay on the last 0.23.x release, so it installs that release, and that
release then updates itself from `stable-2.json` or `nightly-2.json`
([distribution](distribution.md#signed-macos-desktop-updates)).

## The service follows the app

When the desktop app owns the installation, it runs the bundled
`pacer service install` whenever the service needs it: the service is not
registered or loaded, it stops answering, it runs another version than the app,
or it is registered to another executable (a CLI install, Homebrew, or a
terminal command that no longer points at the app). A registration through a
link that resolves to the app's CLI counts as the app's; the app's own installs
register the bundle path itself. Before it replaces a service that is answering,
it asks that service to pause running work, which the new service resumes. This
is the same step after an update, a crash, a manual install or a takeover.

If the install fails while the current service still answers, the app resumes the
work it paused and keeps using that service, even when it is older than the app.
The first failure is a notification ("pacer couldn't move the service to this
app's copy"), and **Settings → Updates** shows the same headline, the reason in
plain words, the error under **Technical details**, and **Try again**. The app tries again on
its own, after 20 seconds for the first three failures, then every 5 minutes, and
pauses work only right before each try. **Try again** tries at once. If the app's
own command-line tool is missing, it does not retry and says to reinstall pacer.
If the current service is too old to use at all, or no service answers, the app
shows the service failure page instead, with the reason, **Try again**, **Install
the latest version** and **Download the latest version**.

A service that answers but refuses sign-in for 30 seconds is registered again.
Because that restarts running agents, the next such attempts wait 5, then 15, then
30 minutes each. A successful sign-in resets the wait. **Try again** signs in at
once and clears the wait; if sign-in is still refused 30 seconds later, the
service is registered again.

Moving `pacer.app` keeps it the owner: when the app command recorded as owner no
longer exists, the moved app records its new path. A second copy of the app does
not take over while the recorded one is still there.

On every launch the owning app also deletes what the old updater and the old
service takeover left behind: the recovery jobs of the installations and takeovers
recorded under this `PACER_HOME`, and their transaction folders and records under
`$PACER_HOME/desktop-updates/` (including `native/takeover/`). The transaction
folders held full copies of the app, so this frees disk space. An old update
whose journal is unfinished and whose files changed in the last ten minutes is
left alone until a later launch. Another pacer home's jobs are not touched.

On Linux the app does not restart the service unit itself.

## Ownership

[ADR 0021](decisions/0021-single-installation-owner.md) records which one
installation, the CLI or this app, owns the service, the `pacer` command, updates
and agent hooks, at `$PACER_HOME/owner.json`. The app becomes the owner when you
accept its Welcome/Consent screen, or when you choose **Use the app's service**
(below);
from then on `pacer update` and `pacer service install|uninstall` from the CLI
exit with a message to use **Settings** here instead, unless that CLI process is
this app's own bundled copy. `pacer update --release-ownership` or
`pacer service install --release-ownership` from a terminal hands the
installation back to the CLI: it restores the terminal command from its
`pacer.pre-app-*` backup when one exists, re-registers the service from the CLI,
and records the CLI as owner. It refuses while tasks or terminal sessions are
running unless run with `--force`.

An attached external service keeps its own update method. An app update replaces
only the app and reconnects to that service. It does not stop it or change its
registration, CLI, hooks or data.

The bundled CLI refuses to replace itself, including when run from inside the
app. Update the whole app instead. Linux and Windows desktop updates, remote host
updates and automatic changes to npm or Homebrew formula installs are outside
this macOS feature.

### Desktop is newer than the running service

If the service is older and the app cannot restart it (it does not own it, or the
restart failed), the app shows both versions before opening the screens, which are
served by
the running service. **Continue current work** uses the older screens for now. It
does not authorize a service change.

Update that installation with its own method: `pacer update`,
`brew upgrade pacer`, or `npm install -g @lamtuanvu/pacer@latest`, then
`pacer service restart` if needed. Finish running tasks and terminal sessions
first when the installed version is old, since its updater may restart the
service at once. Then quit and reopen the app and check the service version
shown there; `pacer --version` alone does not prove that the running service
restarted.

### Use the app's service

When the app does not own the installation (no owner is recorded, or the CLI is the
owner) and the service runs another executable than the app's CLI, the app offers
**Use the app's service**: at launch unless you chose **Keep mine**, and in
**Settings → Updates**. The confirmation is a page bundled with the app, not the
service's web app. It shows the current executable and version, the app's CLI, the
service label, port, data home and the work counts it can read, and says that
running work may be interrupted.

Confirming makes the app the recorded owner
([ADR 0036](decisions/0036-service-ownership-without-helper.md)). With **Also point
the terminal command at the app**, the current `~/.local/bin/pacer` moves to a
timestamped `pacer.pre-app-*` backup and is replaced by a link to the bundled CLI.
The app's service sync then pauses running work and registers the service to the
app's CLI, as above; the new service resumes the paused work. A service too old to
pause stops its work, which resumes as after a crash. Settings and task data stay in
the same home, and the other executable is never run, changed or deleted.

There is no automatic way back. If the app cannot register its service, it keeps
the current service and tries again as described above; if the app's service does
not start, the service failure page offers **Install the latest version** and
**Download the latest version**. To return to the other installation, hand it back with
`pacer update --release-ownership` (see Ownership).

**Not now** keeps the current service and is remembered for that executable's
contents; a changed executable offers the choice again. Choosing **Use this app's
pacer** on the Welcome or Existing page does the same as confirming here.

## Service operations

`pacer desktop-update` and the `desktop.update.*` operations belonged to the
previous updater. They remain in protocol 3 for older clients and are removed in
the next protocol major. `status` reports phase `idle` with no update actions and
an `app_managed` message whose hint points to Settings > Updates and, for an app
from 0.22.x or earlier, to the latest release. `check`, `download`, `restart`,
`cancel` and `configure` are refused with `not_allowed` and the hint to use
Settings > Updates. Service adoption is retired: `adopt` and `adoptCancel` are
refused with the hint to choose **Use the app's service**. The snapshot's
`desktopUpdates` list is always empty. These commands are separate from
`pacer update`, which updates standalone CLI installations.

See [distribution](distribution.md#signed-macos-desktop-updates) for release
requirements and [live validation](testing/live-validation.md) for disposable
fixtures.
