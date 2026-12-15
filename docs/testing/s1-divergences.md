# S1 core-off divergences from the TypeScript core

With `PACER_CORE=off`, the S1 operations (steps 15.2 and 15.3) and the S1.16 verbs answer natively. This file lists every place where the native answer intentionally differs from `src/` behaviour, with the reason and the step that closes it, or "accepted". Texts invented here exist only because TypeScript has no equivalent; a client must not depend on them.

| Area | Native behaviour | TypeScript behaviour | Reason | Closes |
| --- | --- | --- | --- | --- |
| `routing.route` unregistered relative repo | Adds the hint `No repository is registered as <value>.` | Same message, no hint | Plan 15.2: error naming the repo | accepted |
| `account.usage.check`, `limits.refresh` prototype names (`constructor`, `__proto__`) | `invalid_input`: `Unknown account <name>`; in `account.usage.check` the check runs before the strategy loads | Looks the name up on an object, so it proceeds with a function as the account | A TypeScript quirk; no prototype lookup (SEC intent) | accepted |
| `insights.summary` `from`/`to` of 2^64 and over | Number echoed in serde's spelling (exponent) | `JSON.stringify` digits below 1e21 | `serde_json::Value` holds no larger integer; equal as numbers | accepted |
| `job.get`, `job.cancel` for an unreadable or non-JSON job file | `invalid_input`: `unknown job <id>`; `job.list` skips it | Raw file or parse error (internal) | Plan 15.2; the corrupt-file condition is hidden from callers | accepted |
| `dispatch.dependencies.waive` reason with a lone surrogate | Cut text stored with U+FFFD | The engine stores the same replacement character, not run against Bun | Unconfirmed against `bun:sqlite` | 15.7 (verify against the oracle) |
| `dispatch.preview` with `dispatch.engine: plugin:*` | `unavailable`: `Plugin decision engines are not available with the core off (<engine>)`, hint to use `ladder` | Starts the plugin engine and answers its outcome or fallback | Plugin decision engines are not ported; the native service has no plugin runtime for them | the plugin-engine port (before 15.7 or the S8.1 flip) |
| `dispatch.explain` with `dispatch.engine: plugin:*` | Ranks by the ladder and reports `engine_not_running` | Same when the engine is not ready; it asks a ready engine | The engine is never running with the core off | with the plugin-engine port |
| `dispatch.explain` unreadable `strategyDraft` base, nested set/unset | `Invalid strategy draft` with hint `The base strategy could not be read.`; set/unset wording differs | The hint is the strategy problems or the thrown message | Invented text for an unreadable base | 15.7 |
| `dispatch.explain` planner sign-in (conversation) | Recomputed (`includePlannerSignIn`), as TypeScript | Recomputed | Closed in 15.3b | closed |
| `dispatch.preview`/`explain` slot use | Open agent sessions that are starting or alive hold a slot, as TypeScript | Same | Closed in 15.3b | closed |
| `attention.dismiss`/`snooze` of machine, session, setup, executor-down, account and desktop-update items | Core-off raises task-derived items only, so these ids answer `unknown attention item` | Raised from the status | Core-off snapshot has no such items | 15.5 |
| `attention.*` store root or entry that is a primitive | `internal`: `Attempted to assign to readonly property.` (a strict-mode TypeError in TypeScript) | The engine's own TypeError text | Wording of the engine's error is not matched | accepted |
| `mode.hold` `until` of 2^64 and over | Accepted; the file is spelled as `JSON.stringify` does (`1e+30`); the reply carries serde's number spelling | Accepted | Closed in 15.3b (reply spelling is equal as a number) | closed |
| `task.send` OS-level delivery failure | `Interactive input failed: ` plus the raw Rust error text | The prefix plus the JavaScript error text (for example `Error: Error: connect ECONNREFUSED ...`) | Error wording of the platform differs | accepted |
| `task.send` on a task with a backend-owned `live` worker | `unavailable`: `the <backend> backend cannot deliver live input` | Delivers through the backend | No backend delivery core-off | 15.7 |
| `task.send` 1.1 host delivery window ended after typing | Message ends with `... submitted: <reason>` without the doubled `Error: ` TypeScript prints | Doubled `Error: Error: ` prefix | A TypeScript wrapping artefact | accepted |
| `doctor.fix.delegate` core-off | Caller admission checked before the rerun and the scratch repository; admission runs on the blocking pool | Same order of effects | Closed in 15.3b | closed |
| `tasks --json` (S1.16.1) | Omits `requestedExecutor`, `executorFallback`, difficulty fields, `placement.requested`, `result.files`, acceptance `exitCode`/`shell`/`hint` | Prints them | `task.list` and `task.get` do not carry them | S1.16 follow-up |
| `tasks` text (S1.16.1) | No "controlled from" note for a running task | Printed | `task.session` is a stub | 15.x (native `task.session`) |
| `tasks` with the executor role and no grant (S1.16.1) | Refused (exit 2) | Exit 0 (read the task files directly) | The Rust verb reads through the op client; API-5 refuses executor sessions without a grant there | accepted (API-5) |
