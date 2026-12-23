# M3 N6a1 divergences: the bundled plugin registry

With the core off, `pacer plugin list`, `enable`, `disable` and `doctor` now see the 14 plugins compiled into pacer (`plugins/bundled.ts`) as the TypeScript registry lists them: bundled rows first, `bundled: true`, `offByDefault` honoured, an installed folder with a bundled id not listed. Before N6a1 the native registry listed only `$PACER_HOME/plugins/<id>` folders, so a fresh home showed none of them and `plugins.disabled` had no effect on the built-in consumers.

Where the pieces live:

| Piece | Where |
| --- | --- |
| The table: `index.json` (order, `offByDefault`, `executable`) and one manifest per row | `crates/plugin-ops/bundled/` (`assistant-pacer` keeps `crates/assistant-pacer/manifest.json`). TypeScript imports the same files (`plugins/bundled.ts`, each `manifest.ts`); Rust embeds them with `include_str!` |
| Row state (`disabled`, `needs_grant`, `refused`, `idle`), `is_on`, `granted`, `covering_grant`, the `Builtin` and `BuiltinCaps` traits | `pacer_plugin_ops::bundled` |
| Rows in `Host::snapshot`, the shadow rule, the host-routed call | `crates/plugin-registry/src/builtin.rs` and four hooks in `host.rs`; `discover.rs` is untouched |
| The enable core (`covered`, grant write) | `MutationOperations::enable` in `crates/plugin-ops/src/mutations.rs`; `plugin.enable` is a thin arm over it |
| Consumers of the table | planners (`bundle_enabled`), setup (`policy.rs` list), server-ops skill sources, status `BuiltinDoor`, the classifier adapters |

Checked against TypeScript: `scripts/m3-n6-fixtures.ts` runs the TypeScript `pacer plugin list --json` for six scenarios (fresh home, design turned on, design with a stale grant, classify disabled, a folder shadowing `pacer-usage`, the native sibling present) and commits the answers to `test/fixtures/m3-n6/plugin-list.json`; `crates/acceptance/tests/bundled_plugins.rs` compares the native list with them row by row, with nothing normalized.

| Area | Native behaviour | TypeScript behaviour | Reason | Closes |
| --- | --- | --- | --- | --- |
| State of an on built-in | Always `idle`, `pid` null, `served` empty, `protocol` null, `restarts` 0 | The same: a bundled plugin never has a process in the registry's listing | A built-in has no process by M3's definition (class A is compiled-in code, class B runs in-process) | accepted |
| `diagnostic.ping` of a built-in | `{}` for every on row, answered by the host; any other method of a row with no registered `Builtin` is refused (`plugin <id> answers no request in this build`) | Answered by the plugin's own handler | Class A consumers call compiled-in code, not the registry. Class B (`pacer-design`) registers a `Builtin` in N6c1 | open: N6c1 |
| Version check of the `assistant-pacer` sibling | A sibling next to `pacer-core` (or the running binary) must report this build's version (`PACER_BUILD_VERSION`, else the package version, as `currentVersion()`), else the row is `refused` with `native executable pacer-assistant-pacer is outdated (reports X, pacer is Y)`. `PACER_ASSISTANT_PACER_BIN` skips the check | The same (`inspectBundledNativeExecutable`) | none; the native assistant runs in process, so only the person's switch (not `refused`) turns the pacer backend off | closed |
| Where an installed folder with a bundled id is reported | Not listed, logged once to `logs/plugins/<id>.log` (`installed folder shadows the bundled plugin <id>`), logged again if the folder goes and returns | The same (`refusedShadows`) | none | closed |
| `pacer-classify` listing | `net.http` scopes are the hosts of the configured `ollama` and `jev` adapters, from the strategy file at each snapshot; an unreadable strategy keeps the manifest's own scopes | The same (`classifierGeneration`), and an invalid classifier section makes the whole refresh throw | A listing that fails entirely for one bad section is not worth copying | accepted |
| Disabled `pacer-classify` | `default_adapters` gives each adapter the provider `find("classifier")` names: the built-in adapter while `pacer-classify` is on (bundled first, so an installed classifier plugin no longer outranks it), an installed plugin when the bundle is off, else an adapter whose ask fails with `plugin_unavailable: no enabled plugin provides classifier <id>`. `decide` falls back to the rules for a non-rules failure and propagates a rules failure | The same, and `routing.route` with a `goal` fails with `plugin_unavailable: no enabled plugin provides classifier rules` (it calls `decide` and keeps the error); the drain's hooks swallow it as TypeScript's do | The m3-a3b row "the bundled plugin's switch stays open" closes here | closed |
| Consumers of a disabled row | Each consumer takes TypeScript's none-branch (N6a2, below) | The same | see `docs/testing/m3-n6a2-divergences.md` | closed |
| Skill sources | `pacer-design` contributes its skill while its row is `idle` (a stored grant that covers the manifest, not disabled). A grant left by an older version (`needs_grant`) contributes none | The same (`agentSkillSources` takes enabled entries) | Before, a stored grant of any version counted | closed |
| `pacer-design` calls | The row, its tools, commands, workflows and `canvasCheck` kind list and the enable/disable state work. A call to it answers `plugin pacer-design answers no request in this build` until N6c1 registers its `Builtin` | Served by the plugin | N6c1 ports the plugin | open: N6c1 |
| Core on | Unchanged: the TypeScript core lists and runs the bundled plugins | n/a | D1 removes the core-on path | open: D1 |
