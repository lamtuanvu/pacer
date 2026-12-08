# The pacer app

The pacer app is a browser interface for budgets, delegated work and configuration.
It is served by `pacer serve` at `http://127.0.0.1:4317/app/`, with its files
embedded in the pacer binary. It uses the same [2.x compatibility API](protocol-v2.md) as other
pacer clients. Protocol [3.0](protocol.md) is current; `/v2` remains available for one pacer minor release. The app consumes the read model during this overlap.

## Workspace reads

Task-owned session tabs use the full task title, compact title or goal, with the
executor name as fallback. Additional agent tabs combine the owning task title
with the executor and session ordinal. Open tabs update as task data arrives;
tooltips and close controls use the same name.

Workspace's Overview, Changes and Notes tabs stay visible while task details
scroll. On phones they sit below the current header height and above the bottom
navigation. The stacked task list and session share the remaining phone height,
so task tabs are also visible on entry, before scrolling or moving keyboard focus.
Switch tabs by pointer or use Left/Right and Home/End with a tab focused.

Long active-panel identities ellipsize within the header; hover the identity or
metadata for its full text. Status pills remain fully visible in both themes.

The per-task workbench (`#/workspace?task=<id>`) opens from a task on Dispatch or
Tasks. It loads that task's details once; task events refresh those details after
a short debounce. Open session panels retain their output stream.
The task page (`#/tasks/<id>`) also follows events rather than polling task details.
Task pages show the complete display title, with a copy-ID button in the breadcrumb.
Primary task links on Dispatch and Tasks open the selected workspace in every state. The secondary **Task history** link retains the complete task report and diagnostic routes. Queued tasks show the service-recorded waiting reason and next step, then automatically follow the session when it becomes available. No queue position or ETA is inferred. Completed work shows its result and checks; failures offer recovery. Stopped tasks stay labelled stopped. Unknown metrics are unavailable rather than zero.
In live agent sessions, every attached window can type once its terminal has focus.
The PTY size follows the window that most recently typed or gained focus, and the
status names who typed last and when pacer delivered an answer or message. **Hand back** asks to confirm, then ends a takeover session and sends the
task to review. Ctrl-] moves focus out of the terminal, after which app shortcuts work again. **Take over** appears only for a headless run or a session started by an older pacer. Sessions started by an older pacer keep the earlier flow until they
end: they open watching read-only with explicit secondary **Take control**,
followers retain authoritative PTY dimensions, normal-size text and scrolling, and
**Hand back** releases input without clearing output or reclaiming it on reconnect.
Hidden panels never fit or resize the PTY. Terminal surfaces share a dark palette
in both app themes, including ANSI colors and a contrast floor for agent text.
The toolbar uses quiet handback and danger **Stop task** icons. Running
cards name the agent and recorded phase and show up to two meaningful output lines,
omitting echoed instructions and shortening home and temporary paths.
Task file summaries distinguish unavailable changes from a measured empty diff: unavailable
changes show no added/removed line totals, while measured zero counts remain visible.
The shared page-control worker checks for remote actions every ten seconds.

## Open the app

With the background service installed and running:

```sh
pacer open
```

When Orca is running, the app opens in an Orca browser tab; otherwise it opens
in your default browser. `pacer open --browser` always uses the default browser.
A browser that was not opened by `pacer open` has no session and shows
"Session ended"; run `pacer open` again to sign it in.

If you have not installed the service, run `pacer service install` first.
Alternatively, keep `pacer serve` running in a terminal. `pacer open` requires
a running daemon; it does not start one.

To open a particular screen, use, for example, `pacer open sessions` or
`pacer open settings`. Pages use bookmarkable hash routes such as `#/`,
`#/review`, `#/review/<id>` for tasks waiting for review, `#/sessions` and
`#/sessions/<id>` and `#/setup`; bookmarks require an active browser session. Old app routes
(`#/tasks`, `#/tasks/<id>`,
`#/executors`, `#/executors/add`, `#/accounts`, `#/strategy` and `#/hosts`) no longer redirect to their replacement screens. They fall back to
the Dispatch home (`#/`), as do other unknown or malformed hashes. `#/overview`
redirects to `#/` and keeps its `repo` and `scope` query. Incomplete setup
redirects work screens to Setup; Settings stays reachable.

`pacer open --print` prints a sign-in URL instead of opening the browser.
Open it within 60 seconds; it works once. Treat it as a credential and do not
share it. Run `pacer open` again if it expires or has already been used.

`pacer open --logout` signs out all browser sessions. Settings also shows this
command under Sign out; run it in a terminal.

## Read freshness

When the desktop loses contact with the local service, the open terminal and
loaded changes stay visible. After contact returns, the desktop can reuse its
signed-in session with the same service. If the service restarted and the
session expired, the desktop signs in again.

Returning to a screen within two seconds can reuse its last successful read.
Screens sharing the same service connection also share identical in-flight reads.
Changed task/configuration events, reconnects and explicit refreshes request new
data; a failed refresh keeps the last visible result and reports the error.
Connections keep separate results, and unused query history is bounded.

Repository branch choices are cached by the service for at most two seconds
between reads, so a branch created outside pacer can take another read after that
interval to appear. This picker cache does not replace the repository and working
tree checks performed when starting work.

## Screens

| Screen | What you can do |
| --- | --- |
| Setup | Complete required steps, connect agents with a file preview and consent, add an executor, try or skip a first delegation. |
| Dispatch | Start a new task, check the planner budget and where the next task goes, read the period's figures (Today, 7 days or 30 days), see where the tokens went, act on what needs you, follow live dispatch, and start an interactive session. The figures come from task insights; with an older service the strip says so instead of showing numbers. |
| Tasks | Browse running tasks, tasks waiting for review and paginated history; delegate, stop, retry or dismiss work. Back from a task restores the list’s scroll position. |
| Task detail | Follow the live log, inspect the diff and untracked files, accept or reject with a note, retry or stop. |
| Assistant | Read and continue the chat the assistant sheet shows, find and switch chats, copy one. See [the assistant guide](assistant.md#chats-and-the-full-view). |
| Executors | Inspect availability and reasons, block or unblock, test endpoints and remove executors. |
| Add executor | Choose an agent and account; for a model endpoint, enter connection details, discover models and test. Endpoint Ready state requires a passing test. After success, **OK** clears setup and returns to Executors; **Add another executor** resets all choices and starts at agent selection. |
| Accounts & budgets | Inspect usage windows, resets, freshness, sign-in state and endpoint details; add or remove accounts. |
| Dispatcher | See the selected planner, decision ladder and task preview; switch saved global profiles; edit task-kind eligibility rules and repository overrides. |
| Hosts | Add, check and remove remote hosts. |
| Settings | Change the planner, notifications and integrations; check and apply updates, inspect versions and find the sign-out command. |

Headless runs in the Session view show “This run is headless — Take over to work
in it live” with a prominent **Take over** button. Watch-elsewhere options and the
attach command appear only for live or recorded terminal sessions.
The task overview shows a bounded, read-only terminal preview for built-in
interactive sessions, using the raw session stream and its authoritative size.
Text stays at its normal font size in a scrollable viewport, including on narrow
screens. Focus the output region to scroll with the keyboard. It never takes
control or resizes the agent, and reconnects after interruptions.
Headless runs keep a plain output tail; failed checks show their acceptance
output. Orca sessions link through the workspace to Orca.

Opening a running task in the Session view focuses its live Pacer terminal, and
keystrokes go to the agent. Ctrl-] moves focus out of the terminal. On a session
started by an older pacer, the view takes control when no other viewer holds it.
If another viewer is driving, the app opens in watching mode and offers
**Take control** with a confirmation. Releasing control keeps the current view
read-only until you take control again.
When a running session predates the service support window, a compact **Reopen to update** notice stays above its terminal. The task view offers **Create a new task** to start fresh work on the current service; the standalone terminal view offers **Open a new terminal** in the same folder. The old session keeps running. Both actions are reachable by Tab before the terminal input.
Links in the built-in terminal open web pages or workspace files. Code opens at
the linked line; Markdown and HTML open on Source, with Preview one tab away.
HTML preview is static and isolated from the app, and lists the scripts and
external requests it blocked. Ctrl/⌘-click follows links while you control
the terminal; watching viewers can click directly. The terminal stays connected:
when the session area is at least 1100 px wide the viewer opens in a pane
beside it, otherwise it takes the terminal's place (a full sheet on narrow
screens). ⌘F/Ctrl+F searches the whole file, and Enter/Shift+Enter step
through matches. Esc closes search first, then the viewer, and returns focus to
the terminal. While you have control, opening or closing the pane resizes the
agent's terminal to fit, so its screen redraws.

Account sign-in still happens in a terminal: the app shows the command to copy
and refreshes the sign-in state. Setup explains the login service inline; **Install service** confirms that consent. Connecting an agent, or changing the planner with integrations, shows
the affected files and undo command before asking you to confirm.

The app refreshes from live events. If the daemon disconnects, it keeps the
current page content and shows “pacer isn't responding. Retrying…”. It refreshes
when the connection returns. Unsent form drafts are kept in the tab's
`sessionStorage`; endpoint keys are not retained there.

## Guided setup

Setup shows five steps in a left rail: choose a planner, install the background
service, connect the planner, choose executor priority, and try an optional first
task. Only the current step appears in the right panel. Actions refresh the
checklist and advance in place; the Setup route stays open. **Change** returns to
planner selection without connecting integrations until the connection step.

The connection card explains additions and edits in plain words. **Show the files**
reveals technical paths and the undo command before consent. Tab into each long
preview and use the Left and Right Arrow keys to scroll its full text horizontally.
**Skip for now** leaves
connection pending, with a return action in the rail. Restart open planner sessions
after connecting. Executor checkboxes enable or block work, and arrow buttons save
priority. **Looks right** confirms the list; an empty list offers the existing
terminal add-executor flow while keeping Setup open.

The first task shows its chosen executor, progress, diff, and **Accept and finish**
or **Reject** inline. **Skip for now** records that the optional exercise was skipped.
Provider sign-in commands remain in a disclosure with a copy action. Errors appear
under the current action. Until pacer is ready, Home offers **Continue setup**;
banner dismissal lasts until the pending recommended items change.

## Needs you and Tasks

Dispatch starts with Scope and Inspector closed. Open either from the title-bar panel toggles; each window remembers its own choices across navigation and reloads. With no task selected, Inspector offers the most recently updated running task in the current repository scope as a link to its details.

Dispatch follows the canvas board. Its header holds the page title with a live line
(connected agents and the last update), the period switch (Today, 7 days or 30
days; 7 days by default, shown only when the service has task insights), one
"All repos · N" button that opens the repository menu, and New task, which opens
the New task composer (shortcut D). Below it:
Planner budget and Next task goes to in one split section (the planner's pace, its
week caption with the 5-hour window when its account reports one, the next agent,
the chain after it ending in the queue, and the active strategy); the period at a
glance (root tasks handled against the previous period with today's count, tokens
spent per root task, ran outside the planner, and accepted first try), labelled
"This week" for the rolling 7 days; Where the tokens went beside Needs you; Live
dispatch; then Start work, which stays until the New task composer can start
interactive sessions. In the token spread the configured planner is labelled
planner and every other agent executor; the planner's own tokens are stated as not
measured yet. The figures come from `insights.summary`. A figure pacer has not measured
is left out: tokens need a measured or partial reading (partial is shown as a lower
bound), and "ran outside the planner" needs planner coverage. Without the operation,
the strip says the figures need a newer service.
Needs you shows compact cards (bad before warn, then blocked, problems and
decisions, oldest first), one per root task: a glyph, the title, one caption line
and one action, the primary one for a task failure (problems with executors, hosts
or setup keep a secondary action). The standalone Needs you page shows both actions. Needs you and Live dispatch show
five cards per page, with
Previous/Next navigation once there is more than one page. Repository changes reset
scoped lists to their first page. Narrow layouts lead with Needs you and Live
dispatch, then the planner, executors and figures. Agent capacity lives in
Settings › Executors. The standalone Needs you page retains its full actionable
queue.

**Needs you** contains actionable questions, failures, incomplete work and explicit
human review requests, alongside existing account, setup and service problems.
Items follow the service order: blocked items, problems, then decisions, oldest
first within each group. Repository filters narrow work, not shared budgets.
Dismissed and snoozed items stay hidden. Web, tray and TUI use the same reasons
and counts. Ordinary completed runs never escalate merely because no verdict
was recorded, including planner-delegated work after ten minutes.

**Tasks** contains running work and paginated execution history. Each row names the agent, account and model behind the task, as text beside its status (the attempt in flight while running, else the latest one). Open a finished
run to see its result, checks, changes and delivery information before the
collapsed executor transcript. Selecting any task opens it beside a compact task
navigator. The main Tasks link, the task header's Tasks link and browser history
return to the full list; the repository filter and list position are retained.
Attention actions in the native tray open the same task detail route.
Task-detail file counts include both tracked changes and new, untracked files.
Live events wake connected clients after the service persists them; polling still
recovers changes written by another process.
The tray planner header keeps its caption and mode visible at narrow widths; the
pace label truncates first, with the full status available in its tooltip. Below
340px, the four task-count columns fit their full captions with compact insets,
and footer actions use two rows so labels, shortcut hints and controls remain
visible; the More menu stays above the footer and scrolls within short windows,
even with a long expanded strategy list. Large count values ellipsize when space
is tight; count links keep the exact value in their accessible name and tooltip.
A workspace terminal accepts typing once you focus it; it does not take focus when the workspace opens. On a session started by an older pacer, the workspace watches output read-only, **Take control** is an explicit secondary action and **Hand back** releases control. On a takeover session, **Hand back** asks to confirm, then ends the session and sends the task to review. **Stop task** keeps recorded output and changes. Questions sent by the agent appear in the workspace, including while work is running or waiting to start and after an open result settles. `?tab=answer` focuses the answer box. The shared sender marks a question read only after delivery; held answers leave it open. Legacy `pacer ask` questions keep their separate task-answer flow. The workspace's **Messages** tab holds the task thread, with an unread badge, a composer that offers **Answer** while a question is open, and stalled or hand-back notices; `#/workspace?task=<id>&panel=messages` opens it, and the task page links there when a conversation stalls or messages are unread. A task a person started that runs as managed work keeps **Answer**, **Accept**, **Reject** and **Send back**; without a session to continue, they fall back to the matching `dispatch.*` steps. Execution status and quality verdict are separate:
a run can be Completed with Outcome not recorded. Accepted does not mean merged;
Pacer shows Integration not recorded unless integration is independently known.
Existing verdicts do not identify the reviewer, so they are labelled Accepted.

Planners should record a verdict after actually reviewing a result. When a human
decision is needed instead, use `pacer task request-review <id> --note "<concern>"`
or MCP `task_request_review`. The note explains the specific decision. Explicit
requests offer **Mark accepted**, **Send back**, and **Reject result** in detail.
Failed checks and incomplete results expose recovery actions. Ordinary completed
runs keep verdict recording optional. Mixed attention has no bulk accept action.

Acceptance records a verdict only; integrate branches separately. Send back needs
a note. A local task with a resumable session continues in that session with the
note, after the same project policy admission as a new attempt; otherwise it creates
a linked retry on the same executor. Retry on another executor
also creates a linked attempt. Concurrent mutations report a conflict and refresh
the result rather than overwriting another client's decision.

Historical unreviewed completions remain in Tasks without fabricated verdicts or
dismissals. Their retention eligibility is unchanged. Legacy review/session links
open the corresponding Needs you or task destination. Older services cannot create
explicit requests; missing-verdict reviews for known ordinary completions are
suppressed conservatively while failures and other actionable items remain.

## Security model

The app is local to one OS user and daemon. The server binds to loopback only;
remote browser access is not supported. Requests must use the loopback host and
port. Browser changes also require a matching Origin and an app-specific header;
cross-site requests are refused and CORS is not enabled.

`pacer open` exchanges a short-lived, one-time code for an HttpOnly,
SameSite=Strict cookie session. Sessions last 30 days and are refreshed on use.
Only hashes of codes and sessions are stored, in files with permissions `0600`
under `PACER_HOME/app`. The app uses same-origin assets and a restrictive Content
Security Policy. CLI and other bearer-token clients keep their existing access.

Account responses do not expose account emails, keys or tokens. Endpoint key
fields hide the entered value; keys are submitted to the daemon for storage and
are not saved as form drafts. See the [protocol](protocol.md) for the browser
access checks.

## Troubleshooting

### Session ended

When the app says “Session ended. Run `pacer open`.”, run that command to get a
new sign-in link. An old sign-in URL cannot be reused. If you signed out with
`--logout`, every browser session needs to sign in again.

### Daemon not running

If `pacer open` says “pacer isn't running”, run `pacer service status` to inspect
the service, then `pacer service install` to install or refresh it. For a
foreground session, run `pacer serve` in another terminal and leave it running.
Then retry `pacer open`. It does not start a foreground server automatically.

### Port in use

The default port is 4317. If `pacer serve` cannot bind because it is already in
use, check whether an existing pacer service is running before starting another
daemon. If it is pacer, use `pacer open` with that service.

For a conflict with another application, choose a free port and use it for both
the daemon and the opener:

```sh
PACER_PORT=4318 pacer serve
# In another terminal:
PACER_PORT=4318 pacer open
```

For the background service, install it with the chosen port using
`PACER_PORT=4318 pacer service install`, then use the same `PACER_PORT` with
`pacer open`. Do not run both a foreground daemon and the service on the same
port.

## Client compatibility

Console commands and TUI actions use v3 operations. The TUI hides actions
missing from `hello.ops`. Task sessions use the session API. `/state`,
`/console/*`, `/link` and the unversioned `/events` route are removed.
Internal probes and the app use `/v3/snapshot`; `/v2/snapshot` remains only for protocol 2 clients during the one-minor overlap.


`pacer status --line` adds `▸<running> ⚑<attention>` from the service counts.
It waits up to 300 ms, then uses local budget data without counts. When the
service is unavailable and the stored snapshot is over 120 seconds old, it
prints `pacer not running · pacer serve`.

The **Delegate** dialog starts with the active repository filter, an unfinished draft’s repository, or the last repository successfully used in the dialog. It remembers the last used repository across app restarts. Choose an optional **Kind** to guide routing; the preview updates with the goal, repository and kind and shows the next executor. Submit with **Cmd+Enter** (or **Ctrl+Enter**).

Dropdowns in Start work, Delegate, Settings and retry/review use the same picker. Click or press an arrow key to open it; use arrows, Home/End and Enter to choose, or Escape to close. Longer lists offer a search box. Unavailable choices show a reason and cannot be selected. Start work aligns repository with agent/account and workspace with base branch; it defaults to a new worktree, leaving uncommitted changes in the original checkout. Attach files opens the system file picker, while paste and drop remain available.

Collapsing a terminal split returns keyboard focus to the retained tab and keeps both shells open. If session changes cannot be loaded, Changes shows the existing friendly error without an empty-file count or a “No changes” success state.

Task labels use an explicit delegation `title` when provided. Otherwise, pacer
uses the first sentence or line of the goal, strips Markdown formatting, and
shortens it to about 80 characters at a word boundary. Unfinished trailing bracket
groups are omitted. The full execution goal remains in the brief. Selecting a task
keeps the Sessions navigator, its loaded history and scroll position in place.

The Tasks list keeps its selected-task card inside the content area, after the
Activity bar, rather than opening Scope and Inspector beside it. The card shows
linked work, notes and recent activity. At tablet widths it reflows below the
list, preserving readable task titles. Local task hosts are labelled Local Mac.

New task repository choices show a repository icon, label and current base branch.
The composer accepts new attachments up to 10 MB per file. Tasks submitted by the
composer let the planner split work, with at most three concurrent descendants
and no deadline. Branch names remain assigned by the service at launch; the UI
shows that limitation. Acceptance checks are user supplied until the service
exposes repository defaults; Review is not offered as a task kind because the
service does not accept it.


## New task

The initial composer asks for the outcome, repository and success checks, then **Start task**. Tasks default to a new isolated worktree. **Advanced options** retains workspace, base branch, kind, agent and parallel-agent limit choices (default three); drafts keep these choices across reloads. Attachments, file mentions and issue import remain available.

Enabled command checks become the acceptance command and must pass before successful completion. Text checks become instructions in the brief. With no commands configured, the UI makes no automatic verification promise. The route preview names the likely agent, with fallback and budget information under **Routing details**. Unavailable agents are omitted from fallback suggestions. Preview details do not block submission.

Successful creation opens the exact returned task workspace immediately. Submission is deduplicated while pending and retries retain the request ID. On failure the draft remains and focus returns to the outcome field.
