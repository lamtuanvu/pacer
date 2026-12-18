# M3 A4 divergences: planner install by `config.set`

`config.set` of `planner` with `integrations` not `skip` runs the agent-connect transaction natively with the core off (S1-X13 in `s1-divergences.md`), in the order of `set` in `src/core/config.ts`: write the strategy edit, connect the new planner (`pacer_planners::manage::install_planner`, no `--mcp` change), retire the old planner's record, connect again when both used one folder (OpenCode endpoints), and put the old strategy text back if any step fails and nobody else has changed the file. The installer is wired in `crates/server-ops/src/native/planner_effects.rs`; `crates/config-ops/src/config_set_ops/planner_install.rs` keeps the edit, the unchanged check and the rollback. With the core on the change still forwards (`forward/strategy.rs`); that forward and the S1-X13 row go with piece D2.

| Area | Native behaviour | TypeScript behaviour | Reason | Closes |
| --- | --- | --- | --- | --- |
| Plugin-owned skills | Only the compiled-in planners and their own skills are written, as with `pacer install` core-off | The planner plugin host also writes enabled plugins' agent skills | Plugin skill sources are the plugin owner's (`agent_apply_sync::native_effects` forwards those homes on the core path) | D2, with the core-on forward |
| A disabled `pacer-planners` bundle | The compiled-in planners still install | Selection goes to an external planner plugin | Same | D2 |
| Door without an installer | A door that does not route `config.set` through `planner_effects::config_set` answers `unavailable` ("not available in this build yet") for a changed planner, with the file untouched | n/a | Layering: `pacer-config-ops` (layer 7) cannot depend on `pacer-planners` (layer 7) | none |
| Unknown planner agent | `planner plugin unavailable: <agent>` | `unsupported planner: <agent>` | Registry lookup text of the shared Rust connect | accepted |
| Real agent CLIs and folders | Proved with stub agents in a temporary HOME | Real | A real install needs real agents | UNVERIFIED |
