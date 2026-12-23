# M3 N6c1 divergences: `pacer-design` base tools, canvas grants and skill files that follow a plugin

The bundled design plugin now runs inside the Rust service (`crates/design`). It is off by default, and only `canvas.kind.enable` turns it on. Off, none of its tools, commands, workflows or skill files exist and no canvas folder is granted to it.

| Caller | Tools and commands | Canvas projects it reaches |
| --- | --- | --- |
| The person | Yes | The registered ones, and the sources their design systems link |
| Planner session | Once the kind is on (that is the person's opt-in) | The same |
| Executor with a live work grant | Yes | Only its task's copy of a project, or a project that lives in its worktree, with sources inside that worktree |
| Executor with no work grant, orchestrator, run grant, assistant, enforcement token | No | None |

- **Files go through the host.** The plugin crate opens no file, starts no program and uses no network; a test scans it for that. Each folder is granted for one call, a source is read only, and `from` must name a folder below the repository.
- **A call that names a project** also gets read-only copies of the service's layout reports and approvals of it. They are private to the user and removed when the call ends. A folder left by a killed process is removed by a later call.
- **Skill files follow the plugin.** Enabling a plugin takes its skill text once and writes it to every connected agent; disabling it removes the files and the empty folders. A file the person changed stays, and the answer's `skillNotes` says so. Before this, the native service wrote plugin skills only at the next connect and never took an installed plugin's text at all.

Checked against TypeScript: `scripts/m3-n6c1-fixtures.ts` runs the TypeScript plugin over in-memory folders for 39 scenarios (99 calls) and commits every answer and written file to `test/fixtures/m3-n6/design-tools.json`. `crates/design/tests/parity.rs` replays them and compares byte for byte.

## Differences

| Id | TypeScript | Rust | Why | Closes |
| --- | --- | --- | --- | --- |
| N6C1-1 | `check`, `handoff` and `verify` work | They answer `The design tools are not available in this build yet.` with `isError`. A board check fails and shows as failed, never as clean | Built next | N6c2, N6c3 |
| N6C1-2 | A plugin can ask for the layout of a built screen (`canvas.urlReport`) | `unavailable`, reason `no_renderer` | The renderer is deferred past M3 | after M3 |
| N6C1-3 | An invalid JSON file is described in the JavaScript parser's words | In the Rust parser's words, after the same `the tokens file is not valid JSON: ` | Library words | accepted |
| N6C1-4 | A skill file that can't be opened is described in Node's words | In the system's words | Library words | accepted |
| N6C1-5 | A "not installed" line over 1,024 characters makes the taken skill text unreadable | The line is cut at 1,000 characters | It would hold the plugin's skills in place for no reason | accepted |
| N6C1-6 | The design workflow's prompts are in `plugins/pacer-design` | Both languages read `crates/design/assets` | One copy | accepted |
