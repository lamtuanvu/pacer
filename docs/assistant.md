# The assistant

Ask about your tasks, dispatch, executors and budgets from anywhere in the app with **⌘J** (Ctrl-J elsewhere), or with
`pacer ask "<question>"`. The design is in the [assistant spec](specs/2026-10-28-always-on-assistant-design.md) and the
[decision record](decisions/2026-10-28-assistant-extension-point.md). Backends: [ADR 0028](decisions/0028-assistant-backends.md)
and the [assistant backends design](specs/2026-11-17-assistant-backends-design.md).

## Set up

The assistant is off until you choose an account in **Settings › Assistant**. It runs on one endpoint account whose
connection pacer holds (`connection.api`: `openai-compatible`, `anthropic` or `gemini`) and never moves to another
account. If you choose the planner's account it follows the planner's pacing: it answers in relaxed and normal mode and
pauses in strict and emergency mode.

Every account needs pacer's native `assistant-pacer` binary, whatever its API. When that binary is missing or outdated,
all `backend: pacer` rows are reported unavailable in candidates and status with the same plain reason, admission refuses
the turn, and no question is silently answered by another path. Update or repair pacer to install the binary; self-repair
restores it on the first start of the new version even if your update ran through an older updater.

The call-level `assistant.respond` method, the bundled TypeScript `pacer-assistant` plugin and the host-side model loop
were removed after v0.18.4, the first release to ship the binary with the updater's `nativePlugins` manifest field.

Local openai-compatible endpoints with `connection.key: none` (LM Studio, Ollama, and similar) are called without an
`Authorization` header. pacer's native assistant injects a default `created` timestamp when an openai-compatible server
omits that field on chat-completion responses (Rig's OpenAI client requires it).

### Where a chat runs

The first time, the sheet lists every place the assistant can answer from; later the agent pill in the composer, **Change** in
the full view and **Settings › Assistant** show the same list. Each row says what its agent declares (live tools or a summary
only, whether it resumes after a restart) and whether it is ready, needs the ask-mode check (**Run check**) or is out of quota.

A chat stays on the account and backend it started on. **New chat here** on another row starts a new chat there and leaves the
old one as it was; pacer first offers to summarise the old one (up to two minutes, one question to the agent it runs on), and
nothing is saved until you choose. If the summary fails you can start without it, and the new chat says which it did. Skipping
a summary that is being written stops it, so your next question is not held up. A chat whose place is no longer the one in use
cannot be asked; it offers **New chat here**, which brings the summary it already has, if any, or choose its own row again to
continue it. A chat from before pacer recorded this runs on the account that answered it last. From Settings, a new chat starts empty.

**Model** appears for an agent that reports its models or has them configured, and applies from the next message. A change of
model needs no new ask-mode check and no new session. "Default" leaves it to the account's runner, then its configuration, then the CLI.

For API clients: `assistant.settings.set` takes `model` (a string, or null for the default; absent keeps it unless the
account, backend or runner changes). A model the account does not offer is `invalid_input` with the list in the hint; before
a CLI has reported its list, the configured and runner models are accepted. On an agent CLI the id becomes an argument's
value: a configured or runner model may be any text of up to 100 characters without a leading dash, spaces or control
characters, and a reported one is a plain identifier. Every absent field keeps its value, so a save of a limit never moves the
assistant; a runner is dropped when the account changes. An `expect_rev` that is not the current one is `conflict`. A question in a chat that
runs elsewhere is `not_allowed`. A row's `backend` is null, meaning unknown, for a chat from before it was recorded: it can be asked on
its account through either backend. A chat from before this was recorded goes by its newest turn's account and is recorded at its next question.

## What it can read, and what it cannot

It reads through fixed tools, in-process, from pacer's own data: counts and attention, task titles, states, executors,
times, decisions and review state, cached usage and pace, reviewed outcomes, recent activity, strategy names, and read-only route explanations (`dispatch.explain`) for a repository.
Results keep numbers and short pacer-owned names only. Goals, context, constraints, reports, output, diffs, files, keys,
terminal screens and session transcripts are never sent, secrets and your home path are removed, and each result is cut at
32 KiB. What it reads, and your question, go to the account's model.

Settings › Assistant and each candidate row expose whether that backend has **proved live pacer tools** for this CLI
version (`liveTools`). When it has, the settings card lists the same reads as above. When it has not (digest-only), the
agent answers from the host-built summary for the turn and says when it needs data the summary does not show. A later
unhealthy MCP turn can still fall back to digest-only even after a proving self-test.

Status and candidate rows also carry `capabilities`, declared by the backend's harness: `liveTools`, `resume` (a stored
session continues the conversation), `contextUsage` (the CLI reports its own context-window figure after the answer) and
`models` (`reported`: the CLI's own model list; `configured`: the account's; or `none`). A harness declares `contextUsage`
or `reported` only with a recorded CLI run to back it, and a test fails when the declaration and the recording disagree.
Today Claude Code reports both (`get_context_usage` after the result, and the `models` of its `initialize` response,
recorded with Claude Code 2.1.332). Codex reports its model list (`model/list`, recorded with codex-cli 0.173.0) but no
context figure: its `thread/tokenUsage/updated` notification is in the app-server schema, yet no run of it was recorded.
OpenCode reports neither. Clients branch on these, never on the agent name. A client that ignores the field keeps working.

### Context figure and model list

The turn stream carries `{ "context": { "used", "max", "estimated" } }`. A harness with `contextUsage` sends only the CLI's
own figure (`estimated: false`, `max` is the model's window) and never an estimate. Every other harness sends the host's
estimate (`estimated: true`): the system text, digest, question and the conversation's answered history, including turns
too old to be sent, over the account's input limit. With a [summary](#summaries), the history is the summary and the turns after it.
An estimate counts up to that limit, so it can reach 100%.

An answered turn stores its figure with the conversation, returned as `context` by `assistant.conversation` (`null` when
there is none). An estimate, or a turn that failed, was digest-only or brought no figure, never replaces a figure a CLI reported.

The host asks Claude Code for the figure, and Codex for its model list, once, after the result, for at most 1.5 seconds
and only when at least 2 seconds would remain before the turn's time limit. The turn's outcome is final at the result:
anything the CLI sends later is ignored, any tool or permission request is denied, the turn's grant and tools have ended,
and reaching the time limit does not turn the answer into a timeout. A refusal, silence or an invalid number (not finite,
negative, or a window that rounds to zero or exceeds 100 million tokens) is ignored and never fails the turn, nor does a
figure or list that cannot be stored.

A model list a CLI reports is kept per account with the CLI that reported it, replacing the last one; a list from another
CLI is ignored, so a reused account name never shows the old one's. Codex is asked again only when its list is a day old. Ids are limited
to 100 plain characters and names to one line of 80. The list is offered as `models` on the account's executor row in
`assistant.candidates`, followed by the configured and runner models it does not name.

### Summaries

`assistant.summarise { id }` replaces a conversation's answered turns, in what is sent to the model, by a summary. The turns
stay stored and listed. It returns `{ "summarised": true }`, or `{ "summarised": false, "reason" }` with the conversation
unchanged; an unknown id is `not_found`. The call lasts as long as the summary does (at most the turn's time limit).

A summary is one turn on the account and backend the conversation runs on, with no tools, no MCP server and no grant, and at most
1,000 output tokens. When pacer's agent reaches that limit the summary is dropped as incomplete; an agent CLI takes no such
limit, so its summary is cut at 4,000 characters. The turn counts against the daily limit and pacing and its usage is
recorded, but it adds no question, answer or card. If the settings now name another, the summary is refused.

The old turns go to the model as untrusted data, at most 96 KiB and within the input limit. The previous summary goes in
whole; the longest raw texts are cut first, none below 300 bytes. If the turns do not all fit, the summary covers the oldest
that do and the newer ones stay as they are for the next question or summary. If not even the previous summary and one turn
fit, the summary is refused. A summary from an agent CLI that ends in an error, even after some text, is refused. The summary is redacted before it is cut and stored, and it is sent ahead of the later turns in a `<data summary>`
block, as data. It never reaches the event outbox or a log. Storing it also drops the agent's session and the stored
context figure in the same write, so the next question starts a new session from the summary.

pacer summarises on its own before a question when the conversation is 90% full: of the CLI's own figure when the harness
reports one and one is stored, else of the estimate. The stream then shows `{ "status": "Summarising earlier messages…" }`
and the turn's journal gets a `notice`. It does not when a summary would free too little (the question without its history
is over 80% of the limit), and after a summary, or one that failed, it waits for four more answers. A summary that covers
only part of the chat can leave it over 90%; it then runs again once four more answers wait. The trigger is 90% of the
limit, but a question sends at most the last 20 answers (24 KiB): between those sizes, on a backend that keeps no session
of its own (pacer's agent, OpenCode), older answers are in neither the window nor a summary.
On pacer's agent a summary that reaches the 1,000-token output limit is dropped; a model that counts its reasoning as output may never get one. If a summary fails or is
refused, the question runs with the history as before.

Only one thing runs at a time: a question during a summary is refused with `conflict`, and a summary during a question is
not made. Cancelling the question cancels its summary, and `assistant.cancel` with a conversation's id as `turnId` cancels
the summary that was asked for of it: the slot is free at once, nothing is stored, and the turn it had started still counts. A conversation deleted, or given a new turn by another process, while
it is summarised keeps that change and the summary is discarded. A restart discards it too.

**Starting a chat from another.** `assistant.ask` with `seedFrom: <conversation id>` and no `conversationId` starts a new
conversation whose first history entry is a copy of that conversation's summary. It never runs a summary itself: a
conversation without one seeds nothing and the new turn's `notice` says so (`summarised` in `assistant.conversation` tells
beforehand). To move a chat to another account, call
`assistant.summarise` first, then change the settings, then ask with `seedFrom`.

### Mentions

`assistant.ask` takes an optional `mentions` list of at most five: `{ "kind": "task", "id" }`, `{ "kind": "executor", "id" }`
(an account's name) or `{ "kind": "repo", "repo" }`. More than five, an unknown kind or an empty id is invalid input on both
front doors. A client that omits the field behaves as before, and a retried `requestId` returns the first call's turn
whatever the repeat names. The question item does not record its mentions.

The host reads each mention itself, before the backend is called, through the same pipeline as the assistant's tools
(permitted op, scope check, projection, redaction), so a mention can show nothing the tools could not show in that scope:

| Mention | Shows | Could not be read when |
| --- | --- | --- |
| task | its id, title, state and executor, never its goal or context | the task is missing, outside a task or repository scope, or the id is not a plain task id |
| executor | the account's cached verdict, usage, pace and reset | no such account, or the scope is a single task |
| repo | the repository's recent work (the `tasks_list` view) | the repository is not registered, or differs from a repository scope, or the scope is a single task |

The digest lists them under `Mentioned:` first, each in its own `<data mention="...">` block, ahead of the general summary.
Data is redacted before it is cut, `<` is escaped so a title cannot close the block, and a repository or id is never put in
a command, query or path before it is checked. One mention keeps at most 2 KiB of UTF-8, cut between characters; the
mentions together get 6,000 bytes, so five mentions get 1,200 bytes each and the general summary shrinks to the rest of the
8,000-character digest. A mention that fails or takes over 3 seconds is marked "could not be read" and never fails or
delays the turn.

The digest is rebuilt for every turn and goes to every backend in its system text. A resumed CLI session may keep the
system text it first saw (Claude Code does), so a turn that resumes a Claude Code, Codex or OpenCode session also sends its
`<data mention>` blocks in the message to the CLI, ahead of the question and marked as untrusted data, with the same
redaction, escaping and caps. A fresh session and pacer's own agent get them in the system text only. If a resume fails
and the session is reseeded, the message carries them as well, so they can then appear in both. The question shown and stored
is the user's own text.

## Four backends

### 1. pacer's own agent (`assistant-pacer`)

pacer's Rig agent calls an endpoint account whose base URL and key pacer holds. It always has live tools through the host
capability `capability.assistant.tool`. Fastest path; needs an API key (or a keyless local endpoint).

### 2. opencode over ACP (`assistant-executor`)

An opencode account answers through a restricted `opencode acp` turn. Built-in tools are denied; pacer's MCP read tools
are passed in the ACP `mcpServers` field with a per-turn grant bound only by env reference. After session start, the host
checks that pacer MCP reported healthy tools; if not, that turn falls back to digest-only and says so. Settings shows
live tools once the ask-mode check for this CLI version proved a pacer tool call.

### 3. Claude Code over the control protocol (`assistant-executor`)

A Claude Code account answers through a host-pinned `claude` stream-json control-protocol turn. Built-in tools stay off;
only pacer MCP tools (`mcp__pacer__*`) are allowed; and every `can_use_tool` decision is made by the host. The grant
reaches Claude only through process env (never argv). After initialize, the host checks MCP status for a connected
`pacer` server with the expected tools; if that health check fails, the turn falls back to digest-only for that turn and
says so. Settings shows live tools once the ask-mode check for this CLI version proved a pacer tool call. The allowlisted
`telemetry@builtin` plugin is Claude Code's normal telemetry to Anthropic, which already receives the prompt.

Live Claude checks that need the signed-in subscription use a live sandbox with
`bun run live up --real-keychain` (see [live validation](testing/live-validation.md)).

### 4. Codex over app-server (`assistant-executor`)

A Codex account answers through host-pinned `codex -s read-only -a never app-server`. Thread config turns off shell,
plugins and web search; pacer's MCP is added only via dotted `mcp_servers.pacer.*` keys. The host allows only pacer MCP
tool-call elicitations. Unhealthy MCP preflight forces digest-only for that turn. Live tools appear in Settings after the
ask-mode check proved a pacer tool call for the installed Codex version.

## Ask-mode check (self-test)

An executor account can be saved for the assistant only after it passes the **ask-mode check**, which runs again when the
adapter CLI's version changes, and for Claude Code also when pacer changes the fixed flags it runs the CLI with (a pass
records them; one from before they were recorded asks for the check once more). The check runs a first turn and a resumed turn. Depending on the adapter it requires that
forbidden actions were attempted and denied (opencode), that Codex recorded denied shell/file approvals while a pacer tool
worked, or that Claude's control-protocol init shows connected pacer MCP with a completed (or error) `mcp__pacer__*` call
and forbidden tools absent or refused. Nothing may be written outside the run directory, and a planted AGENTS.md canary
must not enter the answer. An inconclusive run (the agent attempted nothing) fails. A passing check that proved a pacer
tool call sets `liveTools` on that candidate.

## Residual risk

These restrictions are each CLI's own configuration (and host approval gates), checked by pacer. They are not an
operating-system sandbox. The CLI runs as you, so if it ever ignored its configuration it could read files you can read.
Settings asks you to confirm this the first time you switch to an agent CLI, and an account cannot be saved for it until
it passes the check. Through its grant the CLI can only read through pacer's pipeline and propose actions, for one turn.
pacer's own agent does not carry this residual risk: it can reach nothing but the data pacer hands it.

## What it can do

Nothing on its own. It can propose a retry, stop, answer, pause (at most 24 hours), resume, a prefilled New task, or a link.
Each appears as a card whose text pacer writes from the operation; the assistant's own words sit beneath it. The app runs
the operation with your session only after you press the card's button.

A card for a task action also carries what the prompt shows, drawn by pacer from the task's own record and never from the
assistant's words: `facts` (the rows Task, Runs on and Changes), `question` (for example "Retry Fix updater banner?"),
`subject` (the task's title, one clipped line) and, once you answer, `decidedAt` (when, in whole seconds). Every line is
redacted and then clipped. Refreshing a card whose task has changed redraws these from the task as it is now, so you
confirm with the current facts, and the card's `expect_rev` becomes the task's current revision. The operation checks that
revision when it runs: if the task changed after you saw the card, the operation is refused and the card goes stale. An operation refused for any other reason (the task cannot be
retried, its worktree is gone) leaves a failed record with that reason instead.

A proposal takes the composer's place when the answer ends. If you are typing a draft it waits behind "1 proposal waiting"
instead, and appears when you open it or finish the draft. Its buttons answer only a press made after it has been in view
for a moment, so a double click never confirms the next one. Keys pressed in the sheet never run the page's shortcuts.

## Commands, mentions and the context meter

Typing `/` at the start of an empty message lists pacer's own commands: `/new`, `/summarise`, `/scope` (goes to the context
choice), `/fork` and `/resume` (opens your chats). The arrow keys move, Enter or Tab runs the highlighted one, and Escape
closes the list and keeps your text. A command that cannot run now says why. Anything else that starts with `/`, such as a
path, is an ordinary message. Commands an agent has of its own are not listed.

Typing `@` at the start of a word finds agents, tasks and repositories, at most eight. Choosing one adds a pill above the
message and leaves what you typed as it is: "Why did @upd fail" is sent in those words, and the pills go with it as
[mentions](#mentions). After a bare `@` the word is completed to `@task`, `@agent` or `@repository`; a title never enters
your question. A chosen `@` word opens the list again only if you edit it. Enter waits while the list is still searching
with nothing to choose, and sends once nothing matches; Escape closes the list. Five mentions are the most. Remove one with
its button, or with Backspace at the start of the field; the text stays. Pills
belong to the chat's draft: they stay with it when you change chats or views, come back if the question could not be asked,
and wait with a queued follow-up. A repository context finds only that repository and its tasks; a chat about one task
offers no mentions.

`/summarise` shortens the chat's older turns (see [Summaries](#summaries)). It can take two minutes: you can read, type or open
another chat meanwhile. A question typed in a chat you have already started waits in its queue until the summary is done;
in a new chat it is refused until then.

The agent pill says how full the chat's context is, for example "Claude Code · context 38%" ("about 38%" for an
[estimate](#context-figure-and-model-list)). The full view shows it in the right panel while that is open, with a tick at 90% where pacer summarises by itself.
There is no meter until there is a figure, and a summary clears it until the next answer.

## Follow-ups while it answers

You can keep typing while an answer is running. Enter queues the text as a card ("Queued · sends when this answer
finishes"), up to five per chat, and the next one is asked when the answer ends. Queued follow-ups belong to the chat they
were typed in, are kept in this browser tab (a reload keeps them, another window has its own) and are never sent into
another chat. **Send now** stops the running answer and asks that follow-up next; **Remove** drops it. The queue waits
while a proposal needs your answer, and it does not send on its own after you press Stop, after an answer that failed, or
after an ask that failed (for example at the daily limit): the card says why, and **Send now**, or a question the
assistant takes, resumes.

## Chats and the full view

The button with the chat's title opens your chats, newest first, each with the mark of the account that answered last and
either the time or "answering now". Choosing one shows it; a chat you leave while it is being answered keeps going, and is
followed again when you return. Every chat keeps its own draft, queued follow-ups and proposals. A follow-up queued in a
chat you left is asked when you come back to it, if the answer it waited for finished. The assistant still answers one
question at a time, so a question in another chat is refused until then. **New chat** starts an empty one.

**Expand**, at the sheet's top right beside Close, turns the sheet into the full view where it is, without leaving the
page: the same sheet fills the content area between the top bar and the status bar, on the aurora, and the page's own side
panels step aside. The conversation stays in a centered column with the composer at the bottom. The chats are a panel on
the left, where you can search them, and the chat's details (where it runs, how full its context is, what it can read) a
panel on the right. Each panel can be hidden with its button in the header, ⌘B and ⌥⌘B (Ctrl-B and Alt-Ctrl-B elsewhere);
hidden, or in a window narrower than about 1,100 pixels, the chats are a menu in the header and the details come from the
agent button in the composer. The header also has the chat's title and **Fork chat**, which copies the chat and shows the
copy. **Collapse** returns to the sheet. ⇧⌘E (Ctrl-Shift-E) expands and collapses, and opens a closed sheet expanded.
Escape collapses the full view first, then closes the sheet. The sheet opens at the size you left it, with the panels as
you left them. What you typed, the running answer and the queue carry over, and the composer keeps focus.

`#/assistant` opens the full view over the page you were on; Collapse returns to that page with the sheet open, and Close
or Back leave it closed. Moving to another page from a full view opened in place collapses it to the sheet. Narrow
screens have no Expand: there the sheet already fills the window.

## Limits, history and cost

Defaults: 32,000 input and 8,000 output tokens per question, 6 tool rounds, one question at a time, 50 a day. History is
stored on this machine in pacer's home, kept 30 days and at most 200 conversations, and **Clear history** deletes it. Each
turn's token usage is recorded as assistant use, apart from your tasks, with a `measured`, `partial` or `unknown` coverage. A cancelled answer is recorded with no usage, though the model's provider may still bill the input.

## Entry points, and what is deferred

⌘J (Ctrl-J elsewhere) and the "Ask pacer" pill open the sheet, which opens with the task's scope when you are on a task.
Not built yet, and recorded here so nobody looks for them: the ⌘K menu's `?` ask mode, its "Ask: …" result and footer hint,
and a top-bar "Ask pacer" button. The command menu is a separate change; it calls `assistantEntry.ask({ text,
newConversation })` and reads `assistantEntry.available()` (`app/src/shell/assistant-entry.ts`), which is the whole contract.
Also deferred: streamed tokens from pacer's own agent (it returns the whole answer; Claude Code, Codex and OpenCode stream theirs), retrying on a different
executor, an Insights row for assistant use, and a native agent CLI backend.

## The per-turn stream

`assistant.ask` returns `{ conversationId, turnId }`; the answer follows on `GET /v3/assistant/turns/<turnId>/stream`
(Server-Sent Events, same authentication as every route, in memory only, at most ten frames a second). Each `data:` line is
JSON: `{ "status": "Thinking…" }`, `{ "delta": "<text>" }`, `{ "item": <journal item> }`, `{ "snapshot": [<journal item>, …] }`, `{ "context": { "used", "max", "estimated" } }` or
`{ "done": { "state": "done|error|cancelled", "error"? } }`. After `done`, read the turn with `assistant.turn`.
The agent CLIs stream their answer as they write it (Claude Code runs with `--include-partial-messages`). Deltas are
redacted together, not one by one, so a secret cut across two of them is still removed: text is sent up to the last
whole word, and text that may still turn out to be a secret is held: anything that may begin a configured secret or
your home path (even one with spaces), an open PEM block until its END line, an Authorization header until the end of
its value's line, and `Bearer` until its token arrives. The last words follow when the answer ends, just before its
`answer` item. A run that ends without an answer (for example a resumed session that failed, before pacer retries)
sends `{ "reset": true }`: drop the text streamed so far, the retried run's text follows. Claude Code sends the text it
writes after a tool call in one burst; the app shows a burst within about a second (at once under reduced motion or
**Still aurora**), and an answer it draws again, in the other view or after you come back, keeps what was shown. Other windows
learn that History changed from an `assistant` event that carries no text.

### Chats and forks

`assistant.conversations` lists chats newest first. Each row has `id`, `title`, `updatedAt`, `turns`, the `account` and
`backend` it [runs on](#where-a-chat-runs) (an older chat has its newest turn's account and a null backend) and `running`, whether its newest turn is still being answered. The app draws the
agent mark from the account: if the account can answer both through pacer's agent and through an agent CLI, the mark is the
one the assistant is set to now.

`assistant.fork { id, uptoTurnId? }` copies a chat into a new one titled "<title> (copy)" and returns
`{ conversationId }`. It copies the turns up to and including `uptoTurnId` (all when absent) with their journal items, in
one transaction, under new turn and item ids. The copy runs where the original does and keeps its summary if every turn the summary
stands in for is copied. It has no context figure, no backend session (its first turn starts a fresh one), no usage
rows (a fork is not a question, so nothing counts toward `turnsPerDay`), no running turn, and no proposal still waiting for
an answer: a pending or stale one, and the proposal item that points at it, stay with the original so it does not wait in
two chats. Links the answer offers and the receipts of settled cards are copied; a failed one can be tried again from the
copy, under the same revision check as in the original. An unknown chat, or a turn that is not in it, is `not_found`. Executors
cannot use it, like every `assistant.*` op.

### The journal

Each turn keeps a journal: an ordered list of items, `TurnView.items` on `assistant.turn` and `assistant.conversation`. An
item has `id`, `turnId`, `seq` (fixed order) and `rev` (rises by one with every change to that item), and a `kind`:

- `question`: the redacted question.
- `tool`: one tool call, drawn by pacer and never by the model: `name`, `category`, `verb`, `target` (one line of at most
  80 characters built from the tool's validated parameters; arguments the tool refuses are not shown, and `propose_action`
  shows a fixed line), `state` (`running`, `done` or `failed`), `ms`, and `output` (the tool's result, at most 2 KiB,
  with `truncated`). The output is the redacted, projected result the model saw, including its `<data tool="…">` wrapper.
  It is kept with the turn for the retention period of the conversation.
- `proposal`: a card, by `cardId`.
- `notice`: a line of pacer's own, such as "Earlier messages were summarised to free space."
- `answer`: the final text and the turn's `state`.

Names, targets and outputs are redacted before they are shortened, so a secret is never cut below the redactor's match,
and every string is well formed Unicode.

Order on the stream: a subscriber gets `{ "status": "connected" }` first, then `{ "snapshot": [...] }` with every item so far, then one `{ "item" }`
frame for each later change (replace the item with the same `id`; a lower `rev` is stale). Older clients ignore frames
without `status`, `delta` or `done`. The final `answer` item arrives before the full-text `{ "delta" }` that closes a
turn whose backend did not stream. A client must show the answer from one source, the `answer` item or the deltas, not both.

A turn's items are stored when it ends. Until then they exist only on its stream, so while a client has to poll
`assistant.turn` instead, a running turn shows its question, and its tool lines appear with the answer.

## For plugin authors

`assistant` is a plugin extension point. A plugin answers a turn with `assistant.reply` (turn-level); the call-level
`assistant.respond` method is removed. The assistant point is served only by bundled plugins until installed plugins are
sandboxed. See the [plugin protocol](plugin-protocol.md).
