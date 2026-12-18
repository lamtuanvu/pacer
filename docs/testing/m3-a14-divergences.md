# M3 A14 divergences

| ID | Area | Divergence | Status |
| --- | --- | --- | --- |
| M3-A14-1 | Planner providers | An external planner provider runs only inside a serving core-off `pacer serve` host. The stdio door and the CLI have only a disk-only host, so they find no provider and answer `plugin_unavailable`, as TypeScript does when no plugin host is running. With the core on, `serve` creates no host and the TypeScript core serves the op. | Accepted. |
| M3-A14-2 | Planner commands | `capability.planner.run` returns command output inline (stdout and stderr, each capped at 512 KiB) instead of through output handles. | Accepted. |
| M3-A14-3 | Planner reads | A read over 256 KiB is served by ranged reads from one hardened full read; the plugin sees the same bytes as with TypeScript. | Accepted. |
| M3-A14-4 | Planner reads | `capability.fs.list` matches globs with a small `**`/`*` matcher, not `Bun.Glob`. Character classes and brace sets are not supported. | Follow-up if a plugin needs them. |
| M3-A14-5 | Handshake | `plannerInstallTransactions` is now offered at hello. This supersedes the ADR 0037 X2 note that the Rust host never offers it. | Accepted. |
| M3-A14-6 | Selection | Core-on `config.set planner` with the bundle disabled and an external provider still refuses natively, since no host runs to start the provider (pre-existing A4 behaviour). | D2 removes the forward path. |
| M3-A14-7 | Selection | `planner.detect` and `planner.check` provider selection is not ported; only `planner.preview`, `planner.install` and `planner.uninstall` are. | Open question for the planner. |
| M3-A14-8 | Test seam | `PACER_TEST_SEAM_PLANNER_DEADLINE_MS` shortens planner call deadlines in a `test-seams` build only. | Accepted. |
