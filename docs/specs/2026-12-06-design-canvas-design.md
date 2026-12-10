# Design canvas: design tools, skill and workflow for any agent harness

Status: proposed 2026-12-06, awaiting the maintainer's approval. Nothing is built.
Decision record: ADR 0033 (to be written with the first implementation PR).
Builds on: [plugin web surfaces and work capabilities](2026-10-31-plugin-web-surfaces-and-work-capabilities-design.md) (ADR 0016, unbuilt; this design builds its plugin tool and command part and reuses its isolation layers), [workflow frame](2026-11-19-workflow-frame-design.md) (ADR 0029, shipped), [agent messaging](2026-10-28-agent-messaging-design.md).

Governance: P1–P4, P13, P14, ARCH-1/2, ARCH-8, ARCH-9, ARCH-12, ARCH-14, ARCH-16, API-5, SEC-3, SEC-4, SEC-5, SEC-7, UI-1 to UI-28, CT-11, REPO-10.

## Intent

The maintainer designs with Claude Design today. It works only with Claude, and they now use several agent harnesses (Claude Code, Codex, Cursor, OpenCode). They want the same kind of capability owned by pacer: any agent gets design tools, a design skill and a design workflow, the result appears on a canvas in the pacer app, and the person previews it and comments directly on it.

The maintainer's priorities, in their words: high quality of the feature matters most; existing pacer designs do not bind this one, and a redesign is acceptable where the feature needs it.

## Goals

- G1. Harness independence. Every step works with any agent pacer supports. Nothing depends on a Claude-only service, format or tool.
- G2. A live canvas in the pacer app: boards appear and update as an agent writes them, with pan and zoom, variants side by side, and a working preview of each board.
- G3. Comments pinned on the canvas, on a board or on one element of it, reach the agent that owns the work, and the agent's reply and revision come back to the same thread.
- G4. Quality comes from the tools. The design system, automated checks, a self-check by screenshot and a critique step hold the result to a standard whichever agent produced it.
- G5. A design system is a first-class part of a project. Where product code already has one, the code stays the source and the project's copy is generated from it and checked for freshness, so boards and code never drift apart unnoticed.
- G6. Main way in: the person works in their own harness, and that session uses pacer's tools and skill. Second way in: start design work from the pacer app, routed and paced like other work.
- G7. A design project (boards, index, design system) is plain files that any tool can read, with no proprietary format. Comment threads are kept by the service and included in an export.

## Non-goals

- Dragging, resizing or restyling elements by hand on the canvas. Version 1 changes boards through agents; small direct edits are a follow-up.
- Several people commenting on one canvas at the same time over the network, or share links. Export as a static folder is included.
- Figma import or export. Import of a Claude Design canvas (`.dc.html`) is a follow-up, not version 1.
- Projects on SSH hosts or paired machines. Version 1 is local.
- A model call made by pacer or by the plugin. Agents do the design and the critique; pacer supplies tools, checks and routing.
- The sandboxed plugin web surface from ADR 0016. The canvas is first-party app code and does not need it.

## Anti-goals (failure even if it works)

- The result is only good when one particular agent is used.
- A board preview can read pacer data, call the service or act as the app.
- A comment is lost, or silently never reaches an agent (V2).
- An agent can mark a board ready while blocking checks fail.
- Design knowledge (tokens, typography, critique rules) lands in the core.

## Constraints

- P1, ARCH-1/2: the service owns projects, comments and revisions; the app, CLI and MCP are clients of new operations and events.
- P3: no surface or tool assumes a harness.
- P13, ARCH-12: the core holds only what a plugin cannot provide today. ADR 0033 records why the canvas frame is core: the canvas needs first-party access to comments, attention and tasks, and preview isolation is a host security duty.
- P4, P14, ARCH-14: all protocol changes are additive, with generated docs and conformance tests.
- SEC-3, SEC-4: board previews never receive the app cookie or bearer token; write bodies stay under the existing cap, so board content travels as files, not request bodies.
- SEC-5: no tool runs free-form text in a shell.
- SEC-7, ARCH-16: comment and index files are written atomically under the shared lock protocol.
- ARCH-8: the CLI stays complete. Everything except looking at the picture is possible from the CLI.
- UI-1 to UI-28 apply to the canvas screen itself. They do not apply to board content, which is the user's design and is checked against the project's own design system.

## Approaches considered

1. **A plugin on the web-surface foundation.** Build ADR 0016's sandboxed web surfaces first, then write design as a plugin. Keeps the core smallest. Rejected: the canvas would sit in a locked frame with message passing only, so comments, notifications and task links are all indirect, and the foundation is a large project before any design feature exists. Weakest for quality.
2. **A built-in feature.** Operations, canvas and design tools all in the core. Fastest to a polished result. Rejected: it puts design knowledge in the core, against P13 and the workflow frame precedent.
3. **A canvas frame in the core, design as a bundled plugin. Chosen by the maintainer.** The core owns the neutral parts (projects, boards, isolated preview, comment threads, delivery to agents, board and comment tools). A bundled plugin owns the knowledge (skill, design system, checks, critique, workflow). Same canvas quality as approach 2, follows the workflow frame precedent, and the frame can later hold other agent output such as diagrams and reports.

## Design

### Concepts

- **Canvas project.** A folder containing `canvas.json`. The default place is `design/<name>/` in a repository; any folder works. The service keeps a registry of opened projects.
- **Board.** One self-contained standard HTML file in the project folder. No template language. A board may load files from the project's shared assets by relative URL and may link to other boards, which makes a clickable prototype.
- **Index.** `canvas.json` lists each board: id, file, title, position, size, section, viewport preset, status (`draft`, `ready`, `approved`), and `variantOf` when it is an alternative to another board. Schema-versioned.
- **Shared assets.** A folder in the project (default `system/`) that every board can load. The frame treats it as opaque files. The design plugin gives it meaning (see "Design system").
- **Comment thread.** Anchored to a board and optionally to one element: a CSS selector, a text snippet, and a point relative to the element, with the board point as fallback when the element is gone. States: `open`, `addressed` (set by an agent), `resolved` (set only by the person).
- **Revision.** Every change to a board file is recorded with its content, time and author (agent task, tool call or direct file edit). The person can compare two revisions and restore one.
- **Finding.** A check result on a board: severity (`block`, `warn`, `info`), message, optional element anchor, and the plugin that produced it.

### Files on disk

```
design/<name>/
  canvas.json            index (boards, sections, order, linked design system)
  <board>.html           one file per board
  system/                shared assets (tokens, components, rules)
```

Agents create and edit board files with their own file tools. A file watcher in the service picks up changes, records a revision, runs checks and emits an event. This is deliberate: it works in every harness, avoids the request body cap, and lets an agent keep its usual edit loop. Tools exist for what files cannot express (position, status, comments, screenshots).

Revisions and comment threads are stored under the pacer data home, not in the project folder: revisions content-addressed, threads in one store per project. A project has several checkouts, and a per-checkout comment file would conflict on merge or vanish when an accepted task's worktree is removed. `canvas.project.export` writes the threads next to the boards as `comments.json`.

A project in a repository can exist in several checkouts (the main checkout and task worktrees). The project is identified by repository and relative path: the repository's git common directory plus the folder's path inside it (the folder's own path outside git). Opening the same folder from the main checkout or any linked worktree gives the same project, and the project list shows it once. Each checkout is a **view** of it. The canvas has one base view, the main checkout's copy when it holds a `canvas.json` (otherwise the folder the person opened), and names it. A task's worktree is that task's view (`task:<id>`); a folder a person opened from another checkout (a linked worktree no task owns, say) is remembered as a plain view (`checkout:<name>`); other worktrees are not discovered. It is shown like an incoming one but labelled with the checkout instead of a task. Boards that exist only in, or differ in, a running or unreviewed task's view are overlaid on the same canvas as **incoming** boards, labelled with the task and the agent that wrote them. This is how variants from several agents appear side by side before anything is merged. Comment threads are keyed by project and board file, so they follow the board across views; a comment on an incoming board is addressed to the task that wrote it. A task's changes reach the base view through the normal review and merge path.

### Preview isolation

Board HTML is written by agents and counts as untrusted. The layers from ADR 0016 apply, none trusted alone:

- Boards are served by the service under an unguessable per-project path, with a `sandbox` Content-Security-Policy on every response so the origin is opaque even if the page is opened top-level.
- No credentials reach board responses, and service routes send `Cross-Origin-Resource-Policy`. The preview route sends `Cross-Origin-Resource-Policy: cross-origin` (ruling R11): a sandboxed board has an opaque origin, so its own scripts, styles and images load as cross-origin requests that `same-origin` would block. The path token stays the only key.
- Board previews block network access to other hosts, with known gaps. The CSP alone is not enough: WebRTC ignores it, a `srcdoc` frame escapes `frame-src`, and some engines follow connection hints. So the service also puts a guard script ahead of everything in a board, which removes WebRTC, child frames and `<link>` elements (a board's own stylesheets still work), and sends `Connection-Allowlist`, which Chromium enforces for the whole page. Only a board runs script; an SVG or any other file opened as a page does not. What remains open is listed in the known gaps in [conformance/canvas-surface](../../conformance/canvas-surface/README.md#known-gaps): mainly, a board can make some browsers connect to a host it names, the name can carry data, and a link that a person opens in a new tab goes wherever the board says. Assets must be local to the project. An allow-list for remote fonts and images is a follow-up.
- Each board renders in a sandboxed iframe on the canvas.
- The service adds a small bridge script to board responses. It reports hit-tested elements (selector, rectangle, text snippet) and applies highlight and scroll requests through a message port the canvas transfers after load. Messages from a board are validated, carry only geometry and short strings, and never count as the person's consent.

**Desktop app.** The desktop window loads only the bundled app origin and its CSP has `frame-src 'none'` (SEC-8 and its proposed replacement). The maintainer decided to amend SEC-8: the desktop CSP allows framing exactly the service's preview path on the loopback origin and nothing else, with no capability or IPC granted to that frame. The amendment is proposed with ADR 0033 and reviewed by the security reviewer. The canvas in a browser needs no rule change.

The hostile-surface conformance kit planned in ADR 0016 is built here for board previews, on Chromium, Firefox, WKWebView and WebKitGTK. A probe that fails on an engine is listed as a known gap.

### The canvas screen

A first-party screen in the app (`app/src/screens/canvas/`), reachable from the activity bar.

```
┌ Projects ▾  settings-redesign · view: main ────────── 100% ─ ☾ ─ ▭ ▯ ─ Present ┐
│ ┌ Settings · A ─ ready ┐  ┌ Settings · B ─ draft ┐   │ Comments (3 open)       │
│ │                      │  │            ②         │   │ ① Tabs too heavy        │
│ │   ①                  │  │                      │   │    codex: reduced to…   │
│ │                      │  │   ⚠ 2 findings       │   │ ② Use the Card here     │
│ └──────────────────────┘  └──────────────────────┘   │ [ Send 2 comments ]     │
│ ┌ Design system ───────┐                             │ Findings · Revisions    │
└──────────────────────────────────────────────────────┴─────────────────────────┘
```

- Pan and zoom, sections, variants placed side by side, board title with status and finding count.
- Click a board or an element to pin a comment. A thread panel lists threads and filters by state.
- Per-board viewport presets (phone, tablet, desktop), light and dark, and a focus view at real size.
- Present mode follows links between boards as a prototype.
- Revision compare: two revisions side by side or with a slider; restore.
- Live updates over the existing event stream when files, comments or findings change.
- A design system panel when the project links one.
- Keyboard access and accessible names for every control (UI-2). The CLI lists and answers threads, so the canvas is never the only route to a comment.

### Comments and delivery to agents

A project has at most one **attached agent** per view: the session or task currently working on it.

- **Collect, then send.** Comments are collected as drafts and sent together with "Send N comments", so a half-finished review never triggers work. An "send as I write" switch exists per project.
- **Attached pacer task or lane.** A running interactive lane receives the batch with the existing `task.send` semantics. A headless task, or one that has finished its turn and waits for review, receives it with `msg.send` semantics, whose resume driver continues the same session and worktree. This is the common case: the agent sets `ready`, stops, and the person then comments. A task that was already accepted (its worktree is gone) cannot be continued; the batch then starts a new task as in "No agent attached". Longer batches are delivered as a short message that names the threads; the agent reads them with the comment tool.
- **Attached session in the person's own harness.** The session attaches by calling `canvas_attach`. It receives comments by calling `canvas_comments_wait` (a blocking tool call, the MCP and CLI equivalent of `pacer msg inbox --wait`), and through the existing Stop and UserPromptSubmit hook delivery where pacer's hooks are installed. Those hooks exist for Claude Code and Codex only. In Cursor and OpenCode a comment arrives only while the agent is blocked in the wait call, so the skill ends every round by waiting (it mirrors `msg_wait`: `timeout_s`, default 600, maximum 3000) and waits again on timeout. The canvas shows whether an agent is currently waiting, so the person knows if a comment will be picked up now or at the agent's next turn; when none is waiting, "Send to an agent" is offered instead. New hook integrations for Cursor and OpenCode are a follow-up.
- **No agent attached.** "Send to an agent" creates a task through normal routing (`task.delegate`, origin `canvas`), with the open threads and board paths as the brief. This is also the second way in (G6).
- Every sent comment has a delivery state the person can see: `queued`, `delivered`, `read by agent`, `addressed`. An undelivered batch raises an attention item after a bounded time; nothing is dropped silently.
- An agent replies on a thread and marks it `addressed`, naming the revision that addresses it. Only the person resolves.

### Operations, events and tools

Client operations (v3, additive), all with CLI equivalents under `pacer canvas`:

| Area | Operations |
|---|---|
| Projects | `canvas.project.list`, `.open`, `.create`, `.get`, `.close`, `.export` |
| Boards | `canvas.board.list`, `.get`, `.set` (title, position, size, section, viewport, status, `variantOf`), `.remove`, `.revisions`, `.restore`, `.screenshot` |
| Comments | `canvas.comment.list`, `.add`, `.reply`, `.setState`, `.send`, `.wait` |
| Attachment | `canvas.attach`, `canvas.detach` |
| Findings | `canvas.finding.list`, `canvas.check.run` |

Events are entity events of the shipped kinds `canvas_project` (id: the project id, `cnv_<10 base32 characters>`) and `canvas_board` (id: `<project id>/<view>/<board id>`), and later `canvas_comment`, `canvas_finding` and `canvas_attachment`. Each carries `{ id, value }` with the whole row, or `{ id, removed: true }`. A `canvas_project` event carries the project's `rev`; a client ignores an older `rev` and refetches the project when `rev` skips ahead. The protocol reference documents them with the `/canvas-preview/` route.

MCP tools in pacer's server mirror the agent-facing subset: `canvas_project_open`, `canvas_project_create`, `canvas_get`, `canvas_board_set`, `canvas_board_screenshot`, `canvas_attach`, `canvas_comments_list`, `canvas_comments_wait`, `canvas_comment_reply`, `canvas_findings`, `canvas_check_run`. Concurrent conflicting changes return `conflict` (P2); writes take `expect_rev`.

Opening a folder without `canvas.json` returns `not_found` with a message naming `pacer canvas create` (ruling R24); it never creates one.

Authority: an executor calling these tools is limited to projects inside its own worktree, and sees only the base view and its own task's view. Setting status `approved` and resolving a thread are person-only: they need the existing `human` participant (an app session, or a local terminal outside planner and executor sessions) and are refused for agent callers. The service records an approval in its own store, keyed by project, board and the board's content hash at approval time (ruling R20). A board is `approved` only while such a record matches its current content: a file that says `approved` without one, a task view's file, or a board changed after the approval shows as `ready` with a note that says why. Setting any other status clears the record. As `src/api/caller-policy.ts` notes, this is not a hard boundary against a same-user agent that reads the operator token. Setting `ready` is refused while a `block` finding is open, unless the person overrides it.

**Screenshot.** `canvas.board.screenshot` renders a board at a viewport and theme and returns an image file path, so an agent can look at its own work. It needs a rendering engine: a locally installed Chromium-family browser run headless, which gives a fixed, repeatable viewport. The browser has no network; the service hands it the board's files itself. There is no fallback to a connected desktop app's capture, which would show an agent the person's window. Without a browser the operation returns `unavailable` with reason `no_renderer`.

**Layout report.** A connected canvas page produces, per board, viewport and theme, a layout report through the bridge script inside the board frame, requested over the existing client-control protocol (an open canvas is itself this renderer): for each element its selector, rectangle, computed colours, font, sizes, overflow state and accessible name. The frame writes it to a file and passes its path to checks, so a check plugin never needs a browser. Without a renderer no report exists; render-dependent checks then return a `block` finding "not verified: no renderer", and `ready` needs the person's override like any other `block`.

### Plugin protocol additions

Three additive extensions, each with conformance tests and an example plugin:

1. **Plugin tools and commands** (from ADR 0016, section on commands and MCP tools, unchanged): `plugin__<plugin-id>__<tool>` in the MCP server and `pacer x <plugin-id> <command>`. An executor's call limits the plugin's file access to that executor's worktree, and the in-flight rule against starting work from an executor call applies.
2. **`canvas.check` extension point.** When a board changes, the frame calls each plugin that contributes checks for the project's kind, passing the board file path, the shared assets path and the layout report path when one exists. The plugin returns findings. Bounded deadline; a slow or failing check produces an `info` finding and never blocks the canvas.
3. **`agentSkill` contribution.** A plugin declares skills (name, description, body, the tools it uses). The existing harness installer transaction writes them to each detected harness in its native form (skill folder, rules file or instructions block) with the same ownership journal and undo as the pacer skill. This reverses the row "Designer or role skills for agents: no new host contribution" in the ADR 0016 spec, because the main way in (G6) needs the skill to be discoverable inside the person's own harness. The plugin also serves the same guidance from a tool, for harnesses without a skill mechanism. Skills are written CLI-first with MCP as an optional adapter, as the pacer skill is, because MCP registration is optional per harness.

These land as the next plugin protocol minor after 1.12.0 with a new `host` floor; the "1.7.0" in the ADR 0016 spec was since used for SSH host runners.

**Consent.** `pacer-design` is bundled but off, so a fresh install behaves as before. A check plugin declares a canvas **kind** (`design`, titled "Design"); the core names no kind itself. The person turns the kind on once, in the app or with `pacer canvas enable design`. That step shows and then applies three things: the plugin's tools are listed to planner sessions and executors; the plugin may read and write only inside registered canvas project folders and the design system sources they link; and the design skill is installed into each detected harness through the installer, undoable like the pacer skill. This replaces ADR 0016's `.pacer/<plugin-id>`-only roots for this plugin's tools.

### The bundled design plugin (`plugins/pacer-design`)

**Design system.** Lives in the project's shared assets as plain files:

```
system/
  tokens.json     colours, type scale, spacing, radii, shadows, motion (Design Tokens format)
  tokens.css      generated custom properties, light and dark
  components/     the component bundle boards load (CSS and scripts), with one example page per component
  RULES.md        the written rules: allowed sizes, radii, density, voice, do and don't
```

- Three ways to get one: extract it from an existing codebase, import an existing token file or `DESIGN.md`, or create it from a brief. Each is a guided procedure in the skill backed by tools; the agent does the reading and writing.
- The format above is the plugin's own and is what boards load: a CSS-level bundle plus optional prebuilt scripts. The frame runs no build step and serves nothing outside the project folder.
- A project may link a source elsewhere in the repository (product code tokens and components). `system-init` generates `system/` from it through an adapter and records the source and its hash. A freshness check raises a `warn` finding when the source has changed since, and regenerating is one tool call. Several projects can link one source. For pacer itself the source is `app/src/ds/`, whose token schema the adapter reads as is; its Preact components are mirrored at CSS level from `components.css`.
- The canvas shows it as a panel of tokens and components. A token change re-renders every board. It takes comments like a board.

**Checks** (`canvas.check`), deterministic and model-free:

- raw colours, sizes, radii or fonts that are not tokens (`block`);
- markup that re-implements a component the system already has (`warn`);
- contrast below WCAG AA, missing accessible names, text overflow and clipped content at each declared viewport (`block` for contrast and names, `warn` otherwise);
- broken links between boards and missing assets (`block`);
- network references (`block`).

**Tools** (plugin tool names cannot contain `_`, so they are listed as `plugin__pacer-design__<name>`): `system-read`, `system-init` (extract, import or create), `check` (run checks on demand), `critique-rubric` (returns the rubric a critic follows), `handoff` (writes a build brief from approved boards: the board files, the tokens used, and measurable acceptance points) and `verify` (compares a built screen on a loopback URL with its board).

**Skill.** One design skill, installed per harness. Its loop: open or create the project and attach; read the design system and the brief; explore two or three variants as separate boards; screenshot and self-check each; fix findings; set `ready`; wait for comments; revise and reply; stop when the person approves.

**Workflow.** A design workflow definition for the workflow frame: brief → design system (choose, extract or create) → variants as a fan-out, each in its own task and shown as incoming boards so the person compares different agents' takes side by side (which executors run them is the dispatcher's choice in version 1; asking the frame for distinct executors per branch is a follow-up) → self-check → critique by a different agent than the author, using the rubric → person's review on the canvas (a structured question that links to the project) → revise → approve → optional handoff into a build run. Choosing a variant, and accepting a revision, is the person's alone: those steps say `review: person`, so the run's orchestrator is never asked and is refused, as are planners and executors; the person accepts or rejects in the app or in their own terminal. The critique always runs as its own new task, never an author's task, session or worktree; that a different executor runs it is the dispatcher's best effort in version 1 (decision 16), like distinct executors for variants. A run started from a kind (`canvas.kind.start`) registers its project at once: the base view is the main checkout's copy of the folder, which stays empty (not missing) until the run's work is published, and every step's worktree is a task view. A repository with no `origin` remote cannot be published: the run fails with that reason instead of returning to the publish approval.

### Phases

Each phase is independently useful and ends with live validation (CT-11).

1. **Frame, read side.** Project files and registry, watcher, revisions, operations and events, isolated preview with the conformance kit, the canvas screen with live boards and incoming boards, `pacer canvas` CLI.
2. **Comments.** Threads, anchoring bridge, attachment, delivery by all three paths, delivery states and attention, the MCP tools.
3. **Renderer, plugin additions and the design plugin.** Screenshot and layout report first, then plugin tools and commands, `canvas.check`, `agentSkill`, then `pacer-design` with the design system, checks, tools and the skill installed in every supported harness.
4. **Workflow.** The design workflow and starting design work from the app.
5. **Handoff and verification.** `handoff`, and a check that compares a built screen with its approved board (computed style and screenshot diff). A build commits the project folder as it is on disk (committed or not) and its handoff on the run's own branch only, so the person never needs git; only boards the service holds approved for their current content are handed off, and a design that changes while the build starts is refused. The host measures each comparison itself, so an agent's result cannot be forged: a result (or failed attempt) for a board the agent's task left unchanged is shown on the person's base board, always labelled with that task and never as the person's (ruling P3-R39); a task's own changed copy keeps its result.

Done for version 1 (phases 1 to 4) means: from each of Claude Code, Codex, Cursor and OpenCode, a session with only the installed skill produces a project with a design system and two variant boards that pass checks; the boards appear live on the canvas; a comment pinned on an element reaches that session, and the reply and the revised board appear on the thread; and the hostile-surface kit passes or lists its gaps.

## Left to the builder

- The anchoring algorithm for element comments and how it degrades when a board is rewritten.
- Watcher implementation and debounce; revision retention limits.
- The screenshot engine choice and how a connected client is asked to render.
- Exact schemas for `canvas.json`, findings and the new protocol messages, within the shapes above.
- Where native (Rust) counterparts are required under the coexistence rules in `.project/rules/rust-crates.md`, and their parity tests.
- Canvas rendering technique (transformed DOM versus tiles) and how many live iframes are kept mounted.
- The native form of an installed skill for each harness.

## Open for the maintainer

1. **Governance.** ADR 0016 is still proposed; ADR 0033 would adopt its tool and command part and reverse its skills row. The recommendation is to propose the constitution amendment for the canvas frame together with ADR 0033 in the first PR.

## Decisions

| Question | Decision | By |
|---|---|---|
| Why build it | Claude Design is tied to Claude; the maintainer uses several harnesses | maintainer |
| Bound by existing pacer designs? | No. Quality first; redesign allowed where needed | maintainer |
| Main way in | The person's own harness first, start-from-app second | maintainer (accepted the proposal) |
| Architecture | Canvas frame in the core, design as a bundled plugin | maintainer |
| Board previews in the desktop app | Amend SEC-8 to allow framing only the service's preview path on loopback; rejected a Tauri-side protocol (duplicates isolation and its tests) and browser-only previews | maintainer |

## Calls made in this design without an explicit decision from the maintainer

1. Boards, not the live running app, are the unit on the canvas. A live-app board type can follow.
2. Boards are standard HTML with no template language; a project is plain files in the repository.
3. Agents write board files directly and the service watches, instead of sending content through tools.
4. Comments are collected and sent as a batch by default.
5. Comment threads and revisions live in the pacer data home, not in the project folder; export includes the threads.
6. Only the person approves a board and resolves a thread; `block` findings stop `ready`.
7. Board previews are given no network access in version 1 (see Preview isolation for the known gaps).
8. A new `agentSkill` contribution, reversing one row of the ADR 0016 spec.
9. The plugin tool and command part of ADR 0016 is built here; its sandboxed web surface is not.
10. The design system format (tokens, component bundle, written rules) and the list of deterministic checks.
11. Critique is done by a second agent following a rubric; neither pacer nor the plugin calls a model.
12. No direct manipulation, sharing, Figma or Claude Design import in version 1.
13. The frame namespace is `canvas`; the plugin is `pacer-design`.
14. Comments reach headless or finished tasks with `msg.send` semantics; an accepted task gets a new task instead.
15. In Cursor and OpenCode comments arrive only while the agent waits; hook integrations for them are a follow-up.
16. Boards from unmerged task views are overlaid on the canvas as incoming boards; distinct executors for variants, and for the critique, are best effort in version 1. The critique is always a separate task and session from every author.
17. Render-dependent checks get a layout report from the frame; without a renderer they block `ready` until the person overrides.
18. Design is off until the person turns it on; that one step grants the plugin its folders, lists its tools and installs the skill.
19. A linked code design system stays the source; the project's `system/` is generated from it with a freshness check.

## Follow-ups

- Direct edits on the canvas (text, token tweak, reorder).
- A live-app board type that frames a running dev server.
- Import of Claude Design canvases and export to other tools.
- Remote asset allow-list.
- Comment delivery hooks for Cursor and OpenCode.
- A workflow frame option to request distinct executors per fan-out branch.
- Projects on SSH hosts and paired machines.
- Other project kinds on the same frame (diagrams, reports).
