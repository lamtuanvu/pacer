# M3 A2 divergences: the Claude usage probe

`account.usage.check` of a Claude account with `usage: quota`, with the consent given, runs the small Claude Code task natively with the core off (`crates/server-ops/src/native/usage_jobs.rs`). It uses the same argument list, prompt, 60 second budget, scratch directory, environment allow-list and stored result as `src/usage/claude-probe.ts` and `src/core/account-usage-check.ts`. S1-X6 in `s1-divergences.md` is therefore closed core-off. With the core on the check still forwards (`forward/core_on.rs`); that forward and the S1-X6 row go with piece D2.

| Area | Native behaviour | TypeScript behaviour | Reason | Closes |
| --- | --- | --- | --- | --- |
| Probe output bound | The shared bounded runner keeps 1 MiB of stdout; a probe that writes 1 MiB or more fails with the usual "usage check failed" text | Fails above 2 MiB (`maxStdoutBytes`) | The runner `pacer_account_ops::net::run_with_stdin` is shared with the runner check and caps at 1 MiB; a one-turn `Reply with OK only.` stream is a few kilobytes | accepted |
| Probe failure detail | A spawn failure, a non-zero exit, a timeout and an oversized stream all answer the one fixed text | Same texts; a spawn failure is exit 127 and takes the same text | None | none |
| Real Claude Code | Proved with a stub agent on `PATH` (success, a non-zero quota-exceeded exit, no rate-limit event, a hung agent, a missing agent, a missing account folder) | Runs the real CLI | A real Claude run needs a signed-in account | UNVERIFIED |
