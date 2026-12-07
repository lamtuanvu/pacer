# Assistant journal chat: tool lines, proposals in the composer, one harness interface

Date: 2026-12-07. Status: approved by the maintainer on 2026-12-07 (Decisions table below). Applies to:
- `src/assistant/**`, `src/api/ops-assistant.ts` and the assistant stream in `src/serve/**`
- `crates/assistant-ops` and `crates/store` (Rust twins of the assistant ops)
- `app/src/shell/assistant/**`
- `docs/assistant.md`, `test/assistant-*.test.ts`

Amends: [Assistant backends](2026-11-17-assistant-backends-design.md), which stays in force for the trust boundary, ask mode and the tool pipeline. This spec changes what the host streams and what the app shows, and names the harness interface that [ADR 0028](../decisions/0028-assistant-backends.md) amends.
Builds on: [Always-on assistant](2026-10-28-always-on-assistant-design.md).

## Problem

1. **The chat shows a status string, not the work.** A turn streams `{delta}` and `{status}`. The user cannot see which tools ran, what they returned, or whether one is still running. After a reconnect the app cannot rebuild what happened.
2. **Proposals sit apart from the conversation.** An action card is a separate surface, so approving, editing or declining it breaks the flow of the chat.
3. **The app knows agent names.** Behaviour that depends on what a backend can do (live tools, resume, context figures, model choice) is decided by which agent it is, and every new backend adds another case.
4. **Context is invisible.** The user cannot see how full a chat is, cannot point a question at a task, and cannot shorten the history except by starting over.

## Goals

1. **A journal of items.** The host turns every turn into a list of items (question, tool lines, answer, proposal) and streams item states. The app renders items only.
2. **Tool work is folded and honest.** Each tool call is one line, drawn by the host from the op name and projected parameters, with a short result the user can open.
3. **A proposal takes over the composer.** The action card appears where the user types, with the controls to approve, edit or decline it.
4. **One harness interface with declared capabilities.** The app branches on capabilities the host reports, never on agent names.
5. **Host-owned context controls.** A context meter, `@` mentions of tasks and agents, `/` commands that are pacer's own, and a summarise action.
6. **A chat list and a full view.** The quick sheet and the full view show the same chat.

Non-goals: see "Not in this spec".

## Visual reference

The design canvas "pacer assistant redesign" is the visual spec. Five boards are tracked in `docs/design/project/` and listed in its `canvas.json` as one row of "Assistant v2" boards:

- `AssistantSheet2.dc.html`: the quick sheet, always on, opened from the float button.
- `AssistantFull.dc.html`: the full view of the same chat.
- `AssistantPrompt.dc.html`: a proposal takes over the composer.
- `AssistantRunsOn.dc.html`: where this chat runs, with each agent's declared capabilities.
- `AssistantComposer.dc.html`: `/` commands and `@` mentions.

The boards were edited to match the decisions below: no "takes follow-ups mid-answer" or "can rewind" capability, and no second command group reported by the agent. Where a board and this spec disagree, the spec wins and the board is corrected in the same change.

## Design

### 1. Journal items

A turn produces an ordered list of items. Each has an id, a kind, a state and a position.

| Kind | Content | States |
| --- | --- | --- |
| question | The user's message | settled |
| tool line | Title drawn by the host, a projected result cut to 2 KiB with a `truncated` flag | running, done, failed |
| answer | The model's text, growing while it streams | streaming, settled, failed |
| proposal | An action card with the host's summary of the action | pending, done, failed, dismissed, stale |

- Titles, tool lines, card summaries and receipts come from op names and projected parameters. Model text never appears in them.
- The tool output shown in the app is the already projected and redacted result, never the raw one. The 32 KiB `RESULT_CAP_BYTES` still applies to what the model sees.
- Every backend already runs its tools through `runAssistantTool`, so tool lines are produced in one place for all backends.
- A turn that ends by deadline, crash or cancel settles every item still running to `failed`. Nothing spins forever.
- Answer text and tool output stay out of the event outbox.

### 2. The stream

The stream carries item states in addition to what it carries today. The change is additive: a client that knows only `{delta}`, `{status}` and `{done}` keeps working.

On reconnect the app rebuilds its rows from a snapshot of the journal, not from replayed events, so a tool line is never shown twice.

### 3. Proposals in the composer

When the model proposes an action, the composer is replaced by the card: the host's summary, the controls to approve, edit or decline, and the receipt after the user chooses. Admission, scope checks and the action's own confirmation are unchanged; only where the card is shown changes.

### 4. One harness interface

One `AssistantHarness` interface wraps the existing per-CLI turn runners. Each harness declares capabilities: `liveTools`, `resume`, `contextUsage`, `models`. The host reports them; the app shows or hides controls from them and never tests an agent's name.

Ask mode is unchanged. It keeps one process per turn, read-only tools, host-pinned argv, the per-turn grant in the environment only, and the ask-mode check per CLI version. It fails closed. The harness interface adds no way around any of these.

### 5. Context controls

- **Meter.** The harness's own figure when the CLI reports one; otherwise a host estimate, labelled "estimated". ACP agents report nothing, so they always show the estimate.
- **Mentions.** `@` inserts a reference to a task or an agent. A mention of a task outside the chat's scope, or one deleted since, is refused with a plain note and the turn still runs.
- **Commands.** `/` lists pacer's own commands only: new, summarise, scope, fork, resume. Commands an agent reports are not shown (see Decisions).
- **Summarise.** A summary turn shortens older turns. If it fails or pacing refuses it, the conversation keeps its full history and the next ask still works.

### 6. Where a chat runs

A chat stays on the account and backend it started on. The "Where this chat runs" view lists each agent with its status and declared capabilities. Choosing another agent starts a new chat seeded with the summary of this one.

## Decisions

Approved by the maintainer on 2026-12-07.

| Topic | Decision | Why |
| --- | --- | --- |
| Process model | Keep one process per turn with resume. No long-lived session process. | The security belt and ask-mode check are built on it. Revisit only if measured cold start per turn is over 3 s. |
| Follow-ups mid-answer | Queue in the app; "Send now" cancels the running turn, then sends. | Without a long-lived process nothing can be injected. The design's "takes follow-ups mid-answer" pill is dropped. |
| Agent-reported `/` commands | Not shown. Only pacer's own commands. | Ask mode passes `--disable-slash-commands`. The second command group on the composer board is dropped. |
| Rewind | Not built. Fork only. | The assistant changes no files; rewind has nothing to restore. |
| Personas, skills, extra directories | Not adopted from Orca. | They widen what the agent reads. |
| Switching agent mid-chat | A chat stays on its account and backend. Switching starts a new chat seeded with the summary. | Sessions are not portable across harnesses. |
| Context meter source | Harness figure when the CLI reports one, else a host estimate labelled "estimated". | ACP agents report nothing. |

## Constraints

- Ask mode is unchanged: no change loosens `isClaudeControlArgv`, `codexAskThreadConfig` or the ACP permission rules.
- One process per turn, `ASSISTANT_MAX_DEADLINE_MS = 120_000`, `maxToolRounds` 6 and `turnsPerDay` 50 are unchanged.
- Stream changes are additive.
- Every op with a Rust twin keeps parity with its TypeScript form.
- No emoji; vendor marks go through `AgentMark`; copy follows the design system's Words section.

## Failure cases the implementation must cover

1. A stream that reconnects mid-turn rebuilds the same rows from the snapshot, with no duplicated tool lines.
2. A tool result containing a secret or the home path reaches the app only as redacted text.
3. A turn that dies with tool lines still running settles them to a failed state.
4. A mention outside the chosen scope, or of a deleted task, is refused with a plain note and the turn still runs.
5. A failed or refused summary leaves the full history in place.

## Not in this spec

Long-lived agent processes and mid-answer injection; agent-reported slash commands; rewind; personas and skills; moving a chat between agents; a host-owned queue shared across windows; mobile.
