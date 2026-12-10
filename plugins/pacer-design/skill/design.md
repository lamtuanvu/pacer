# Design on pacer's canvas

Use this when the person asks you to design screens, pages or components and wants to see them, compare options and comment on them. The work happens on a canvas project: a folder with a `canvas.json` index, one HTML file per board, and a design system under `system/`.

## How to run the commands

Every step below gives the CLI line first and its MCP equivalent after it. Use whichever your session has. The canvas commands and tools are available to a delegated agent and to a planner. The design plugin's tools (the `x` command with the plugin name, and the plugin's MCP tools) are different: a delegated agent does not have them, and a planner session has them only when the person opted in (turning on the design kind does that). Do not assume them. If a call to one is refused or the tool is missing, work without them as the step says, and tell the person (or the planner that delegated you) which tool was missing so they can enable it or run it for you. Never skip a step silently because a tool failed.

What needs someone else, by role. A delegated agent cannot start a check on demand and does not have the plugin tools (checks still run by themselves when a board file changes); a planner session has the tools only after the person opted in and may start a check. Only the person turns the design kind on, opens the canvas so a renderer exists, overrides a blocking finding, approves a board or resolves a thread. When a step needs one of them, say so in your reply and carry on with what you can do.

Do not rely on `--help` for the canvas commands. The lines below spell out every flag you need. Add `--json` to any canvas command when you want to parse the output. Reply text that starts with a dash goes after a bare `--`.

## 1. Open or create the project and attach

- Open an existing project folder: `pacer canvas open <folder>`, MCP `canvas_project_open`.
- Start a new one in a folder with no `canvas.json`: `pacer canvas create <folder> --name <name>`, MCP `canvas_project_create`.
- A project is checked only when its `canvas.json` names the design kind. After `canvas create`, open `canvas.json` and add `"kind": "design"` next to `"name"`; keep every other field. (`system-init`, step 2, adds it when it is missing, so a project that went through it already has it.) Without the kind the canvas says "Checks don't apply to this project" and nothing is checked, so do not skip this.
- The result carries the project id (`cnv_...`). Read the state again whenever you need it: `pacer canvas show <id>`, MCP `canvas_get`. Its `rev` is the `expect_rev` the MCP `canvas_board_set` and `canvas_board_add` take.
- Attach, so the person's comments reach you: `pacer canvas attach <id>`, MCP `canvas_attach`. It prints a lease. Keep the lease to yourself and pass it to every wait, reply and comment listing. A lease lapses after 60 seconds without renewal. When your work between waits runs longer, renew it: `pacer canvas attach <id> --lease <lease>`, MCP `canvas_attach` with `lease`.

## 2. Read the design system, or create one first

- Read it: `pacer x pacer-design system-read --project <id>`, MCP `plugin__pacer-design__system-read`. It returns the tokens, the components (each with an example file under `system/components/`) and the rules text, or `system: null` when the project has none.
- When there is none, create a starter: `pacer x pacer-design system-init --project <id> --mode create`, MCP `plugin__pacer-design__system-init`. To use what the repository already has, pass `--mode import --from <token file>` or `--mode extract --from <folder>` instead. Ask the person which they want when it is not clear. Never overwrite an existing system unless the person asks; `--force` is for that.
- If these tools are not available to you, read `system/tokens.css`, the files under `system/components/` and `system/RULES.md` straight from the project folder when you can, and tell the person or the planner that the design plugin tools were missing. Do not invent a system in their place.

## 3. Explore two or three variants

Add every board with a command, never by editing the `boards` list in `canvas.json`: write the board's HTML file in the project folder, then `pacer canvas board add <id> <board> <file> --title <title>`, MCP `canvas_board_add` with `file` and `title`. It sizes and places the board for you and starts it as a draft. Change a board later with `board set`.

For an open design question, draw two or three variants as separate boards rather than one. Add each with `--variant-of <first-board>` (MCP `canvas_board_add` with `variant_of`), or mark an existing board with `pacer canvas board set <id> <board> --variant-of <first-board>`, MCP `canvas_board_set` with `variant_of`. Give each a title the person can tell apart; change one with `pacer canvas board set <id> <board> --title <title>`, MCP `canvas_board_set` with `title`. When the request is narrow ("fix the spacing on this card"), one board is right.

## 4. Board rules

- A board is one standard HTML file in the project folder. No framework build step, no script that fetches anything.
- Local assets only. No network references: no remote fonts, images, scripts or stylesheets. The checks and the screenshot run with no network, and a board that needs one is wrong.
- Colours, type, spacing, radii and shadows come from the tokens, through `system/tokens.css` (`<link rel="stylesheet" href="system/tokens.css">`). Do not write raw values the system has a token for.
- Build with the components in `system/components/`: copy their markup and link their stylesheets rather than restyling the same thing.
- Design the empty, loading and error states too, as extra boards or variants, when the screen has them.
- Set a viewport when the screen is for one size: `--viewport phone` when you add the board, or `pacer canvas board set <id> <board> --viewport phone`, MCP `canvas_board_set` with `viewport` (phone, tablet or desktop).

## 5. Check your own work

Checks run by themselves: pacer checks a board a few seconds after its file changes, for every role. You do not start them. Who may start one on demand is limited: a delegated agent cannot run `pacer canvas check <id> --board <board>`, MCP `canvas_check_run`, and is refused if it tries (the person or a planner session can run it; ask them if you need a check right now). Everyone reads the result the same way.

For each board, before anyone sees it as ready:

1. Look at it: `pacer canvas screenshot <id> <board>`, MCP `canvas_board_screenshot`. It prints a PNG path; read the image. Use `--theme dark` for the dark theme and `--viewport <w>x<h>` for another size.
2. Read the findings: `pacer canvas findings <id> --board <board>`, MCP `canvas_findings`. Add `--severity block` to see only the blocking ones. A board that changed since its last check has no findings until the automatic check finishes, so after you edit, wait about ten seconds and read again; an empty answer straight after an edit means not checked yet, not clean. A planner session or the person may run `pacer canvas check <id> --board <board>` (MCP `canvas_check_run`) instead of waiting. A delegated agent only waits and reads again.
3. Fix every `block` finding, edit, and let the automatic check run again. A `warn` is a judgment call: fix it or say in your reply why you did not.
   - "Not verified: no renderer" and "Not verified: report truncated" are `block` findings too, and editing does not clear them. No renderer means no canvas page is open and no browser could be started. This step needs the person: ask them to open the canvas in the app (or in a browser) so one exists, and read the findings again after it opens. Only the person can override a block; you never do. Do not report the board clean, do not mark it ready, and do not loop on the findings. For a truncated report, simplify the board (fewer elements) and wait for the next automatic check.
4. Critique the board with the rubric: `pacer x pacer-design critique-rubric`, MCP `plugin__pacer-design__critique-rubric`. Score each area, fix anything below 3. Without the tool, apply the same eight areas from memory: hierarchy, spacing rhythm, alignment, contrast and states, density, copy, consistency with the system, empty, loading and error states.

## 6. Mark the board ready

Only when no `block` finding is open: `pacer canvas board set <id> <board> --status ready`, MCP `canvas_board_set` with `status` set to `ready`. The canvas refuses `ready` while a `block` finding is open; fix the finding. Do not try to override it: only the person can. Do not set `approved`; that is the person's.

## 7. End every round by waiting

After you set boards ready, or after you answer comments, end the round with `pacer canvas wait <id> --lease <lease> --timeout 240`, MCP `canvas_comments_wait` with `timeout_s` 240. The default is 600 seconds, which can outlast your shell's limit, so always pass a shorter one. It returns the person's comments as threads and a `hand_over` value. The person's comments reach you only while you wait.

A wait also returns when the person approves one of your boards: `approved` names them (the CLI prints `approved: <board>`); stop as in step 9. After every timeout, look at the boards: `pacer canvas boards <id>`, MCP `canvas_get`. If a board is `approved`, or none of your boards is waiting for the person any more (set back to draft or removed), stop as in step 9; otherwise wait again.

On receipt, before you edit, confirm the comments so they are not delivered twice: `pacer canvas comments <id> --lease <lease>`, MCP `canvas_comments_list` with `lease`. Comments you do not confirm come back on the next wait; to confirm them there, pass the `hand_over` back: `pacer canvas wait <id> --lease <lease> --confirm <hand_over> --timeout 240`, MCP `canvas_comments_wait` with `confirm`. List the open threads for a board with `pacer canvas comments <id> --board <board> --state open`.

### After approval

Once the person has approved a board, render it and hand it off. First `pacer canvas check <id> --board <board>`, MCP `canvas_check_run` with `board`: it renders the board in both themes through a page that shows the project's canvas, so ask the person to open the canvas if the findings say render.unverified. Then `pacer x pacer-design handoff --project <id> --boards <board>`, MCP `plugin__pacer-design__handoff`, writes `handoff/<board>.md` (a build brief) and `handoff/<board>.accept.json` (measurable acceptance points). A board a person has not approved is refused, and so is a call that covers more than 12 boards; with no current render it answers no_renderer, which means to run the check again.

When you have built a screen from the handoff and it runs on this machine, check it against the board: `pacer x pacer-design verify --project <id> --board <board> --url http://127.0.0.1:<port>/`, MCP `plugin__pacer-design__verify`. pacer loads only `http://127.0.0.1:<port>/`, `http://[::1]:<port>/` and `http://localhost:<port>/` addresses (never a port pacer itself uses), in its own browser, and the page may not leave them. It compares the acceptance points of the handoff and returns the differences (missing elements, style and text; `differences` names each element the way a person would, such as `button "Sign up"`) and two pictures, the built screen and the board. If the board changed after the handoff it answers conflict: run handoff again. After `pacer canvas build`, the handoff is on the build run's branch only: in the run's own worktree verify finds it as is; from anywhere else (the planner, or the person's checkout) add `--run <run id>` (MCP input `run`) so verify reads that run's worktree. Verification never changes your code and never marks anything reviewed; fix the differences yourself and verify again.

Starting the build is the person's step, `pacer canvas build <id> <board>...`, never yours: it carries the project folder as it is on disk (no commit needed) and hands off the approved boards onto the run's own branch (the person's checkout is not changed) and starts a workflow run whose brief names the handoff files and the verify command. The handoff files are in the run's worktrees, not in the person's folder; a verify an agent runs from the run's worktree on a board it did not change shows on the person's board, labelled as that task's agent, never as the person's. To verify from the person's checkout or as the planner after a build, add `--run <run id>` so verify reads the run's worktree. An agent that builds from that run is delegated and may hold no plugin tools, so it may lack MCP `plugin__pacer-design__verify` without a work grant. It does not skip the check and does not claim the screen matches: it states in its result that verify needs the planner or the person, with the board and the address the screen runs on, and the planner or person runs it.

## 8. Answer each comment

For each thread, change the board, let it be checked and read the findings as in step 5, then:

1. Reply with what you changed, or why you did not: `pacer canvas reply <thread> <text> --lease <lease>`, MCP `canvas_comment_reply`.
2. Read the board's current revision hash: `pacer canvas board get <id> <board>`, MCP `canvas_get` with `board`.
3. Mark the thread addressed with that revision: `pacer canvas addressed <thread> --revision <hash>`, MCP `canvas_comment_addressed`. Only the person resolves or reopens a thread.

Then wait again, as in step 7.

## 9. Stop

Stop when a board shows `approved` in `pacer canvas boards <id>` (MCP `canvas_get`), when none of your boards is waiting for the person any more, or when the person says they are done. Then give the person a short summary: the boards, what is ready, and any `warn` or "Not verified" finding still open.
