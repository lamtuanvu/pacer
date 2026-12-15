`status-text.txt`: output of the TypeScript `pacer status` (`bun src/cli.ts status`) in an empty home whose
`strategy.yaml` is the one `crates/acceptance/tests/cli_loop.rs` writes, with `codex` a stub on PATH and no usage data.
The Rust verb must print the same text.

`tasks-json-ts.json`: the TypeScript `pacer tasks --json` row (`summarizeTask`, indent 1) for a done task built by hand in a script
(`bun` importing `src/tasks/api.ts`; no paths). `crates/cli-loop` unit tests rebuild the row from the `task.get` view and compare,
after dropping the fields the views do not carry (`requested_executor`, `placement.requested`, `result.files`, `result.acceptance.exitCode`).
