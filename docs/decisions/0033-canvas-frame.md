# ADR 0033 — Canvas frame: pacer shows agent design work and takes comments on it

Date: 2026-12-06

Status: Proposed. Accepted when the maintainer merges it. The maintainer decided the architecture and the SEC-8 amendment below on 2026-12-06.

Source: [design canvas design](../specs/2026-12-06-design-canvas-design.md).

## Context

The maintainer designs with Claude Design, which works only with Claude. They use several agent harnesses (Claude Code, Codex, Cursor, OpenCode) and want pacer to own the same capability: any agent gets design tools, a design skill and a design workflow, the result appears on a canvas in the pacer app, and the person previews it and comments directly on it. Comments must reach the agent that owns the work.

Three things stand in the way:

- Agents write HTML that pacer must treat as untrusted, so previews need isolation.
- Comments, attention items and tasks live in the service. The canvas needs first-party access to them.
- [ADR 0016](0016-plugin-web-surfaces-and-work-capabilities.md) (proposed, unbuilt) plans sandboxed plugin web surfaces and plugin tools, but not a skill contribution.

## Approaches considered

1. **A plugin on the web-surface foundation.** Build ADR 0016's sandboxed web surfaces first, then write design as a plugin. Rejected: the canvas would sit in a locked frame with message passing only, so comments, notifications and task links are indirect, and the foundation is a large project before any design feature exists.
2. **A built-in feature.** Operations, canvas and design tools all in the core. Rejected: it puts design knowledge (tokens, typography, critique rules) in the core, against P13 and the [workflow frame](0029-workflow-frame.md) precedent.
3. **A canvas frame in the core, design as a bundled plugin.** Chosen.

## Decisions

1. **pacer owns the canvas frame; design is a plugin.** The core holds the neutral parts: canvas projects and boards (plain HTML files with an index), a registry, a file watcher with revisions, isolated preview, comment threads, delivery to agents, findings, and the `canvas.*` operations, events and tools. The bundled `pacer-design` plugin holds the knowledge: design system, checks, critique rubric, skill and workflow. The core names no design kind.
2. **P13 and ARCH-12 justification.** ARCH-12 keeps a capability in the host when a plugin cannot hold it. The frame meets that test for two reasons. The canvas needs first-party access to comments, attention and tasks, which a plugin surface would reach only through message passing. And preview isolation is a host security duty: a plugin cannot be trusted to sandbox its own output. The maintainer confirms this reading by accepting this ADR. Version 1 is local only; the frame can later hold other agent output such as diagrams and reports.
3. **Preview isolation reuses ADR 0016's layers.** Board HTML is served under an unguessable per-project path with a `sandbox` CSP on every response, no credentials, `Cross-Origin-Resource-Policy`, network egress blocked as described below (with known gaps), and a sandboxed iframe per board. A small bridge script reports hit-tested elements through a message port. Preview responses send `Cross-Origin-Resource-Policy: cross-origin`, because the sandbox gives a board an opaque origin and its own script, style and image loads from the project are then cross-origin requests that `same-origin` would block; the unguessable path token stays the only key and responses are `no-store`. The canvas itself is first-party app code, so ADR 0016's sandboxed plugin web surface is not built here.

   **Network egress.** A review on 2026-12-07 showed a board sending data out over WebRTC despite `connect-src 'none'`. `webrtc 'block'` does not stop it in current Chromium, and removing the constructors is not enough, because a `srcdoc` child frame (which `frame-src 'none'` does not cover) or an SVG file opened in the frame has them again. Three layers now apply:
   - a guard script, first in every board, before any board code can run. It removes WebRTC, child frames and `<link>` elements, stops clicks with a modifier or another button (the sandbox lets those open a tab), and a Trusted Types default policy cleans the HTML that scripts parse. The service takes `srcdoc`, declarative shadow roots and `<link>` out of the board's own markup;
   - `Connection-Allowlist: (response-origin)`, enforced by Chromium (present in 158, absent in 145);
   - no script in any file that is not a board.

   Cost to boards:
   - no child frames or declarative shadow roots;
   - a `<link>` is a `<meta>` with the same attributes. A stylesheet's `href`, `media`, `disabled`, load and error events and removal work. `querySelector("link")`, `sheet`, `relList`, alternate stylesheets and every other `rel` (such as `preload`) do not;
   - in inline scripts, `<link`, `srcdoc =` and `shadowrootmode =` are respelled with JavaScript escapes. Plain JavaScript and JSON mean the same; JSX with `<link>` or `srcDoc=`, text templates and `String.raw` do not;
   - in inline SVG, a `<link>` element is an unknown element, so what follows may not draw;
   - `document.write` is emulated: from the head, its content is not shown; a script it writes does not run before the next one; and a tag split over two calls does not nest;
   - a click with a modifier key or a button other than the left does nothing by default, on any element. The board still gets the event;
   - a script click on a link to another host does nothing, and a script click on any link dispatches a new mouse event.

   What was tested, and the known gaps, are in [conformance/canvas-surface](../../conformance/canvas-surface/README.md#known-gaps). In short: a board can make Firefox, or a Chromium without `Connection-Allowlist`, connect to a host it names, and the name can carry data; a person who opens a board or its link in a new tab lets it send data anywhere (in Chromium with `Connection-Allowlist`, this was not tested); and in the desktop app a board can reach `/canvas-preview/` on another local port.
4. **Adoption of ADR 0016, in part.**
   - Adopted: the plugin tool and command part (`plugin__<plugin-id>__<tool>` in the MCP server and `pacer x <plugin-id> <command>`, with an executor's file access limited to its worktree). It is built with the canvas phases and lands as the next plugin protocol minor after 1.12.0.
   - Not adopted: the sandboxed plugin web surface (`contributes.ui.web`). ADR 0016 stays proposed for that part.
5. **Reversal of ADR 0016's skills row.** The ADR 0016 spec says "Designer or role skills for agents: no new host contribution." This ADR reverses that row. A new `agentSkill` plugin contribution lets a plugin declare skills that the existing harness installer writes to each detected harness in its native form, with the same ownership journal and undo as the pacer skill. The person's own harness is the main way in, so the skill must be discoverable there. The plugin also serves the same guidance from a tool for harnesses without a skill mechanism.
6. **A second new extension point.** `canvas.check` lets a plugin return findings when a board changes, with a bounded deadline; a slow or failing check produces an `info` finding and never blocks the canvas.
7. **Consent.** `pacer-design` ships bundled but off. Turning on the kind (in the app or with `pacer canvas enable design`) is one step that lists the plugin's tools to planner sessions and executors, lets the plugin read and write only inside registered canvas project folders and the design system sources they link, and installs the skill into each detected harness.
8. **Authority.** Setting a board `approved` and resolving a comment thread need the `human` participant and are refused for agent callers. The approval is recorded in the service store by project, board and the board's content hash at approval time. A board shows `approved` only while that record matches its current content; a file that says `approved` without one (or a task view's file) shows `ready` with a note, and a content change lapses the approval. `ready` is refused while a `block` finding is open unless the person overrides it.
9. **Amendment to SEC-8 (decided by the maintainer on 2026-12-06).** Desktop windows load only the bundled app origin and the CSP has `frame-src 'none'`. Board previews in the desktop app need one exception. The CSP may frame only `http://127.0.0.1:*/canvas-preview/`, and that frame receives no Tauri capability and no IPC. The exception is safe only while all of these hold: the canvas frames boards in an iframe whose `sandbox` lacks `allow-same-origin`; every preview response carries the `sandbox` CSP; the preview route answers GET and HEAD only; no credentials are forwarded to or accepted by it; the frame gets no IPC, because Tauri injects its scripts in the main frame only and IPC needs the window's invoke key; and the hostile-surface probe set in `conformance/canvas-surface/` passes. Rejected: a Tauri-side custom protocol (it duplicates the isolation layers and their tests) and browser-only previews (the desktop app would have no canvas). The security reviewer reviews the amendment. The canvas in a browser needs no rule change. The exact text is recorded in [rules/security.md](../../.project/rules/security.md) and the constitution's "Amendment 0.28.0".

## Consequences

- New additive `/v3` operations (`canvas.project.*`, `canvas.board.*`, `canvas.comment.*`, `canvas.attach`, `canvas.detach`, `canvas.finding.*`, `canvas.check.run`) with CLI equivalents under `pacer canvas`, events, and MCP tools. All are v3-only. ARCH-8 holds: the CLI does everything except show the picture.
- Comment threads and revisions live under the pacer data home, written atomically with mode 0600 (SEC-7). `canvas.project.export` writes threads next to the boards.
- Plugin protocol gains tools and commands, `canvas.check` and `agentSkill` in the next minor after 1.12.0.
- A hostile-surface conformance kit is built for board previews on Chromium, Firefox, WKWebView and WebKitGTK. A probe that fails on an engine is listed as a known gap.
- The frame adds a first-party canvas screen to the app, subject to the UI rules.
- The work is delivered in phases, each with live validation (CT-11) and independent review (REPO-10). Phase 1 is the read side: files, registry, watcher, revisions, operations, isolated preview, the canvas screen and the CLI.
