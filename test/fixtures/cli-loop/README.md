`status-text.txt`: output of the TypeScript `pacer status` (`bun src/cli.ts status`) in an empty home whose
`strategy.yaml` is the one `crates/acceptance/tests/cli_loop.rs` writes, with `codex` a stub on PATH and no usage data.
The Rust verb must print the same text.
