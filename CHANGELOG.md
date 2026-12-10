# Changelog

Notable changes are recorded here, following [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and [Semantic Versioning](https://semver.org/). Releases from 0.1.15 on are published on GitHub Releases, npm and Homebrew.

## [Unreleased]

### Added

- Design canvas: `pacer canvas board add <id> <board> <file> --title <t> [--status draft|ready] [--viewport …] [--variant-of …]` (operation `canvas.board.add`, MCP `canvas_board_add`) adds a board for an HTML file in the project folder, sized for its viewport and placed beside the board it is a variant of, so agents no longer edit `canvas.json` by hand; only draft or ready can be given, and ready is gated on the findings as `board set` is. The design skill and the variant prompt use it.
- Design canvas first run (board CanvasStart): the empty canvas says what Canvas is in one sentence and offers **New design**, **Open a design folder…** and your projects with their board counts and what waits for you (to review, approved, read-only), with no terminal command anywhere.
- New design: the repository is a folder picker with recent folders (repositories pacer knows and folders you started a design in) and **Paste a folder path**; a folder pacer does not know yet is checked as a git repository and registered as a task's repository is, so no task has to be started first. There is no Browse: the desktop app gives its page no file dialog.
- New design: while Design is off the dialog asks for consent inline (**Turn on Design**, ticked, with what it changes); **Start** turns Design on and starts the run in one call. A refused folder or consent is said next to its field, and the brief is always kept.
- After **Start** the canvas opens the run's project at once with a placeholder board per variant ("Agent drawing variant A…") and a status line from the run's own state: how many agents are drawing and on which executors, the elapsed time, what happens next, and **Stop**. Each placeholder gives way to the variant's board when it arrives.
- Claude Design exports (canvas.json version 3): opening one asks whether to **Open read-only** (boards and comments; agents cannot change it) or **Import a copy** (an editable pacer project in a sibling `<name>-pacer` folder; the original is not changed). The CLI says the same: `pacer canvas open <path> --read-only` or `--import`.
- API (additive): `canvas.kind.start` takes `enable` and returns `project_id`, and refuses a folder that is missing, a file or outside git with `invalid_input` and `data.field: "repo"`; `canvas.project.open` takes `mode: read_only | import` and answers an export without one with `conflict` and `data.choice: "claude_design_export"`; project states and list rows carry `read_only` and `export` for an export, and list rows carry `ready` and `approved` counts.

- New design checks, before **Start**, that an agent can run the run's checked steps in the chosen repository. When one needs its one-time check it says so inline ("Claude Code needs a one-time check") with **Verify now**, so a run never just sits in the queue; a failed check says the service's own reason and offers **Connect** when the account's hooks are missing.
- New task: **Add a repository folder…** under the repository picker registers a git repository by path and selects it at once. `pacer repo add <path>` and `pacer repo list` do the same from a terminal.
- `pacer canvas create <path> --name <name> --kind design` makes a project its kind's checks answer for (`canvas.project.create` takes `kind`).

### Fixed

- Dispatch, setup and the tray no longer say "0 enabled plugins" while plugins such as Design are on: the open policy line counts policy plugins and says so ("policy: open · no policy plugins", "2 policy plugins · a failing one is ignored").
- `pacer tasks --include-run-steps` lists a workflow step's task by its step title instead of the start of its prompt ("Text between data markers is input data…"), and a task without a title is named by the first line after a prompt's data markers (TypeScript and the native read model alike).
- Design verify: an element the built screen has with other markup (an added `id` changes its selector) is no longer reported "missing": after the selector and the text, verify matches by tag or role at the board's position, and a control rebuilt with another tag is found by its role and text. Differences name their element the way a person would, such as `button "Sign up"` or `textbox in label "Email"`, in the tool's new `differences` lines, in the Build tab and on the Compare outlines; the selector stays below for the builder. Handoffs record each point's role and label.
- Design canvas: after an agent changes an element's text as a comment asked ("Sign up" to "Create account"), the thread no longer warns "Element changed… the element is gone": the pin stays on the element found at its selector where the comment was, and the thread says "Changed as requested" (or "Its text changed" while the thread is still open).
- `pacer x` reads standard input only when asked with `--stdin` (`pacer x --stdin <plugin> <command>`), so an agent's `pacer x pacer-design …`, whose shell leaves standard input an open pipe, no longer waits forever and returns as soon as it prints its result.
- Interactive Codex sessions start again with Codex 0.175: pacer no longer passes the `PostToolUseFailure` hook, which that Codex rejects as an unknown configuration field, so Build's brainstorm planner and every other interactive Codex turn no longer fail at once.
- Design canvas: **Build this** no longer refuses with "commit the design first" and a list of files. The project folder as it is on disk (committed or not) goes onto the build run's own branch with the handoff, so a person never needs git; only boards approved for their current content are built, and a design that changes while the build starts is refused. The folder is staged as `git add -A` would stage it, in an index of its own (ignored files left out, links kept as links), up to 5000 files and 100 MB. Your checkout, index and branch are not changed.
- Design canvas: `pacer x pacer-design verify` takes `--run <run id>` (MCP input `run`), so the person or a planner checks a built screen against the handoff in the build run's worktree (read only) without touching their own checkout; a build's brief and verify's "no handoff" message say so. An executor still reads its own worktree, and a step worktree made a moment ago is found without waiting for the next scan.
- Design canvas: `pacer canvas wait` (MCP `canvas_comments_wait`) returns as soon as the person approves one of the waiting agent's boards, with `approved` naming them, so a design agent stops instead of waiting out its timeout.
- Design canvas: once a build has started, the Build tab shows its run ("Build run · Running · Open run") instead of offering **Build this** again, also after a reload; a run that failed or was stopped says so and offers **Build this** again. `canvas.project.get` lists each board's latest build run (`builds`) for the person.
- Pausing a run now holds a planner retry that was already scheduled, also when the person's own action started the failed turn; the run reads "planner failed 1×, paused" until it is resumed.
- An interactive agent that exits with an error before reporting now records its own error line (`Last error: …`) in the task report, and a failed planner turn shows it on the run ("planner failed 1×, retrying: Error: …") instead of only the count (with keys and tokens in it redacted).

### Changed

- The sidebar's **Canvas** opens the canvas before setup is finished instead of sending a first-time person to the setup checklist.
- A waiting run step says why, in words, on the canvas status line, the run strip and the run page ("waiting. Claude Code needs a one-time check before it can run this step"), and the running step counts up instead of a still "now".
- The footer and Dispatch's running and queued numbers count a run's steps.
- Settings › Dispatcher: a failed control check shows the job's own reason (and **Connect** when the account's hooks are missing) instead of "verification could not complete".
- The Turn on Design dialog says what changes in plain words; the exact permissions, tool ids and files are under **Details**. It names no terminal command.
- A design run's folder name is cut at a word boundary. Escape leaves comment mode from anywhere on the canvas page. The desktop viewport control is labelled and names each size.
- The New design brief is kept on this device after **Cancel** or leaving the canvas.
- The agent check before Start always offers **Choose another agent**, holds Start only while the check is read (at most a few seconds), and keeps the service's own error under **Details**; once Verify passes on the status line it stops asking. Hidden files in an export are never served. The Turn on Design dialog lists any permission beyond project folders openly.
- A Claude Design export opened read-only serves its support files and attachments to its boards, stays read-only even when its canvas.json cannot be parsed, and hides Restore and the Build and design system actions. A start that turns Design on checks its other inputs first, so a refused start leaves Design off.

## [0.26.0] - 2026-12-10

### Changed

- Design canvas: a Fit at the 25% floor starts at the top-most board (and in its row the left-most), so a board is always in view even when one sits far to the left and below; on a phone the top edge fade is thin, so a row header is not washed out.
- Design canvas: a pan along one axis is judged along that axis only (a board reached along its own row or column), so a board below and to the right no longer pulls a down-only pan past the boards that are in view and leaves an empty stage at the limit.
- Design canvas: a pan that gets closer to any board is always allowed, so a gap between boards can be crossed in small steps with the keys or a drag; a clamped stage keeps at least a quarter of the stage (up to 160 px) of a board in view, and a view outside every board (zoomed into empty space) never jumps on the next pan.
- Design canvas: the project picker shows its full name as a tooltip when cut off, and a View menu left open when the toolbar widens closes and returns focus to Turn off Design.
- Design canvas: panning also keeps at least one board (48 px of its box) inside the stage, so a ragged canvas can no longer be panned to an empty stage.
- Design canvas on a desktop: when the toolbar is narrower than about 890 px (a small window with the panel open), Turn off, Comment, theme and viewport move into a **View** menu, as on a phone, so **New design** always stays in view; the folder path shows when there is room for it and the view caption shows its full text as a tooltip.
- Design canvas: picking the preview theme the app already has forgets the saved choice, so the stage follows the app again. The "more boards" chip also names the arrow keys and sits at the top of the stage.
- Design canvas on a short phone: the stage is at most half the screen height (never more than 380 px).
- Design canvas on a desktop: **Fit** never goes below 25% (the phone's floor is 30%); a canvas wider or taller than the stage starts at its top left, with edge fades and a "More boards right and below" chip, and the rest is reached by panning.
- Design canvas: panning (keys, drag and wheel, desktop and phone) stops when the boards' extent has 48 px left in the stage, so the canvas can no longer be dragged into empty space. Fit is unchanged.
- Design canvas: the preview theme starts as the app's own light or dark and follows it; a theme chosen for a project still wins.
- Design canvas on a desktop: the toolbar is one row as the Canvas board draws it (project, view, Turn off Design, then zoom, Comment, theme, viewport, and **New design** at the far right); the folder path and view caption shorten instead of wrapping onto a second row.
- Design canvas on a phone: the stage is about 380 px tall, as in the Canvas phone boards, instead of a 240 px strip.
- Design canvas on a phone: **Fit** zooms so the widest row fills the screen width (12 px gutters), never below 30%, and the rest of the canvas is reached by scrolling down, instead of shrinking every board to a speck. A row too wide at 30% pans sideways, with the next board peeking in, an edge fade, a position bar and a "Board 1 of N · scroll sideways" chip. The View menu shows the zoom percent with a **Fit width** button. Desktop Fit is unchanged.
- Design canvas on a phone: the toolbar is one row (project, **New design**, **View**), with zoom, comment mode, theme, viewport and **Turn off Design** in the **View** menu; board headers are 44 px touch rows and each row of boards keeps room for them; **Build** and **New design** open as full-height sheets with their actions in a sticky footer; the panel keeps room for **Ask pacer**.

### Fixed

- Design canvas: a board whose file is missing or too large to preview no longer says "No findings" in its header (it is never checked; the board draws no count for it).
- Design canvas: turning Design off no longer leaves "9 blocking" or "No findings" in the board headers until the page is reloaded; they say "Not checked", as after a reload.
- Design canvas: a revision compare names when each revision was made as the app writes times everywhere ("18:36", "Yesterday 18:36") instead of a locale date string.
- Design canvas on a phone: the fit the canvas makes itself (on load, or when a failed branch's slot arrives) is no longer announced as a move to "Board i of N"; only a pan is.
- Design canvas: the page background the checks use treats any zero-alpha colour (`transparent`, `oklch(0 0 0 / 0)`, `color(srgb 0 0 0 / 0)`) as unset, and no longer mistakes an opaque colour whose last channel is 0 (`rgb(255, 200, 0)`) for transparent.
- Plugins: a dangling symlink in the plugins folder is skipped instead of stopping discovery of every plugin.
- Design canvas: when no page can render a board, its checks retry after 1, 2, 4 … up to 15 minutes instead of every minute, and start over at once when a canvas page opens.
- Design canvas: two builds of one project started together now start one run, not two. A start that crashed before its run was stored no longer leaves its run branch behind: the next start of that home takes it back (a note under `$PACER_HOME/run-seeds/` records it). Private grant and check folders left by a killed process are removed (they are now named `pacer-grant-<pid>-…` and `pacer-check-<pid>-…`).
- Design canvas: a started design run whose project can't be registered is still returned, and the activity log says so, instead of failing the call and inviting a second run.
- Workflows: the run's orchestrator can no longer stop or skip a `review: person` branch, with or without naming the branch; only the person resolves it.
- Plugins: a capability-tree write refuses a file nobody may write (mode 0444) instead of replacing it, reports a full or read-only disk as such, and keeps its own error when cleanup also fails. The host refuses an absolute source path before it grants a tree for it.
- Design plugin: `system-init` import keeps a tokens file's size group; a colour the checks can't evaluate is reported on boards with no design system too; restoring a skill file the person deleted says so.
- Design canvas: the Findings badge counts the same rows as the panel; a board header keeps its build pill next to a findings pill; the live preview shows a focus ring, also when focus moves between the two compare frames; compare scrolls from the left on a phone; the verify address scrolls instead of breaking; the "Not saved" note scrolls into view after each failed write; Escape on a picked difference no longer also closes the Build sheet.
- Design canvas on a phone: the extra room for a section label above the first row is kept only when that row starts a section. A malformed run seed note is reported in the activity log when it is removed, and the check scheduler forgets projects nobody has opened for a while.
- Design canvas: an unreadable `canvas.json` no longer claims a last good version that doesn't exist, and says checks can't run and the file needs fixing.
- Plugin tools: one plugin runs at most two tool or command calls at once, so a plugin whose calls hang no longer holds up every other plugin's tools and `pacer x` until they time out.
- Plugin tools: a tool's description reaches agents as one marked line, without line breaks, control characters or direction marks, the titles and descriptions inside its input schema are cleaned the same way, and `pacer x` names the plugin in an error the plugin returned instead of printing it as pacer's.
- Plugin tools: a planner session's MCP server waits up to 3 seconds for a busy service when it lists plugin tools, instead of listing none after 300 ms for the rest of the session.
- Plugins on the native host: a plugin version that adds a workflow is held until the person enables it again, as on the TypeScript host, instead of starting with the workflow unapproved.
- Design skill: step 7 says plainly to stop once a board is approved and otherwise wait again, and how to confirm handed-over comments on the next wait with `--confirm`.
- Plugins: a plugin whose tool `inputSchema` nests deeper than 100 levels is refused when its manifest is read ("inputSchema is nested at most 100 levels deep"), instead of crashing the check or breaking the plugin tool list for every plugin.
- Plugins: a plugin folder whose manifest can't be checked (one nested too deep for the check, say) is listed as refused with the reason, and the plugin folders after it are still found.
- Plugin tools: one of the four shared tool-call slots is kept for a plugin with no call running, so two plugins whose calls hang no longer hold up a third plugin's tools until they time out.
- Plugins: a link in the plugins folder that points nowhere is still skipped, but one that cannot be followed for another reason (no permission, a loop, a disk error) is listed as refused with "plugin folder cannot be read: <code>" instead of disappearing without a reason.
- Plugin tools: strings in a tool input schema's `enum`, `const`, `default`, `examples` and `$comment` values reach agents as one clean line, like its titles and descriptions, and a plugin whose input schema has a key (a property name, say) with a control, line separator or direction character is refused when its manifest is read ("inputSchema property names have no control, line separator or direction characters"), as is one with such a character in any other schema string pacer does not clean, such as `required`, `pattern`, `format`, `$ref` or an `x-` keyword ("inputSchema strings other than titles, descriptions and example values have no control, line separator or direction characters"), on the TypeScript and native hosts.
- Design canvas on a phone: the "Board i of N" position is announced only when the person pans or changes the board in the middle, not once right after **Fit**, whose own message already speaks.
- Design canvas: layout reports carry the page colour the browser rendered in each theme (`pageBackground`, optional: the root's background, else the body's, else the canvas colour of the page's colour scheme), and the design plugin's contrast check measures text against it instead of guessing the dark page colour from the `bg` token. Reports without it still validate and keep the guess.


## [0.25.0] - 2026-12-10

### Changed

- **Use the app's service** no longer runs a separate replacement step with its own recovery. Confirming makes the desktop app the owner of the installation and, if you choose, points the terminal command at the app (the previous command is kept as `~/.local/bin/pacer.pre-app-<time>`). The app then pauses running work and registers the service to its own CLI, and the new service resumes that work. A service too old to pause stops its work, which resumes as after a crash; the confirmation says so.
- If the desktop app can't move the service to its own copy, it keeps using the current service, even an older one, resumes any paused work and tries again on its own (after 20 seconds, then every 5 minutes). A notification says so the first time, and **Settings → Updates** shows the reason with **Try again**. If the app's own command-line tool is missing, it does not retry and says to reinstall pacer.
- When the desktop app owns the installation, it also moves a service that runs another executable than its own CLI, such as a Homebrew or terminal install, or the terminal command link, to the app. This replaces the separate repair of a service registered through the terminal command.
- Releases publish only `stable-2.json` and `nightly-2.json`. `stable.json` and `nightly.json` stay on 0.24.0, the last release with the previous updater's code, so the desktop app from 0.22.x or earlier first updates to that release and then to the current one.

### Removed

- The desktop app's previous updater: its update helper, transaction journals, recovery jobs, rollback and the native update connection to the service. On launch the app removes what it and the previous service replacement left behind, including their recovery jobs.
- The **Replacing the pacer service**, **Kept your current service** and **Service replacement needs attention** pages, and the previous updater's **Installing update** and **Restoring the previous version** pages.
- Service adoption. `desktop.update.adopt` and `desktop.update.adoptCancel` now fail with `not_allowed` and point to **Use the app's service**. Like the other `desktop.update.*` operations they stay in protocol 3 until the next major version; `desktop.update.status` reports that the desktop app manages its own updates, and the snapshot's `desktopUpdates` list is empty.

## [0.24.0] - 2026-12-09

### Added

- Workflow authors get three options for design runs, all optional and unused by the `pacer-dev` workflows. A fan-out may `join: settled`: it waits until no branch is running, succeeds when at least one branch succeeded, fails only when all failed, and adds `failedBranches` to the join result. A code step or fan-out `each` may say `review: person`: only the person accepts, rejects or sends back its work, and agents are refused on it (`task.review`, `dispatch.review`, `pacer review`, and skipping the parked step), with no `review_due` wake-up for the orchestrator. A `human` step's `question` may carry `link: { canvas }`, a template that must resolve to a canvas project id (otherwise the step fails to start); the question then reports `link: { canvas }` and the app shows **Open canvas**, a disabled link when the canvas is not open, and a "Revision in progress" pill while approval waits for the author to answer the comments. See [the workflow frame design](docs/specs/2026-11-19-workflow-frame-design.md).
- `pacer canvas` commands now work for an agent under a work grant: they go to the service on the grant, which names the task. `pacer canvas wait` keeps its connection for its timeout plus 30 seconds.

### Changed

- Behaviour change: a step result with a required key set to `null` is now refused with `invalid_input`, so the agent sees the error and resubmits; it was accepted before.
- Behaviour change: a run whose publish fails in a repository with no `origin` now fails with a clear message instead of asking for the approval again and looping. This also applies to `pacer-dev` runs.
- A client that holds a work or run grant (`pwg_`, `prg_`) skips the hello call. The service still authorizes every call.

### Fixed

- The plugin crates changed by the design canvas are bumped so the release can publish them: `pacer-plugin-protocol` 0.8.0, `pacer-plugin-contribution-protocol` 0.2.0 and the SDK `pacer-plugin` 0.9.0. Nothing was published.

## [0.23.0] - 2026-12-09

### Added

- The macOS desktop app updates itself, and nothing stops it: choose **Install** and it downloads the release, checks its signature, replaces itself and relaunches, whatever tasks are running and whatever happened to an earlier update. **Install updates automatically** (on by default) installs when the window is not in use, and **Settings → Updates** has the channel and a **Download the latest version** way out if a step fails. Versions up to 0.22.x reach this release through their own updater; if yours is stuck, install the latest `.dmg` over the old app and keep `~/.pacer`. See [desktop updates](docs/desktop-updates.md) and [ADR 0034](docs/decisions/0034-desktop-updates-never-blocked.md).
- The pages the desktop app shows while its service is down, unusable or another installation's offer **Install the latest version** and **Download the latest version**, and a failed service install checks for a newer release at once.
- A download that receives nothing for 60 seconds, or runs for 30 minutes, fails with **Try again** and **Download the latest version**. An install asked for during a background check still happens.
- An app opened where it cannot replace itself, such as straight from Downloads or from a read-only disk, says to move it to Applications and offers only the download.
- The `work.pause` operation stops running tasks and agent sessions so that a new service can resume them. The desktop app calls it before it replaces itself.
- Releases publish `stable-2.json` and `nightly-2.json` for the new updater, beside `stable.json` and `nightly.json` and with the same content.

### Changed

- A desktop update no longer waits for running work. Tasks are paused and then resumed with the agent's own session resume, in the same session and worktree, without counting as a retry. A service that starts after a crash or a reboot resumes them the same way.
- When the desktop app owns the installation, the background service follows it: the app registers, loads or restarts the service with its bundled CLI whenever it is missing, not answering or on another version than the app.
- A service that answers but keeps refusing sign-in is registered again after 30 seconds, then no sooner than 5, 15 and then every 30 minutes later, so running agents are not restarted in a loop. **Try again** clears the wait.
- Moving `pacer.app` keeps it the owner of the installation, and the relaunch after an update keeps a custom `PACER_HOME` or `PACER_PORT`.
- A release is installed only if its signature names its version.
- After an update installed by a previous version's updater, the new app holds back its service sync, cleanup and automatic installs until that updater exits, for at most ten minutes (three if it had already exited), and leaves the files of an old update that may still be running alone.
- Settings and the tray take the app's update state from the app itself. The tray popover keeps showing an available update after the service stops. An app from 0.22.x or earlier whose service is newer is told to download the latest app.
- The new updater follows `update_channel` as before: a nightly install stays on Nightly and is offered the newer of the stable and nightly releases.

### Removed

- Desktop updates no longer roll back, keep a journal or run a recovery job, and the **Recovery needs attention** screen no longer appears. A bad release is fixed by installing a newer one.

### Fixed

- A failed desktop update can no longer leave the service unloaded or block later updates. On launch the app deletes what the old updater left behind under its own pacer home, which frees disk space: its transaction folders held full copies of the app.
- `pacer service restart` now starts a service that is not loaded instead of failing.

## [0.22.2] - 2026-12-09
||||||| base

### Fixed

- pacer no longer writes or reads the per-account Claude usage caches (`cache/claude-rate-limits*.json`), the remote Codex usage cache or the old usage store. The service deletes them at start, and every usage figure comes from the one reading per login under `usage/` ([ADR 0035](docs/decisions/0035-usage-ledger.md)). Each account shows "No usage figure" until its first report after the upgrade. The legacy `~/.claude/state/budget/claude.json` file is no longer a source.
- An old usage figure now reads "Last reported 13d ago" on every screen instead of "Reading 13d old · refresh", which offered a refresh that Claude accounts never had. The Usage popover shows its refresh button only when an account has a source pacer can ask again, names who reported each figure ("Reported by Claude Code sessions", "Codex session logs", "Limits learned from failed runs"), and says when an account shares its login with another account.
- Usage readings are read from the usage ledger everywhere, and each window is stored once ([design](docs/specs/2026-12-08-usage-ledger-design.md)). A usage source that fails to answer no longer turns a recent reading into "Historical usage" or makes the account an uncertain choice: the failure is reported beside the reading, which keeps its own age. The same window is no longer listed two or three times. A Claude Code session in a folder pacer does not list now shows the budget of the account signed in to the same login. An account with no reading reports `freshness: "unknown"` and `stale: false` (it was `"historical"` and `true`); `account.list` diagnostics add `owner` (`kind`, `shared`) and, for Claude accounts, `unlinkedOwners`.
- A Claude Code session in a config folder pacer does not know no longer overwrites the default Claude account's usage. Its limits are saved for the account that is signed in to the same Claude login, or for no account, and the status line no longer prints "unknown CLAUDE_CONFIG_DIR; using the default Claude account". This is the first step of the usage ledger ([design](docs/specs/2026-12-08-usage-ledger-design.md)): every usage reading is saved once per login under `usage/` in the pacer home.

## [0.22.1] - 2026-12-08

### Changed

- The assistant's full view is the expanded sheet. **Expand**, with Close at the sheet's top right (⇧⌘E, Ctrl-Shift-E elsewhere), turns the sheet into the full view in place: the aurora fills the content area, the conversation stays in a centered column, and the chats and the chat's details float beside it as panels, each of which can be hidden (⌘B, ⌥⌘B). **Collapse** returns to the sheet; Escape collapses first, then closes; the sheet opens at the size you left it. `#/assistant` still opens the full view. The composer keeps the + menu, context and agent; the chat menu moved to the sheet's header. The collapsed sheet now covers the page behind its messages. See [the assistant guide](docs/assistant.md#chats-and-the-full-view).

### Fixed

- The plugin crates changed by protocol 1.13.0 get new versions, so the release can publish them to crates.io: each protocol crate and `pacer-plugin-protocol` move up one minor version, and `pacer-plugin` goes to 0.8.0.
- The assistant's context list opens upward when there is no room below it, instead of being cut off under the composer of an expanded sheet.
- A tooltip no longer stays open after a click leaves focus on its button, and Escape with a tooltip shown closes only the tooltip.
- A list item with code in it (a task id, a setup step) lost its bullet in the assistant and wherever pacer shows formatted text: the item clipped its own overflow, which hides an outside bullet. Long code still scrolls within the line.
- The assistant's answer on a Claude Code account now streams as Claude Code writes it: pacer starts it with `--include-partial-messages` and sends each piece of text as it comes, instead of the whole answer at the end. Text Claude Code sends in one burst, as it does after a tool call, is shown within about a second. Because the Claude Code command changed, a Claude Code account asks for the ask-mode check once more. Streamed text is redacted across pieces, so a secret cut in two is still removed. A running turn also shows that it is working: a turning spinner while it thinks and a blinking caret while it writes, both still under reduced motion and with **Still aurora**.

## [0.22.0] - 2026-12-08

### Added

- Design canvas, phase 4: start a design run from a terminal. `pacer canvas start design --brief <text>` (the person's, and refused to agents) starts the design workflow in a project folder `design/<slug>/` of the repository, with `--input variants=1|2|3`; a second start with the same title gets `-2`. It needs Design turned on (`Turn on Design first`), and a check step of a run whose kind was turned off fails with that message. New operation `canvas.kind.start`; a plugin's `canvasCheck` kind may name `startVariants` (the workflow for each variant count).
- Design canvas, phase 4, in the app: a **New design** button on the Canvas toolbar (the person's) opens a dialog with a brief, a repository, an optional name and 1 to 3 variants, and starts the design run; if Design is off the dialog says `Turn on Design first` and offers the enable step, keeping the brief. A run strip under the toolbar names each step of the run with its state in words (including `Settled` with its failed branches and `Revision in progress`) and links to the run; a branch that failed shows a slot that says so. The run view gets a **Canvas** row with **Open canvas** once the Design system step has made the project. A start now reserves its project folder at once, so two starts at the same moment get two folders; the repository is compared by its real path, and a `Project folder:` line in a brief cannot name the folder.
- Design canvas, phase 1. A folder with a `canvas.json` is a canvas project; each board is a standalone HTML file that agents write with their usual file tools. The new **Canvas** screen shows a project's boards live, side by side with the boards that running tasks are writing in their worktrees, and keeps every board revision so you can compare and restore one. Boards run in an isolated, sandboxed preview that cannot reach pacer or your session and blocks network access to other hosts, with some gaps: a hostile board can make some browsers, Firefox in particular, connect to a host it names, and the name can carry data; and a link you open in a new tab goes wherever the board says. See the [known gaps](conformance/canvas-surface/README.md#known-gaps). Only you can approve a board: an `approved` written by an agent shows as ready. Use `pacer canvas` (`list`, `open`, `create`, `show`, `boards`, `board get|set|remove`, `revisions`, `restore`, `export`, `close`), the `canvas.*` operations and the `canvas_project` and `canvas_board` events. See [the design canvas design](docs/specs/2026-12-06-design-canvas-design.md) and [ADR 0033](docs/decisions/0033-canvas-frame.md).
- Design canvas, phase 2: comments. Pin a comment to an element, a point or a whole board in the **Canvas** screen, with the mouse or the keyboard, then send your drafts together or turn on **Send as I write** for the project. Comments go to the agent on the board: the task that made it, resumed if it has finished, or a Claude Code, Codex, Cursor or OpenCode session that attached. With no agent, sending starts a task. Each comment shows whether it is a draft, queued, delivered, read or addressed, and comments that reach no agent show up in what needs your attention; pacer keeps trying and may repeat a comment rather than lose one. Agents reply and mark a comment addressed with the board revision that does it; only you resolve it. In a terminal, `pacer canvas` gains `comment`, `comments`, `reply`, `addressed`, `resolve`, `reopen`, `send`, `set`, `attach`, `detach` and `wait`. Agents use the new canvas MCP tools (`canvas_project_open`, `canvas_project_create`, `canvas_get`, `canvas_board_set`, `canvas_attach`, `canvas_comments_list`, `canvas_comments_wait`, `canvas_comment_reply`, `canvas_comment_addressed`). New operations: `canvas.comment.*`, `canvas.attach`, `canvas.detach` and `canvas.project.set`; new events: `canvas_comment` and `canvas_attachment`.
- Design canvas, phase 3: layout report and board screenshot. The `canvas.board.report` operation has a pacer page that shows the project's canvas render a board out of sight and report its computed layout: for each element its selector, rectangle, colours, font, sizes, overflow, role and accessible name, as a file you or an agent can read. `pacer canvas screenshot <id> <board>` (the `canvas.board.screenshot` operation and the `canvas_board_screenshot` MCP tool) renders a board in a headless Chrome, Chromium, Edge or Brave on the machine that runs pacer, with no network, and stores a PNG; set `PACER_CANVAS_BROWSER` to use another browser. Both take a viewport and a theme, and the same board content gives the stored result. A report needs a page open on that project's canvas; without one, or without a browser, they fail with `no_renderer`.
- Design canvas, phase 3: design checks. A plugin that declares `canvasCheck` can check the boards of a project of its kind: pacer asks it, with the board file, the shared assets folder and the layout reports, for findings with a severity (`block`, `warn` or `info`), a rule, a message and an element selector. Checks run by themselves when a board changes, and `pacer canvas check <id>` runs them now; `pacer canvas findings <id>` lists what they found. A board with a blocking finding cannot be set to `ready` or `approved`, and a `ready` an agent writes into `canvas.json` is shown as `draft` with a note; you can override the findings for that content with `--override-findings`, and agents cannot. A board that no pacer page rendered has a blocking `render.unverified` finding ("Not verified: no renderer"). A plugin that is slow, fails or floods leaves one `info` finding and affects no other plugin's findings. pacer remembers every kind a project has named, so editing `kind` in `canvas.json` does not turn the checks off (`pacer canvas set <id> --forget-check-kinds` clears them). With no check plugin enabled nothing changes. New operations `canvas.finding.list` and `canvas.check.run`, the MCP tools `canvas_findings` and `canvas_check_run`, and the `canvas_finding` event.
- Design canvas, phase 5: verify a built screen. The design plugin's `verify` tool (`pacer x pacer-design verify --project <id> --board <board> --url http://127.0.0.1:<port>/`) loads the screen you built from a handoff in pacer's own headless browser, measures it as a board is measured and compares it with the acceptance points of the board's handoff: missing elements, style and text differences, and two pictures (the built screen and the board). Only `http://127.0.0.1:<port>/`, `http://[::1]:<port>/` and `http://localhost:<port>/` are loaded, never a port pacer itself listens on; the page may not leave them (a redirect or script that goes elsewhere fails with `not_allowed`, and other hosts are blocked), and no browser or profile is left behind. A handoff whose board changed since is refused with `conflict`. The latest result shows on the board as `verify` (`matched`, `mismatches`, `at`, `stale`) in the `canvas_board` entity. For plugins that declare `canvas.projects`, protocol 1.13.0 adds `capability.canvas.urlReport` and `capability.canvas.verifyRecord`, answered only for the project the call names, and a `built` tree; the person can run the same report with the new `canvas.url.report` operation. A result lists at most 500 differences; a longer list keeps every missing element and says how many it left out (`omitted`).
- Design canvas, phase 5: hand off and build. The design plugin's `handoff` tool (`pacer x pacer-design handoff --project <id> --boards <board>`) writes a build brief (`handoff/<board>.md`) and measurable acceptance points (`handoff/<board>.accept.json`) for boards a person approved; with `write: false` it returns them instead. `pacer canvas build <id> <board>...` (the person-only `canvas.kind.build` operation) starts a workflow run from approved boards (default `pacer-dev/feature`, `--workflow` to pick another): it refuses while the project folder has uncommitted changes ("commit the design first: <paths>"), commits the handoff on the run's own branch before the first step so every step's worktree has it, and leaves your checkout, index and branch as they are. The run's brief names the handoff files and the verify command. The run's base (`execution.base_branch`, else your HEAD) must hold the design as you committed it, or the build is refused with the paths that differ. A verify, or a failed attempt, that a step runs on a board it did not change is shown on your board, labelled as that task's agent and never as yours (`from`). To verify from your own checkout after a build, write the handoff there first; verify says how.
- Design canvas, phase 5: the **Build** tab. Each board's Build tab offers **Build this** for an approved board and then shows the handoff (from your folder or from the build run's worktree), the latest comparison with its differences (select one to outline its element on the board), side-by-side and slider comparison of the built screen and the board, and a verify that was refused or timed out, with its address and reason. `canvas.board.get` returns `compared` (the latest result, whether the board changed since, and the pictures' ids), `attempt` (the last verify that failed before a result) and, with `pictures` (`true`, `"built"` or `"board"`), the pictures' bytes, at most 8 MB per answer; `true` names a picture that did not fit in `compared.pictures.next`. The pictures are served at `GET /v3/canvas/<project>/shots/<id>`. `canvas.url.report` (person only) reports the layout of a built screen on a loopback address, as verify does, without recording a result.
- Plugins can add MCP tools and commands (plugin protocol 1.13.0). Run a command with `pacer x <plugin> <command>`. Executors with a work grant get the tools of every enabled plugin; planner sessions get a plugin's tools, and can run its commands with `pacer x`, only after you run `pacer plugin tools <plugin> on` in your own terminal. Enabling a plugin names the tools and commands it adds for agents, and an update that adds one asks again. pacer works out who is calling, marks the results as plugin content and limits their size. See `plugins/examples/pacer-example-tools`.
- Plugins can ship agent skills (`contributes.agentSkill`). pacer writes them into each Claude Code, Codex, Cursor and OpenCode setup you have connected, next to its own skill, and removes them when you disable or remove the plugin, uninstall the integration or undo the connect. A skill file that is already there and that pacer did not write is kept, a link or folder you put at that path is never followed, and one you edited is left as it is. pacer takes a plugin's skill text when you enable it; editing the plugin's folder changes nothing until you enable it again. `pacer plugin enable`, `disable` and `remove` print which harness failed and which skill files were kept or left. Enabling a plugin names its skills, and an update that adds a skill asks again; changed skill text does not. Doctor reports a missing plugin skill as repairable and lists skills it could not install, such as two with the same name.
- Design canvas, phase 3: the bundled `pacer-design` plugin, off until you turn it on. `pacer canvas kinds` lists the canvas kinds plugins offer; `pacer canvas enable <kind>` shows what it will do and, once you agree, enables the plugin, lets planner sessions use its tools and commands (`pacer x`) and installs its skill into each connected harness; `pacer canvas disable <kind>` reverses all three. The new plugin capability `canvas.projects` (with `fs.tree`) gives a plugin call the registered canvas project folders and the design system sources they link, and nothing else; an executor's call reaches only the projects inside its own worktree. The design tools themselves arrive in the next changes.
- `assistant.fork` copies an assistant chat, up to a turn if given, into a new chat titled "<title> (copy)" with its journal, without usage, backend session, running turn or proposals still waiting for an answer. `assistant.conversations` rows also carry the `account` that answered last and whether a turn is `running`. Both are native in the Rust service.
- An assistant turn now keeps a journal of what it did: each tool call with a one-line description drawn by pacer, its state and duration, and its output (at most 2 KiB), plus the question, proposals and the answer. `assistant.turn` and `assistant.conversation` return it as `items`, and the turn stream sends `item` and `snapshot` frames. Tool names, targets and outputs are redacted before they are shortened or stored. See [the assistant guide](docs/assistant.md#the-journal).
- The assistant chat shows its work and takes your answers in place. Tool calls fold into one line you can open, an action it proposes is answered where you type and leaves a one-line record (with **Try again** if it failed), and you can queue up to five follow-ups while it answers. See [the assistant guide](docs/assistant.md#follow-ups-while-it-answers).
- The assistant keeps several chats. A menu in the sheet lists them with the agent that answered each, and **Full view** opens the same chat as a page with the list beside it, where **Fork chat** copies one. Each chat keeps its own draft, queue and proposals. See [the assistant guide](docs/assistant.md#chats-and-the-full-view).
- The assistant shows how full its context is. The turn stream sends `{ "context": { "used", "max", "estimated" } }`: Claude Code's own figure when it reports one, otherwise pacer's estimate, marked `estimated`. `assistant.conversation` returns the last figure as `context`. A Claude Code or Codex account also lists the models its CLI reports in `assistant.candidates`, once a turn has run. See [the assistant guide](docs/assistant.md#context-figure-and-model-list).
- A question to the assistant can mention up to five tasks, agents or repositories. `assistant.ask` takes `mentions` (`{ kind: "task", id }`, `{ kind: "executor", id }`, `{ kind: "repo", repo }`; a client that omits it works as before, and six or more are invalid input). Each mention is read with the assistant's own tools, so it shows no more than they would in that scope (a task's title and state, an agent's cached usage, a repository's work), and one that is outside the scope, unknown or slow to read is marked "could not be read" while the turn still runs. See [the assistant guide](docs/assistant.md#mentions).
- Long assistant chats keep more of their beginning. When a chat is 90% full, pacer summarises its older messages before the next question, in one turn without tools on the chat's own account that counts like any other; the messages stay in History. `assistant.summarise` does it on request, and `assistant.ask` takes `seedFrom` to start a new chat from another one's summary. If a summary fails or pacing refuses it, the question runs as before. A question still sends at most the last 20 answers, so between that size and the 90% trigger some older answers are in neither the window nor a summary. See [the assistant guide](docs/assistant.md#summaries).
- Choose where an assistant chat runs. The sheet, the full view and Settings › Assistant list every agent with what it can do, its check and its quota, and let you pick a model the agent offers (`model` in `assistant.settings.set`). A chat stays on the account and backend it started on: **New chat here** starts one elsewhere, with a summary of the old chat if you like, and a question in a chat that runs elsewhere is refused. A partial save of the assistant's limits no longer resets the others. See [the assistant guide](docs/assistant.md#where-a-chat-runs).
- The assistant's composer has commands and mentions, and a context meter. Type `/` to start, summarise, copy or reopen a chat or change its context, and `@` to point a question at up to five tasks, agents or repositories. The agent pill and the full view's right panel show how full the chat is. See [the assistant guide](docs/assistant.md#commands-mentions-and-the-context-meter).

- Plugins can be handed directory trees. The `fs.tree` capability (plugin protocol 1.13.0) lets the host grant one call up to 8 directory trees, each `read` or `read-write`, which the plugin lists, reads and writes through `capability.fs.tree.roots`, `.list`, `.read` and `.write`; a plugin sees nothing outside the granted trees. The grant of a plugin that declares `canvasCheck` now names the canvas kinds it checks (`canvasCheck` in `plugin.enable`), and a version that adds a kind asks again.
- A planner session can now call a plugin's commands (`pacer x`) once you have allowed the plugin's tools (`pacer plugin tools <id> on`); the allowance covers tools and commands together. You at a terminal and executors with a work grant are unchanged. Text a plugin returns, and design-check findings, are marked as the plugin's wherever an agent reads them.
- A terminal's session on the service lasts about two minutes and is renewed while a call uses it, so a long call is not cut off. The 256-session limit and the lock around the session file are gone.

### Changed

- Executors can no longer enable a plugin (`plugin.enable`), as they already could not disable or remove one, and cannot close, remove or restore a canvas project's boards or run design checks (`canvas.check.run`, `canvas check`, `canvas_check_run`). An executor with no work grant can still set `ready` on its own board when no check plugin applies; when one does, the service's stored findings decide.
- A design-check plugin applies only to projects whose current or remembered `kind` it declares; a project with no `kind` gets no checks.
- `POST /v2/session/end` is gone: ending a session is `POST /v3/session/end` (protocol 3 only).
- The host no longer checks a plugin tool's input against its `inputSchema`; it passes the input on as given and the plugin checks it, so a schema can no longer slow the service down. The `ajv` and `ajv-formats` dependencies are removed. The manifest's shape and size limits stay.
- Plugin manifests lose two fields nothing read: `contributes.commands[].args` and `contributes.agentSkill.skills[].tools`. A manifest that still has one is refused as an unknown field. A skill's file path with a control or bidirectional character is refused.

### Fixed

- Design checks: a board's overrides, findings and check records are now deleted for the view that went away, not for the board in every view. A board with a "no renderer" finding is checked again when a page that can show the project connects, instead of staying blocked, and no check loop runs while no page is connected. The database is written only when a check result changes, and never when no check plugin applies.
- A plugin's output printed by `pacer x` is cleaned in time proportional to its size; a crafted reply could keep the terminal command busy for minutes.
- With more than 64 plugin skills held in place, pacer now sends the planner installer nothing instead of dropping the extra names, which would have retired their files.
- pacer no longer restarts a finished task while its planner has not read the report. Each restart spent executor quota, and they could repeat every few minutes. Agents that really are waiting on each other still get reminders, now at most `max_nudges` per exchange.
- A task's question is no longer lost when a message was already waiting for the task, or when pacer or another task messages it on its own. The messages now go out with your answer. If you retry the task instead, they go to the retry, and pacer no longer starts the old task beside it in the same worktree. The planner is still woken to answer.

## [0.21.5] - 2026-12-07

### Fixed

- **Before installing this version, finish or close all open work, especially workflows.** The version you are updating from performs this update, so the fix below protects the next one.
- Desktop updates no longer stop your work. Since 0.21.1, an update that waited two minutes stopped running tasks and whole workflows, which could lose them. Updates wait for open work again, and no longer try to keep sessions running while the app is replaced, which could make the update fail. The app still says that tasks pause after about 2 minutes; they no longer do.
- The assistant can be set to a Claude Code or Codex account again. Choosing a checked account no longer fails with "Choose an endpoint account with a model."

## [0.21.4] - 2026-12-07

### Fixed

- Account usage checks work again with Claude Code 2.1.332, which reports only the weekly window. Check usage no longer fails with "No new usage observation" or, on the default account, "Claude Code usage check failed" (it was signing in with a different Keychain login), and a fresh weekly reading is no longer shown as Historical usage because of an old 5-hour reading. Metered endpoints whose executors have no model say there is no spend to check instead of failing.
- A terminal session or task that kept running through an earlier desktop update no longer makes every later in-app update fail with "Desktop update adapter could not complete the operation". macOS cannot verify a process whose app files were since replaced, so such work now goes through the normal pause-or-wait path instead of being offered to the installer as a survivor.

## [0.21.3] - 2026-12-06

### Added

- An orchestrator turn resumes a Claude Code headless session only when that same planner assigned the id and the attempt recorded it. The first Claude turn is given the id on the fresh launch; it is not resumed until that attempt has started. Every other runner, including Codex, Cursor, OpenCode and interactive launches, starts a fresh session with the handover prompt on each turn and `pacer run show` records why. Resume for those runners is a follow-up. `run.set_planner` still starts a new session. A refused Claude resume does not drop the wake-up, and the turn is still counted once.
- A strict workflow step that holds only its enforcement credential can read with `run show`, `run list`, `workflow list` and `workflow validate`. Those reads stay on that credential and do not become a work grant or the person. A write still needs the run's orchestrator or the person. Destination and reader project policy for a cross-run read follow the run's repository when an engine-created workflow root has no resolved repo field, including a run that has no root or step yet.
- A run participant (a step task, or the run's orchestrator task) can read another run with `run.get`, `run list`, `run show`, `workflow.list` and `workflow.validate`. On the service the step's identity is its work grant, which carries no client-supplied task id, and that grant's CLI allows `run show`, `run list`, `workflow list` and `workflow validate` for the participant. A plain-mode step has no work grant; the same four reads stay on that step's task identity and do not become the person. `run show` without `--json` still prints the run when `question.list` is outside the credential. An orchestrator turn's CLI allows the same four reads; a write to another run stays refused. The decision log is left out for that verified principal, including when the role env is unset. A foreign run is included only when the reader's messaging policy and that run's tree or project policy both allow `run_peer`; list and get use the same decision. Changing a run stays with that run's orchestrator or the person. `task.review` with verdict `retry` stays refused for a run grant, because it would delegate a new task; retrying a failed step is `step.retry`.

### Fixed

- A planner switch queued during a live turn stays queued until a turn that planner actually runs has succeeded, so the new planner does not resume the previous planner's session. Switching again while that handover is still running keeps the latest request queued.
- An interactive or non-Claude orchestrator turn does not resume or store a native session id. It starts with the handover prompt and records why. A later Claude Code headless turn can still resume the id Claude itself recorded.
- A refused Claude resume is Claude's structured result naming the session id this attempt asked to resume, including when the owned executor report is replaced by the last message. The wake-up stays on the same turn, which continues once as a fresh handover and is still counted once. A launcher exception, a bare log line, a usage limit or an ordinary failure does not retire the session.
- A later Claude turn with no recorded session id, or with an id that cannot be resumed, records a fallback and uses the handover prompt. The session marker is written by an exclusive temp file and rename, and a marker failure does not block settling the turn.
- A Claude session stays with the planner that recorded it, including when that attempt is the turn that ends the run. Another planner does not resume that id. An assigned id that the attempt never recorded is not resumed.
- A refused resume is replaced before the claimed orchestrator step is failed, including on the last budgeted turn and when startup finds the refused attempt, so the fresh handover can still report that step. One refusal launches one handover.
- A run records its project key once at creation, using the same repository identity `project.messaging.set` stores. A nested repository keeps its own project instead of the registered parent, and a linked worktree uses the main checkout's origin. Later cross-run reads use only that stored key: they do not probe the checkout, and they do not follow a later origin change. If the identity cannot be established, the run stores `unresolved`. A run with no stored key is treated as unresolved. Unresolved identity denies the cross-run read (fail closed) instead of the global messaging rules, with hint `Cross-run read denied: project identity is unresolved`. The run's own tree stays readable.

## [0.21.2] - 2026-12-06

### Changed

- Ordinary task lists, the Tasks screen, and running and queued counts omit workflow run step tasks. The snapshot keeps those tasks, marked `runStep`, so a run, the Live board, an open step and host capacity still see the executor and whether it has stalled. `task.list` and `pacer tasks` skip hidden rows before the page limit. `pacer tasks --include-run-steps` and `task.list` with `include_run_steps: true` show them. Opening one by id still works, and Needs you still lists their questions. Orchestrate and workflow-root tasks stay omitted.
- Settings → Dispatcher is now one page, **Who can run what**. It shows the active profile, warnings with their fixes, the order pacer applies its rules (repository, task-kind and default lists, then how it picks), profile switching with an inline comparison, and **Try a task**. The separate Profiles tab is gone; `#/settings/profiles` opens the new page.
- While a desktop update waits, Settings → Updates and the terminal dashboard say that pacer pauses running tasks after about 2 minutes so the update can install, and that paused work resumes afterwards.

### Fixed

- Stopping or reviewing an orchestrate or workflow-root task no longer puts that task back on the Tasks screen or the Dispatch ledger. A task event keeps a run step's stalled state and an open agent session, and clears them when they are over. The Dispatch inspector and repository counts follow the same ordinary-task rule as the ledger. The web client's 200-row window counts pinned rows inside the cap, including when a pinned row settles, so it matches the service.
- The Tasks screen and the Dispatch running ledger no longer list the workflow engine root or a run step. `dispatch.list` with `exclude_run_steps` skips both before the page limit; an unfiltered list and dispatch by id still return them. An engine-owned row carries `engineOwned: true`.
- A full page of newer queued run steps no longer drops an ordinary task or a still-running step from the snapshot, and no longer zeroes machine or host capacity. Ordinary tasks and run steps each keep their own 200-row window. Running tasks and unanswered questions stay beyond that cap. Capacity counts the running records themselves. The web client keeps the same rows when it applies a task event.
- After the target version was installed by hand, Settings → Updates no longer shows a stale "Desktop update adapter could not complete the operation" error; the update status returns to up to date.

## [0.21.1] - 2026-12-06

### Changed

- Desktop updates never wait forever. Work that can survive the update keeps running, as before. After 2 minutes, pacer pauses running tasks that still block the update. It stops them once they are recorded, and resumes them by retry after the update installs, rolls back or is cancelled; each retry keeps its worktree and explains the pause to the agent. After 10 minutes nothing blocks the update. See [Updates never wait forever](docs/desktop-updates.md#updates-never-wait-forever).

### Fixed

- Desktop updates no longer wait on runs left over from before the last restart of the Mac, or on internal queue leases whose release failed while the update database was busy.
- A waiting update request clears itself once its version is installed another way, for example by hand.

## [0.21.0] - 2026-12-03

### Added

- Cursor routes keep working when the CLI migrates to Grok Build. Machines with both CLIs can also configure `grok` as a separate executor with its own account and reactive limit tracking.

### Changed

- In the Rust plugin SDK, `UsageReadParamsAccountKind` now includes `Grok`. Plugins that match every account kind must handle this variant when upgrading to `pacer-plugin` 0.7.0 or `pacer-plugin-protocol` 0.6.0.

## [0.20.3] - 2026-12-02

### Fixed

- Desktop stays signed in when the local service answers slowly under load: transient hello/snapshot/event-stream timeouts use the same consecutive-miss tolerance as heartbeats, log a distinct `stopped: …` reason when a session does end, and the task pane no longer shows a red alert for `Service is connecting` while reconnecting. A transient disconnect against the same service identity reopens the event stream with the existing cookie session instead of clearing it and running a full desktop sign-in. When session reuse itself fails (service identity changed, or reuse probes exhausted), the desktop falls back to full sign-in instead of re-probing forever.
- Dispatcher now lets you add a ready agent to a routing list even if its last test task failed.
||||||| parent of 966648066 (feat: route workflow steps by the runner tools list)
### Added

- A workflow step's `needs` now routes only to executors whose `runners.<id>.tools` list includes every need. When none does, the step is not launched on another executor: the prompt tells the agent to report those surfaces as unverified, and the run shows the missing tool.

### Fixed

- Admitting a workflow step reads runner status, tools, the project allowlist, the brief and the task together, and commits the reservation, the wait or the settlement only while that revision still matches. A change at any step retries the decision instead of failing the step or launching from the stale snapshot. A stop is kept when the needed tool disappears at the same time. Routing hooks read the brief revision that is current, including a revision written while status was in flight.
- Admitting a workflow step now commits one decision. The runners that advertise its tools, the project allowlist and the reservation are checked again together before the step is reserved, failed for a missing tool, or stopped at the project limit. A host note removed from the brief is bound into that decision, so removing it no longer cancels an admission that can run.
- The queue drain and a direct launch admit a workflow step from one snapshot of runner tools, runner identity and the project allowlist, and commit that snapshot with the reservation, the capacity wait or the closed settlement. A runner that gains its tool during the status read is launched from that later snapshot, including when only the project allowlist could use it. An account change is not reserved from the previous project selection. A capacity wait on either path records who qualifies and drops a stale missing-tool note.
- A retry of a workflow step keeps that step's tool needs, and the queue reserves only a runner that advertises every one of them. When none still does, the queued step fails instead of waiting on an incompatible runner. Missing-tool attention stays only while that attempt can be retried or skipped, including while a planner wake is open, and leaves after a retry or a dismissed fan-out branch. The terminal run view and the Live board offer Retry and Skip for that item and say a failed step is waiting.
- Queue admission re-reads runner tools at the moment it reserves or fails a step, so a strategy change during the status read cannot reserve a runner that no longer advertises the step's needs, or fail a step that a runner can now do. A retry and a capacity wait drop a stale unverified-tools note and record who qualifies now. Dismissing a missing-tool fan-out branch says the branch stays failed, and what that does to the join.

## [0.20.2] - 2026-12-01

### Changed

- The Workspace task list can be searched, grouped by status or project and filtered to Needs you, Running or Stopped. Sections collapse, retries fold into one card with a try count, and one task, a section or a selection can be dismissed with 8 seconds to undo. The card's Dismiss button moved into its More actions menu.

### Changed

- Native subagent control is inspected, probed and renewed for the headless launch, the only one that can be certified, whatever launch mode the runner is configured with. A runner on the interactive default (or set to `session: interactive`) no longer reads as unsupported in Dispatcher or `pacer dispatch enforcement`.
- Scheduled certification probing now applies including with the default launch mode, so it can spend the planner account's quota where it spent none before: with `pacing.planner_probe: auto`, or `ask` once you have consented. Set it to `off` to stop scheduled probes. Strict work outside workflows on an interactive runner is still refused.

### Fixed

- Workflow steps no longer fail with "Native subagent control is certified only for headless launches". Tasks a workflow delegates to an executor (agent and reviewer steps, fan-out branches, the children they delegate, and their retries, send-backs and follow-up messages) now always launch headless on the direct backend, whatever the runner's `session:`, `execution.launch_mode` or `execution.backend` says; they have no live agent terminal to watch or take over. A step task stored by an older version switches on its next attempt. Tasks delegated outside workflows and planner turns keep their launch mode. A strict step still starts only once its runner holds a headless certificate, and only Claude Code can be certified today.
- A publish hold is its own attention kind (`publish_hold`), labelled "Publishing failed" and counted under Failed — not under Questions / "Needs your answer". The tray uses the shared failure mark (not the amber waiting glyph) for `publish_hold`. The web and terminal run views show the hold with Stop run (terminal prose wraps in the list pane); a held publish question view also shows the Stop control its text mentions. Stop run confirmation names the run it stops (and the parent when a chosen workflow hold ends that parent); in the terminal Enter cancels and `y` confirms. Hold detail only mentions Retry or Skip when those controls are actually offered on that run (an open failed-step wake and a chosen child's hold say only Stop); Skip on a failed publishing step that reopens approval no longer claims the run continues as finished. CLI `run show` mentions the hold on the root and on a held child with the same stop target Needs you uses; accepting Stop run is announced. Protocol docs list the `publish_hold` kind.
- Failed choose steps that still owe a publication no longer offer Skip (or leave a skip command in `pacer run show` / a step_failed wake) when the engine would refuse it: the shared `failedBranchActions` rule now owns the publish-skip gate, so attention, wakes, waits_on (TypeScript and Rust) and the engine agree. When neither retry nor skip is accepted there is no empty item and no open wake; Stop run remains on `publish_hold` once the tree is idle. `publish_hold` no longer says "Retry the failed step" when no failed row can be retried. An open planner question on a failed step counts as work for the publish dead end so the question is not withdrawn — including the planner's own blocking asks to the person (`asker_kind=orchestrator`), not only questions the planner answers. Rust `waits_on` now matches TypeScript on superseded publication debt (a nested router at the retry cap whose replacement already published reads `you`, not `nothing`). Retry at the cap on an owing choose names the retry limit instead of saying the step is not actionable.
- Workflow step prompts now name the run evidence directory, the place outside the worktree that `pacer step artifact` accepts, so an agent no longer saves a report to a temp directory and has it refused. The accepted locations are unchanged. Each step and fan-out branch gets its own subdirectory, so same-named files no longer overwrite each other.
- **A workflow run no longer reads done when its approved publish did not happen.** The run asks the publish approval again, with Approve and Stop run in Needs you (revise is a typed answer), whatever the workflow or the agent reports, and skipping the failed step does not pass it — including when the owed publication sits on a chosen child and the root's choose step is skipped. Stop run on a held chosen child stops the root of the choose chain. The bundled feature and bug workflows (new versions: feature@3 and @4, bug@2) require the publishing step to report `published` and return to the approval after a failure, at most 3 times. Publishing counts when GitHub shows the work on an open pull request, or on a merged pull request whose head is the approved tip; a closed pull request does not.
- Bundled `pacer-dev` prompts (including ask@2) name the run evidence directory as the one exception to never touching pacer's data home.
- Files saved in a workflow run's evidence directory, such as a `session.json` capture, no longer block a desktop update.
- The `publish: draft` opt-in updates a pull request only while GitHub confirms it is still a draft that was published as one. A ready pull request needs an approval of the new commit, nothing is pushed when the state cannot be read, and a closed pull request (or a merged one whose head is not the approved tip) is refused with the command to push the branch yourself. A merged pull request whose head is the approved tip counts as published even if the branch was deleted.
- Stopping a whole run keeps the parent's choose or generate step `stopped` too, with no `step_failed` wake-up left on the stopped tree; stopping one chosen or generated child alone fails that parent step and wakes the orchestrator, so it can choose again or stop.
- A merged pull request counts as published only when its head equals the approved tip and, when the local run branch still exists, the current local branch tip; an open pull request at an approved but older tip is likewise not silently recorded — later accepted work that was not pushed is pushed or refused with the reason and the by-hand command, with and without the draft opt-in.
- A retried choose step: the superseded child's owed publication is discharged only once a later child of the same choose step owes nothing in its own tree and a run in that tree (the replacement itself or a chosen descendant, next to helper children that never publish) recorded a publication that answered a person approval; draft opt-in alone does not; a replacement that publishes nothing, fails, is skipped or is stopped leaves the superseded child's debt, so the root never reads done without a publication. Skipping a failed choose keeps the child stamp so a published-then-failed replacement is not mistaken for the superseded child again.
- A run tree that owes a publication is never left waiting with nothing in Needs you: when nothing in the tree is under way, every live run in it with a failed step offers Stop run (`publish_hold`), including when a replacement child failed before any approval and the debt sits on a superseded child, and when an approved run's own publishing step failed. While any run in the tree still works (for example a chosen child that is publishing), nothing is shown and nothing is failed for the debt. When a choose step has used its 3 retries and one of its own children ended owing, that run fails with "publishing was approved but did not happen" (a nested router's fails only that run, so the root can still retry). A dismissed `publish_hold` stays dismissed across unrelated run updates. `publish_hold` is a v3-only workflow attention id in both TypeScript and Rust outbox indexes, so v2 clients do not see its events or counts.
- A publication is recorded only with a tip confirmed from GitHub or the remote, never `unknown`: an open pull request uses `headRefOid` when it can be read (the remote branch tip only when the head is missing), and an approved tip is recorded only once the pull request really has it.
- A closed pull request never counts as published and is not replaced by a new pull request opened for the same branch: closing one and opening a fresh one is a known limitation (the run keeps the closed pull request's URL and must be published again). By-hand advice for a closed or merged pull request no longer suggests opening a new one; a rejected push shows git's reason, not only the `To ...` line.
- Failed fan-out branch actions come from one rule (`failedBranchActions` in the shared view-model): while the join waits, the latest failed attempt of a branch may retry (under the real-retry cap, branch-only) and may always skip; superseded, dismissed, or already-joined rows have neither. Skip of a held (review-rejected) branch still goes through the join as done; skip of an ordinary failure only dismisses it (branch stays failed and can no longer be retried; join any/quorum/all consequences are said in plain words with the required count from the failing row's own run). After a dismiss, `waits_on` (and every surface that reads it) counts only still-actionable failures, so a sibling that is still running reads Executors rather than You. Detail copy starts the dismiss consequence with "If dismissed,". `step.skip`/`step.retry` return additive `action` `{ mode, step, branch?, attempt }` for the row acted on; the CLI and decision record use that (including when `--branch` is omitted). Surfaces say Failure dismissed with the step and branch after a dismiss; held and non-fan-out skips still say skipped. Several open actionable branches without `--branch` refuse as ambiguous. Retry without `--branch` when the only candidate is at the cap names that branch and the limit (not a dismissed sibling). Retry limit counts only real retries per fan-out visit (joined or dismissed failures do not spend it). CLI errors that list branches escape CR/LF/tab and zero-width/bidi so they stay visible on one line.
- Retry and skip of a fan-out branch act only on that named branch, refuse non-actionable or already-joined rows, expose optional `branch` on MCP `step_skip`/`step_retry`, and `pacer run show` lists only actionable failures without printing a command whose arguments terminal sanitising would change or a multi-line branch label.
- A one-click "Yes" or "No" on a human step now takes the matching edge and approves publishing. A retry on a paused run is refused before anything changes, and the planner can only ask about a step that exists. Executor shells cannot answer workflow questions or retry or skip steps.
- **Terminal yes/no answers now require a visible choice.** Arrow keys move a marker onto Yes or No before Enter answers; Enter alone or an arrow that shows no marker answers nothing, and the error text no longer suggests moving into an unmarked "yes". Web and terminal confirmations now wrap the full question being approved instead of cutting it. Web run views show a failed step's reason with Retry step and Skip step, and a blocked planner's retry control, matching Needs you. Attention rows no longer claim "the first button answers …" or print a CLI command and ids. After Skip, the snapshot refreshes and focus is kept on the page.
- **A blocking question now holds a workflow's planner step.** When the planner asks a question that blocks the step or branch, the step waits instead of failing with "no step result", and the answer starts a new turn that carries it. A headless planner turn is told to end after such a question.
- **An answer now reaches a live interactive planner turn.** pacer types it into the planner's terminal between its responses, never while a viewer holds the terminal. Where that is not possible or does not happen, the next turn carries it, exactly once, and a turn that reaches its deadline after an answer is not counted as a planner failure. A planner's terminal takes only those answers: any other message to a planner task is reported held, stays pending, shows as undelivered and never starts a turn. A planner waiting for an answer is not nudged as stalled.
- **Text pacer types into a live agent session is stripped of control characters** (line breaks and tabs stay), so a message cannot press keys in another agent's terminal.
- **You can recover a failed workflow step.** `pacer step retry` and `pacer step skip` now work for you as well as for the planner, including for a rejected fan-out branch. A failed step nobody is working on appears in Needs you with both actions. `pacer run show` lists open questions and failed steps with the command to use. A retry or skip started twice, or both at once, acts on the step once, and withdraws the old attempt's open questions.
- **Plan approvals are visible.** A generated plan that needs approval now raises an approve-or-revise question, shown in Needs you, `pacer question list` and `pacer run show`; with auto mode on, the planner is asked for `approval: auto` steps. A re-plan that asks always goes to you.
- Planner turns are headless unless a step they perform is `interactive: true`; an interactive turn keeps the two-hour deadline.
- Text written by agents (questions, step errors, messages) is printed by `pacer run`, `pacer question`, `pacer msg` and `pacer watch` without terminal control sequences.
- A planner blocked on something you have since resolved continues without "Retry now". `pacer run retry-orchestrator <run>` retries a blocked planner from the command line.
- A plan approval question is written in plain words in every client; `pacer run show` prints the command for the full plan. In the terminal dashboard, Enter on the confirmation of a human-step answer or of skipping a step cancels it; press y to send.
- **One key can no longer approve a workflow step.** In the terminal dashboard, Enter on a workflow question in Home or Needs you opens the answer form instead of picking the first answer, and an approval or human-step form starts with nothing chosen. Every one-click answer to a human step or plan approval asks for confirmation first, in the app, tray and terminal.
- **Needs you in the web app lists a workflow run's own items.** Questions (publishing included), a blocked planner, a failed step and planning budgets were missing there; they are now listed, counted in their tabs and answerable from the row or the run view.
- Live validation: the guarded `pacer` lets a sandbox planner turn send a task back (`pacer review <task> --send-back`), and still refuses `--retry-on` and other delegation.
- A failed step, blocked planner or adoption item reads **Run blocked** (red) on every surface: web Needs you, the run view, the tray and the terminal Home and Needs you. They all use the shared `attentionStatus` view model; Needs you no longer overrides the label locally.
- A refused Retry step or Skip whose row is still waiting no longer keeps saying "Already handled elsewhere": after the page catches up it says the action was not applied and can be tried again, so the person can press again.
- Reading the offer again before a run action refreshes the revision only when the same item still has the same since and offers the same actions with the same parameters. A moved-on title or live count in the detail does not refuse the refresh, so a budget-warning press as the used count changes is accepted and opening a run no longer makes a branch-conflict press refuse. A Stop run held from an earlier blocked episode is refused once the run is blocked again. Changing the offered actions still refuses the old revision.
- Skip step and Retry step name the fan-out branch they act on. Needs you, the run view, the tray, the terminal and `pacer step retry|skip` send that branch; the service acts on exactly that open failure, or refuses if it is gone. Several open failures without a branch refuse with how to choose (`--branch`). The terminal run view matches a failed step by its full step and branch identity, so `build#1` is not confused with `rebuild#1`.
- Terminal answer forms wrap a long question at the same width the box draws (capped at 72 columns), cap PgUp/PgDn at that wrapped length so every line is reachable on wide short terminals as well as taller ones, and do not leave PgUp dead past the end. Planner questions start with nothing chosen, so Enter alone does not answer them. The terminal run view offers Retry step and Skip step for a failed step, as the web run view does.
- The tray shows "Nothing has changed yet" above the footer (not below the scroll area) and does not announce it twice. After a Retry removes a row, focus returns to the popover (never another row's action). Failed-step rows name the run in their detail, Skip confirmations name the run and step, and the raw word "failed" is not shown; Retry/Skip are announced as outcomes ("Retrying the step.") rather than the button label. Web Needs you keeps the run on its meta line without repeating it in the detail. The run conversation marks undelivered planner messages with a short Not delivered pill and wrapping reason text, and a planner's messages panel no longer says "Stalled — needs a decision".
- Needs you Yes/No, Retry step, Retry now and Skip show pending and then done as soon as the service accepts the call, announce the outcome at once, hold the row's choices, and fetch the row's change without waiting for the next service update. The held choices keep focus, which moves to the page only when the acted control leaves it, never on a timer. A row that does not change says so when its choices work again. The tray does the same for run actions.
- The first press of Retry step, Skip step, Retry now and the other run actions of an attention item is no longer refused as "Already handled elsewhere": the app, tray and terminal dashboard read the offer again just before sending, after any confirmation, and take the newer revision only when the same item still has the same since and offers the same actions with the same parameters. Otherwise the offered revision is sent, so a press on a run that has changed is refused. Opening a run no longer takes its failed-step item away while the planner only writes its since-you-last-looked summary. Stop task on a task's failure and trace pages sends the revision its attention item offers.
- No web or terminal surface offers a message control for a workflow planner, which can never receive free-form messages: the run view, the Live board, the Messages panel, message answers, the terminal reply actions and the terminal help. A stalled planner's attention item opens the task. Messages that never arrive are marked Not delivered, and a held send in the terminal status line uses a warning tone (not a success tick) with the reason first so it stays readable.
- A run with a failed step, a blocked planner, a branch conflict or a spent planning budget no longer reads "Waits on: Nothing" or "Orchestrator": one shared rule says You (or the review reason) in the web run header, runs list, Live board and terminal Runs list, and the Live board's You station and the several-runs queue no longer say nothing waits on you beside it.
- A planner's step result, chosen workflow, submitted graph, step decision or answer to the step's own question is refused while its own blocking question about that step is open, so a run cannot advance past an unanswered blocking question.
- In the run view each attention action appears once, a step waiting for review keeps its Review link and is not labelled Run blocked, and the planner reason line is not dropped when an orchestrator-failed attention row is already shown.

## [0.20.1] - 2026-11-30

### Changed

- Release 0.20.0 (#1395).

### Fixed

- Claude ask-mode check passes on current Claude Code (#1420) (assistant).

## [0.20.0] - 2026-11-27

### Added

- List Codex, Cursor and Antigravity models in Add a model (#1390).

### Changed

- Release 0.19.0 (#1391).

## [0.19.0] - 2026-11-27

### Changed

- Settings › Dispatcher › Overview, Who can run what and Profiles are redesigned. Each starts with what is happening right now, worked out from the default list and the agents' models, sizes and availability, the same way the dispatcher decides: where simple, standard and complex work goes (for example, complex tasks going to the planner through its fallback, which covers complex tasks only), or how many agents in the default list can take work and who could be added. Overview adds a difficulty strip and an agents-and-models table with filters and links to each agent; Who can run what shows the default list, task-kind lists, repository lists and how Pacer chooses side by side; Profiles shows what switching to a profile changes before you switch (lists, pacing, the choice method, model sizes and each agent's models), lets you try a task with it, and saves the current settings as a new profile.
- Dispatcher › Agents › Add a model now lists the models of Codex, Cursor and Antigravity agents: Codex's saved model list (models Codex hides are left out), `cursor-agent models` and `agy models`. A listing that fails or comes back empty shows why instead of an empty list, and a model you already use is not flagged as missing because Codex's list leaves it out.
- The Dispatcher tabs scroll sideways on narrow screens instead of widening the page.
- On Who can run what, giving a task kind its own list now starts that list as a copy of the default list (it used to start empty).

### Fixed

- Workflow orchestrator turns work behind the native front door: `run publish`, `run submit-graph`, `run choose`, `run decide`, `step retry`, `step skip` and the other run-grant operations no longer answer HTTP 401. The front door forwards a `prg_` run grant on operation posts only and the core verifies it, as before. `pacer api --stdio` in an orchestrator turn now leaves every operation to the core instead of running some natively.
- Security: `pacer api --stdio` holding an enforcement identity (`PACER_ENFORCEMENT_TOKEN`) or an assistant grant (`PACER_ASSISTANT_GRANT`) ran some operations natively, such as `repo.add`, even with an invalid token. The front door now leaves every operation to the core, which refuses them as before. Strict executors' denial reports and the assistant's MCP server are unchanged.
- Interactive and PTY attempts that hold a scoped grant, such as workflow planner turns and delegating workers, now start instead of failing with "executor wrapper state is uncertain": the grant's command allow-list no longer refuses the session host, the session hooks or `pacer report` for the attempt.
- The hooks `pacer install` adds to an agent's user settings no longer fail inside workflow planner turns and delegating workers. `pacer msg hook`, `pacer status --hook` and `pacer statusline` do nothing there, and `pacer guard` applies its usual policy instead of blocking every matched tool call; strict enforcement is unchanged. Cursor's `session-start` hook is not covered yet.
- Installed builds can snooze and dismiss workflow items (run budget, stopped planner and restart wait) instead of answering "unknown attention item", and `snapshot.get` lists them while a workflow run is live.
- **Workflow code now reaches the run branch and the pull request.** A code step waits for review when its task finishes: the run's planner is woken to review it, and the person can accept or reject it from Needs you or `pacer review`. The next step starts only after the accepted work is merged into the run branch, and every later step of that run (reviewers and research steps included) starts from that branch. Steps that already advanced before an upgrade are left as they are.
- **Executors on workflow code steps are told to commit.** Uncommitted tracked changes are refused when the step reports its result; accepting refuses uncommitted or untracked files and commits left on another branch, so no work is silently left out. Ordinary tasks keep their instructions and review behaviour.
- A generated sub-workflow now works on its parent run's branch, so the parent's publish approval and `pacer run publish` include its code; a retry of a step under review takes the step over and its work is merged.
- A `generate` or `choose_workflow` step result now carries the child's `status`, so edges such as `result.status == 'done'` match and runs of the bundled feature workflow continue past planning.
- A workflow chosen by the router keeps the `publish: draft` choice made at `run.start`.
- `pacer run publish` refuses a run branch with no commits beyond its base.
- A step delegation that races another task change (the planner's turn is live while a review advances the run) is made again instead of failing the run.
- Rejecting one branch of a fan-out no longer fails the run: the branch is a decision like any failed step (retry only that branch, skip it, or re-plan a generated sub-workflow), and `join: any` or a quorum still finishes when enough branches are accepted.
- The planner may send a step task under review back to commit or fix its work. It continues the same task and worktree and never starts a new one. Reporting a step result now also refuses untracked files, as accepting does.
- A merge conflict can be resolved in the product: send the task back to merge the run branch, or commit the merge in its worktree, then accept. The conflict record closes by itself and no longer raises a question nothing can answer.
- A verdict can no longer land between an accept's merge and its record, and a retry takes its workflow step over before the new task can report.
- Generated runs that already had a branch of their own before this update hand it to the parent run with its merged work, and publishing a generated run publishes the parent's branch under the parent's gate.
- Ending a run or resolving a join stops a task that was sent back and is running again, and leaves finished tasks reviewable.
- A merge conflict no longer blocks publishing after its work is given up: rejecting, skipping, stopping or retrying the step, or moving it to a new task, drops the marker and closes its record.
- Work accepted after a run's pull request was opened is pushed to it under a new approval, or publishing says why it was not; it is no longer skipped.
- The `publish: draft` opt-in updates a pull request only while GitHub confirms it is still a draft that was published as one. A ready pull request needs an approval of the new commit, nothing is pushed when the state cannot be read, and a closed or merged pull request is refused with the command to push the branch yourself. After that push, publishing reports success.
- A conflict marker stays while its work can still be wanted: a retry the failed step did not take over, or an accept of a failed step's task, keeps publishing closed until the work is merged or the task is rejected or retried.
- A generated sub-workflow can no longer declare `approves: publish`, and an answer in one stored earlier approves nothing.
- A review whose process died is taken over after 90 seconds; a live process keeps its lock, and waiting behind it ends with an ordinary error that names the lock file.
- After one fan-out branch is retried, the run view and later steps still see the whole fan-out, and a branch at its retry limit no longer blocks retrying the others.
- The review gate is usable from Needs you in the web app, the browser tray and the terminal. Code-step reviews, merge conflicts, base-update conflicts and sub-workflow branches that cannot reach the run branch are listed with the actions that can work, and a finished or partial step keeps Accept and Reject.
- An accept or base update that conflicts says that nothing was merged, instead of reporting success or nothing. Accepting a code step says it merges, the tray asks before it does, and a run is not stopped by one key press.
- A base-update conflict keeps one open record, shows the commands that resolve it, and its record can be accepted only once the conflict is resolved. A parked step reads "waiting for review".
- A step under review reads "Waiting for review" on every surface, a Dispatch conflict card says "Merge conflict", review-gate titles end with the run letter, and an accept, reject or send-back is announced with focus kept on the page. Conflict records are titled by step and described in plain words, and a blocked planner's reason is no longer shown as an internal code.
- Needs you and Dispatch show review-gate actions as secondary buttons, the terminal's detail pane agrees with its list about a step under review, and a review gate can no longer be dismissed or snoozed (dismissing it dismissed the task under review).
- A task that a workflow review is waiting on cannot be dismissed, archived or cleaned (also on a remote host) and keeps its worktree, and "Send back to resolve" reports success only when the task actually resumed; a task already dismissed or without its worktree says so and keeps the conflict.
- A generated run whose code cannot be added to the run branch is shown in Needs you with the reason.
- Settings › Dispatcher › Overview shows **Native subagent control** again, below the redesigned Overview content: each executor's certification status, **Verify control** and the scheduled-probe consent buttons. The section had not been rendered since 0.13.0, so executors could only be certified or consent answered from the terminal. With no registered repository it now says so and reads nothing, and the "View agents" link is underlined. Each result appears beside its executor and only under the repository it came from; an in-progress line or an old error is cleared, and a "verified" message goes when a later reading says otherwise. Verify and consent buttons stay focusable and ignore repeat presses while a request runs. When the button that had focus goes away during or after its action, focus moves once to that action's status, which shows a focus ring, even if a service update removes the button before the action replies or another action was started in between. A status that holds focus is never emptied. While a check or consent answer is running, its line stays and unavailable buttons say why. The probe and consent operations are unchanged.

## [0.18.8] - 2026-11-26

### Changed

- Settings › Dispatcher is now a hub with four tabs, each its own link: Overview (model choice and preview), Agents, Who can run what (guided rules) and Profiles (saved setups). The separate Agents, Accounts and Model matrix pages are gone; their links open Dispatcher › Agents and keep the selected agent.
- Dispatcher › Agents lists the planner and executors beside one agent's page: usage, account and sign-in, where it runs, its models and its limits. Size each model, pick the default, turn models on or off, and add models from the agent's live listing (with a suggested size) or, for Claude Code, its aliases and pinned versions; any id can still be typed. Refresh re-reads an agent's models and usage. Models and limits save together from one save bar; Takes work and the planner's tier fallback apply at once.

## [0.18.7] - 2026-11-26

### Changed

- **Desktop updates no longer wait for handover-capable work.** Runners that advertise the handover protocol, their executor sessions and session hosts started by this version are marked as survivors. When the installed app and the update both support it (0.18.7 or later), an in-app update installs while they run: the update helper checks each survivor's code signature against the release signer before installing, and the new service asks older runners to hand over once the update commits (never during the rollback window). Other work, such as queue drains, launches, Orca sessions, remote runs and work started on older versions, still makes the update wait. While an update can still roll back, `service.handover` signals nothing and returns `deferred: true` ([ADR 2026-11-25](docs/decisions/2026-11-25-desktop-update-with-running-work.md)).

### Fixed

- `pacer service restart` and `pacer update` now hand running work to the new service instead of warning "running work was not handed over: pacer core is restarting".
- Settings › Updates no longer keeps showing a failed update after you install that release another way, such as by hand; pacer drops the installed offer and checks again.
- After you install a newer pacer.app by hand, the app restarts its own older service onto the new version (handing running work over) instead of leaving the old service running with an "Older service" banner. It does this only on macOS, for the service it owns, with no update in progress.

### Fixed

- Live validation: executors, certification probes and orchestrator turns launched by a sandbox keep their own identity when they call the guarded `pacer`, so certification and orchestrator answers work without a wrapper script. Sandboxes also turn the login-shell environment off unless asked, so the login profile no longer reorders an executor's `PATH`; an unseeded sandbox still resolves agent CLIs from the inherited `PATH` behind its own `bin`.
- Live validation: the guarded `pacer` keeps the caller's directory inside the sandbox home or repository, so relative paths from a task worktree resolve correctly. It ignores `.env` and `bunfig.toml` there, rejects identity paths with `..`, and passes the assistant server only a home inside the sandbox.

### Fixed

- **Workflow step workers can report.** An executor holding an attempt credential can now run `step.result`, `step.artifact` and `question.ask` (`pacer step result`, `pacer step artifact`, `pacer ask --type …`, and MCP tools) for its own step only. The identity comes from the verified credential and `PACER_TASK_ID`, which must agree; a step whose attempt was issued a credential cannot be reported on without it. No HTTP bearer gains an operation, and tasks that are not workflow steps are unchanged.
- `pacer ask --blocks` without a value means `step`, as the workflow prompts show it.

### Fixed

- **Workflow orchestrator turns run only on the run's planner.** A turn queued for a busy planner is now started when the planner has a free slot instead of waiting out its deadline. When the planner is unavailable the turn stays queued with the reason, and no executor receives it or its run grant. `task.retry` refuses orchestrator tasks.

## [0.18.6] - 2026-11-26

### Fixed

- crates.io: bump protocol crates changed by the assistant.respond removal

## [0.18.5] - 2026-11-25

### Changed

- **Planner models are editable in the Model matrix.** The planner row in Settings › Model matrix accepts model tiers (the planner tier fallback reads them); `runner.models.set` and `set_many` no longer refuse the planner runner. Suggestions still leave the planner alone. Saving the row sets the planner runner's default model, which managed tasks on that runner use; the planner's own session is unaffected.

### Added

- **Planner tier fallback.** When a task is `complex` (or a dispatch brief sets `min_tier`) and no executor other than the planner declares a model at the target tier, Pacer runs it on the planner's own account as a managed task, even when the planner is ahead of pace. A busy planner makes the task wait rather than run below its tier. New setting `pacing.planner_tier_fallback` (`on` by default); `pacer route --difficulty` and `routing.route { difficulty }` (protocol 3 only); `pacer status` shows a `Tier fallback:` line while it applies. The planner runner needs a declared `tier: frontier` model to qualify.
- **TUI Runs screen.** Tab/`6` opens a Runs list (open person-answerable questions first) and a run view that draws the engine graph as a tree with a details pane; answer, pause/resume, stop, priority, auto and orchestrator message keys use existing ops. `run.get` adds an optional `definition` projection; `run.answer` accepts an optional `note` (same sanitize/trim rules as `question.answer`).

### Changed

- Planner-started workflow runs no longer raise human banners for blocking items unless the caller has been silent for 30 minutes; run snapshots expose `origin`.
- **The assistant uses only its native agent.** Removed the deprecated plugin method `assistant.respond`, the bundled TypeScript `pacer-assistant` plugin and the host-side model loop. Every `backend: pacer` turn now goes to `assistant-pacer` through `assistant.reply`; with a missing or outdated binary, all pacer-backend rows are unavailable and admission refuses with a plain reason to update or repair pacer. This lands directly after v0.18.4, the first release whose updater installs the binary ([ADR 0028](docs/decisions/0028-assistant-backends.md)).

### Fixed

- The desktop menu-bar indicator no longer shows an update failure when a check was only interrupted or unavailable, keeps an available update visible after a failed re-check, and reads "Not checked yet" like the app.
- Keep sessions you start through pacer open until you end them: idle checks no longer stop them, an agent's done report no longer closes the terminal, and ending the session keeps the reported outcome for review.
- Label tasks a person starts in the app or TUI as user-started even when the request names no client, so a Diagnostics "Fix with agent" task no longer shows as started by the planner.

## [0.18.4] - 2026-11-25

### Changed

- Release 0.18.3 (#1286).
- Assert plugin.disable workflow side effect; link SDK in plugin.list parity test (#1258).

### Fixed

- Name each picker row's real CLI and hide disabled accounts (#1289) (assistant).
- Read sign-ins and models on OpenCode 2.2; require a provider model when adding an agent (#1287) (opencode).
- Keep grant workflows in Rust strategy validation and parallelize the host release compile (#1260) (plugins).

## [0.18.3] - 2026-11-25

### Changed

- Release 0.18.2 (#1283).

### Fixed

- Accept the workflow protocol crate in the archive check (#1284) (release).

## [0.18.2] - 2026-11-25

### Changed

- Release 0.18.1 (#1280).

### Fixed

- Publish the workflow protocol crate before the SDK (#1281) (release).
- Remove Workspace list page; onboarding gates first run only (#1263) (app).

## [0.18.1] - 2026-11-25

### Changed

- Release 0.18.0 (#1262).
- Allow ten minutes for the host release compile (#1275) (release).

### Fixed

- Bump plugin crates changed since their last publish (#1264) (crates).
- Settle a pending stop whose attempt is already recorded (#1261) (tasks).

## [0.18.0] - 2026-11-24

### Changed

- **The Workspace list page is gone.** The rail, menu bar and command palette no longer open it; old `#/workspace` and `#/terminal` links open Tasks. The per-task workbench (`#/workspace?task=<id>`) is unchanged, and Tasks stays highlighted while it is open.
- **`messaging.liveness.nudge_in_modes` defaults to all four modes** (`relaxed`, `normal`, `strict`, `emergency`). Executor nudges (idle, silent prompt, no-progress, cycle, undelivered retry) now run in strict and emergency too; those modes still save the planner's budget. Planner wakes use the new `messaging.liveness.caller_wake_in_modes` (default `relaxed`, `normal`), so planners are still not woken in strict or emergency unless you opt in.

### Fixed

- **Onboarding no longer reappears after it was completed.** The setup check records a sticky `onboarded` flag (`onboarding/onboarded` under the pacer home) the first time setup completes. After that, no app page (Insights included) redirects to Setup and the TUI no longer swaps work screens for Setup when a required check later fails; regressions show as the Setup rail dot and in Diagnostics. Snapshots and `setup.check` carry the new field.
- **`pacer retry` of a task that ran with placement `current` no longer fails with `local new placement is not selected`.** The owned local runner now classifies a reused checkout the same way as the legacy direct path: `current` when the path is the brief repo itself, `new` otherwise. This also covers retries of in-place tasks with `auto` placement, which, like the legacy path, are not refused for a dirty checkout (the changes are usually the earlier attempt's own work). When the reused checkout is a separate worktree, the retry's requested placement is recorded as `new`.
- **Interactive resume turns no longer tell the agent both "do not run pacer report" and "completion requires running pacer report".** Interactive runners get a live turn prompt so the session can finish with `pacer report`.
- **A delegated interactive session stuck in phase `needs-input` with no open pacer question is detected as a `silent_prompt` stall** after `execution.idle_after_min` and nudged to finish with `pacer report` or ask a question, instead of waiting forever while active time is paused. Human conversation tasks waiting at their prompt stay exempt.

## [0.17.10] - 2026-11-23

### Added

- Homebrew cask for the desktop app (#1221) (release).
- Pacer in Orca's sidebar, added from Settings › Apps (#1223) (orca-panel).

### Changed

- Expect each plugin crate's own published version (#1238) (crates).
- Release 0.17.9 (#1226).
- Size the external-event tail bound to the route's poll interval (#1069) (serve).
- Run Orca panel tests in Bun shards; expect the Apps settings entry (#1227) (ci).

### Fixed

- Allow Rosetta time for signed x86\_64 desktop smoke runs (#1229) (release).
- Publish pacer-plugin and its assistant protocol as 0.4.0 (#1225) (crates).

## [0.17.9] - 2026-11-23

### Added

- **pacer in Orca's sidebar.** A new Orca panel shows your pace, what needs you (answer, accept, reject, retry in place), delegation from the worktree you're in, what's running (stop, watch in Orca, open its worktree), who runs next and what finished today, scoped to the Orca workspace you're in with an All repos view; its status bar item shows pace and how many items need you. Proposed with constitution amendment 0.27.0 ([ADR](docs/decisions/2026-11-19-revive-orca-panel.md), [design](docs/specs/2026-11-19-orca-panel-plugin-design.md)).
- **Settings › Apps.** The desktop app ships the Orca panel and adds it to Orca from Settings › Apps, after showing what Orca will let pacer do and only when you confirm. New `apps.list`, `apps.add`, `apps.open`, `apps.update` and `apps.remove` operations back the page; pacer only ever changes its own panel in Orca.
- **`pacer plugin install` shows Orca's approval.** It lists what Orca will grant and accepts `--approve <fingerprint>` instead of asking you to approve in Orca.
- **Homebrew cask for the desktop app.** Stable releases publish `Casks/pacer.rb` to `lamtuanvu/homebrew-tap` after the desktop feed advances. Install with `brew install --cask lamtuanvu/tap/pacer` (conflicts with the CLI formula; the app updates itself, so plain `brew upgrade` skips it unless `--greedy`).
- **Anthropic and Gemini for `assistant-pacer`.** Endpoint `connection.api` accepts `anthropic` and `gemini` beside `openai-compatible`. The native assistant plugin selects the matching Rig client, passes the remaining output-token budget on each model call, and reports those accounts unavailable (never legacy-routed) when the native binary is absent. Keyless (`key: none`) stays openai-compatible only.

### Changed

- **`assistant.respond` is deprecated.** Prefer `assistant.reply` on the native `assistant-pacer` (or `assistant-executor`) plugin. The host still falls back to the legacy TypeScript `pacer-assistant` / `assistant.respond` loop for openai-compatible accounts when `pacer-assistant-pacer` is missing or outdated, and logs one Activity warning naming that cause. Removal is planned for one pacer release after the native-plugin updater ships ([ADR 0028](docs/decisions/0028-assistant-backends.md), [assistant backends design](docs/specs/2026-11-17-assistant-backends-design.md) phase 4 step 2).
- **Rust plugin crates: `pacer-plugin` and `pacer-plugin-assistant-protocol` 0.4.0.** `AssistantReplyParamsEndpoint.base_url` is now optional and the endpoint gains an `api` field, so plugins that read `base_url` must handle `None`. The other generated protocol crates stay at 0.3.0. 0.17.8 did not publish crates, because the changed protocol crate kept its 0.3.0 version.

### Fixed

- **Automatic desktop updates no longer stay broken after the native control socket file is deleted.** The service notices the missing path, logs `pacer: native control socket missing; rebinding`, and restarts with backoff instead of listening forever on an orphaned fd. Failed native hellos now log a rate-limited reason to `serve.log`, and the desktop distinguishes a handshake close from storage I/O.
- **Desktop updates stay connected while pacer is busy.** Connecting and read-only native update status no longer require every pacer process to be covered. Install still waits for running work to drain, treats the service's own process tree and enrolled lease trees as covered, ignores short-lived same-path CLI clients, prunes local leases that cannot survive the current boot (including unfinished `runDir` evidence from a previous boot or a missing `runDir`), and still refuses a foreign-path pacer binary. Settings shows that the update will install when running tasks finish instead of "Automatic desktop updates are unavailable".

## [0.17.8] - 2026-11-22

### Fixed

- **Choosing Use the app's service no longer loops forever when a CLI service is already installed.** In release builds the app now moves that service to its own bundled command once your tasks and terminals are idle, and plain Consent still shows the Existing page so you can keep yours. A stuck install that still names the app's own terminal link is repaired once without asking, and a failed automatic move is not retried for the rest of that launch.

## [0.17.7] - 2026-11-20
- **`liveTools` on assistant candidates and status.** Each assistant candidate row and `assistant.status` say whether that backend currently gets live pacer tools (pacer's agent always; opencode ACP and Codex app-server after a self-test that proved a pacer tool call). Settings › Assistant and the sheet setup rows list the same reads when tools are live, and keep the summary-only wording when they are not.
- **`liveTools` on assistant candidates and status.** Each assistant candidate row and `assistant.status` say whether that backend currently gets live pacer tools (pacer's agent always; opencode ACP, Codex app-server, and Claude Code control-protocol after a self-test that proved a pacer tool call). Settings › Assistant and the sheet setup rows list the same reads when tools are live, and keep the summary-only wording when they are not.

### Fixed

- **Release 0.17.6 was tagged but not published.** Its Linux desktop builds could not find the native assistant plugin, which the CLI download had lost the executable bit for. This release ships everything listed under 0.17.6, plus a Linux desktop build that stages the assistant plugin.

## [0.17.6] - 2026-11-20

### Added

- **One usage record everywhere (ADR 0030).** `computeStatus` emits one usage record per account and per runner — scope, source, figure, windows, active limit, blocked runners, observation time, freshness, verdict, eligibility, spend and error — and every service output reads it: the snapshot's executor, account and planner rows carry an additive `usageState` field and quote their figure, window, reset, verdict and staleness from it, `account.list` rows carry `usageState` plus `diagnostics.readings` (the raw provider readings) from the same computation, and `limits.check`, the hook text, `pacer status`, `pacer account list` and MCP `budget_status` agree with them. An active limit mark or fact makes the record quote 100% over "limit" until it ends; the account verdict is also EXHAUSTED when every runner is quota-blocked for its configured model, with the blocked runners listed (auth failures block without changing a verdict). Mode now follows the planner's own runner record instead of the account summary, so it can become stricter when the planner runner is limited. `pacer status --json` includes the records on `accounts[].usageState` and `providers[].usageState`.
- **Planners are asked to review and decide.** When a delegated task settles and the planner that delegated it has not reviewed it, pacer records how to reach that planner (its session, process and terminal, from the CLI or MCP) and, after `messaging.liveness.caller_wake_after_s` (new key, default 300 s), types one line into its Orca terminal when the pane is idle with an empty prompt. Otherwise, and after `escalate_after_s`, you are notified with "Waiting for <planner> to review and decide" on the task. Resuming a closed planner session is included but switched off until it is hardened.
- **A persisted usage cache.** The last good reading of each account is kept under the pacer home (`state/usage/`, keyed by the account's evidence identity), so a one-shot CLI process and the service see the same reading, and `limits.refresh` compares against it. Removing an account deletes its cache.
- **`pacer account set <name> --allow-paid true|false`.** Paid overflow had no command; it now has one, warns that it can spend paid credits, and cannot be enabled from a delegated task. `account list` shows `· paid overflow on`.

### Changed

- Claude Code ask mode for the assistant executor now offers pacer's MCP read tools (`mcp__pacer__*` via `pacer mcp --assistant`), with the turn grant bound only through a host secret reference into process env, deterministic session UUIDs, and a digest-only fallback when the pacer MCP server fails to connect. The ask-mode check requires a successful pacer tool call and refused shell/read/webfetch.
- **Unmetered accounts report verdict UNMETERED instead of OK** on protocol 3 surfaces (the snapshot's account and executor rows, `routing.status`, `status --json` and the CLI text). Protocol 2 clients keep `OK` (v2 is frozen), and routing treats the account as available exactly as before.
- **`account.list` `usageReading` is deprecated.** Rows now carry `usageState` (the record above) and `diagnostics.readings`; `usageReading` stays for the rest of protocol 3.x and is removed in protocol 4.0. It no longer carries an invented `limit` window for reactive and unmetered accounts (those readings report no windows and `capturedAt: null`). The `observed N ago` age in the planner hook prints days once an observation is two days old.
- **`account.list` `signedIn` follows the snapshot's per-runner derivation (ADR 0030).** Local non-planner runners are probed individually: an account whose runners report no sign-out is `signedIn: true` — including accounts that carry no login indicator of their own — and `false` when any checked runner is signed out. Accounts without a checked local runner keep the account-scope probe; endpoint accounts report null.
- **Rust plugin crates 0.3.0 on crates.io.** `pacer-plugin` and its generated protocol crates move to 0.3.0 for plugin protocol 1.11.0. The generated top-level type is renamed (`PacerPluginProtocol1100` becomes `PacerPluginProtocol1110`), so plugins that name it need the rename. `pacer-plugin-assistant-protocol` is published for the first time.
- **Usage readings no longer invent a figure for reactive and unmetered accounts.** `account.list` `usageReading` used to report a `limit` window at 0% with the current time as `capturedAt` for reactive accounts (and the current time for unmetered ones), which the Usage popover showed as "0% · Updated 1s ago" next to an account that was out of quota. These readings now have no windows and `capturedAt: null`. Limits still come from limit marks and evidence ([ADR 0030](docs/decisions/0030-account-usage-single-owner.md)).
- **"Observed N ago" reflects the budget reading.** The evidence age now comes from the budget observation (or the newest availability fact when there is none) instead of the oldest fact on record, and availability and spending facts that expired more than 7 days ago are pruned.
- **One set of freshness thresholds.** Every usage freshness threshold is defined once (`src/usage/freshness.constants.json`); dispatch treats a quota at 97% or more as exhausted, the same threshold as the verdict.

### Fixed

- **An exhausted executor no longer looks blocked.** `executor unblock` no longer reports success when nothing was blocked: it says `was not blocked by you` and names what still excludes the executor. A reported limit reads `quota limit reached until <latest reset>` with the account's `allow_paid` state, and the refusal reads "Budget exhausted; paid overflow is off (allow_paid: false)".
- **Native `runner.list` reports a limit like TypeScript.** It used the earliest fact deadline and treated any exhausted budget as a quota row; it now uses the `budget_exhausted` reason and the limit's latest reset.

## [0.17.5] - 2026-11-19

### Changed

- Release 0.17.4 (#1122).
- Cargo fmt the task row model and account changes (#1123).

### Fixed

- Repair main after the task-row runner changes (#1125).

## [0.17.4] - 2026-11-19

### Fixed

- **Release 0.17.3 was tagged but not published.** Its plugin conformance and M1 gate failed because the native plugin owner had just become the default. This release reverts that default (the plugin owner is opt-in again, as in 0.17.2) and ships everything listed under 0.17.3: OpenCode tasks run on the chosen model, and `pacer tasks` and the Tasks page show each task's agent, account and model.

## [0.17.3] - 2026-11-19

### Fixed

- **Interactive OpenCode tasks run on the model pacer chose.** Interactive OpenCode takes its model only from `OPENCODE_CONFIG_CONTENT`, and pacer filled it with the executor's default model, so a task recorded as `glm-5.3-flash` could run on the default. The task's chosen model now wins; takeover session discovery keeps the attempt's model.

### Added

- **`pacer tasks` shows who runs a task.** Task summaries list each attempt's `model` and `account`, and `current_attempt` for an attempt in flight; the text output shows `executor · account · model`.
- **Task rows say who runs the task.** Every row on the Tasks page shows the agent, account and model beside the status (for example "OpenCode · oc-glm · opencode-go/glm-5.3-flash"): the attempt in flight while running, the latest attempt otherwise, preferring the model that actually launched. The task read model and live task events carry `account` and `model`.

## [0.17.2] - 2026-11-18

### Added

- New publishable generated crate `pacer-plugin-assistant-protocol` 0.2 (CRATE-3 split): the 1.11.0 `assistant.reply` and `capability.assistant.tool` types, re-exported through `pacer_plugin::types`.
- Plugin protocol 1.11.0 (additive): the `assistant` point adds the turn-level `assistant.reply` method, the `capability.assistant.tool` capability (answered only under the owning reply call's authority, for its turn, within `maxToolRounds`) and the `assistant.delta` notification. A contribution names its `backend` (`pacer` or `executor`) and whether it provides `reply`; the contribution stays open to other keys.
- Assistant settings and candidates gain an additive `backend` choice (`pacer` by default) and `available`. A stored `executor` backend is refused with a reason until a plugin answers it. Each conversation keeps the backend's resume handle for the same account and backend; clients never see it.
- A running executor that keeps producing output but makes no progress (no file change, commit or outgoing message) for `execution.no_progress_min` (new key, default 30 minutes) is pinged up to `messaging.liveness.max_nudges` times; if it still makes no progress, pacer stops it and moves the task to the next executor, and a second unresponsive attempt fails the task with `executor unresponsive`. In `strict` and `emergency` mode pacer raises a stalled item instead of pinging. Liveness pings now use per-attempt ids, so a retried attempt is pinged again, and pings left on a stopped run no longer restart the task.

### Fixed

- Default local runs (the bundled `pacer-exec-direct` path) are watched again while they run: task progress is recorded, so the idle alert and idle stop (`execution.idle_after_min` / `idle_fail_min`), needs-input alerts and live message delivery work there as on other paths.

- Settings → Updates and the TUI no longer offer a service Install that is always refused: `update.check` reports `managedBy` (`desktop`, `homebrew` or `npm`) with `managedHint` when another installer updates the installation, `update.apply` refuses a desktop-owned installation before anything else, and an error no longer repeats its hint.

- A desktop whose `com.pacer.serve` runs a build the app cannot verify no longer ends up with **Automatic desktop updates are unavailable** and no way out. When you kept your own command at Welcome, Settings → Updates now reports the replaced service and offers **Review service replacement**, which opens the same confirmation page only when you ask for it; the launch-time **Use the app's service** page is unchanged for a service the app owns. Once you confirm, the app records that you chose its service, so it stops running your own command for its sign-in.

- Replacing the service no longer fails because launchd still lists the job, or the old process is still exiting, a moment after `bootout`. The stop step now waits on awake time for that one job and its process to actually go away, and never signals a process it cannot prove is the inspected one. A takeover step that fails now names the step and the check that failed in `desktop.log`.

- OpenCode provider retry loops are now detected while the screen animates, instead of waiting for a quiet period that a retrying screen never reaches. A rate limit moves the task to the next executor at once, as a detected usage limit does today. A transient provider error (for example HTTP 524) moves the task to the next executor after `execution.transient_retry_min` (new key, default 10 minutes) with no file change. A plugin-owned attempt stopped for a provider retry loop now moves to the next executor like a detected limit, instead of failing the task.

## [0.16.0] - 2026-11-17

### Added

- Notification health (Parts A and B): `client.register` and `client.heartbeat` carry optional `notification_permission` and `notification_alerts`, and the registry records `permission_changed_at` whenever either changes between two real states (not on a first report, an `unsupported` transition, or an unchanged value, so an app relaunch does not reset a delivered test); new ops `notifications.test`, `notifications.ack` (desktop clients only; must match the targeted desktop's `client_id`, and omits `error` on success), `notifications.request` (waits up to `wait_s`, default and maximum 20/25 s, under the desktop's 30 s service-call timeout; publishes a `control` v3 event that plugins may observe) and the cheap read `notifications.health` (v3 only); a `Notifications` doctor check with ordered state table and remedies `allowNotifications()`, `notificationSettings(caption)` and `testNotification()`, with a structured `tested_at` on the ok detail; `setup.skip` skips the optional setup step (stored in `settings.json` under the config lock); the Notifications remedy stays out of Setup and Diagnostics fix-all; executor sessions cannot run the new `notifications.test/ack/request/health` ops or `setup.skip` (`notifications.get` and `notifications.set` keep their prior policy); desktop reports raw permission/alert state (omitting the permission until macOS has answered a real settings read) and acks every posted notification, opens System Settings via `open_system_settings`, setup gains a "Turn on notifications" step (renderable as Skipped) and Settings shows a Desktop banners row. State is stored in `state/notification-health.json`.
- A user-selectable notification sound: `notifications.set` accepts a new sibling `notificationSound` setting (`"pacer"` default, `"default"`, `"off"`, or one of the 14 built-in macOS sounds `"basso"`, `"blow"`, `"bottle"`, `"frog"`, `"funk"`, `"glass"`, `"hero"`, `"morse"`, `"ping"`, `"pop"`, `"purr"`, `"sosumi"`, `"submarine"`, `"tink"`), `notifications.get` returns the effective `{level, sound}` pair, and the macOS desktop plays the bundled `pacer-drop` sound (or the system default, a built-in sound from `/System/Library/Sounds`, or none) via `UNNotificationSound`, read from `settings.json` on every post so a change takes effect without a restart. `notificationSound` stays a plain sibling key; `notifications` remains a string level. Desktop banners were silent before; existing installs now play the pacer sound by default until the user picks another sound or Off. On macOS, Settings › General › Notifications shows the choice as a picker with a Send test button beside it that posts a real banner with the selected sound (or the banner remedy when notifications are not allowed). See the bundle recipe in `desktop/src-tauri/sounds/README.md`.

### Fixed

- While a service update restarts pacer, the app's banner says "Updating pacer…" instead of the generic "Reconnecting to pacer…", and Settings > Updates no longer keeps a stale "Service is connecting" error once the update has finished.

## [0.15.1] - 2026-11-16

### Changed

- Let the session-limit run print its own screen (#1026).
- Release a pinned commit from its tag (#1053) (release).

### Fixed

- Fit long release notes into the desktop update feed (#1054) (release).

## [0.15.0] - 2026-11-14

### Added

- The **Checking setup** gate can repair itself: when checks fail to run it shows the error, marks unchecked steps **Not checked** and offers **Run checks again** and **Restart service**; with two or more automatic fixes it offers **Fix N issues automatically** behind one confirmation.

- A **Model matrix** page under Settings → Dispatcher (`#/settings/models`) shows every model each executor can run from its provider listing and declared models: turn models on or off, rate their size (Small / Medium / Frontier, or back to Unrated), add a model by ID when the listing is unknown, and suggest on/off and sizes from provider price and tool facts. **Save matrix** writes only the executors whose models or default changed in one revision-checked `runner.models.set_many` edit, preserving each declared model's strengths, tools and context. The planner executor is read-only here.

- New ops `dispatch.tierTargets.get` and `dispatch.tierTargets.set` read and update the difficulty-to-tier mapping in the active setup in place (refusing a decreasing mapping), and `runner.models.set_many` validates and commits many executors' models in a single revision-checked edit. Model choice now saves in place into the active setup, or as a new named setup, instead of always forcing a new name.

- The ⌘K command palette finds tasks of any age: it queries `task.list` with a new `q` parameter (debounced) when the text looks like a task id or its short suffix, or when nothing local matches, and its rows open the task. `q` matches every space-separated word case-insensitively in the id, title or goal, in both the TypeScript and Rust implementations, and is a protocol 3 addition only.

- Executor default and allowed model management with `pacer executor models`, declared `small|medium|frontier|unknown` tiers, model availability validation and the **Model offered** readiness check. Delegate briefs accept `difficulty` and `model`; task attempts record model selection and fallback reasons. Dispatcher settings preview difficulty-based model choices.

- Opt-in load-aware executor selection: `pacing.balance: least-loaded` starts each task on the least-loaded executor (running tasks over its `max_tasks`) among those equally acceptable on budget, so parallel work spreads across executors instead of filling the first one before spilling over. Budget tiers (expiring, normal, near-limit, ahead, uncertain; cheap-before-metered under `cheapest-first`; `accounts: fill`) are never crossed, an explicitly requested executor still wins, and `pacer route` / `dispatch.explain` show each candidate's load. The default `off` keeps today's order. See [the design](docs/specs/2026-11-10-load-aware-executor-balance-design.md).

### Changed

- With the native plugin owner on (`PACER_NATIVE_PLUGIN_HOST=1`), the service stops a direct-executor attempt whose runner has gone, after `task.stop`, as with the owner off: the task settles `stopped` and the executor process is ended, instead of staying `running` with the executor alive. The pacer core keeps the one-use stop and inspection grants itself and answers the executor plugin's stop and inspection requests with the same checks and refusal messages as with the owner off. A failed stop reconciliation is now written to the service log. Terminals the service opens for you (session viewers, sign-in and setup terminals, built-in terminals) no longer inherit the plugin host socket (`PACER_HOST_SOCKET`). See [ADR 0027](docs/decisions/0027-one-native-plugin-owner-per-home.md).
- With the native plugin owner on (`PACER_NATIVE_PLUGIN_HOST=1`), the service's own plugin calls (`plugin.doctor` diagnostics, plugin views and their actions, settings checks), and those of a stdio connection that owns its plugin processes, go through the TypeScript core's sealed owner call. A plugin that asks for an endpoint key or a machine signature during such a call now gets the same answer or refusal as with the owner off (an undeclared signing request is refused and audited), instead of the owner's "secret alias was not issued" or no answer. Each call also keeps its owner-off deadline (a diagnostic ping 5 s, a view 2 s, an action 10 s, a settings check 2 s) instead of a flat 30 s. A plugin call that fails or misses its deadline keeps the plugin's `capability.log` lines in its log, as with the owner off; before, they were dropped. A plugin whose first call fails or misses its deadline shows as `idle` in `plugin.list` until a later call succeeds, where with the owner off it shows as `ready`.

- The **Model matrix** save is now conflict-safe: while a save is in flight every editing control (Add model, per-row Accept, Suggest, Accept all, Dismiss, switches and size radios) is disabled, and the save result is folded back onto the current drafts — any edit made while the save ran is kept and stays dirty, while every saved runner's baseline is rebuilt from the returned server models (turned-off models drop out of the declared baseline), so a later refresh with identical server models stays silent. A refresh that arrives over unsaved edits adopts the newer revision silently when the loaded models are identical, and keeps the old revision when they differ, so Save hits the server's revision check rather than overwriting another client's change. The Model choice preview matches the "can take it" count to the executors automatic dispatch actually routes a difficulty to (an executor whose rated models are all below the target is shown as skipped by automatic dispatch and runs its default only when picked directly), and its notes are consistently sentence-cased.

- With the native plugin owner on (`PACER_NATIVE_PLUGIN_HOST=1`), only pacer's own core can reach the plugin owner. Each start of the service, or of a `pacer api --stdio` connection that owns its plugins, draws a new random key, and every connection to the owner's socket must prove that key before its first request. Another program running as the same user is refused with `unauthorized` (-32001), even when it can open the socket, so it cannot start, stop or call a plugin, nor reach the assistant's resolved endpoint key or the core's signatures through one, unless it reads the user's own files. The service keeps its key in `run/host.key` (readable only by the user) for stdio connections that attach to it. The core receives the key on its stdin, never in its environment, so plugins, task runners and executors never see it. After the service restarts, a stdio connection attached to it must reconnect: its plugin calls fail with a hint that says the service restarted or the socket is not the connection's plugin owner. The owner also refuses plugin calls without the core's start details and authority, and no longer starts a plugin on request. See [ADR 0027](docs/decisions/0027-one-native-plugin-owner-per-home.md) (#918).

- The service and `pacer api --stdio` hand the pacer core its secrets (the plugin owner's key, the service's internal credential and the config-sync key) in a versioned frame on the core's stdin instead of its environment, which any program of the same user can read, even from inside an agent sandbox. The core reads the frame once as it starts and refuses to start when the frame is missing or malformed, or has not arrived within 10 seconds; none of the three reaches a plugin, task runner or executor. The `pacer` front door and `pacer-core` must come from the same build: the desktop app, `pacer update` and self-repair install them together, but a hand-copied mix fails to start the service or loses plugin calls over `pacer api --stdio`, and the core names the mismatch where it can see it. Executors stay unsandboxed by design and pacer ships no sandbox profile: if you turn on an agent's own sandbox, do not let it connect to Unix sockets under `$PACER_HOME/run` or pacer's per-user socket directory (see [executors](docs/executors.md#agent-sandboxes-and-the-plugin-owner)). A test now keeps the attended Codex session at `-s workspace-write` with no socket, network or configuration override (#918).

- With the native plugin owner on (`PACER_NATIVE_PLUGIN_HOST=1`), a task's detached runner no longer inherits the service's or the stdio connection's plugin owner socket (`PACER_HOST_SOCKET`). It starts and owns its own plugin processes, as with the owner off, so direct executor attempts run instead of failing with `executor.run needs host-side call options the native process owner bridge does not carry`, and an attempt finishes after the stdio connection that dispatched it ends or the service restarts. While a runner is alive, its plugin processes run beside the owner's.

- With the native plugin owner on (`PACER_NATIVE_PLUGIN_HOST=1`), a plugin's own error keeps its code, message and hint in `plugin.doctor`, `plugin.ui.render` and `plugin.ui.action` replies, as with the owner off, instead of a `plugin_unavailable` error carrying the raw reply. The Rust front door's `routing.status` now includes `policy`, `calendarPace`, `warnings` and `executors.uncertain`, in the TypeScript key order, and names the planner as `<agent>#<account>` unless that account is the agent's only default account, as the TypeScript core does. The owner now frames messages to plugins in `JSON.stringify` key order, so a planner reconnect or startup refresh writes `install-manifest.json` with the same bytes as with the owner off. Known limits found by the flag-on consumer matrix are listed in the [M2 port ledger](docs/testing/m2-ledger.md).

- With the native plugin owner on (`PACER_NATIVE_PLUGIN_HOST=1`), the service's and a stdio connection's own plugin calls (diagnostics, plugin views and their actions, settings checks) run the way calls from the TypeScript core do. The capabilities issued to one call can no longer be used by another call to the same plugin. Plugins that declare themselves reentrant run overlapping calls at the same time, as with the owner off. A plugin's `capability.log` lines appear in its log with their level (`[warn] …`) and up to 4,096 characters, as with the owner off; before, the service's own calls dropped them and other calls wrote them as `[stderr] [warn] …`. After a `pacer api --stdio` connection attached to the service started a plugin, the service's `plugin.list` shows it `ready` once the service calls it, instead of `idle`. A plugin marked `failing` is refused with the hint "Enable the plugin through the pacer service.", and a call that waited behind a plugin stop fails with `plugin_unavailable` "the plugin is stopping" without reaching the plugin. `plugin.doctor` now answers for a plugin granted task reads or event subscriptions. See the [M2 port ledger](docs/testing/m2-ledger.md).

- With the native plugin owner on (`PACER_NATIVE_PLUGIN_HOST=1`), plugins that subscribe to task and activity events receive them as with the owner off: the same events, filtered by the plugin's grant and configured types, in the same order and with the same bytes. Their task reads in event callbacks work as before. A request a plugin sends between calls is no longer answered by its next call. Disabling or reconfiguring the plugin, or stopping the service or the stdio connection, ends the subscription and stops the plugin process. See [ADR 0027](docs/decisions/0027-one-native-plugin-owner-per-home.md).

- With the native plugin owner on (`PACER_NATIVE_PLUGIN_HOST=1`), plugin crashes are handled as the TypeScript owner handles them. A call in flight when its plugin child dies fails with `plugin_unavailable` naming the plugin and how it exited, the next start waits the restart backoff (1 s, doubling up to 30 s), `plugin.doctor` counts the restart, and three crashes within a minute mark the plugin `failing` until it is enabled again. A `pacer api --stdio` connection attached to the service cannot restart a crashing plugin sooner than the service would, nor a plugin the service marked `failing` until it is enabled again through the service. Stopping the service, or ending a stdio connection that owns its plugins, sends each plugin child SIGTERM at once and SIGKILL 2 seconds later, so no child is left behind, even while a plugin call is in flight (that call fails with `plugin_unavailable`); a plugin child that closes its output gets the same SIGTERM, then SIGKILL. A second flag-on `pacer serve` on another port, on a pacer home whose plugin host socket (`run/host.sock`) is live, waits up to 5 seconds for the other one to exit, then exits with code 3 (beside 1 for runtime errors and 2 for usage errors) and names the socket, the other pacer's pid and `pacer service stop`; on the port the other one still listens on it fails to bind first and exits 1, and a socket left behind by a killed pacer is replaced without waiting. Known limits: enabling a plugin over an attached stdio connection, or through a `plugin.enable` forwarded to TypeScript (`PACER_FORWARD_OPS`), does not clear the service owner's restart wait or `failing` mark; and a crash that happens while the service's core is restarting is not counted by the new core. `pacer doctor` adds a **Plugin host socket** check that reports a live socket with its owner's pid, or a stale one that the next start replaces. See [ADR 0027](docs/decisions/0027-one-native-plugin-owner-per-home.md).

- The stdio front door (`pacer api --stdio`) answers the twelve `plugin.*` operations natively after a protocol 3 hello, as the HTTP front door does; before the hello and for operations listed in `PACER_FORWARD_OPS` they still go to the TypeScript core. With `PACER_NATIVE_PLUGIN_HOST=1`, a stdio connection uses the service's plugin processes when the service on the same pacer home runs the native plugin host (its `run/host.sock` answers as the same user). Otherwise, including beside a service without the native plugin host, the connection starts its own plugin processes and stops them when it ends or receives SIGTERM. Its private socket lives in `run/`, or, when that path would exceed 103 bytes, in a private per-user directory (`DARWIN_USER_TEMP_DIR` on macOS, `$XDG_RUNTIME_DIR` on Linux); if no such directory is usable, the connection refuses to start and suggests `PACER_NATIVE_PLUGIN_HOST=0` or a shorter `PACER_HOME`. A flag-on service still needs its `run/host.sock` path to fit in 103 bytes. With `PACER_NATIVE_PLUGIN_HOST=0`, the stdio core ignores an inherited `PACER_HOST_SOCKET`. Native `plugin.doctor` reports on both front doors now list their fields in the TypeScript order. See [ADR 0027](docs/decisions/0027-one-native-plugin-owner-per-home.md) and the [M2 port ledger](docs/testing/m2-ledger.md).

- Questions and failures from managed work can be answered and retried from Needs you, the Dispatch board, the tray and desktop notifications. Their attention items offer `dispatch.answer` and `dispatch.retry` with the task revision and a stable request ID, where `task.answer` and `task.retry` refused managed work; a service without those operations gets a link to the task instead, and v2 clients receive navigation actions. Task rows add the optional `work { rootId, parentId, depth, allowDelegation }` field for tasks in managed work.

- The Rust front door removes repositories (`repo.remove`) natively for registries the TypeScript core writes, including fractional `lastUsed` times, extra entry fields and unusual JSON, with the same file bytes. Like TypeScript, it reads through symlinked state files, replaces a symlinked registry file with a regular file and overwrites an unreadable registry instead of refusing; its parameter errors now match the core. Registries with lone UTF-16 surrogates, deep nesting or a non-regular file still go to the TypeScript core. See the [M2 port ledger](docs/testing/m2-ledger.md).

- The Rust front door now lists and registers repositories (`repo.list`, `repo.add`, and the registry reads behind `project.strategy.*`, `issue.*` and `files.search`) for unusual registries the way the TypeScript core reads them: arrays and strings spread into index keys, integer-like keys listed first, an own `__proto__` key, aliases that are numbers, arrays or `null`, `lastUsed` values compared as JavaScript numbers, and an infinite `lastUsed` written as `null`, with the same replies and file bytes. For registries where TypeScript would throw, or whose sort order depends on the engine, and for relative paths, nesting deeper than 128 levels and special files, `repo.list`, `repo.add`, `project.strategy.*` and `issue.*` still go to the TypeScript core. `files.search` reads such registries natively and searches fewer or none of their repositories; a FIFO registry no longer blocks it. If the registry changes into one of these shapes while `repo.add` waits for the registry lock, it now reports a conflict instead of overwriting the other entries.

- The Rust front door handles `config.set` for the planner and the task backend natively when no integration install or Orca check is needed: refusals, a planner change with `integrations: "skip"`, an unchanged planner with `install`, backend `direct`, and any backend value while `PACER_BACKEND` is set. A changed planner with `install` and backend `orca` without `PACER_BACKEND` still go to the TypeScript core. A second change to the same setting while one is in progress is refused with `conflict`, as in the core. HTTP `config.set` bodies the native decoder cannot read, such as one starting with a byte order mark, go to the TypeScript core as on stdio. Live validation now lets network `config.set` through its service guard except planner changes that would connect integrations, refuses `pacer config set planner` from the guarded CLI, and forwards only exact registered operation paths. See the [M2 port ledger](docs/testing/m2-ledger.md) and [live validation](docs/testing/live-validation.md).

- The Rust front door handles `account.list`, `account.signin`, `task.send`, `runner.check`, `service.install`, `update.check`, `update.apply` and the dispatch lifecycle refusals natively, answers `host.check`, `host.clean` and `host.repo.setup` refusals (including setup without `consent: true` or with an unmapped repository key) and `host.clean` dry runs itself while the TypeScript core still runs host checks, cleanups, clones and identity changes, and validates `doctor.run` and `setup.health` parameters before the core runs them. `runner.set` checks a model natively against connection-account models and a fresh OpenCode model listing cache; a missing or stale listing still goes to the TypeScript core to run `opencode models`. Requests it cannot answer the same way still go to the TypeScript core, and parity tests compare both paths. See the [M2 port ledger](docs/testing/m2-ledger.md).

- Native task cost reads skip peers when usage is absent and query a private scalar projection instead of decoding historical task records. The first cost-bearing read builds the projection in resumable transaction batches; large histories can still delay that read. See [ADR 0025](docs/decisions/0025-private-task-cost-projection.md).

- Task history pages apply repository, visible-state and executor filters in indexed SQL before selecting the page, avoiding full-history record decoding for selective and empty results while preserving existing filter semantics.

- The service owns periodic background work in a separate worker to keep request handling responsive. HTTP task mutations that encounter a busy task lock return `conflict` promptly and can be retried; required runner completion and cleanup after definite input-delivery failures wait asynchronously for the lock. See [dispatch](docs/dispatch.md).

- The service polls task changes every 500 ms and publishes changed or active tasks between the 15-second status and entity passes. Native and TypeScript event streams use a 250 ms fallback, while task-log follow retains its 1,000 ms default. Periodic work runs in a background worker, and settled history is reconciled incrementally. See [service responsiveness](docs/specs/2026-11-09-service-core-responsiveness-design.md).

- Setup checks now test for reviewed tasks without loading every historical task into JavaScript, retaining the existing onboarding cache behavior.
- Automatic model choice now uses `simple → small`, `standard → medium`, `complex → frontier` by default for executors that declare models. Managed dispatch tries higher tiers, then unrated models, when needed; plain delegation keeps its routed executor and falls back to its default. Executors without model lists retain default-model behavior.

- With the native plugin owner on, a refused first result chunk now ends the plugin call, as it does with the owner off: the plugin can no longer fall back to a plain result after any chunk attempt, the owner's own refusals are reported as pacer's errors rather than the plugin's, and a chunk that belongs to another call is refused without ending the current one.

- With the native plugin owner on (`PACER_NATIVE_PLUGIN_HOST=1`), endpoint runner launches and Orca executor attempts and live-worker control run through the owner instead of being refused. An endpoint launch (`endpoint.launchEnv`) is the only call that crosses with an empty credential-binding list, and Core still writes the OpenCode config, so the file and the launch settings match the owner-off path. Every other call that carries credential bindings is still refused with `plugin_unavailable`: a call that names a credential reference, so no secret crosses the socket, and keyless model discovery (`endpoint.models`) and keyless classifier questions (`classifier.ask`), which the owner does not yet serve with the owner-off exact-host HTTP scope and classifier configuration checks. For an Orca attempt the owner receives the sealed attempt grant and forwards every Orca effect to Core, which holds the attempt session, so the outcome, Orca commands and attempt log match the owner-off path; stopping or inspecting a live worker works the same way, and an attempt's grant lasts as long as its call instead of the 600-second cap of other calls. File writes larger than one bridge frame are still refused on this path. An Orca provider that sends progress during an attempt now fails that attempt with the owner off ("invalid or unhandled executor progress") instead of having the progress ignored, while the owner drops that progress and the attempt goes on; the bundled provider sends none. Executors no longer inherit `PACER_HOST_SOCKET`, so an agent's environment does not point it at the owner's socket. With the owner off nothing else changes.

- Undo snapshot cleanup skips a busy installation lock during diagnostics and runs after the service listener binds, so a long connect or undo no longer delays these paths by up to 30 seconds.

- Live sessions have one interactive mode (session protocol 1.2): every attached interactive client can type, the PTY size follows the most recently active client, pacer's answers and live messages go through a quiet, guarded delivery window instead of a controller lease, terminal-query replies are answered by the host, and ending a takeover session is an explicit `task.hand_back` rather than a side effect of releasing control. `controller` stays on `TaskData.session` and `task.session` as a deprecated field (always `null` for 1.2 sessions, removed only in the next major API protocol release); additive `active` (the label of the client that typed last) and `sessionMinor` fields are added. Viewers of a session on a remote host (reaching it through the SSH bridge) stay read-only until a later decision grants them input; paired-machine session viewing does not exist yet and will need its own enforcement, and delivery refusals name the cause and the client, e.g. "Not delivered: unsent input in the agent from Pacer desktop". See [ADR 0023](docs/decisions/0023-single-interactive-session-mode.md).

- Make the service do less work as task history grows. A task update that changes nothing no longer rewrites the record, its JSON copy or its revision, so the queue drain stops rewriting every queued task on each pass (about 0.65 s to 0.02 s per pass at 5,000 tasks). Both runtimes import task JSON copies when they open the store instead of rescanning the folder on every access; the service checks the folder once a minute in the background, and a single-task read still picks up a newer copy of that task. See [the design](docs/specs/2026-11-09-service-core-responsiveness-design.md).

- Client-owned notification delivery: the service selects per-medium presenters (`desktop` → OS, `tui` → terminal, standalone `app` → browser; browser omitted while desktop is live), publishes `notify` events with additive `recipients`, and exposes `service.notifiers` on the snapshot (`service.notifier` stays the `os` presenter for older clients). The bundled notifier plugin (`pacer-notify` / `osascript` / `notify-send`) runs only when no delivery client is live. See [ADR 2026-11-06](docs/decisions/2026-11-06-client-notification-delivery.md).

- Move Workspace agent questions out of the center terminal column into a floating idle mini-card and the right-panel Overview answer composer, so the terminal stays the main middle UI. See [workspace question support UI](docs/specs/2026-11-06-workspace-question-support-ui-design.md).

- Own Trace's detail column, Setup's step rail and Settings › Agents detail as shell side panels (`FrameSlot` left/right, with in-page fallbacks when panels cannot show), keep Settings navigation and Dispatch scope at the shared 272px panel width, and remove nested scrollers inside Dispatch and Workspace panel bodies so each panel has one scroller. See [ADR 0022](docs/decisions/0022-shell-owned-page-regions.md).

- Make Diagnostics attention-first with status filters, search and collapsible categories. Keep specific causes and recovery steps visible, preserve original technical evidence, and remove empty progress spacing and unmeasured timing placeholders.

- Identify workspace session tabs by task title and additional agent tabs by owning task, executor and session ordinal; refresh existing tab labels when task data arrives.

- Keep delegated tasks interactive by default without implicit headless fallbacks; preserve answerable terminals and timeout accounting across input waits and supervisor reattachment. Built-in PTYs accept live sends and answers, and Orca retains unanswered workers.

- Tighten the app UI for space and consistency: a narrower activity rail, one framed list with hairline rows for Tasks (grouped Running, Needs you, Accepted, Stopped) and the workspace list, two-line task and Needs you rows that wrap when narrow, single-line subtasks, consistent same-role font sizes, and status tint only on the selected or focused row.
- Show session output directly under a status strip, name only the session in the workspace header, float the reconnect banner over the page, cross-fade between screens without overlapping tab panels, and let dragged executor rows follow the pointer.

### Added

- Executor models: Settings › Agents › executor detail gains a Models section to choose or change the default model from the models its provider serves (live `opencode models` listing for OpenCode executors, `connection.models` for managed endpoints), with a warning and Replace when the provider stops serving it. `runner.set` refuses a model the provider does not serve and warns when it cannot check; the runner check gains a "Model offered" step; doctor reports drifted defaults and OpenCode accounts left without an executor. New v3 operation `executor.models.available`. See the [design](docs/specs/2026-11-09-executor-model-management-design.md).

- Diagnostics remedies: every warning or failure from `doctor.run` and `pacer doctor` carries an optional typed `remedy` (`auto`, `review`, `user`, `agent` or `internal`) naming the one operation, URL or agent task that fixes it, and `pacer doctor` prints its CLI equivalent on a `run:` line. A remedy whose operation requires consent (`agent.connect`, `service.install`) carries `consent: true`; clients show what will change and send consent only after the person's click. Failures pacer raises itself (such as `plugin_unavailable`) are classified by error code as warnings pacer could not check, with a restart of the pacer service rather than an agent reinstall; a plugin's own error reply never counts as pacer's failure, whatever code it carries. The new `doctor.fix.delegate` operation turns a failing check into a delegated fix or investigation task whose brief pacer builds from its own redacted result for that check and the checks about the same agent, with reported output fenced as untrusted data; accepting the task (in the app or with `pacer review --accept`) reruns the check and records whether it passes. Task reads (`task.get`, `task.list`, snapshot tasks) expose `diagnosticCheck` and `diagnosticRecheck`. Diagnostics and Setup Health keep their existing setup links for checks whose remedy they cannot run yet.

- Opt-in P4d-1 native plugin-host wiring in `pacer serve`: set `PACER_NATIVE_PLUGIN_HOST=1` and/or `PACER_HOST_BRIDGE=1` to claim a Rust `ProcessOwner`, bind `$PACER_HOME/run/host.sock`, and pass `PACER_HOST_SOCKET` to the Core child. Default (flags unset) remains TypeScript-owned.

- P4d-2: when that flag path is on, reverse-bridge `_host.plugin.call` / `_host.plugin.find` reach live `ProcessOwner` children instead of dark stubs. Flag-off and unbound bridges keep the stub answers.

- P4d-3: native HTTP handlers for `plugin.enable` / `disable` / `remove`, `plugin.settings.set`, and `plugin.ui.render` / `action` / `visibility` via the X3 mutation library and an expanded authenticated `/_internal/plugins` channel (`stop` / `changed` / `publish` / `log` and UI plugin calls). TypeScript Core remains the process owner; stdio and `plugin.install` stay forwarded. Flag-off child ownership is unchanged.
- P4d-4: when `PACER_NATIVE_PLUGIN_HOST=1` (or `PACER_HOST_BRIDGE=1`), serve `ProcessOwner` starts/supervises plugin children for native HTTP plugin RPC; Core seals `spawn_spec` / `ready` over `/_internal/plugins` and refuses local spawn while `PACER_HOST_SOCKET` is set. Reverse bridge gains `_host.plugin.spawn` / `stop`. `plugin.install` is a native HTTP refuse. Flag-off path unchanged; `pacer-core` still ships.
- P4d-6: flag-on `ProcessOwner` installs a hello-sealed `PluginCapabilitySession` so `capability.log` / `capability.config.get` answer through `pacer-plugin-host`; native fs/process/http modules work when `CallResources` are attached (library proof). Default serve stays off (call-scoped Core resources + CT-11 still open).
- P4d-7: Core seals call-scoped `CallResources` over private `/_internal/plugins` `call_authority` (exact `fs.read` paths and `net.http` hosts from granted manifest scopes; host-supplied reads/commands/http validated). Flag-on `ProcessOwner` binds those resources so fixture `capability.fs` / `process` / `http` attach for the call. Default serve stays off (executor-class resources, observation/hosts/orca, CT-11 still open).
- P4d-8: Core `call_authority` also seals observation bootstrap (`callToken`, read context) for `diagnostic.ping` / `policy.before` when `tasks.read` / `events.subscribe` are granted; flag-on `ProcessOwner` answers `capability.tasks.list` through `ObservationGeneration` (library proof). Host `HostOperationResource` sealing is validated; provider snapshot attach and Core-backed task projection remain open. Default serve stays off.
- P4d-9: Core `call_authority` seals `hostSnapshots` when `hosts` resources are issued; flag-on `ProcessOwner` binds `with_hosts` and `NativeHosts` (library PROBE proof; live SSH provider bridge when snapshots are present). Orca attach and default-on remain open.
- P4d-10: Core `call_authority` seals `orcaAttempt` / `orcaLive` and `orcaContext`; flag-on `ProcessOwner` binds `NativeOrca` (library prepare proof; live Core bridge via `orca_bridge` private IPC when a bridge token is stashed). Default serve stays off (executor native call path + CT-11 still open).
- P4d-12: Core `call_authority` seals `executorClaim` and `executorContext`; flag-on `ProcessOwner` binds `NativeRun` (library `claimRun` proof). Default serve stays off (live Core executor.run stashing + CT-11 still open).
- P4d-13 (reverted before release; see Fixed): flip `serve_starts_reverse_bridge_by_default` so unset env enables the native plugin host on `pacer serve`; `PACER_NATIVE_PLUGIN_HOST=0` / `false` / `no` escapes to TypeScript ownership. Integration tests cover default-on UI mutations and the escape path.
- P4d-5: keep default serve TypeScript-owned (native `ProcessOwner` still lacks `capability.*` for bundled plugins; CT-11 live cutover open). Land `PACER_NATIVE_PLUGIN_HOST=0` / `false` / `no` as the escape hatch for the future default-on flip, retire private `/_internal/plugins` `call` when `PACER_HOST_SOCKET` is set, and cover flag-on / escape with integration tests.

- [ADR 0021](docs/decisions/0021-single-installation-owner.md) ownership record at `$PACER_HOME/owner.json`: the CLI claims ownership on a successful `pacer service install` or the standalone installer's service step (only when unclaimed or already its own), and the desktop app claims it on the Welcome/Consent screen or a committed service takeover. `pacer update`, `pacer service install|uninstall` and `pacer uninstall --all` now exit with code 2 and point at the app's Settings when the app owns the installation, except when run as the app's own bundled CLI. `pacer update --release-ownership` and `pacer service install --release-ownership` hand the installation back to the CLI, restoring a `pacer.pre-app-*` terminal-command backup if one exists and re-registering the service; both refuse while tasks or terminal sessions are running unless given `--force`.

- Rust library effects for named strategy saves, routing and runner edits, and notification settings. The TypeScript runtime is unchanged.

- Rust strategy activation and removal library effects, with atomic activation and restrictive 0700 home and 0600 active-file modes. The TypeScript runtime is unchanged.

- Per-file change statuses: `agent.preview` now reports how each file a reconnect writes changes (`create`, `update`, `restore`, `unchanged` or `kept`), shown as change pills in the Diagnostics review sheet, and `agent.connect` returns an additive `undo` flag so the done sheet offers Undo only when that repair left something undoable (with a short reason when it did not).
- Consent-gated 7-day undo of the last repair: the last file-changing `agent.connect` keeps private snapshots under the pacer home's undo store (verified by revision, hash and size before restore), and `agent.undo` restores or removes exactly those files within 7 days after explicit consent. Expired or superseded snapshots are pruned at service startup and by `doctor`.
- The Fix-with-agent sheet shows the executor pacer would route the fix task to (`routing.route`), read-only.
- Executor sessions are denied operations that rewrite real agent folders or the installation: `agent.connect`, `agent.disconnect`, `agent.undo`, `pacer install`, `pacer uninstall` and `pacer setup`, plus the `config.set` planner switch.

- Record every real task change in a shared `task_changes` log in the task database, filled by SQLite triggers so changes from either runtime and from older binaries are captured without re-reading all tasks. `taskChangesSince` reads changes after a cursor and reports a gap when the cursor is outside the retained window; the daily maintenance run prunes the log to 7 days or 100,000 rows. This is the base for a background pass that processes only changed tasks.

### Fixed

- Pacer stops routing to an executor whose interactive session hit its usage limit. When a quiet session shows the provider's own limit error (for example Cursor's weekly limit), the service stops it at the next observation renewal and the task fails over instead of waiting at the agent's prompt.

- New machine identities stay out of the Keychain when `HOME` has no login Keychain and use the file backend, so macOS no longer shows repeated "Keychain Not Found" dialogs (for example during test runs).

- The native front door reports `package.json`'s version in `hello`, matching the TypeScript core in every build.

- A plugin lock caught mid-release is retried within its deadline instead of failing as unsafe.

- macOS no longer shows a stream of "Keychain Not Found" dialogs while the test suite or a seeded live sandbox runs. When `HOME` has no login Keychain, the machine identity key and install salt are kept in files instead of calling `security`. This applies to both the TypeScript and Rust implementations; homes with a login Keychain are unchanged.

- Pacer no longer keeps sending work to a Cursor account that is out of usage. An interactive Cursor session that hits its limit prints the error and waits at its prompt, so the attempt never ended and the limit was never recorded. Pacer now checks a quiet interactive session for the agent's own limit error (Cursor only; other agents are still checked from their output when they exit), stops the attempt, marks the account exhausted until the reported reset ("resets in 5 days") and moves the task to the next executor. Sessions that reported a result, conversations, takeovers and sessions a person is typing in are left alone.

- Executors no longer stay **Skipped** after their usage recovers. An expired manual limit mark (`pacer report-limit`) is dropped once that time passes, like a reactive cooldown mark. The Claude status-line reader reports only the windows Claude includes, and a newer reading from the same source that leaves out a window retires that source's unknown or expired value for it. A window still at or above the exhausted threshold is kept until its reset, and readings from other sources are never retired this way.

- An executor check no longer fails at **CLI found** with "plugin call passed its absolute deadline" while the planner plugin starts. Agent detection allows each `planner.detect` call 20 seconds instead of 5, so the plugin's start-up and the 5-second `--version` probe both fit. `runner.check` detects only its runner's agent, and a timed-out detection names the agent ("Detecting Cursor timed out") with a hint to run the check again.
- With the native plugin owner on (`PACER_NATIVE_PLUGIN_HOST=1`), a plugin's stderr reaches its log: `pacer serve` and stdio connections that own their plugins append each stderr line to `$PACER_HOME/logs/plugins/<id>.log` as `<time> [stderr] <line>`, with the same line cut, the note for a dropped line over 1 MiB and the rotation to `<id>.log.1` at 1 MiB as with the owner off. The owner used to discard it.
- With the native plugin owner on (`PACER_NATIVE_PLUGIN_HOST=1`), a plugin call outside an owning call, such as a `plugin.doctor` ping, no longer gets the exact `fs.read` paths and `net.http` hosts its manifest declares. Every scoped capability (files, processes, HTTP, usage state, hosts, worktrees, Orca and `secrets.check`) is refused with the TypeScript owner's `scoped capability requires an active owning call`, and an installed plugin granted `net.http` may use a declared `*` host scope inside an owning call, as with the owner off. The assistant answers flag-on: Core resolves its endpoint key for `capability.secrets.resolve` and signs `capability.identity.sign` requests itself, on the call's own connection to the owner; on those calls a signing request from a plugin that did not declare `identity.sign` is refused and recorded in the identity audit log, as with the owner off. The key is not logged or stored and reaches no other plugin, and endpoint and classifier calls with credential bindings stay refused. See [ADR 0027](docs/decisions/0027-one-native-plugin-owner-per-home.md).
- With the native plugin owner on (`PACER_NATIVE_PLUGIN_HOST=1`), a plugin that starts slowly gets 10 seconds to answer its handshake, as with the owner off, instead of 5. A slow-starting assistant no longer fails its turn with "plugin call passed its absolute deadline" under load. A plugin that never answers fails with `plugin_timeout` "plugin.hello passed its 10000 ms deadline", as with the owner off; a call whose own deadline is shorter still ends at that deadline.

- Tasks that still require the user no longer age out of **Needs you**, the workspace snapshot or the tray after 24 hours of no updates. The activity selection kept only tasks updated in the last day plus queued and running tasks, so a stored `needs_input` task with an unanswered question older than 24 hours was dropped before the attention rules could raise its question item. `needs_input` — both the stored state and a running task with an open unanswered question — now always stays in the active set, in the TypeScript store, the snapshot read model and the Rust front door, so an unanswered question raises a `question` item and appears in the snapshot regardless of how long it has waited. Answered, dismissed and retried questions still raise nothing.

- An ended session now shows when its agent really exited, instead of the moment you opened it: exit frames carry the recorded exit time (`session.ended`, else the exit receipt's time), and the strip shows the relative time today, yesterday, on a weekday within the week, or on the date otherwise, or no time when none was recorded. When a task is still waiting for an answer but its agent is no longer running, the strip leads with the one actionable fact ("Answer to start a new attempt · agent exited (code 143) yesterday at 10:48"); a running task whose session has exited just shows the plain exited copy. A session whose host gave an end time but no exit record reads "Ended at 10:48 · exit code not recorded", and one that recorded neither "Exit not recorded".
- The workspace now replays the saved terminal recording of an ended task attempt read-only, instead of always saying "No saved output is available for this earlier attempt". `task.get` attempts carry `recording` (whether the run directory holds a recording), the task session route accepts `?attempt=<n>` to replay that attempt offline, and the desktop bridge forwards and validates the attempt number. An attempt without a recording says "No recording was saved for this attempt."
- The **Checking setup** screen no longer closes by itself 1.2 seconds after it finishes with recommended fixes. It stays until you apply the fix, choose **Continue to pacer** or open Diagnostics; only an all-passed check still enters the app by itself. Before, the fix and continue buttons vanished before they could be used, and the Overview chip's **Review** reopened the screen only for it to close again.
- Opening an ended agent session in the desktop app no longer flashes between "Reconnecting…" and "Refreshing the terminal snapshot…" forever. The server replays an ended session's whole recording, and the desktop bridge dropped the attachment as soon as more than 1 MiB awaited the page, so a long replay (2 MB for a day-long Cursor session) overflowed on every attach and never reached the exit frame. The bridge now waits for the page to acknowledge output and stops reading the socket meanwhile, falling back to a fresh snapshot only for a single frame larger than the budget or after 30 seconds without an acknowledgement. The connection message now shows in the terminal strip's status instead of a separate line under the pane, and is not repeated while the snapshot refreshes.
- With the Rust front door, `project.strategy.*` and `strategy.preview` answer natively when the strategy is missing or fails the schema, or when `project-strategies.json` cannot be read or fails validation. `project.strategy.*` reports the strategy error as `internal`, as TypeScript does, not `invalid_input`. Strategy files that Bun's YAML reader may read differently from Rust's, with an error from Bun or Node, or selected by an `active` name that Node's `path.join` resolves to a different path (for example an absolute name), are still answered by TypeScript. Rust readers of `project-strategies.json` now read the file as `JSON.parse` does. An own `__proto__` project key is ignored, and a lone surrogate, a number out of range or deep nesting is accepted where the schema never looks; before, the file was rejected. Task admission reads the same files as TypeScript does.
- With the Rust front door, task rows in snapshots (`snapshot.get`, `GET /v3/snapshot`) and task events now match the TypeScript front door. `placement` carries only `mode` and `why` instead of the whole stored record (which included `requested` and any other fields), and `question` follows `placement` instead of `fullTitle`. Task event rows now include the task's `question`, as TypeScript's do.
- With the native plugin host on (`PACER_NATIVE_PLUGIN_HOST=1`), Orca `abandon` and `finish` text limits count Unicode code points, as the TypeScript schema does, so text with emoji near a limit is no longer refused.
- With the native plugin host on, a failed host run or fetch, an invalid or oversized run result, or a host change during a call now closes that host session. A failed open or a failed close affects only its own session; the call's other host sessions can still run and close, as in TypeScript.
- With the native plugin host on, native file writes and process output capture recheck that the plugin call has not expired before staging and before publishing, so neither lands after the call ends. If a staged file disappears or is replaced before it can be removed, later writes in that call are refused.
- The Rust strategy validation now rejects a `providers` strategy whose `planner` names an account or host (for example `codex#work`), as the TypeScript core does. Before, it accepted such a planner.
- The external planner's Stop and prompt hooks no longer keep reporting a task question that was already answered or can no longer be answered. `pacer answer` and `dispatch.answer` on a live interactive run, and answers given by retry, record the answer only on the task, so the hook, which waited for a linked answer message, blocked every stop with the answered question, and `pacer msg read` could not clear it. A question from `pacer ask` now waits only while it is still the task's open, unanswered, un-retried question. Any question from a stopped, reviewed, dismissed or message-closed task no longer waits.
- A message turn no longer freezes the service for 20 seconds when the task's work is being retried or answered at the same time. `pacer retry` and `pacer answer` hold the task's `work-retry` file lock across real awaits (git, live delivery), and a message turn waiting for the same lock in the same process spun on `Atomics.wait`, which blocks the event loop the suspended holder needs to resume and release; the turn then failed after its whole wait ("timed out waiting for …/work-retry-….lock"), and a waiter allowed to spin past the stale-lock age could take the file over while the holder was still inside. `withLock` now records when its holder suspends at an await, and `withLockSync` refuses such a wait at once, before any stale-lock takeover, instead of spinning. Waits on locks held by other processes still wait as before, and the file lock remains the only grantor, so mutual exclusion is unchanged. `task.delegate` is unchanged: it already failed fast with "Workspace admission is busy; refresh and retry" when a session creation held `session-create`.
- `pacer msg send <task> "…" --answer <id>` now delivers the answer to an agent that is waiting on that question in its live interactive session, exactly as `pacer answer` does. Before, the answer was stored and the CLI said `sent (live)`, but nothing was typed and the task stayed `needs_input`. A reply that cannot be typed now reports an error instead of claiming delivery. `pacer answer` also accepts `--json` and rejects unknown options.
- With the Rust front door, `msg.send` answers to a waiting question (and retries of a stored answer with the same request id) are handed to the TypeScript core, so they are typed into the live interactive session as above instead of being stored while the CLI or API reported live delivery.
- Preserve the interactive session host while it records an escalated agent exit, so reported completion does not fail because shutdown killed the receipt writer. Missing exit records still cannot certify success.

- An interactive task whose execution budget is exhausted no longer stays **Lost contact / working** forever when its executor wrapper and session have already ended. The runner records the exhausted budget as a pending deadline stop and releases the task, but supervision then only settled an attempt whose wrapper left a recorded exit: a wrapper that died without one (killed, crashed, machine asleep through the stop) satisfied neither the live branch nor the existing settle, so the task stayed running with no runner, no answer and no relaunch, hour after hour. The supervision tick now settles such a pending stop exactly once: a deadline stop settles failed with a clear timeout report ("Executor deadline reached; the executor wrapper ended without a recorded exit", attempt marked timed out), a user stop settles stopped, and the live run past its budget keeps being stopped as deadline as before. Before settling, supervision terminates surviving members of the dead wrapper’s process group with bounded TERM/KILL cleanup; an unidentifiable child or failed process probe leaves the stop pending. An explicitly unverified exit receipt allows retry or continuation on the same task ID.

- Pending local stops reap surviving interactive PTY groups after their host dies, checking process birth times and ownership. Stops that remain uncertain for ten minutes from the first durably recorded cleanup attempt settle with an explicit cleanup-unconfirmed report; running wrappers still receive identity-checked stops after that deadline. Legacy requests always get an initial cleanup attempt, and child processes born after the child record are not signalled as owned orphans. Reused wrapper PIDs are never signalled.
- Direct task stop recovery now inspects an existing wrapper or exit receipt when its start intent is absent, instead of leaving the task running indefinitely. Ambiguous runs without a verified exit remain pending.

- Tasks no longer fail at start with "timed out waiting for …/orca/evidence-….lock". `withLock` kept a lock until the next microtask even when its work was synchronous. When the holding process then blocked its event loop (for example in a synchronous `withLockSync` wait on another lock), the release could not run, and a runner waiting for the evidence lock in another process timed out after 20 seconds. `withLock` now releases as soon as synchronous work finishes, and evidence reconciliation, `withTaskLockAsync` and the runner's `session-create` section run synchronously inside their locks. Evidence writes stay serialized and atomic.

- The desktop app no longer prints an unstyled "Reconnecting to pacer… Your workspace is kept here." line over the window controls while it reconnects. The app's and tray's own reconnecting notices already cover that state, and the older-service warning now uses the same notice bar, shown below the top bar in the main window.

- Reconnecting an agent without MCP now retires a stale MCP record instead of warning about it forever. When something else removed pacer's MCP registration from an agent config (`opencode.json`, `config.toml`, `mcp.json`), `pacer install opencode` re-edited the agent's other files but left the install record's entry for that config behind, so `pacer doctor` kept reporting "managed integration content changed", "planner reports missing or changed files" and "missing or changed", each recommending the same reinstall that could not clear it. A record entry whose only managed content was pacer's MCP registration is now dropped when an install or reconnect runs with an explicit `--no-mcp`: the registration, if still present, is removed exactly as uninstall would first. Without a flag, the entry is dropped only when the registration was already removed elsewhere; a registration still present — or a file pacer cannot parse — is a live integration, so the entry and the file are left untouched, matching how the automatic refresh treats a legacy record. Other MCP servers, providers and settings in those files are never touched, and installs with MCP on behave as before.

- Host check, cleanup and repo setup no longer fail with a "bridge unavailable" error when the Rust front door serves the request.

- Diagnostics no longer takes pacer down when it installs or restarts the service on macOS. The service ran `launchctl bootout` on its own job, which stopped it before it could load the new registration, so the app stayed on "Reconnecting" until the service was started by hand. The service now saves the registration, replies, and a detached helper reloads the job, restoring the previous registration if the new one does not stay running. `service.install` reports `restarting: true` in that case; Diagnostics and the setup check run that fix last and wait for the new service process before they recheck.

- Settings › Agents no longer shows an endpoint whose test task has not run as **Skipped**. Routing still sends it work, so it now shows a neutral **Not tested** status and Overview counts it among agents that can take work. **Skipped** stays for agents routing really passes over (unconfirmed availability, all parallel slots in use).

- Settings › Add executor no longer locks out an OpenCode provider whose account outlived its executor, or one already added with a broken model. Adding over a left-behind account takes it over; an added provider opens a **Save model** step that changes its executor's model and flags a model the provider no longer offers. The model list leaves out catalog models that `opencode models` does not serve, and a failing test task shows the agent's real error instead of a bare colour-reset code.
- The macOS desktop now delivers its notifications. It posted them through tauri-plugin-notification, which uses the deprecated `NSUserNotificationCenter`, and macOS recorded nothing even with notification permission allowed. The desktop now posts through `UNUserNotificationCenter`, the API it already uses to check permission, and logs delivery errors. Clicking a notification opens its screen, and its buttons run the service's actions. Notification and button ids include a per-launch value, so a button on a notification from an earlier launch can never run another notification's action.
- Notifications are no longer lost while the desktop is open but macOS has denied it notification permission. The desktop now registers and heartbeats with `notifier: false` after an explicit denial (rechecked every heartbeat), so the service falls back to its notifier plugin; `client.heartbeat` accepts an optional `notifier` flag that older services ignore.
- Running tasks no longer get stuck on **Lost contact** while their session keeps working. The supervision worker launched runners using its own `argv[1]`, which names the worker module, so every runner it started failed: in the compiled binary with "unknown command" (`/$bunfs/root/tasks/supervision-worker.js`), and from source as a process that never ran the task. A run that lost its owning plugin call was then never supervised again. The service now passes its own self command to the worker, and `selfCommand` (TypeScript) and `self_command` (Rust) also ignore embedded entrypoints.
- Long interactive runs no longer drop to **Lost contact** with "owning plugin call ended" on a busy machine. The runner watches an interactive run through a 60-second plugin call that it renews whenever the call times out. That call and its capability owner share one deadline. When the owner saw the deadline first, for example when the provider's next poll arrived before the late timer fired, the call ended as "owning plugin call ended" instead of a timeout, so the runner gave up the live run, and every reattached runner lost its call the same way. A plugin call that fails at or after its own deadline now always reports a timeout, so the renewal happens. A runner that reattaches to a run also clears the Lost contact mark, which nothing else rewrites for owned runs.
- Opening a task's workspace no longer shows "Session reservations changed during acquisition" while the service is busy. WAL checkpoints of the service's writes change `tasks.db`, so a session read could lose that race. Reads now retry a fresh, fully validated acquisition up to four times, and a read that failed because the database changed under it counts as the same race. A database replaced mid-read still never yields mixed results, and failures that are not races (for example an unreadable store) report "Session reservations could not be read" without retrying.
- Desktop tests no longer overwrite the real `~/.pacer/owner.json`. The Welcome/Consent setup recorded the owner in the environment's pacer home instead of the caller's, so running the desktop test suite left an owner record pointing at a deleted temporary app. The pacer home is now passed in.
- The Claude Code `SessionStart` hook (`pacer msg hook session`) finishes again. Since 0.13.0 it waited forever on its own CLI module, so sessions never got the budget context. With stdin at end of file, for example from a closed terminal, it also kept most of a CPU core busy until it was killed.
- Turn the native plugin host back off by default on `pacer serve` (reverts P4d-13). With it on, the TypeScript core refused to start any plugin child, and only the public `plugin.*` HTTP operations could start one through the native owner. Usage refresh, the doctor and setup-health integration and Usage checks, and the planners plugin all failed, and usage readings stopped updating. `PACER_NATIVE_PLUGIN_HOST=1` still opts in, with the same limitation.
- Cursor sessions no longer stop at Cursor Agent 2026.11's "Workspace Trust Required" prompt in new task worktrees. Every Cursor launch (headless, interactive, resume and planner) passes `--trust`. The launch arguments changed, so strict-enforcement certifications for Cursor are re-probed once.
- Watching a session no longer enlarges its terminal to fill a wide pane, which made a 120×40 session look zoomed in. The terminal now only shrinks to fit a small pane.
- Under the native process owner (`PACER_HOST_SOCKET` set), Core plugin calls go to the Rust `ProcessOwner` over `_host.plugin.call` instead of failing with `native process owner supervises plugin children`. Core seals the spawn spec, hello and call authority (including `$HOME`/`$PACER_HOME`/`$ACCOUNT_HOME` scope roots, and issued commands pinned to their resolved absolute executables); the owner starts, hellos and authorizes the child, so Core still never spawns a second owner. The call deadline covers the wait for the owner and the hello, a caller that hangs up cancels its call, plugin error codes and hints are kept, and an unreachable socket reports `plugin_unavailable` naming the socket. Calls to different plugins run in parallel, from Core, the front doors and host runners alike, and a reentrant plugin's calls share its child, each routed by its own capability token, as on the TypeScript host; a call refuses more than 16 outstanding capability requests. Codex live usage commands are sealed with the flag-off restrictions, Core answers usage state and Codex log reads for the call it sealed, and read-only planner calls (plan, preview, detect, check) are carried. Planner install and uninstall transactions, including the startup reconcile, also run over the bridge: Core keeps the transaction itself (consent, preview revision, journal, backups, file-capability checks and compensation), and the owner forwards the transaction's pinned commands, their output and the prior record back to Core, refusing to run any of them unless the child negotiated `plannerInstallTransactions` from its hello; a grant revocation or a planner configuration change cancels an in-flight transaction the same way it does flag-off, and the cancellation surfaces as `plugin_unavailable: owning plugin call ended` exactly as flag-off reports it. `pacer doctor`'s usage, integration freshness and planner checks run flag-on. Known limits on this path: credential bindings other than an endpoint launch's empty list (a credential reference's secret would have to cross the socket), progress or stream owners, host-runner issuers and hosts resources are refused; a crash of an owner-supervised child is reported only to the Core of the front door that owns it, so an attached stdio connection's `plugin.doctor` can show fewer restarts than the service's; and a planner install or uninstall result over 768 KiB is served over the bridge by forwarding its `$/resultChunk` pieces to Core with the same size bounds and ordering as flag-off: a chunk is staged only when the call sealed `$/resultChunk` and the child negotiated `chunkedResults`, so read-only planner and diagnostic results stay within flag-off's plain single-frame limit.
- Expired Cursor (and other reactive) rate-limit marks no longer keep an executor **Skipped** forever. Execution `limit` cooldown facts that have passed their cooldown end are dropped on the next status or usage refresh, and eligibility only treats still-current evidence as conflicting — so a normal refresh is enough; no manual evidence cleanup. Active cooldowns still bind past the short-window freshness cap. See [Execution eligibility and evidence](docs/executors.md#execution-eligibility-and-evidence).
- Stop the desktop app from stealing focus and restarting in a loop when its executable is run as the `pacer` command. A bare command now forwards to the bundle's CLI or fails with guidance, instead of starting another GUI. CLI discovery skips desktop executables on PATH. The automatic relaunch after the app bundle is replaced stays in the background. The desktop README names `Contents/Resources/pacer` as the CLI. [ADR 0021](docs/decisions/0021-single-installation-owner.md) records the ownership model.
- Offer **Review service replacement** on the desktop's **Kept your current service** page, so a service replacement that was rolled back can be reviewed and tried again without hiding the offer. The service changes only after you confirm the offer.
- Preserve unrelated notification settings containing malformed UTF-8 in native reads and writes, and match TypeScript number formatting in saved strategy YAML.
- Keep task-history backfills and retention off the service request thread, retry temporary backfill writer contention, and avoid unnecessary SQLite writer locks when opening or scanning existing task stores. Desktop sign-in no longer waits for historical maintenance.

- Preserve shared legacy task imports, older SQLite migrations, malformed run errors and UTF-8 decoding in native task-log follow streams through the TypeScript compatibility fallback.
- Reset native task-log stderr offsets when a running task loses its run record, so output from a restored run is delivered from the start.
- Parse decimal and exponent task-import numbers with correctly rounded doubles, preserving TypeScript safe-integer boundary behavior.

- Recover Codex eligibility through fresh quota polling without dispatching a task: ignore nonpositive window durations, read secondary-only limits, and safely retire historical `0h` artifacts while preserving real quota constraints and manual limits.
- Reject invalid publication snapshot sequences consistently in TypeScript and Rust, and keep activity rotation working when a stale temporary file exists.

- Secure publication directories and files to 0700 and 0600, including existing permissive state on the next write.

- Truncate published task, alert, strategy and activity text at Unicode character boundaries so stored JSON never contains a lone surrogate.

- Have the Rust strategy writer replace existing state atomically with restrictive file and directory permissions.

- Write Rust JSON state atomically with private files (0600) and directories (0700), including when replacing permissive state.

- Preserve TypeScript session recording and version parsing semantics in the Rust library, including integral decimal JSON numbers and numeric prereleases. Write session artifacts atomically with owner-only modes.

- Add a Rust SQLite task store and retention adapter with cross-runtime parity tests; the TypeScript runtime remains unchanged.

- Route selection no longer fails with "Task changed during route selection" when its own bookkeeping write changes nothing and so keeps the task's revision, which could leave a dispatched reservation waiting.

- Usage staging folders (`.pacer-usage-state-*`) left in `PACER_HOME/cache` and `PACER_HOME/state`, and atomic-write temp files (`*.json.<pid>.<id>.tmp`) left in `PACER_HOME/cache`, by killed pacer processes are removed once they are an hour old. The service sweeps them when it starts, and writable usage reads sweep at most every 10 minutes in the background; symlinks are never followed and read-only reads never sweep.

## [0.14.0] - 2026-11-01

### Added

- Native operation routing in the Rust front door for authenticated v3 HTTP and accepted protocol 3 stdio sessions. The production registry starts empty; `PACER_FORWARD_OPS` can force registered operations through the TypeScript core.

## [0.13.0] - 2026-10-31

### Fixed

- Keep phone Workspace task tabs above bottom navigation and Ask pacer on entry, accounting for the wrapped header when sizing the task list and session.

- Keep Workspace Overview, Changes and Notes tabs visible while reading long task details, including below the wrapping phone header.

- Stop repeatedly probing naturally exited added-agent history on warm task reads, slot checks, workspace admission and lifecycle pumps, while preserving ambiguous starts and retry invalidation.

- Fail closed when the session database is replaced during reservation acquisition, instead of caching old sessions under a replacement database's identity.

- Make Stop all cancel pending task-agent checks before claim or acceptance launch, stop running checker children, retain checkout ownership through diff capture, and report cancelled checks even before a child starts.

- Retain overlapping checkout ownership through task-agent final acceptance and diff capture. Apply delegation and route plugin policy to added-session create, retry and resume before invalidating prior results or spawning an agent; reject amendments that cannot preserve the parent task and checkout.

- Keep the Accounts status pill stale when a retained pacing verdict belongs to expired or old usage.

- Attribute Orca task diffs to the recorded task base or current-checkout start commit, including committed work without a direct session record. Give the live UI sample its own Git repository so repository discovery cannot escape into the source checkout.

- Fit live workspace sessions to the visible pane and keep workspace entry read-only until explicit Take control. Occupied sessions keep their controller until confirmed takeover; followers scroll at normal font size. Handback preserves the terminal, hidden tabs never resize it, and available sessions reconnect with control. Terminal colors use a coherent dark palette in both app themes, and workspace toolbar controls share quiet compact styling with danger reserved for ending a session.

### Added

- Plugin protocol 1.10.0 (additive): the `executor` point accepts `backends: ["orca"]`; `executor.run` adds an `orca` variant (host-selected task revision, attempt, runner, model and timeout only) that may return `{ orca: { fallback } }` or `{ orca: { refused } }` before any worker can exist; `executor.sessionState` may report `host: "orca"` with the live worker's terminal handle (staged: no host feature calls it for Orca yet); and the consented `orca` capability adds task-owned `capability.orca.*` effects (`status`, `liveAnswer`, `prepare`, `place`, `terminal`, `abandon`, `start`, `lookup`, `adopt`, `unstarted`, `wait`, `settle`, `finish`, `stop`, `sessionState`), each bound to the host-issued attempt or live worker of the owning call. A manifest that declares `orca` or contributes an `orca` backend sets `host` to `>=1.10.0`. The generated Rust types are in the `pacer-plugin-exec-protocol` area.

- Orca execution now runs through the bundled `pacer-exec-orca` provider (M0 SP10). The provider sequences the #461 terminal-worker attempt: live-answer reattachment, placement, the agent terminal, a terminal-bound `worker-start`, supervision, release or stop and cleanup. The host still builds every Orca argv and the shell-quoted `exec env ...agent` command passed to `orca terminal create --command`, keeps the brief in `--spec`, checks worktree, terminal and worker identity, holds the work lease until closure proof, and settles its own effects if the provider fails. The host records one start intent before `worker-start`; a start it cannot confirm is reconciled from the run's worker listing and is never replayed or replaced by a direct attempt. Headless launches, strict managed work, connection accounts, unsupported agents, work grants and an unavailable Orca (including a disabled provider) keep the direct route, and the attempt log names the reason. Releasing a kept-alive lane goes through the provider's `executor.stop`; when the provider is disabled, fails or returns an invalid result, the host stops the exact recorded worker and closes its terminal itself. There is no built-in Orca executor. Known limitations: the host still makes every Orca CLI call and runs supervision (`capability.orca.wait`), outcome mapping, recovery and cleanup, so the provider only sequences host effects; and `pacer send` into a live Orca lane is a host-guarded effect that does not go through the provider (ADR 0018).

- Plugin protocol 1.9.0 (additive): the `executor` point adds `executor.run`, `executor.stop` and `executor.sessionState`; the consented `worktree` capability adds `capability.worktree.inspect`, `resolveBase` and `createOrReuse`; `capability.process` adds `claimRun`, `startRun`, `pollRun`, `readRunOutput`, `completeReportedRun`, `stopRun`, `inspectRun` and `outputChunk`; and `capability.hosts` adds `prepareOwned`, `claimOwned`, `startOwned`, `pollOwned`, `readOwnedOutput`, `stopOwned` and `transferOwned` for the bundled direct executor only. Every effect is a one-use host-issued grant bound to the task and attempt. A manifest that declares `worktree` sets `host` to `>=1.9.0`; the bundled `pacer-exec-direct` manifest requires `>=1.9.0`.
- Direct execution now runs through the bundled `pacer-exec-direct` provider for local pipe and interactive attempts (in place or in a task worktree), message turns, strict managed work, same-task retries, restart reattachment and configured remote pipe attempts. The host still resolves the launch mode, terminal environment, native session, strict `Agent|Task` guard and interactive settings, and writes the run's launch files only after the empty run-directory claim. When the provider owns a route, its refusal leaves the task unavailable or pending rather than falling back. Not yet extracted, and still run by the built-in direct owner: conversations (`session.create`), remote full/PTY and interactive sessions, remote managed work, a new placement outside a Git repository (which runs in place), and further attempts of a task whose earlier attempt ran on the built-in owner. Take over is not yet extracted either: a provider-owned run reports it unavailable and keeps running, while runs on the built-in owner keep take over.
- Plugin protocol 1.8.0 (additive): the `policyRedactionMetadata` hello feature, negotiated by host and TypeScript SDK at protocol >=1.8.0, adds `goalLength`/`goalHash`/`repoKey` to delegate and `noteLength`/`noteHash` to review `policy.before` input; older peers receive the legacy shape with those fields omitted. `capability.secrets.resolve` accepts `kind:name` references; legacy `endpoint/name` remains accepted.
- Plugin protocol 1.7.0 (additive): the `hostRunner` (`hostRunner.check`, `open`, `run`, `upload`, `stream`, `fetch`, `close`), `remoteCaller` (`remoteCaller.reachability`, `fetch`, `identity`, `questionRead`) and staged `executor` (`executor.available`) extension points; the `hosts` capability (`capability.hosts.open`, `run`, `fetch`, `close`) with host-owned broker sessions on configured SSH aliases; bounded `capability.process.duplex.*` and `capability.process.stageBundle`; and the private `$/streamAck` and `$/streamInputAck` stream transport for an owner-bound `hostRunner.stream`. A manifest that uses any of these sets `host` to `>=1.7.0`. Only the bundled `pacer-ssh` and `pacer-remote-caller` plugins may contribute `hostRunner` or `remoteCaller`; installed plugins that do are refused. Their Rust types are generated into the new `pacer-plugin-hosts-protocol` and `pacer-plugin-exec-protocol` crates; `pacer_plugin::types` keeps their names.
- SSH host runners now run through the bundled `pacer-ssh` host-runner plugin and the `pacer-remote-caller` plugin: reachability, host checks and setup, clone and cleanup, prepare, start, stop, reports, output and question reads, Codex usage, binary checks and uploads, runtime probes, session discovery, full-session paging, interactive full-session viewers and result-bundle transfer. Every fixed-script SSH operation uses a one-use host-issued grant for a configured alias and has no direct-SSH fallback; disabling either plugin reports the plugin as unavailable.
- Make task workspaces the primary destination from Dispatch, Tasks and successful task creation. Simplify the composer with advanced controls and routing details, explain configured checks, show queued/result/question states, make watching and explicit control clear, and preserve unknown metrics. Task history remains available. Workspace agent questions use the shared message answer composer, with explicit answer focus and unread questions preserved when delivery is held.
- Check usage directly from Agents › Accounts for planner and executor accounts, including accounts without an executor. Claude asks consent for a small quota-consuming telemetry task; other providers report fresh, unchanged or failed reads honestly, with reactive and unmetered limitations. Account rows keep progress and failures compact, with provider guidance and technical errors in one expandable Usage check details disclosure and no duplicate job toasts. The planner card links to account usage controls. New v3 operation: `account.usage.check`.

- Upgrading the service no longer interrupts running agents or terminal commands. `pacer update`, **Settings → Updates** and `pacer service install|restart` restart the service onto the new version. Each task's runner then hands its live attempt to a new-version runner that reattaches to the same agent, without re-certifying, requeueing or new grants, and session hosts keep running. Waiting interactive lanes with live workers count as running work; they stay on the previous runner until answered, and a failed worker release is reported as not stopped. Every path reports "Updated to v<version>. N tasks and M sessions kept running; K stayed on the previous runner." `pacer status` and **Settings → Updates** list work still on an older runner or host. Sessions outside the three-minor support window show **Reopen to update**. New operations `service.handover` and `service.work`. This starts with the first upgrade *from* this version: upgrading *into* it uses the old code, and on Linux that first upgrade still stops running work.
- Save app density on this device, filter SSH alias rows with their hostnames, show detected session terminals and machine platform details, restore the worktree row, and include elapsed time and a copy action in Diagnostics. App updates link to release notes and show the last check time.
- Describe trace token usage by executor work and distinguish routing-only candidate records from stored dispatch decisions.
- Add a root task Dispatch trace page with recorded decisions, subtasks, token accounting, candidates and acceptance evidence. Open it from Tasks or the session header.
- Rebuild Needs you as a tabbed waiting list and add a keyboard-accessible Answer side panel. Answer links from Dispatch and the tray open the question directly; review, failure and trace links target their task pages.
- Keep the assistant reachable before setup and while capacity is unavailable. Choose an endpoint explicitly in the setup sheet; App preferences can hide the floating button or keep the aurora still while the keyboard shortcut remains available. The button follows the open terminal dock.
- LAN discovery: pacer machines on the same local network notice each other and offer to pair. The `pacer` front door advertises and browses `_pacer._udp.local` with a record holding only a per-network discovery id, the machine name, the pacer version and optional pairing-plugin hints, never the machine id or the OS user name. pacer asks once per network before advertising there (**Allow** or **Not on this network**) and keeps listening so it can show found machines. A found machine is offered once with **Pair**, **Later** (7 days), **Not mine** and **Stop on this network**, at most 3 prompts per hour; names are shown as unverified and Pair only starts pairing through a plugin, and a hand-over closes the prompt. Discovery runs on pacer's own small mDNS responder (`pacer-mdns`), over IPv4 only, on the default route's interface, and drops packets from outside that link; on macOS and Linux it receives only mDNS group traffic, leaving unicast mDNS to the system responder. pacer keeps about 256 found machines, plus those with an open prompt or a silence, and forgets those not seen for 30 days. `pacer discovery off` (or the switch in Settings › Machines) stops listening and advertising; the switch is machine-local state, so it works before `pacer setup`, and an unreadable state file leaves discovery off. Discovery is unavailable without the front door (the development `bun src/cli.ts serve`). See [LAN discovery](docs/discovery.md).
- New: `pacer discovery ls|on|off|pair|later|ignore|mute-network|network`, the `discovery.list`, `discovery.set`, `discovery.respond`, `discovery.network.get` and `discovery.network.set` operations and the `discovery.found` event. All of discovery is v3 only: v2 clients get none of its operations, events, attention items or notifications. Executor sessions may read discovery but not turn it on or off, answer prompts or change network answers, through the API or the CLI.
- The app shows the network question and found machines as a notice and in Needs you, adds a Discovery section to Settings › Machines (on/off, machine name, current network state, per-network Allow or Stop and Reset id) and a neutral Pair machines page when no pairing plugin is installed.
- Plugin protocol 1.5.0: the `pairing` extension point (`pairing.start`) and the declarative `net.p2p` capability. When the user chooses Pair for a machine found on the LAN, the host calls `pairing.start { discoveryId, name, hints }` on an enabled plugin contributing `pairing` and validates its `{ accepted }` result; an invalid result or an error counts as not handed over. A manifest with `contributes.pairing` declares `net.p2p` and sets `host` to `>=1.5.0`. `net.p2p` has no host methods yet. The TypeScript plugin SDK adds the typed `pairingStart(handler)`.
- Plugin protocol 1.4.0: the `identity.sign` capability signs a payload with the machine key under the domain-separated format `"pacer-machine-sig/v1" 0x00 plugin_id 0x00 purpose 0x00 payload`. A plugin may sign only the purposes it declares in the capability's manifest `scopes`, its manifest sets `host` to `>=1.4.0`, and each signature is recorded in the plugin's log by purpose and payload hash. The plugin id `pacer` is reserved for the host's own signatures. The TypeScript plugin SDK adds `host.identitySign(purpose, payload)`.
- New: `pacer machine show|rename|rotate` and the `machine.get`, `machine.set` and `machine.rotate` operations. Each pacer home has a machine identity with a display name; executor sessions can read it but cannot rename or rotate it, and `pacer machine rename|rotate` refuse them too. Activity entries and task records carry the `machineId`; see [Machine identity](docs/machine-identity.md) for key storage, copied-home detection and redaction.
- Plugin protocol 1.6.0 (additive): the `usage`, `classifier`, `notifier`, `endpoint`, `planner` and `policy` extension points; the `fs.write` and `usage.state` capabilities; scoped `capability.fs.*`, `capability.process.*`, `capability.net.http*`, `capability.usage.state.*`, `capability.planner.*`, `capability.tasks.*` and `capability.events.subscribe` methods; chunked results (`$/resultChunk`); and `capability.secrets.check`, which reports only whether a secret reference resolves. `capability.secrets.resolve` keeps its 1.3.0 contract. A manifest that uses any of these sets `host` to `>=1.6.0`. Policy types are generated into the new `pacer-plugin-policy-protocol` crate.
- Add plugin policy checks for delegation, executor routing and task review, with bounded task observations, event subscriptions, failure modes and policy status across API, CLI, TUI and app surfaces.
- Expose pure planner integration editing and undo helpers through `@pacer/plugin/install`, including JSONC-preserving edits, managed blocks and hook records.

- Resolve interactive agent reports from the authenticated launch run directory, so an overridden `PACER_HOME` no longer prevents completion. Report invalid launch paths, task states, attempts and tokens with actionable errors.

- Allow acceptance deadlines of 1–120 minutes via `acceptance_timeout_min` / `--acceptance-timeout-min` (default 10), preserve them on retry, and report acceptance timeouts explicitly with a hint to raise the deadline.

- Keep task-page titles complete, expose Open workspace in every state, move copy-ID into the breadcrumb, and show a concise running summary without echoed executor instructions or machine paths.

- Match Workspace task heads and nested sessions to board 26, restore active-panel controls beside search, and prefer live child sessions on opening a task.

- Restore the Tasks board layout and selected-task card, preserve tablet titles, and keep search icons clear of their text. Show repository and branch identity in New task, enforce its 10 MB attachment limit, and align its split-work summary with submitted policy.

- Match Dispatch, Needs you and Insights board spacing, typography, chart colours and mobile containment; retain complete path-safe task titles and readable budget status.

- Align Settings board controls, agent details, account marks, dispatcher setup and plugin actions; distinguish stale and missing budget readings.

- Give a managed service adopted from a legacy macOS Background registration Standard launch priority, while retaining the original registration exactly for rollback.
- Consolidate task destinations into the task page and add Workspace for sessions, shells, files and diffs.

### Changed

- Make the app behave like a desktop app instead of a web page: interface chrome is no longer selectable and uses the arrow cursor, the window no longer rubber-bands, navigation links no longer drag, and the webview's own right-click menu appears only in text fields, code, the terminal and selected content. Settings moves from `,` to ⌘, (Ctrl+, elsewhere); ⌘[ and ⌘] go back and forward; in the desktop app ⌘1–4 open the main sections and ⌘F opens find in the visible terminal.

- Policy plugins without a declared and granted `tasks.read` receive an empty delegate `goal` and an opaque `repo`; review notes are omitted. The goal, repository and note hashes are keyed per plugin, changing the meaning of those fields for existing policy plugins. Plugin protocol 1.8.0 adds the negotiated `policyRedactionMetadata` feature for redacted-field lengths and keyed hashes.
- Stream an attached remote PTY viewer through bounded, one-use SSH plugin reads. Detach cancels the pending read, reconnect resumes from the committed cursor, and a refused read never falls back to direct SSH. Consecutive empty polls back off from 200 ms to 2 s plus SSH round-trip latency.
- Start persisted remote runs through a one-use bundled SSH plugin grant with private stdin and a completion receipt. Launch input over 50 MiB is refused; uncertain starts do not retry through direct SSH.
- Mirror full-session remote recordings through bounded, one-use SSH plugin reads. A changed or incomplete recording snapshot pauses that poll, and publication failures restore the prior local files without retrying direct SSH.
- Check a remote attempt's committed work after a failed executor exit through the bundled SSH host runner. A disabled or uncertain provider stops that transfer decision without a direct SSH retry.
- Probe the remote platform for full-session binary setup through the bundled SSH host runner with a one-use persisted-run grant. A disabled or failing provider stops startup without a direct SSH retry.
- Install remote agent binaries through the bundled SSH host runner using a one-use, hash-bound upload. Uploads over 128 MiB are refused; a missing completion receipt stops the attempt without a direct SSH retry.
- Stop persisted remote task runs through the bundled SSH host runner's fixed STOP script with a one-use grant. A missing completion receipt leaves that stop operation unsettled even if a later stop succeeds; there is no direct SSH fallback.
- Clean eligible remote task worktrees through the bundled SSH host runner with a one-use task grant and completion receipt. Disabled providers and ambiguous completion do not trigger a direct SSH retry.
- Run consented remote checkout clones through the bundled SSH host runner with a one-use configured grant and completion receipt. Missing receipts leave the operation unsettled and never trigger a direct SSH retry.
- Check remote checkout existence for setup and clone consent through the bundled SSH host runner's fixed read-only script. Plugin refusal stops setup without a direct SSH retry.
- Check configured remote account folders, checkouts and repository identity through the bundled SSH host runner's fixed read-only script. Plugin refusal does not retry these checks through direct SSH.
- Run the initial `pacer host check` SSH and tool diagnostic through the bundled SSH host runner. Disabled or failing plugins report the specific plugin as unavailable; paused hosts remain diagnosable.
- Check remote runner reachability through the bundled remote caller and fixed SSH provider. A disabled or failing plugin reports the specific plugin as unavailable without trying direct SSH.
- Read configured remote Codex usage through the bundled remote caller and fixed SSH provider with a one-use account/host grant. Plugin refusal produces no direct SSH retry; previously cached readings remain available.
- Receive remote task questions through one-use host-issued `remoteCaller` reads; keep the accepted text durable and ignore the remote question file at preflight only while its exact content matches.
- Receive committed SSH task results through the bundled remote caller and host-issued, verified bundle; import its immutable bytes and compare-and-swap the local branch without a direct host fetch fallback.
- Route `pacer host setup` repository identity updates through the bundled remote caller and SSH provider with a one-use host-issued grant. Setup reports a plugin error if either required plugin is disabled.
- A remote full-session run accepts at most two attached viewers, and at most four viewers stream at once across all runs; extra viewers receive a visible refusal before web upgrade or in CLI attach. Viewer streams never take the plugin call slots that reachability, usage and run polling use.
- Replace loading indicators with delayed, accessible page skeletons for tasks, lists, settings and Dispatch; keep loaded content visible during refresh.

- Run planner integration install, uninstall, consent preview, detection and checks through `pacer-planners`. The host retains exact file/process admission, manifest v1, schema1 file recovery and lock/journal settlement; disabled plugins have no installer fallback. Negotiated planner transactions prepare data without claiming a durable child commit.
- Run OpenAI-compatible model discovery, managed OpenCode configuration and fixed endpoint tests through the bundled `pacer-endpoints` plugin. Keys remain host-owned; protocol 1.6.0 adds bounded file writes and exact process contexts with bound credential references. Account edits await configuration rendering, and disabled endpoint plugins have no built-in fallback.
- OS notification delivery moves to the bundled `pacer-notify` plugin behind exact per-message spawn authority; the host retains levels, client preference and delivery ledger. Plugin protocol 1.6.0 adds `notifier.deliver`.
- Run rules, Ollama and Jev classifiers through the bundled `pacer-classify` plugin. The host retains decision policy and resolves HTTP authorization by reference; disabled classifiers have no built-in implementation fallback.
- Run Claude Code, Codex, Ark Coding Plan and metered OpenCode usage readers in the bundled `pacer-usage` plugin, preserving rich readings and host pacing policy. Disabled or failing readers report unavailable usage without a built-in fallback; inspect them with `pacer plugin list` and `pacer plugin doctor`.
- The Linux user unit sets `KillMode=process`, and upgrades rewrite and reload an older unit. `systemctl --user stop` therefore no longer stops running work. `pacer service uninstall` lists running work and asks first; `--stop-work` stops only processes whose identity still matches, and `--yes` skips the question. Delegated tasks can no longer run `pacer update`, `pacer service install|restart|uninstall`, `update.apply`, `service.install` or `desktop.update.*` changes ("upgrades are not allowed from a delegated task").
- Live-validation desktop fixtures use their own bundle identifier, `dev.pacer.desktop.fixture`, so native validation runs while the installed pacer app stays open and never touches its settings. Release builds refuse fixture identifiers.
- Unify routed pages around uncapped desktop gutters and a 36px title bar with consistent layout controls and New task navigation. Rebuild the workspace terminal as a resizable, persistent panel with inline tab rename, floating Find and side-by-side splits.
- Added task failure inspection and result review routes with retry feedback, changed-file diffs, and recorded verdicts.

### Fixed
- Collapsing a terminal split restores focus to the retained tab without closing either shell. Unavailable session Changes keep their friendly error and no longer show a successful empty count.

- Close an SSH session viewer when an owned duplex broker reply is lost, using a finite per-call deadline while leaving the remote task running.
- Wake event subscribers promptly after same-process persisted writes while retaining polling for other writers, batch task-list enrichment, and include untracked files in task-detail change counts.
- Keep unavailable task file changes distinct from measured zero counts in Overview and the Now card.
- Keep Workspace panel menus reachable after resizing, fit the workspace canvas to its frame, and keep narrow header controls visible. Long panel identities ellipsize inside the header while status pills retain theme contrast. Ended sessions show read-only metadata, failed session loads offer Retry, and the new-agent flow is accurately labelled as a new task in the selected worktree.
- Keep the tray planner header contained at narrow widths by truncating the pace label before the planner name, and place footer actions in two rows below 340px so every control remains visible; constrain expanded More menus to the space above the taller footer in short windows, and keep all four count captions fully legible at 260px. Large counts ellipsize with exact values in their accessible names and tooltips; short-window menus retain their top border.
- Reuse recent screen reads and coalesce identical requests within each app connection; refresh on events, errors and reconnects. Briefly cache repository branch choices to avoid rescanning every registered repository on rapid navigation.

- Let keyboard users scroll long setup connection previews horizontally with the Left and Right Arrow keys after Tab focus, keeping complete paths and undo text visible.
- Keep bundled plugin children on the current source core behind the development Rust front door, preserving configured wrapper routing without forwarding ambient selectors to installed plugins.
- Resolve interactive agent reports from the authenticated launch run directory, so an overridden `PACER_HOME` no longer prevents completion. Report invalid launch paths, task states, attempts and tokens with actionable errors.
- Strip inherited Orca terminal and session caller attestation from read-only terminal and worktree discovery commands.
- Keep the Reopen to update notice compact in narrow sessions and make its new-task or new-terminal action reachable by keyboard before the terminal input.
- Retry the paired core's startup handshake during desktop service takeover; a transient refusal could cause a real 0.12.0 takeover to roll back.
- Restore takeover live validation after the fixture and takeover changes merged; the five takeover scenarios had not worked together on main.
- Give a managed service adopted from a legacy macOS Background registration Standard launch priority, while retaining the original registration exactly for rollback.
- Bind live accessibility inspection to an owned AX window, stop cyclic observations, and report uncertain native action effects honestly.
- Render interactive task overview output as a bounded, read-only terminal from the raw PTY session instead of flattening terminal redraws into log lines; keep full-size text in a keyboard-scrollable viewport.

- Preserve complete API task titles even when they match the goal, while legacy briefs still produce clean compact labels.

- Load workspace task details only for the selected task, coalesce duplicate reads and event bursts, and stop polling the task page.

- Preserve board-sized segmented items and subtask chips across device densities, restore usage-popover button padding, and align repository chips and current-task row styling.

- Give immediate Settings changes inline saving, success and rollback feedback; keep Agents tab headers stable and remove the duplicate Dispatcher setup summary.

- Derive readable task labels from Markdown briefs, preserving explicit titles and complete bracket groups; keep the Sessions navigator mounted with its scroll and data when selecting another task.

- Start Dispatch with Scope and Inspector closed, remember their toggles per window, offer the latest running task from an empty inspector, and preserve the ledger’s 9px by 20px row padding in both densities.

- Apply the saved device density across shared controls: Comfortable defaults to 32px and Compact uses 28px, immediately and after reload, without a service configuration write.

- Budget & pacing mode choices update immediately, release holds on Automatic, and restore the previous choice with an inline error when a write fails. Held state no longer inherits the routing-status cache lifetime.
- Idle settings queries ignore unrelated configuration events; stale snapshots retry with backoff instead of replaying invalidations. Client control and setup polling use bounded intervals without overlapping requests.
- Terminal scrollbar and truecolor cell styling comply with the existing strict CSP.
- Align Tasks with its board: short task titles and accessible names with full-text tooltips, a sticky selected-task summary with duration, planner-attributed linked work, notes and a dispatch trace link, measured token totals, and the board’s row geometry and selection colours.
- Match the 340px tray board: preserve eligible executor usage, omit the planner from a single-line executor strip, group off executors and link overflow, restore attention glyphs, board typography and the planner caption, soften shortcut chips, format upcoming resets by weekday, and wire the desktop Open at login switch to native login items. Review rows use the blue review dot, unmetered executors show a muted dash, off tooltips name the actual state, and tray actions retain 32px targets.
- Keep command-menu scope tabs visible in recent and command views, match board row styling, prefill an empty New task draft from an unmatched query without reloading or replacing existing work, preserve matches across empty scopes, and show only available keyboard actions. Keep selected subtitles and scope counts readable and use the dark backdrop and shadow tokens.
- Match Dispatch to its design board: sentence-case section headings, four KPI tiles with explicit unmeasured states, planner advice and a single usage caption, Ready routing preview, three attention cards, and a recent dispatch ledger with one row per root, subtask token totals, and compact unknown-token states. Remove the redundant Start work composer and link cards to their task actions.
- Align the live session with the Session and ViewerDesktop boards: a separate session header, compact Sessions tree with dispatch parent links and a centered status pill, workspace and live usage details, acceptance checks, diff links and file preview tabs.
- Show rounded percentages, friendly agent and account names, clear readiness reasons and weekly usage in Settings and Work. Show bundled plugin names, versions and descriptions. Keep technical eligibility details in tooltips and hide the unimplemented command-menu open-beside shortcut.
- Keep resolved failed tasks retryable, retain brief editing when retry is unavailable, show remaining attention after acceptance, and offer result file preview only for a current local direct run.
- `pacer clean` no longer stops at a settled task whose source repository was deleted. That task is kept with "source repository is missing; use --force to delete the worktree". With `--force`, clean deletes only that task's own worktree directory (`<worktrees>/<repo-tag>/<task-id>`, with no symlinked or out-of-place path components). A saved worktree path that fails this check is kept as "worktree path is not this task's worktree; not deleted". This forced delete refuses a worktrees folder that is itself a symlink ("worktrees folder is a symlink; not deleted"); folders above it may be symlinks, such as macOS `/var` → `/private/var`, and are resolved. A normal clean, with the repository present, still removes worktrees through git when the worktrees folder is a symlink, such as one moved to another disk. Just before the forced delete, clean checks that the worktrees, repo-tag and task folders are still the same real directories it verified; if any changed, the task is kept as "worktree changed during cleanup; not deleted" and nothing is deleted. It then renames the task folder to a fresh `.pacer-delete-<task-id>-<random>` name directly inside the worktrees folder and checks that the renamed folder is still the one it verified and that the worktrees folder is unchanged; only then does it delete the renamed folder. If the rename fails or a check fails, the folder is moved back when its original place is still free, the task is kept with the same reason and nothing is deleted. This is not atomic: a process running as the same user that changes the worktrees folder between the last check and the delete, by replacing the folder itself or renaming another directory into the `.pacer-delete-*` name, can still get that directory deleted. A `.pacer-delete-*` folder left by an interrupted forced clean is reported as kept ("unfinished forced cleanup; not deleted, remove … by hand") and is never deleted automatically. `--dry-run` reports the same decisions and renames nothing. Remote tasks are kept because remote cleanup needs the local repository. Other per-task errors are reported as kept and the remaining tasks are still cleaned. When a worktree is removed, including through an execution host such as Orca, but its run files cannot be pruned, the task is kept as "worktree deleted; run files could not be pruned: …", and the next clean retries the pruning.
- Desktop keeps its service session through a single slow `/health` reply. It ends the session only after 3 consecutive failed probes, and never while a desktop update or service adoption is waiting, reserved or installing. Before this change, one stalled reply could replace the session in the middle of an adoption and cancel it.
- A desktop update helper that refuses a command before its hello is reported as "could not complete the operation" instead of "protocol was rejected". Genuine protocol rejections now write the failing check, frame kind, sequence, expected sequence and phase to the service log.
- Automatically clean settled task worktrees after review (accept or reject), dismissal and resolution, plus at service startup and hourly. Preserve dirty/shared worktrees, unanswered tasks and local branches; record lifecycle cleanup failures without failing task actions and retry quietly during sweeps. A retry that reuses an ancestor’s checkout releases it when the entire retry chain is settled and reviewed, dismissed or resolved; the ancestor retains ownership and its local branch stays. Disable automatic cleanup with `execution.auto_clean: false`.
- Reclaim stale test temp roots using process ownership markers, preserve live runs, and clean on SIGINT/SIGTERM. Keep shell test temporaries under the run root and handle termination in Linux bundle scripts; `PACER_KEEP_TEST_TMP` preserves debugging roots.
- Show the placement override reason in text `pacer delegate` output when a requested current checkout becomes a new worktree.

## [0.12.0] - 2026-10-29

### Fixed

- On the Orca backend, a runner with an account (`claude-code#work`) runs its task in the Orca worktree pacer created for it. Orca stores a worktree name with `#` and `@` replaced by `-`, pacer rejected the renamed worktree, and the task fell back to the direct backend.

- Keep every Accounts column visible in narrow Settings containers with labelled cards, align its desktop columns with the board, and show More actions only for existing sign-in or refresh help. Give Agents and Accounts continuous table header bands and Add agent navigation links full touch targets.

- Keep Add agent steps and forms contained at tablet and phone settings widths. Agents uses five columns with visible More actions controls, moves priority editing into details, and shows labelled cards in narrow containers. Restore Machines board rows and responsive cards, enlarge touch targets, and frame unknown-host errors with a link back to Machines.

- Settings pages expose one page heading. Agent details use a section heading, preserve task-limit edits on Escape, restore focus when closed, and report Takes work failures above the table even after closing details. Add agent focuses and announces newly detected agents after Check again.

### Added

- Add interactive long-lived delegated lanes: `pacer delegate --interactive` runs a routed, budgeted, reviewable task with a live terminal (an Orca worktree and terminal on the Orca backend), and `--group NAME` nests every lane sharing that name under one Orca parent worktree. `pacer send TASK_ID "<message>"` (op `task.send`, MCP `task_send`) delivers a message into the running lane's agent without starting a new attempt (a lane waiting on its question is answered instead). The agent replaces its terminal's shell, so the terminal ends when the agent exits. A message is refused as `unavailable` unless the lane's terminal still reports the lane's agent, and as `conflict` when another client (another app window, MCP planner or terminal) sent in the last 60 seconds, unless `--force`. When an interactive lane's executor runs `pacer ask`, its worker stays running and keeps its executor slot, so each answer is delivered live to the same process, round after round. `pacer stop`, review, a retry on another executor or four idle hours stop it. A stopped or settled lane's Orca worktree is removed when it holds no work; a lane waiting for an answer keeps it. A group's parent worktree is removed once no lane is left under it. See [Interactive lanes](docs/dispatch.md#interactive-lanes) and [ADR 0014](docs/decisions/0014-interactive-lanes.md).
- Add a New task composer at `#/tasks/new`, opened with ⌘N (Ctrl+N elsewhere). Write the request, attach files or mention paths, pick the repository, where it runs, the kind and acceptance checks, optionally send it to a specific agent, and delegate with ⌘↵. A "Will go to" card previews the route with the read-only `dispatch.explain` op and says so when the connected service doesn't offer it yet. When supported by the connected service, From an issue searches and imports issues as plain text with a visible source note. The routing preview distinguishes queued work from a task with no eligible agent. Below 560px the composer is a full-screen sheet whose rows open their own choice sheets. The draft is kept until the task starts.
- Extend Claude Code's planner delegation guard from the Agent/Task subagent hook to the Bash tool: it now also blocks a shell command that starts a known executor CLI (`claude`, `codex`, `pi`, `opencode`) with `PACER_ROLE=executor` or a pacer-managed `CLAUDE_CONFIG_DIR`/`CODEX_HOME`, pointing to `pacer delegate` instead — recognized through `env`/`exec`, an `export` earlier in the same command, and `bash -c`/`sh -c`, not just the bare inline form. Same exemptions as the subagent guard (`PACER=off`, relaxed mode, executor sessions, no eligible alternative executor); a strict-managed executor's own Bash use stays unaffected. This is a best-effort pattern match on the command text, not a shell-level security boundary, and it now runs `pacer guard` on every Bash call rather than only Agent/Task. See [Terminal and servers](docs/install.md#terminal-and-servers).

- pacer now ships as a Rust front door, `pacer`, paired with its TypeScript core, `pacer-core`. The front door owns the CLI, stdio, loopback HTTP/SSE/WebSocket and the desktop's native listener. Operations and routes it does not handle itself go to the core with the same requests, results, errors, authentication and events, so the API stays the same. Keep both files together: the install script, npm, Homebrew and the desktop app install and update them as a pair. See [Distribution](docs/distribution.md).
- When `pacer-core` is missing or reports a different version, the front door repairs it automatically; `pacer self-repair` does the same on demand. It downloads the core for its own version from the release, checks its size and SHA-256 against the release manifest, runs a version smoke test and only then replaces the file. A read-only installation directory is left unchanged, and `PACER_NO_SELF_REPAIR=1` turns off the automatic repair. The desktop app is never repaired piecemeal: reinstall the complete app instead.
- Desktop can take over a separately installed, compatible `pacer` service: **Use the desktop service** switches its login registration to the app's bundled `pacer`/`pacer-core` pair after active work finishes. If the new service fails its startup check, the original registration is restored and verified.
- Rust plugin SDK crates on crates.io: `pacer-plugin` (the SDK) and the generated protocol crates `pacer-plugin-protocol`, `pacer-plugin-decision-protocol` and `pacer-plugin-agent-session-protocol`. The SDK re-exports them all as `pacer_plugin::types`.
- Record private, bounded OTA request-stage diagnostics in live validation evidence while preserving fixture authorization and HTTP behavior.
- Add the Insights screen and the read operation `insights.summary`: root tasks handled, subtasks, retries, accepted first try, tokens with coverage, the spread per agent, a daily series, task kinds by agent and the dispatcher's ladder rules and skip reasons, compared with the previous period. Workload counts use distinct roots and child tasks from attempts ended in the period, matching the union of the agent rows. Acceptance and retry counts retain the first-settle cohort. Narrow chart labels no longer collide; Insights table columns, frame and period control follow the board.

- Add the always-on assistant: ask about tasks, dispatch, executors and budgets from anywhere with ⌘J (Ctrl-J elsewhere). It runs on the endpoint account you choose in Settings › Assistant, reads pacer's own data through fixed read tools with secrets and free task text removed, and can only propose actions (retry, stop, answer, pause, resume, a prefilled New task) that run after you press the card's button. New `assistant` plugin extension point (plugin protocol 1.3.0, bundled `pacer-assistant`, bundled-only until installed plugins are sandboxed), client protocol additions `assistant.*` with an ephemeral per-turn stream at `/v3/assistant/turns/<id>/stream` (the answer arrives as one frame until plugins can stream), an `assistant` event that carries no text, and `pacer ask` (outside executor sessions; executors keep their question). New design-system `AuroraSheet`. The ⌘K `?` mode is wired by the command menu through `assistantEntry` in a follow-up.
- Match the tray board with a pinned footer, paused delegation banner, compact task lists, and New task (⌘N) opening the New task composer at #/tasks/new; the planner name stays readable at narrow widths (the pace label truncates first).
- Add agent-to-agent messaging with configurable guardrails, so a caller can keep collaborating with a delegated agent instead of handing off once. `pacer msg send <task> "…" [--wait]` (and the `msg_*` MCP tools) continues the task's own native session in its own worktree (`codex exec resume`, `claude -p --resume`, `opencode run --session`), and the turn's result comes back as a report. `pacer ask`, `pacer answer` and `pacer review --send-back` now continue the same task and session instead of starting a new one, with the previous behavior as a fallback when no session exists. Routing between agents is a configurable `messaging:` guardrail (default: top-level sessions may message their children and each other; children may message their parent, and with a work grant their siblings and children; anyone may message the human). Turns are metered, capped and recorded; a rejected resume replays once with the thread. Adds the `msg.*` and `tree.status` ops and the `message` event (additive, v3), and a "Waiting on you" attention item. See the [design](docs/specs/2026-10-28-agent-messaging-design.md) and [ADR 0011](docs/decisions/0011-agent-messaging.md).
- Add a liveness broker that detects stalled task conversations, sends bounded nudges as `broker`, and escalates unread planner or human messages after `messaging.liveness.escalate_after_s`. `liveness.status` exposes stall and wait-for state, and a `stalled` attention item asks for a decision. Claude Code and Codex planner installs add per-session `SessionStart` identity plus `Stop` and `UserPromptSubmit` message hooks; Stop blocking can be configured or turned off.
- Deliver messages to idle live conversations and interactive delegated agents through the terminal session, without taking control from a viewer. Add repository messaging rules in a revisioned `project-messaging.json`, editable with `pacer msg policy --project`. Human-started tasks receive scoped managed-work grants by default, with `delegate --no-grant` and `messaging.grants.user_started_tasks` opt-outs; conversations and planner delegates are excluded. App and TUI task details add message threads, replies, unread state and stalled notices.
- Add the Plugins settings page, host-drawn plugin settings pages, the Extend settings navigation group and the activity-bar Plugins section.
- Switch task execution between Direct and Orca in Settings, the TUI or `pacer config`; Orca again runs supported agents as supervised workers in Orca terminals with pacer's permission flags. Orca hosts interactive launches (the default launch mode) with the direct interactive launch's command and per-run Claude settings file; headless tasks and strict managed work run directly. Claude terminals use `CLAUDE_CODE_SANDBOXED=1` instead of configuration edits, and in Orca worktrees pacer created for the task they keep the source checkout's rejected MCP servers off; pacer removes worktrees left by failed starts and keeps terminals whose worker start is uncertain for later reconciliation. Tasks that allow delegation run directly, because their work grant cannot be placed in a visible Orca terminal command.
- Align Machines and Add agent with the settings boards: machine header cards, guided SSH aliases, native account/location options, reported model choices and a contained live Test task block.

- Align Agents and Accounts with the settings boards: compact tables, factual sign-in details, account spread/fill controls, an executor details editor and a save bar that appears only while needed.

- Restyle the app frame chrome to the design canvas: a 44px title bar with the pacer mark, planner chip and panel-toggle buttons, a 52px activity bar with an active indicator and count badges, and a 28px status bar with per-vendor budget meters, running and queued counts and the terminal shortcut. The Setup and Settings attention dots are now red.
- Let plugins contribute UI as host-rendered data (plugin protocol 1.2.0): `contributes.ui` declares activity items, panel tabs, a settings page and a status item; the host validates every view document and settings value, and grants cover surface kinds. Adds the `plugin.ui.*` and `plugin.settings.*` client ops (additive, v3), the `pacer plugin settings` and `pacer plugin ui list` commands, and a strategy-independent plugin settings store. See [Plugin UI contributions](docs/specs/2026-10-28-plugin-ui-contributions-design.md).
- Add the read-only `files.search` operation (protocol 3) for the app's command menu Files scope: it searches tracked file paths in registered repositories with `git ls-files` and returns the repository, repo-relative path, size, matched ranges and the running tasks that changed each file. Results, query length and per-repository listing time and size are capped, executors are refused, and nothing is written; the change is additive. See the [design](docs/specs/2026-10-28-files-search-design.md).
- Add the read-only `issue.import` and `issue.search` operations for starting a task from a GitHub issue. They read a registered repository's issue through the user's `gh` login, take the GitHub repository from the checkout's `origin` remote, return the title, body, labels, URL and state as capped plain text, and are refused for executor sessions. Two error codes are added, `unavailable` (503) and `rate_limited` (429); the change is additive. See [Import a GitHub issue](docs/dispatch.md#import-a-github-issue).
- Add the read-only `dispatch.explain` operation and `pacer route --explain`: which executor a request would go to, the ladder step, coded reasons, fallbacks with exclusion reasons, and the planner's cost (`unknown` until a planner adapter reports tokens). It reuses the dispatcher's decision code, starts, reserves and writes nothing, and the change is additive. See [Explain a route](docs/dispatch.md#explain-a-route).
- Record token usage for each attempt with a `measured`, `partial` or `unknown` coverage label. Codex gets its final `tokens used` total as a partial, self-reported figure and Claude Code gets measured usage from its `stream-json` result. The service indexes existing history in the new `attempt_usage` table without touching task files. See [Token accounting](docs/dispatch.md#token-accounting).
- Roll token usage up through work trees (`totals.tokens`, with coverage counts, a lower-bound flag and a split per agent) and show it in task detail. Add per-field `reported` and `complete` flags to totals and executor splits so unreported counts are distinguishable from measured zeros and sums from mixed reporting are shown as lower bounds with a missing-field note; Session Details omits unreported fields and shows only the total and partial note for lower bounds. `Attempt.tokens` is added to task and work-tree results; the change is additive.
- Rebuild a task's screen as a session screen inside the frame: the built-in terminal fills the centre, the Tasks list sits in the left panel, and Changes, Details (and Work for dispatched work) share the right panel with a title-bar toggle (Ctrl-Shift-B). End session moves to the title bar as an icon button that still asks to confirm, an ended session offers no actions that cannot work, and the task's next step stays reachable as a title-bar button while the panel is closed. A watching terminal now passes Ctrl combinations (such as Ctrl-b) on to the app.
- Add a Files scope to the ⌘K command menu. It searches tracked file paths through the read-only `files.search` operation (debounced), shows the match highlighted with its repository and "changed by …" when a running task changed the file, and explains in plain words which repositories could not be searched. Enter opens the task that changed a file, or copies the path of any other file (a repository file viewer comes later). The left-panel shortcut label, the key registry's macOS detection and the title-bar trigger's focus ring are tidied alongside. Also repairs a stray merge marker that disabled the task tree list styles.
- Add the ⌘K / Ctrl-K command menu, also opened from the title-bar search. It searches tasks, agents and machines from the data the app already holds, runs commands with `>`, shows recent items on open and offers New task when nothing matches. Commands, menus and keyboard shortcuts now share one command registry, and a `CommandMenu` design-system component backs it. The menu also runs Dispatcher commands (pause or resume dispatch, switch saved setup, Budget & pacing) and suggests the oldest item waiting on you; ⌘↵ runs a command and keeps the menu open. Keyboard changes: the left panel toggle is now ⌘B on macOS (Ctrl-b elsewhere), so Ctrl-b stays free for a shell or terminal multiplexer; Go to Tasks is now `g t` (was `g s`) and Go to Terminal is `g e` (was `g t`), so Tasks matches the redesign board.
- Add collapsible side panels (the Settings navigation collapses with its panel button or ⌘B on macOS, Ctrl-b elsewhere), a terminal dock below the work area (Ctrl-` or the status-bar Terminal button), and a `PanelTabs` design-system tablist with a "+N" overflow menu.
- Add redesign foundations to the design system: calm chart and aurora color tokens, new icons, `StatusDot`, `HostChip`, `MetaRow`, `AgentStack`, `Identicon`, and an `icon` prop for `IconButton`. The Settings rail icon is now a gear.
- Settings › Dispatcher is a guided setup: choose the scope (all repositories or one repository), order who may do the work per task kind beside the available executors, reorder the choice ladder, and try a task: it explains with `dispatch.explain` where the task would go, why, who else was considered and what could change it, and can include the unsaved choice ladder. Saved setups show an identicon. Lists reorder by drag or with Move up, Move down and Remove buttons, and every change goes through one save bar with a change count and Discard. Adds the `SortableList` and `SaveBar` design-system components.
- Show tasks as task tree cards and rebuild Tasks to match the design board: a page title and summary, search, a repository picker and New task, filters for All, Needs you, Running, Accepted and Stopped with counts, nested subtasks under each task, "Show more" paging, and a Selected task panel with its linked work, notes and latest activity. Cards show status, what needs you, host, branch, agents, tokens and quick links to notes, terminal and changes. Problems and decisions sort first, then running work, then recent work. The Session panel uses the same cards. Dispatched work is now part of Tasks. Task list rows from `dispatch.list` also carry the branch and a token roll-up. Facts pacer has not measured, such as tokens or a PR, are left out rather than shown as zero.
- Add a persistent built-in terminal with workspace shells, tabs, splits, search and integrated app action sessions.
- Strict native subagent control for new managed work: Pacer excludes uncertified executors before dispatch, checks again before launch, and exposes certification status and a quota-using canary in Dispatcher and the CLI. Existing managed tasks retain cooperative behavior.
- Scheduled native control certification. Certificates expire within 24 hours, so the service can now renew them on a timer instead of waiting for a manual canary. **A probe spends the quota of the account it certifies**, so it runs only after you consent: `pacing.planner_probe` defaults to `ask` and nothing is probed until you answer, `auto` allows renewals without asking and `off` disables scheduling entirely. `pacing.planner_reserve_headroom` (default 25 percentage points) is a floor that keeps Pacer from spending the headroom it is protecting; it is separate from `pacing.planner_reserve`, which remains a pace multiplier. Probing also backs off on repeated failures and pauses after a daily ceiling, when the last probe cost too much, and when measured headroom is unknown. Dispatcher and `pacer doctor` show the consent state, the next eligible probe and the last measured cost.
- Delegated tasks now start interactively by default: they open in the agent's terminal UI and finish when the agent runs `pacer report`. To switch back to headless runs, set `execution.launch_mode: headless` with `pacer config set` or in **Settings → This machine**. A runner's `session:` setting still takes precedence. Remote runners, Codex older than 0.162.1 (or of unconfirmed version), agents with no interactive launcher and endpoint test tasks run headless and record why. Managed work under strict native control stays headless; only a runner with an explicit `session: interactive` is refused for it, at once and with the setting to change. Interactive Claude Code launches in a pacer-created task worktree mark that worktree as trusted in the account's Claude state, and unattended task launches approve project MCP servers for that launch, so the folder-trust, external-import, bypass-permissions and MCP prompts no longer block them. Servers you rejected in the source checkout stay off; takeovers and conversations keep Claude's MCP prompt. See [Launch mode](docs/executors.md#launch-mode).
- Executor sessions now start from your login shell's environment instead of the service's, so PATH, locale, proxies and other profile exports match a normal terminal. Pacer adds only its own variables and launch options, listed in [Session environment](docs/executors.md#session-environment). Set `PACER_LOGIN_ENV=off` to use the service environment.
- Open HTTP(S), local file and source-location links from the built-in session terminal. A read-only viewer shows code, Markdown and an isolated static HTML preview without disconnecting the session.
- The macOS desktop can take back its own service after another build replaces `~/.local/bin/pacer` (for example a source build copied over the app's link). It explains what changed, lists the running work it can see, and switches the service to the app's signed copy only after you confirm, restoring the original if the switch fails. Settings → Updates shows the reason and a **Review service replacement** button, and notes when the terminal command and the service run different builds. See [Desktop updates](docs/desktop-updates.md).
- Add the Dispatch home, which replaces Start work and Overview, laid out as the approved board: the Dispatch title with a live line, a Today / 7 days / 30 days period switch, an "All repos" menu and a New task button (opens the New task composer); the planner budget and the next task in one split section, with the planner's pace, the chain of next agents ending in the queue, and the active strategy; the period at a glance from task insights (root tasks handled, tokens spent, ran outside the planner, accepted first try); where the tokens went beside Needs you as compact cards; Live dispatch; and the interactive session composer. Figures pacer has not measured are left out, and without task insights the strip says so.

### Changed

- A conversation (`pacer session start`, `session.create` and the app's chat) is now routed, verified and reviewed like a delegated task. A requested executor is a preference: when it is unavailable, the conversation falls back to the next ranked executor instead of waiting, and `dispatch.explain` reports that route instead of `queue` with `override_unavailable`. An ended conversation gets a diff, runs its acceptance check, and can settle as `needs_input`, wait for review or be retried, instead of always settling `done`/`failed` with no files. Conversations still run on the direct backend; only `--interactive` lanes use Orca. Upgrade note: clients that treated conversations as never reviewable should show their review state, and callers that need one specific executor should check `executor` on the result.
- Run local tasks without a fixed cap by default. `execution.local_max_tasks` is now optional (`unlimited` by default; a whole number of at least 1 still sets a hard cap, with no upper ceiling), and new local tasks wait only while macOS memory pressure reaches `execution.local_memory_pressure_limit` (`critical` by default, or `warning`/`off`) or the load per CPU core exceeds the optional `execution.local_load_limit`. Running tasks are never stopped. Waits report `machine_memory_pressure` or `machine_load` with the observed value, the snapshot `machine` row adds `hardCap` (null without a fixed cap), `unlimited` and the guard state, and Settings › This machine and the TUI edit and show it. Existing numeric caps keep working. `machine.max` stays a number but is deprecated; without a fixed cap it is `Number.MAX_SAFE_INTEGER` so older clients' free-slot arithmetic still works, and clients should read `hardCap`/`unlimited` instead. Client compatibility: protocol 3 clients must accept the string `"unlimited"` from `config.get` for `execution.local_max_tasks`, and the new queue reasons; the 2.x compatibility snapshot keeps `machine.max` numeric (the sum of the local executors' own limits when there is no fixed cap).
- Complete the Agents, Accounts, Machines and Add agent board headings. Machines uses shared board rows within its cards. Takes work now saves immediately without saving other draft edits, reports failures inline, and restores its saved value on failure. Escape closes agent details and restores row focus. Missing agents can retry detection; failed host checks link to host management for recovery.

- `pacer --version` and `pacer status --line` are answered by the Rust front door without starting the core, so shell prompts and status bars that call them return faster.
- The Needs you page shows task items as task cards, most urgent first. Agent capacity and recent activity left the home; capacity lives in Settings › Executors. The quick delegate form is replaced by the top bar's Delegate. While Dispatch is open, the status bar shows the planner's mark without its figure, because the Planner budget states it.
- Keep App plugin switches focused during changes and reloads, label the plugin list, describe refused plugins, and preserve loaded rows and inline errors when a reload fails.

- Add the service-backed App Plugins list with explicit capability grants, content-sized Terminal selection, and semantic Budget row headings through additive design-system options.

- Group the Settings menu into Dispatch and App. Overview lists every settings page with its status, Budget & pacing replaces Planner & pacing, and App preferences holds Updates, Notifications and Appearance on one page; their old links still open the right section. Settings rows share one layout with the new `SettingRow` and `SettingsNav` design system components.
- Refine the terminal file viewer: it opens beside the terminal when there is room (a full sheet on narrow screens), starts on Source, adds whole-file search with match stepping (⌘F/Ctrl+F), lists what the isolated HTML preview blocked, explains missing, outside, too-large, binary and changed-session files, and closes with Esc or Back to terminal.

- Rebuild Budget & pacing around planner pace, mode holds and reported budget windows. Preserve planner integration consent, pacing policy and account controls using shared board rows.

- Rebuild Settings Overview with real readiness and setup facts, and App preferences with board-aligned theme, notification, terminal and update controls. Keep existing operations, legacy section links and desktop OTA controls; add opt-in board rows, segmented controls and a compact Switch.

- Rebuild Settings Diagnostics with report totals, grouped check disclosures, report copying and the existing previewed repair flow.

- Match the Settings navigation board with a 240px panel, Back to Dispatch and save guidance. Agents and Machines replace the executor and machine menu labels; Accounts, Add executor and Remote hosts stay reachable from their parent pages.

- Group the Settings menu into Dispatch and App. Overview summarises readiness and the current setup, Budget & pacing replaces Planner & pacing, and App preferences holds Updates, Notifications and Appearance on one page; their old links still open the right section. Settings rows share one layout with the new `SettingRow` and `SettingsNav` design system components.

### Fixed

- Make `dispatch.explain` choose by the additive `via` entry point: `delegate` (the default) explains executor ranking, while `dispatch` explains the managed ladder even without a dispatch block. CLI route previews pass `delegate` and support `--via dispatch`; ranking reports ignored model inputs, follows conversation planner eligibility and identifies strategy/project policy sources. Both paths remain read-only.
- Restore the Tasks list’s work-area scroll position when returning from a task with Back, including when list layout is delayed.
- The Tasks tree refreshes work rows when a task starts, settles or appears, so a running work tree's token total includes each subtask as it finishes instead of waiting for a reload. The `--seed ui` live sandbox now includes a running work tree with measured subtask tokens.

- Scheduled certification follows the repository where managed work runs rather than the one most recently viewed, and the Dispatcher row names it by its repository picker label.
- Scheduled certification retries after a pause of at least 24 hours when a probe exceeds the cost ceiling or repeated repository switching invalidates certificates, instead of stopping permanently. The daily probe ceiling still applies; Dispatcher consent and documentation now describe the pause and retry.
- Executor sessions now match a terminal more closely: the login shell's `umask` applies to the agent, direnv and mise apply for the task folder as their own trust allows (pacer never allows or trusts a folder), interactive sessions keep `NO_COLOR`/`FORCE_COLOR` from your profile, and the default account honours `CLAUDE_CONFIG_DIR`/`CODEX_HOME` from your profile (not from direnv or mise) for the run, its folder trust and usage readers. Managed work under strict native control runs with the service environment it was certified with. Backend selection now uses the same launch mode as the attempt under strict enforcement. See [Session environment](docs/executors.md#session-environment).
- The session file viewer opens files in sessions that run in a Pacer task worktree instead of refusing them as private state.
- The acceptance command runs exactly as written (`bash -c`, not `bash -o pipefail -c`), so idioms like `grep -v ... | (! grep .)` and `cmd | grep -q ...` keep their ordinary meaning instead of reading as a pipeline failure. Opt in with the new `acceptance_pipefail` brief field (`--acceptance-pipefail` on `pacer delegate`), or write `set -o pipefail;` in the command yourself. The result now always records the acceptance command's exit code and which shell/options ran it, with a hint for a 141 (SIGPIPE) or an instant empty-output failure; the `rules` check adapter no longer reports high confidence on a verdict that rests only on an exit code with no output.
- The consent disclosure in Settings → Dispatcher, which says whose quota a scheduled certification probe spends, is bounded to a readable width again. Rebuilding the row off the settings grid had left it running the full width of the card.

## [0.11.0] - 2026-10-26

### Added

- macOS desktop releases include a `.dmg` for first installs: open it and drag pacer into Applications. It holds the same signed app as the `.app.tar.gz` update package; release validation checks that the two match.

### Changed

- Let a conversation's session UI fill the task workspace between a slim action row and a pinned control footer, and stop calling it a terminal. The footer shows who is driving, Take/Release control, size and the screen reader toggle; files stay with the session. A hidden or collapsed pane no longer resizes the agent's terminal, and Tab no longer traps focus in a watched terminal.

### Fixed

- Open current task details from native tray attention actions after the Tasks route migration.
- Detect macOS iTerm.app consistently when opening session viewers through the preferred terminal.
- Let live native controls inspect a completed managed OTA fixture without transferring teardown ownership, and keep authority collection and input within the original command deadline.
- Restore the documented live UI control commands and retain OTA event traces as context without counting them as unverified behavior checks.
- Wait for a remote session's recording-mode handoff before reporting a fast exit, preserving native recordings and pipe-fallback output.
- Keep paired desktop helper channels alive through authenticated startup by acknowledging descriptor receipt before Root releases its duplicate; transfer both startup descriptors together and retain them until Core confirms receipt.
- Show Ark CLI authentication failures as unknown subscription status instead of no active subscription, with sign-in and refresh guidance in Settings › Accounts.
- The desktop shows the live service version before loading older service screens and no longer restarts a mismatched service automatically.

## [0.10.0] - 2026-10-26

### Added

- A dedicated Settings → Dispatcher page shows the default planner, active decision ladder, model choices, and a read-only task preview. Its editor validates and activates a new named strategy. Routing and project strategy precedence are explained in the UI.

- Managed work dispatch through CLI, API and MCP: any supported executor can request a child task, and Pacer selects an eligible executor, account and model using configurable strategy steps, capability tiers, live capacity and usage evidence. Decisions, reservations, lineage, dependencies, scoped grants and independent reviews are recorded for inspection.
- Replaceable decision engines and observation adapters, with bounded provider refresh and reviewed-outcome learning. The Tasks UI and TUI show dispatched work, its tree, timeline, model evidence and review actions. Ordinary interactive sessions and legacy delegation retain their existing routes.
- Managed work can retry or answer in the same task and worktree with revision checks, stable request IDs, cumulative attempt limits and prior review evidence. Work views distinguish execution, dependency, capacity and child waiting, and group shared account usage without counting overlapping parent and child readings twice.
- Refresh usage for idle accounts every 15 minutes while the service runs, or on demand with `pacer limits refresh [account]`, the v3 API, and the app Usage popover. Codex queries its read-only app-server rate limits; provider adapters retain historical readings when refresh fails.
- Discoverable v3 CLI operations through `pacer api list`, `describe` and `call`, with filtered metadata, JSON schemas and bounded JSON file/stdin input. The Pacer skill teaches on-demand discovery for product controls.
- Scriptable authenticated session I/O, attachment upload/list/download/removal, and targeted acknowledged page/native controls for appearance, navigation, windows and tray actions.

### Fixed

- Release a finished conversation's runner ownership so a failed session can resume once its terminal has stopped. Explain disk-full failures and provide an attach command when a terminal viewer cannot open.
- Use the preferred terminal selected in This machine for session viewers and other local terminal actions, while preserving existing terminal.app preferences.
- Round the tray panel corners and overlay its More menu without growing the panel.
- Reopening a running Pacer task from the Tasks list now takes control of an unheld live terminal, including interactive conversations, while preserving explicit takeover when another viewer holds it.
- Keep legacy connected Claude settings usable after unrelated settings edits when pacer's hooks are intact; show the recorded failure reason on a failed interactive session.
- Honor protocol v3 for in-process clients and retain executor role restrictions when generic CLI calls use a planner-owned service. Explicit service selection never retries refused calls locally.
- Complete native interactive adapters for Claude Code, Codex and OpenCode: detect CLI capabilities instead of pinning an exact version, retain native conversation identity for resume, honor named accounts and OpenCode models, and report native session activity. Explicit conversations can select the planner account while retaining execution guardrails.
- Align Tasks and Start work with Overview's full-width page gutters and bordered sections. Keep task metadata and actions in stable desktop columns, show complete titles when space permits, and retain full-title tooltips when long titles clip.

- Remove compounded spacing in app sections, cards, settings and embedded page headers; keep task disclosures evenly spaced and compact while preserving touch targets. Add shared spacing ownership checks and browser geometry regressions.

### Changed

- Settings → Dispatcher now contains saved global profiles and executor eligibility, including repository overrides. Former Routing and Strategies links redirect there.

- Open tasks in a split workspace with a task navigator and a larger session pane. Keep task details compact, make each list row one navigation target, and use the main Tasks route for returning to the list.
- Add a read-only `ui:ready` preflight for PR evidence and make skipped local evidence checks explicit; centralize the agent readiness procedure in the UI rules.

## [0.9.0] - 2026-10-23

### Fixed

- Retry desktop update coordination and status delivery after transient failures, restore controls only after fresh native verification, and keep verified completed or restored updates terminal when cleanup needs another attempt.
- Automatically refresh previously connected agent hooks, policies and skills at service startup and before new local agent launches, including named accounts. Preserve customizations with actionable conflicts, and report freshness separately in doctor.

- Select the ArkCLI quota reader for OpenCode’s `coding-plan` provider during setup and recover existing Ark Coding Plan quota accounts that have no usage source configured.

- Use one keyboard-accessible, searchable dropdown style across Start work, delegation, Settings and retry/review, with aligned Start work fields and a styled native attachment trigger. Missing repository/workspace choices now block starting a session.

### Changed

- Use macOS native title-bar controls and rounded window corners; keep the compact header fixed while content scrolls.
- Show usage and screen shortcuts in a persistent desktop status bar, and keep Overview cards sized to their own content.
- Open account-level quota windows, reset times, and reading freshness from the desktop status bar.

## [0.8.1] - 2026-10-22

### Fixed

- Refresh each executed account's available usage source after a task completes, so Codex session logs and supported provider commands can update the recorded ending usage without waiting for their normal cache interval.

## [0.8.0] - 2026-10-22

### Fixed

- Keep Pacer-managed Claude quota readings current after ordinary headless and interactive turns. Managed accounts gain passive status-line capture, headless runs record Claude's structured quota events, and idle accounts do not consume usage for refresh probes.
- Preserve embedded agent TUI fonts, cell layout and ANSI colors under the app's strict security policy; prevent automation color suppression from flattening native interactive sessions. Session end/resume reads the current revision rather than retaining stale progress state, and resume does not replay the initial prompt or attachments.
- Restore a compact left navigation rail and unify the desktop page header with custom window controls, removing duplicate titlebar rows while preserving touch navigation.
- Finish executor setup with **OK** to clear the wizard and return to Executors, or **Add another executor** to start fresh at agent selection.
- Task details use the short name and persistent Summary/Session tabs, with quiet back navigation and remembered task-list scroll position.
- Align desktop buttons, dropdowns and inputs with the compact Delegate control, tighten task-page spacing, and preserve touch targets, multiline fields and compact tray controls.
- Show native desktop update connection failures in Settings instead of silently presenting manual installation as the normal update path.
- Start work agents with unattended permission settings across headless, interactive, resumed and strategy-planning sessions. Codex worktrees and reporting hooks no longer stop at trust prompts; Antigravity and OpenCode interactive launches use their supported prompt and configuration interfaces. Orca-selected work falls back to direct execution because its worker API cannot enforce permission bypass.
- Refuse automatic release tags after a missing or failed dry run, or when the merge differs from the tested PR head. Prebuild Rust test fixtures during release verification and update the desktop navigation assertion.

### Added

- Interactive start screen with agent/account selection, isolated worktrees, private file and screenshot uploads, and persistent native agent terminals. Conversations retain their selected executor, survive completed turns and window closure, and support explicit end/resume where the agent reports an identity.

- Diagnostics groups setup issues by integration and account, with reviewed repair actions, inline progress and errors, automatic rechecks, and collapsed passed checks and technical details. The live harness can validate the fixed Codex repair in its isolated UI fixture.

## [0.7.1] - 2026-10-22

### Fixed

- Allow cold Rust fixture compilation during release verification and check the current desktop titlebar in responsive shell tests. This unblocks publishing the companion-aware bridge updater.

## [0.7.0] - 2026-10-22

### Fixed

- Restore desktop capture-worker enrollment during client registration so native live diagnostics can capture owned windows.
- Offer “Add another account” after executor setup, resetting the completed setup and clearing the successful account form.
- Setup labels its footer version as the running service version, avoiding confusion with the independently versioned desktop app.
- Claude executor checks collect quota telemetry from Claude Code's structured test-task output for the selected account, then verify usage instead of silently skipping it when no status-line cache exists.

### Added

- Companion-aware bridge updater: validates and verifies `pacer-core` release assets, stages and smoke-tests both executables, installs the core first, and rolls it back if replacing `pacer` fails. Manifests without companions keep the existing single-binary behavior. The bridge remains a single Bun binary.
- `pacer watch <task-id> [--timeout <seconds>] [--json]` streams task output and state changes until settled, with newline-delimited JSON events and observation-only timeout/Ctrl-C. Planner guidance now uses watch instead of polling private logs. The additive `task.log.source` marker lets watchers reset offsets when executor rerouting changes logs.

- Agent live-control commands for browser/tray, TUI and native macOS targets, with authenticated owned-window self-capture and explicit native permission setup.
- Native permission setup in desktop Diagnostics: a draggable hosting-app chip docks to System Settings, with a Finder alternative, cancellation and owned-window access verification.

## [0.6.2] - 2026-10-21

- Normalize absent compiled desktop signer pins and validate production macOS signing in enabled release dry runs before tagging.

## [0.6.1] - 2026-10-21

- Fix Linux desktop release compilation, secure temporary macOS signing keychain permissions before importing release credentials, and create missing parent directories for the release feed dry run.

## [0.6.0] - 2026-10-21

### Added

- macOS desktop OTA support with complete app/service packages, explicit restart after download, work admission, verified recovery, and shared Settings, tray, TUI and CLI controls. Until pacer has an Apple Developer ID, releases are signed with a pinned project certificate; a later bridge release moves installed apps to Developer ID builds by update. macOS desktop downloads are the signed, auto-updating app; Linux packages are unchanged.
- Separate `desktop.update.*` operations on protocol v3 and `pacer desktop-update` commands; existing standalone CLI update operations retain their behavior.
- Explicit human review handoff through `task.request_review`, MCP `task_request_review`, and `pacer task request-review <id> --note <concern>`, with revision guards and no inferred acceptance.

- Rust front door for local source builds: native version and status line, HTTP/SSE/WebSocket and stdio transports forwarding to a supervised TypeScript core, shared-state locking, Rust plugin SDK and conformance fixtures. Release packaging remains the single Bun binary until paired updates ship.
- Guided OpenCode endpoint setup: `pacer account add` and Settings › Add executor list providers already signed in to OpenCode, local model servers (Ollama, LM Studio) and catalog providers, recommend a model that can call tools, set the usage type from the models.dev catalog and offer an optional weekly dollar cap. Signed-in providers are stored as `source: opencode` accounts that refer to the provider and never hold its key. `pacer account add opencode <provider> [--model] [--cap-usd] [--name] [--no-test]` does it in one command. Spend is read in dollars from `opencode stats --cost`, and new API ops `executor.setup.candidates`, `executor.setup.models` and `executor.setup.connect` serve the app.
- Plugin host: `pacer-plugin.json` manifests, `plugin.list/enable/disable/remove/doctor` operations and `pacer plugin …` commands, a stdio JSON-RPC plugin transport with deadlines and crash backoff, the `@pacer/plugin` runtime, a conformance suite and the generated `docs/plugin-protocol.md`. No plugin is bundled yet; behavior is unchanged for a fresh install.

### Fixed

- Executor routing shares timestamped, scoped eligibility evidence across status and launch guards; uncertain fallbacks remain permitted and visibly labelled, and historical usage no longer implies current quota.

- Native desktop buttons keep readable backgrounds when switching Light/Dark appearance instead of retaining the previous theme during a stuck background transition.
- Settings > Updates distinguishes the native desktop app version from the connected service version, provides desktop download/replacement guidance, and labels the service-only update action explicitly. Failed update checks no longer appear as up to date.

- Settings categories open separate pages with icon navigation and a proper gear icon. Forms use consistent compact sizing, bounded widths and aligned spacing; narrow layouts keep category navigation and focused controls visible.

### Changed

- Session details now show a structured Brief, readable executor reports alongside collapsed technical logs, a responsive Activity panel, and an on-demand retry dialog.
- Overview uses aligned pairs of cards and paginated attention, running, capacity, completed-work and activity lists, keeping the existing design system and compact layout.
- Repository filters use filled count badges and a searchable **Find repo** menu anchored to its trigger, with compact rows, selected checkmarks, keyboard navigation and narrow-screen containment. The finder includes repositories with no current work.
### Fixed

- Delegation preserves an explicitly selected checkout's real path instead of substituting a registry checkout of the same repository.
- User-blocked executors cannot be selected through aliases, dispatch races or fallback. Confirmed budget exhaustion refuses explicit requests when paid execution is forbidden; newer scoped recovery evidence and explicit paid permission remain effective.
- New worktrees fetch origin's default branch tip and record its SHA. `--worktree-base head` explicitly selects the current HEAD. Review retries reuse the original local worktree, including uncommitted changes.
- Automatic child placement still starts executors in local-only repositories without origin, preserving session takeover support; explicit new/default requests continue to require origin.

## [0.5.0] - 2026-10-20

### Added

- One-click releases: **Prepare release** picks the next version from commit titles, opens the release PR, dry-runs it and auto-merges it; **Release tag** then tags and publishes. Release PRs that change only version strings no longer need a UI evidence manifest.
- Settings Diagnostics runs doctor checks with repair guidance, distinguishes configured integrations from fixture-tested handlers and unverified Claude invocation, and flags disabled or incomplete Claude hooks.

### Changed

- Needs you replaces the routine review queue across the app, tray and terminal dashboard. Successful completion without a verdict stays in Tasks; failed checks, incomplete work and explicit human decisions remain actionable. Task results put checks and changes before collapsed transcripts, separate execution from verdicts, and clarify that acceptance does not merge branches. Legacy task links remain supported.

- `pacer dashboard` is redesigned on the shared design system: Home, Review, Sessions, Settings and Setup screens mirror the app, statuses are glyph plus label, colors follow the design tokens for dark and light terminals, destructive actions confirm, and `--plain` and `--once` print screen-reader-friendly or single frames. The dashboard now reads and writes only through the API.

### Fixed

- Executor eligibility now uses timestamped availability and budget evidence across routing, guards and launch checks. Confirmed eligible choices come before automatically permitted, labelled uncertain fallbacks; expired quota remains historical and credits do not override paid-execution policy (#213).
- Linux arm64 gets an AppImage again. AppImages now bundle the CLI untouched: linuxdeploy's patchelf step corrupted Bun-compiled binaries, so they are repacked after bundling and the bundled CLI is checked before release (#217).
- The interactive account and endpoint setup checks each answer as it is entered and asks again instead of aborting: kind, name, key storage, usage, weekly token budget (with a budget-specific message) and quota source. A blank quota source selects `arkcli` instead of saving an empty value, with a warning when `arkcli` is not on `PATH`. Endpoint setup now asks where to keep the key on add as well as edit (Keychain on macOS and a file elsewhere by default). Endpoint save errors show their full reason instead of only the first line, and migration notices no longer print array indexes.
- Account sign-in state now has one source, the local login indicator plus recorded authentication failures, shared by `account list`, routing, the Executors and Accounts screens, attention and `runner.check`. `account list` reports `signedIn: true/false` for native accounts instead of always `null`; a signed-out executor shows as Unavailable with its reason instead of Ready; the Accounts screen shows endpoint state (Ready, Not tested, Not working, Key missing) for endpoints and offers **Fix sign-in** only for signed-out native accounts.
- `runner.check` no longer fails a signed-in Claude or Codex account that has no usage reading yet: **Signed in** uses the sign-in state rather than usage, and **Usage readable** is skipped with the reason, so the test task runs.
- `pacer route` without `--repo` uses the project policy of the registered repository in the current directory, as `pacer delegate` does, instead of always showing global routing.
- `pacer project strategy set --executors ''` explains that `pacer project strategy remove` restores the global strategy, instead of reporting an unknown option.
- When an explicitly requested executor cannot run and another one does, the task records `executorFallback` (`executor_fallback` in summaries) with the requested executor and the reason, and `tasks`, `tasks <id>` and `delegate --wait` show it. Fallback behavior is unchanged.
- The Executors settings no longer claim that an executor failing its check is skipped until it passes; a failed check marks it Failing and raises attention, and routing keeps using it unless it is unavailable for another reason (as before). Disable it to skip it.
- An endpoint executor that has never passed its test task reads **Not tested** in the Executors screen, Overview and tray instead of Ready, matching its account (routing still uses it, as before; the executor summary adds `untested: true`). Add executor offers **Sign in** only for a signed-out native account, each **Fix sign-in** disclosure names its account for screen readers, and an executor row no longer repeats its reason under Last check.
- The accounts guide gives the real default folder for pacer-managed accounts, `~/.<kind>-<name>`, instead of `~/.pacer/accounts/<name>`.

## [0.4.0] - 2026-10-20

### Added

- Per-project executor allowlists with strict priority order, persistent policies, revision-checked API and CLI configuration, and a Routing settings editor (#190).
- The desktop app ships its own CLI, shows Welcome and one consent screen before it changes anything, links `pacer` into `~/.local/bin` and can add an opt-in PATH line; recovery pages each offer one action; unsigned desktop downloads are published with each release. Linux arm64 ships as `.deb` only for now: the AppImage tool corrupts its bundled CLI.
- Setup walks through five steps with an inline connection preview, executor priority controls, and first-task progress and review.

### Removed

- The Orca plugin: its panel, worker, marketplace manifest, `orca-plugin` branch and tag publishing, `pacer link status|probe`, the `pacer init` live-panel step and the "Orca panel" setup item. Use the desktop app or `pacer open`. Running delegated work in Orca worktrees is unchanged. `pacer plugin uninstall` and `uninstall --all` remove an earlier install; other `pacer plugin` subcommands exit 2. Protocol 3 keeps the `plugin.install` op, which now fails with `not_allowed`, `update.check` returns `plugin: null`, and `version.get` no longer includes its optional `plugin` field; the op and the null field go with the next protocol major.

### Fixed

- Setup discovery avoids IDE launchers and local-model app startup, so selecting a planner does not launch another app over the pacer window.
- The desktop app's "Another pacer is running" page names the ports when only the port differs and shows how to free the service (`pacer service uninstall`); on Linux without systemd or a CLI it shows the install page instead of a stuck sign-in (#194).
- `pacer service install` refuses to replace another pacer's login service (`--replace` overrides); `uninstall --all` refuses while delegated tasks run (`--force` overrides) and removes the app's link and PATH line; `pacer update` points to the app when its CLI came with the app.

## [0.3.1] - 2026-10-19

### Fixed

- The macOS service is installed as a Standard launchd job instead of Background. Background jobs get throttled disk I/O, and under memory pressure that stalled the service and its health thread for 30–90 seconds, so the desktop app kept restarting it. Reinstalled on update.

- `release:prepare` now keeps the desktop app configuration, Cargo manifest and lockfile version in step with `package.json`; the desktop version is corrected to 0.3.0 (#188).

## [0.3.0] - 2026-10-19

### Added

- Shared UI foundation checks for canonical controls, token usage and import boundaries, plus required UI compliance and review evidence metadata for UI-changing pull requests (governance adoption by maintainer merge).
- Reviewed or dismissed settled tasks archive after 14 days (configurable), with compressed logs, `tasks --all`, `tasks prune --dry-run` and `tasks restore <id>`.

- Live validation supports `up --seed ui` for isolated setup-complete UI sample data without starting executors.

- Cargo workspace for the Rust host, generated protocol types, and required Rust CI checks.

- Rust plugin SDK `pacer-plugin` (unpublished until M1 completes).

### Fixed

- The service no longer restart-loops when building a snapshot is slow: a listener thread answers `/health` (reporting `backendLagS` from a main-thread heartbeat, 503 when it is older than 45s), snapshot and status reads serve the last value while refreshing in the background, and the desktop app restarts the service only after repeated failed probes over at least 30 seconds.
- Status and activity readers scan Claude and Codex session logs incrementally (per-file cursors, appended bytes only) instead of re-reading the whole 28-day history on every status refresh; `PACER_TRACE_STATUS=1` prints per-phase timings.
- Running tasks are supervised by a 5-second service timer; task reads no longer respawn or fail runners, and resolution checks no longer rewrite unchanged tasks every minute.
- `pacer serve --help` prints usage instead of starting a second server.
- Task records use a private SQLite store with indexed active/recent queries, concurrent transactional updates, non-destructive legacy import and atomic JSON write-through for older binaries.

- Delegate defaults to the active repository filter or remembered repository, supports an optional task kind, previews routing and submits with Cmd+Enter (Ctrl+Enter on Linux).
- Headless Session views explain the run and highlight Take over instead of showing unavailable watch options.
- Desktop sign-in loops show a diagnosis and last error after 45 seconds, keep retrying with a tray error dot, and write lifecycle logs to a rotating private desktop log.
- Account, runner and endpoint edits automatically migrate legacy settings with a backup instead of asking you to run `pacer config migrate`.

- `pacer delegate` accepts common kind aliases (`bugfix`/`fix`/`bug`, `test`, `doc`, `perf`) and suggests the closest kind for invalid input.
- The macOS desktop app detects replacement of its running bundle every 30 seconds and relaunches the installed bundle while preserving window visibility and route and reconnecting the tray.

- Informational planner pace notices stay on the planner strip and tray header without adding Needs you items, badge counts or a tray attention dot.
- Service startup refreshes the managed Orca plugin only when bundled asset hashes differ, with one dismissible Needs you reload reminder per changed bundle (#124).

- Desktop uses `/v3` for native authentication, snapshots, events and operations, and accepts protocol major 3 while retaining major 2 compatibility.

- Local builds embed the package version and Git revision; update notices no longer offer equal or older releases to development builds.
- Completed tasks retain their review diff and file statistics after their worktree is cleaned up (#121).

- Task titles keep bare file names such as `calc.py`; a real path or URL in mid-sentence now ends the title instead of leaving a hole.
- Snapshots report `service.waiting { kind, path, since }` while a repository file-system call is stuck, e.g. behind the macOS removable-volume permission prompt; identical stuck calls are shared instead of piling up.
- Serve avoids synchronous repository I/O and reports stalled repository folders as unreachable while retaining cached task identities.
- Service snapshots, event replay and task resolution stay responsive when repository volumes stall; repo existence and canonical paths refresh asynchronously.
- Desktop windows silently sign in again after expired sessions and service restarts, with bounded retries and shell recovery pages. Browser error pages use themed pacer cards and sign-in guidance.
- macOS builds and staged updates use the optional stable `dev.pacer.cli` signing identity so removable-volume consent survives updates; doctor detects pending or denied access and ad hoc signatures.

### Changed

- Local builds produce a Rust front door `dist/pacer` next to the bun-compiled `dist/pacer-core`.
- App links now point directly to Overview, Review, Sessions and Settings. Retired UI routes fall back to Overview; old screens and route redirects have been removed.

### Added

- Parallel tasks controls for each executor and this machine, with shared-capacity and queue wait explanations in the app.
- Overview and Review support accepting all tasks with passing checks, repository filtering, and multi-select accept/reject with task-list confirmation and per-task results. Verdicts do not merge branches.

- Executor questions raise blocked Needs you items with Answer and Stop actions; `pacer answer`, `task.answer` and MCP `task_answer` retry on the same executor with cumulative question/answer brief context (protocol 2.7.0).
- Protocol 2.6.0: client registry with a notifier lease, one delivery per notification with a built-in system-notification fallback, notify events, `task.retry_all`, console and TUI commands as v2 operations, status line running and needs-you counts.

- Protocol 2.5.0 completes executor and host controls: configured slot limits, a wait queue, delegation pause/resume and mode holds.
- Shared jobs and readiness checks, enabled executor settings, account sign-in attention and job entity events.
- Host capacity and pause controls, repo/account setup, cleanup previews and a 300-second probe that raises attention after two failures.

- Snapshot gains repo identity, capacity rows, planner meter, counts and today; new entity events (protocol 2.1.0).
- Service-owned Needs you queue with actions, dismiss and snooze, attention counts and activity history; app and Orca attention models consume the service queue (protocol 2.2.0).
- Full task detail with routing explanation, usage cost, acceptance timing, diffstat, per-file diffs, retry options and timeline; accept, reject, send-back and retry-elsewhere verdicts.
- Idempotent delegation with request ids, base refs and source labels; repository operations, task list filters and goal-based routing previews.
- Task revisions and optional `expect_rev` checks on task mutations return the current task on conflicts.
- Bearer-authenticated `POST /v2/session/exchange` creates an app cookie session without a sign-in URL.

### Removed

- Old app route redirects. Retired and unknown hashes now fall back to Overview (`#/`); incomplete setup redirects to Settings.

- Protocol 3.0 snapshot fields `v`, `budget`, `alerts`, `console`, `consoles`, `serviceInstalled`. Read `planner`/`accounts`/`executors`, `attention` and `setup` instead.
- Protocol 3.0 `budget` and `alert` events. Subscribe to `planner`, `account`, `executor`, `attention` and `notify` instead.
- Bearer-only `/link` and legacy `/events` routes (404). Use `/v3/snapshot` and `/v3/events`; `/state` and `/console/open|forget` were already removed in 2.6.
- Orca storage bridge writes, channel sends and plugin HTTP/channel/bridge transports. The plugin uses the v2 API over HTTP or a `pacer api --stdio` child; run `pacer update` and restart the plugin if it cannot connect.
- `pacer console`, automatic console opening/restarting, `CMD_NAMES` and shell command line encoding/decoding. Use `pacer dashboard`, `pacer open` or API operations; old `agent-done` and `worktree-created` commands are no longer accepted.

### Changed

- Protocol 3.0 is served at `/v3/*`; `/v2/*` restores 2.8.0 shapes through an adapter for one more pacer minor release. Stdio clients select `{ protocol: 3 }` in `hello` (default remains 2 during overlap); v3 hello advertises `previous: "2.8.0"`.
- In v3, `task.review.accepted` is removed; send required `verdict`. `task.diff.diff` is removed; read `patch`. `task.list` no longer returns a bare array; read `{ tasks, next }` and paginate. `notifications.set`, `pacer status --json` and planner hook output are unchanged.
- Durable outbox events are named `OutboxEvent` and omit `v`; pre-upgrade v3 event cursors receive `reset` and must fetch a fresh snapshot.
- The owner waived the v1 retirement release gate on 2026-10-18. The next minor release removes the v2 adapter, routes, reference document and `hello.previous`.

### Fixed

- `pacer serve` answers right after a restart. Clients replaying events from cursor 0 made the service read every task file once per outbox event, blocking all requests for over a minute on a large home; task events are now enriched in one batch. While the first status is still being computed, snapshots answer within a second with `service.starting: true` instead of waiting.

## [0.2.3] - 2026-10-16

### Fixed

- The Orca panel stays current even when Orca does not start the plugin worker.

## [0.2.2] - 2026-10-16

### Fixed

- The Orca plugin's worker never started, so the panel kept showing the page the old plugin last wrote. Orca starts a plugin worker only for a command or a declared event; the plugin declares `agent.status.changed` and `worktree.created` again so Orca starts it soon after opening.

## [0.2.1] - 2026-10-16

### Changed

- `pacer open` opens the app in an Orca browser tab when Orca is running; `--browser` uses the default browser.

### Fixed

- `pacer serve` refreshes an installed managed Orca plugin after any binary update and reports how to reload it. Plugin installation instructions now list capabilities from the bundled manifest.

## [0.2.0] - 2026-10-16

### Added

- Managed OpenCode endpoint accounts: connection setup, key stores, model discovery, generated config, automatic runners, test-gated Ready state, and edit/test/adopt operations through the CLI and v2 API.
- App API operations for configuration, notifications, accounts, runners, routing, agent connections, setup, service status, plugin installation, strategies, hosts, versions and updates, with `config` events for client refreshes.
- The daemon-served pacer app, with setup, live budgets and tasks, delegation and review, executor and account management, strategies, hosts and settings. Open it with `pacer open`; `--print` prints a one-time sign-in link and `--logout` clears browser sessions. See the [app guide](docs/app.md).
- Browser access through one-time codes and cookie sessions, with loopback Host checks, Origin and client-header checks, security headers and no CORS.

- Remote runners over SSH: `hosts:` in the strategy, runner ids `<agent>[#account]@<host>`, `pacer host list|check|setup|clean`, results returned as a git bundle on `pacer/<task-id>` after an identity and ancestry pre-flight, Codex usage probed over SSH.
- Client protocol v2: `pacer serve` `/v2/*` (hello, snapshot, events with resume, ops, task log), `pacer api --stdio` JSON-RPC, and `docs/protocol.md`.
- `pacer limits check [--json]` shows each account's usage source, capture time, age, freshness and guidance.
- `pacer retry <task-id> [--executor <id>] [--json]` re-delegates a task's stored brief, refusing an already queued or running retry.
- `pacer clean [--dry-run] [--force] [--json]` removes settled, reviewed, dismissed or resolved tasks' pacer-owned worktrees and run directories; dirty worktrees require `--force`, and branches stay.

### Changed

- The Orca plugin reads pacer through the v2 API: `pacer serve` when running, otherwise a `pacer api --stdio` child. The storage bridge and `orca plugin send` channel transports are deprecated and will be removed in the next minor release.
- The Orca plugin shows information only: a read-only status page, no buttons, no consoles started by the plugin; `pacer: Open` points to `pacer dashboard`. `pacer console` is deprecated.
- `pacer dashboard` reads and acts through the v2 API (`pacer serve` when running, in-process otherwise); task actions, executor block/unblock and strategy switching are API operations.
- Stale usage no longer decides routing verdicts: accounts with only stale readings show their last numbers marked stale with verdict `UNKNOWN`.
- Orca's `account list` is never read for usage. Orca-linked Claude and Codex accounts read their own data (Claude status-line caches or reactive limits, Codex session logs in the account folder); Cursor, Antigravity and endpoint accounts no longer try Orca first. Explicit `usage_source: orca` remains accepted but is ignored with a status warning.
- `pacer report-limit <runner>` exhausts the runner's whole account, including every runner sharing it.
- `pacer dismiss` reports unknown ids and exits 2 while still dismissing known ids.
- `execution.backend: auto` uses pacer's own supervisor through the direct backend; Orca is opt-in with `execution.backend: orca`.
- Direct execution honors new placement with a pacer-owned worktree; task reports begin `ran in new worktree <path> (<why>)`.
- Executor timeouts send TERM to the process group, then KILL after a five-second grace period, instead of killing immediately.
- Idle tasks stop after `execution.idle_fail_min` minutes without output or file changes (default 30).

### Fixed

- `pacer account add` for endpoints no longer reports success without a working connection.

## [0.1.24] - 2026-10-14

- Add dashboard Settings on `,` with the shared validated CLI writers, prompt-line account and runner setup, confirmed removals, executor ordering, and terminal handoff that returns after login. Align panel removal reasons below their row titles and keep boundary-arrow reasons in tooltips.

- Add live panel Settings with planner, accounts, runners, executor controls, pacing, strategies, updates and plugin preferences; retain values without a console, confirm removals on a second click, and refresh changed settings without flashing unchanged panels. Show selected choices as segmented controls, explain unavailable actions and pacing policies, and hide the fill threshold in spread mode.
- Reject malformed account names and runner ids before console removal commands reach shared writers.

- Add validated console settings commands for planner and pacing changes, account and runner removal, and fixed terminal actions in the focused worktree.
- Collect account and runner add arguments in the terminal while keeping the shared CLI write path.

## [0.1.23] - 2026-10-14

- Always use direct execution for non-default account folders, even with Orca/auto selected, to avoid interactive workspace-trust hangs; record the reason in attempt logs and preserve default-account backend behavior.

- Detect Claude subscription limits and resolve agent-specific patterns for named runners; honor reported reset times and zones before quota-window/cooldown fallbacks and exhaust the shared account.
- Default new Claude/Codex account homes to `~/.claude-<name>` / `~/.codex-<name>`; show compact folders separately from account sources while retaining full paths in JSON.
- Infer runners added without settings from routing references and preserve flow-list padding when editing strategy lists.

- Show runner ids with their agents, accounts and shared usage in status, route, dashboard and live panel rows, grouping runners by account while preserving legacy strategy rendering; label and align account and runner list columns without changing JSON output.

- Add account and runner list/add/remove commands, private account homes with interactive agent login, sanitized Orca links, endpoint budgets and validated removal safeguards; add config get/set with effective-value provenance, planner integration movement and undo commands.

- Install planner integrations into the selected Claude/Codex account folder, record account-scoped uninstall paths and command environments, and resolve hook budgets from the running session with a warning for unknown folders; init offers agent then account selection.

- Launch Claude and Codex runners on their selected account homes in direct execution, and exclude usage-only Orca accounts whose folders are missing.

- Read usage per account from native Codex sessions, separate Claude status-line caches and Orca active/inactive rate limits; filter Orca account emails, retain native/reactive fallbacks and validate derived Orca account folders.

- Add accounts and runners to the strategy model, with validated agent/account pairings and a compatibility loader for existing provider strategies.
- Add account spread/fill settings and a validated fill threshold (default 90%).
- Add validated, atomic strategy edits that preserve comments and untouched layout, and migrate provider strategies during init, update or `pacer config migrate` with a recovery backup and restore command.
- Pace and route runners against shared account budgets, with account headroom spread and fill preferences restricted to matching agent/account-kind groups (excluding endpoints), migration-equivalent ordering and planner reserve applied to the planner account; add account summaries and runner account fields to status and route JSON.
- Identify runners as `agent#account@host`, resolve default accounts and legacy provider aliases, and infer runners from planner and routing references; reserve remote host ids with a clear validation error.
- Keep default models on accounts with optional runner overrides; migrate routing and pacing to canonical runner ids and omit redundant runner declarations while preserving comments and recovery backups.
- Keep the default OpenCode planner from adding a phantom endpoint budget account.

## [0.1.22] - 2026-10-14

- Make `pacer init` the complete, consent-based setup flow with planner selection, agent connections and live panel guidance; `setup` is an alias.
- Open setup or dashboard in the focused Orca worktree once per launch, and retire marketplace automation when the live panel connects.
- Add a live heartbeat and a real-Orca bootstrap release harness.
- Show real setup checks in the live panel and dashboard, with manual re-checks and automatic operations view once required checks pass; agent connections remain optional.
- Make the marketplace panel static setup guidance with manual install commands and live-panel instructions.

## [0.1.21] - 2026-10-14

### Added

- Cached, opt-out update checks for the CLI and Orca plugin, with version-aware notices and plugin update instructions.
- Live panel update controls and dashboard keys `c` (check) and `u` (update with confirmation).

### Changed

- `pacer update --check --json` reports current/latest versions and installed plugin status without installing anything.

## [0.1.20] - 2026-10-14

### Fixed

- Marketplace installs open the pacer terminal again. 0.1.19 looked for an Orca session id that the plugin worker never has, so the dashboard never opened; it now keys on the Orca app process.

### Changed

- The marketplace setup panel always lists the manual setup commands (install script, `pacer setup`, `pacer dashboard`) under "Setup not finishing?", and opens them after two minutes. Failure notifications point there.
- If Orca can't open the pacer terminal, the plugin now says pacer is running and how to open the dashboard, instead of reporting that pacer couldn't start.

## [0.1.19] - 2026-10-13

### Added

- `pacer dashboard`: live terminal budgets, ranked executors, attention groups and tasks, with keyboard delegation, retry, stop, focus, dismiss, blocking and strategy switching.

### Changed

- Marketplace installs open the dashboard in a **pacer** terminal once per Orca session instead of requiring a manual development-folder handoff. The sidebar folder is still prepared as an optional alternative.
- The static bootstrap panel shows installation progress and elapsed time, dashboard reopening instructions and collapsed sidebar setup steps.

## [0.1.18] - 2026-10-13

### Changed

- `pacer update` refreshes the managed Orca plugin folder.
- The marketplace setup panel shows an activity indicator with elapsed time, and a hint to check the install after two minutes.

### Docs

- Explain how to get marketplace and development-folder plugin updates.

## [0.1.17] - 2026-10-13

### Fixed

- Marketplace installs no longer modify Orca's integrity-checked plugin folder.

### Changed

- A static bootstrap panel and persisted progress notifications install and start pacer, prepare the managed development folder automatically, then show the one-time Orca settings steps for the live budget panel.
- `pacer plugin install` writes a versioned marker and prints the one-time Orca steps; `pacer plugin status` reports marketplace and development copies.

## [0.1.16] - 2026-10-13

### Added

- The Orca plugin installs pacer itself: it downloads the checksum-verified binary for its own version, creates a starter strategy and installs the login service, then keeps the service running and the binary in step with the plugin.
- A live setup checklist in the plugin (install, start, connect) and a one-click **Connect my agents** button, backed by the new `pacer setup` command. Agent configuration is only changed after that click.

### Fixed

- Orca workers stuck on a provider's "model at capacity" message are resent the task with backoff and then handed to the next executor; workers idle without progress are nudged, then failed.

## [0.1.15] - 2026-10-13

### Added

- First public release: Apache-2.0 license, community policies, contribution guidance, GitHub templates, user documentation, design system and roadmap.
- Release pipeline: binaries for macOS and Linux on GitHub Releases with checksums and build provenance, `install.sh`, npm (`@lamtuanvu/pacer`) and Homebrew (`lamtuanvu/tap/pacer`).
- Orca plugin published as `lamtuanvu.pacer`, installable from the pacer repository as a marketplace source.

### Changed

- `pacer update` refreshes agent integrations, and points npm and Homebrew installs to their package manager.
- Install summaries report Claude MCP changes.

## [0.1.14] - 2026-10-13

- Made the CLI and installed skill the primary agent interface, with optional MCP.
- Cleared resolved Needs attention cards and added task-session focus actions.

## [0.1.13] - 2026-10-13

- Added per-task current/new/auto worktree placement with safety vetoes.

## [0.1.12] - 2026-10-13

- Fixed acceptance pipeline failure handling, needs-review outcomes, duplicate retries and requested-executor fallback.

## [0.1.11] - 2026-10-13

- Fixed notification level control without unsupported panel settings calls.

## [0.1.10] - 2026-10-12

- Fixed agy launch arguments, broken-executor fallback, attention lifecycle and Orca coordinator recovery.

## [0.1.10-hotfix.1] - 2026-10-12

- Published each task alert once to prevent notification storms.

## [0.1.9] - 2026-10-12

- Showed unchanged panel snapshots as updated rather than stale.

## [0.1.8] - 2026-10-12

- Added launchd/systemd service management and restart on update.

## [0.1.7] - 2026-10-12

- Opened a pacer console automatically in the focused Orca worktree.

## [0.1.6] - 2026-10-12

- Added agent-built strategies through MCP tools, CLI commands and the panel builder.

## [0.1.5] - 2026-10-12

- Made panel action buttons equal in height.

## [0.1.4] - 2026-10-12

- Redesigned the Orca budget panel.

## [0.1.3] - 2026-10-12

- Refused release builds with stale generated plugin assets.

## [0.1.2] - 2026-10-12

- Added the Orca plugin, console and brain link.

## [0.1.1] - 2026-10-12

- Added guard event IDs for decision feedback.

## [0.1.0] - 2026-10-12

- Established budget readers, active-hour pacing, routing, task delegation and planner integrations.
- Added the CLI/MCP interfaces, classifiers, benchmarks and checksum-based release build/update tooling.
