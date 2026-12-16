`ts-output.json`: what the TypeScript CLI (`bun src/cli.ts`) printed for the review verbs on settled tasks it held in a
temporary home (captured with a script that went away with the TypeScript verbs, S1.18d; the file is frozen). `seed` holds the task records (`$REPO` is the repository
path); `cases` holds each command with its exit code, stdout and stderr, paths written as `$PACER_HOME` and `$REPO`.
`crates/acceptance/tests/cli_review.rs` seeds the same tasks, runs the same commands against the Rust CLI and compares.
`review ... --retry-on` without a value is a table usage error in Rust, so that case is not compared (see
`docs/testing/s1-divergences.md`).
