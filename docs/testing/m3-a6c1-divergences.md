# M3 A6c1 divergences: interactive tasks with the core off

## A new plain task that no runner can take (RC5-1)

A TypeScript delegate started a runner at once; when that runner found nobody it ended the task (the end of `runTaskOnce`, `src/tasks/runner.ts`). The native drain left such a task `queued` with no reason. It now ends it (`crates/runner/src/drain/nobody.rs`): `failed`, or `limit` when a runner is out of budget, with `no executor available (<runner>: <reason>, ...)`, the requested runner's own text, or `executor not working: <reason>` for a broken one.

| Area | Native | TypeScript | Why | Status |
| --- | --- | --- | --- | --- |
| Which tasks end | A plain task on its first look (no `queue` entry), and a person's root that just lost its work node | The same: a runner exists only for those; a task that already waits is the drain's and goes on waiting | | matches |
| Managed work, a person's strict root included | Never ends here; it waits as before | `no_candidate`'s rules | A3d holds are untouched (tested) | matches |
| A requested runner that is not available | Blocked by the person or out of budget: the task fails at once. Any other reason: another ranked runner takes it, `executorFallback` is recorded and the report starts with `requested <x> unavailable (...)`. Full: it is waited for | The same | Native pinned the request and waited for ever | fixed |
| A conversation whose chosen runner is unavailable, and a planner turn whose planner is | Wait `waiting_retry` with the reason, looked at again every 30 s | Wait with the reason | Only the `nextAt` differs | matches |
| Runners removed by route policy | `excluded by plugin <ids>` names every policy plugin that was asked | Names the plugin that removed it | The native gate does not report which plugin removed a runner | accepted |
| A continued turn (`Turn requested`) whose runner is unavailable | Goes on waiting | Its runner ends the task | It has a `queue` entry natively; not a new task | open, reported |
