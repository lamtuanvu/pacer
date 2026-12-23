# M3 MCP1 divergences: plugin tools, `report_limit` and `guard_feedback` in `pacer mcp`

`pacer mcp` now lists and calls plugin tools as `plugin__<plugin>__<tool>` (`src/mcp/plugin-tools.ts`). It starts no plugin: the running service lists the tools, derives the caller and runs them. `report_limit` marks an account through `limits.report`; `guard_feedback` appends one line to `labels.jsonl`.

| Session | Plugin tools | `report_limit`, `guard_feedback` |
| --- | --- | --- |
| Planner | Those of the plugins the person opted in (`pacer plugin tools <id> on`) | Yes |
| Executor with a live work grant | Every enabled plugin's, as its own task. No grant reaches the plugin | No |
| Executor with no work grant, or only an enforcement token | None; a call is refused before the service is asked | As a planner's session, see below |
| Orchestrator (with or without a run grant), assistant | None; the name is not found or has no live grant | No |

- **During a session:** every `tools/list` asks the service, so an opt-in, a disable or a new grant shows at the next list and at the next call. TypeScript sends no `list_changed` for it, and neither does Rust.
- **No service:** the session has pacer's own tools. A plugin call answers `The selected service is unavailable` with a hint, or for a work grant `This operation requires a running service`. TypeScript answers the same.
- **`report_limit` and `guard_feedback` name no task.** They take an account's runner and a guard event id. TypeScript offers them to every session with no work or run grant and checks neither the role nor whether the event exists. Rust does the same.

## Fixed in the service for this

These calls were already native, but answered differently from TypeScript:

- A tool's description and its schema's titles, descriptions and example values were listed as the plugin wrote them. They are now one line each, without control, invisible or direction characters.
- One plugin could hold all four running calls. A plugin now has at most two, and one place is kept for a plugin with none.
- A plugin's own error showed as host text around raw JSON with the code `plugin_unavailable`. It now shows the plugin's message and code.
- An invalid result was `internal`. It is now `plugin_refused`, with a line in the plugin's log.
- `plugin.tool.allow` refused a bundled plugin for having no grant.
- A tool or command call went on for up to 60 s after its caller left. It now ends, and the plugin gets `$/cancel`.

## Differences that remain

| Id | TypeScript | Rust | Why |
| --- | --- | --- | --- |
| MCP1-1 | An invalid result also says which field was wrong | `plugin <id> returned an invalid mcpTool.call result` | The schema library's words |
| MCP1-2 | An argument with half a surrogate pair reaches the plugin | Refused with `native operations cannot represent lone UTF-16 surrogates or nonfinite numbers` | As every other native tool |
| MCP1-3 | `pacer mcp` run by a person at a terminal is the person's | Always a planner's | A client talks over a pipe. The planner sees less, never more |
| MCP1-4 | With `PACER_ASSISTANT_GRANT` set outside `--assistant`, the session is a planner's | It has no tool at all | Existing native choice |
| MCP1-5 | The token file is read whatever its mode, and the health probe waits 300 ms before a call | An unsafe token file is refused, and the probe waits up to 1.5 s, three times | Shared with every other native service call |
| MCP1-6 | `pacer-design` tools work | Closed by N6c1, but `check`, `handoff` and `verify` still answer `isError` | N6c2 and N6c3 port those three |
| MCP1-7 | A plugin error text is cut at 2,000 UTF-16 units | At 2,000 characters | Existing |
