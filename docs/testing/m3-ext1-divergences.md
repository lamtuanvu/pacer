# M3 EXT1 divergences: installed usage readers, notifiers and observation sources

With the core off, a folder plugin that contributes `usage`, `notifier` or `observation` is asked by the Rust service as TypeScript asks it. The features (`pacer-status`, `pacer-events`, `pacer-dispatch-ops`) reach the plugin host through `pacer_plugin_ops::consumers`; `crates/plugin-registry/src/consumers.rs` implements it and issues what each call may use. The bundled `pacer-usage` and `pacer-notify` stay compiled in. With the core on nothing changes: TypeScript owns the plugins.

| Kind | Asked when | Issued | Time | Failure |
| --- | --- | --- | --- | --- |
| `usage` (`usageCallSpec`) | `find`: the first enabled reader of the provider, bundled first, then `localeCompare` | Codex: the account's `sessions` folder (list it, and read `rollout-*.jsonl` below it), the `codex-cursors` store and, on a refresh, one `codex … app-server` live read. Ark: `arkcli usage plan …` and its cache. Metered: `opencode stats …` and its cache | 10 s | An error pacer raised keeps its code, the plugin's own reply does not (`CoreError: <text>`). A reading that breaks the schema is `plugin_refused: usage reader returned an invalid reading` |
| `notifier` (`deliverWithPlugins`) | No app or browser is live: every enabled one in UTF-16 id order until one delivers | The platform's one command with this title and body | 5 s each | `[warn] notifier.deliver failed` in that plugin's log, then the next one. The item stays pending when none delivers |
| `observation` (`collectObservations`) | Each refresh: every enabled or failing one, for every scope and method, all at once | Nothing | `dispatch.timeoutMs` for the wait, 5 s for the call | One `error` row for that scope and method; the refresh is `partial` and backs off |

## Differences that remain

| Id | TypeScript | Rust | Why |
| --- | --- | --- | --- |
| EXT1-1 | Every plugin call shares one admission: 8 run, 32 wait, the rest fail with `plugin registry call capacity exhausted` | The same numbers and text, counted over these three kinds only. Other calls (policy, tools, endpoints) are neither counted nor refused | The native host has no global admission. A flood of observations can't take a policy call's place |
| EXT1-2 | A CLI run without the service starts the plugin itself | It asks only what is compiled in; a provider whose only reader is installed says `no enabled plugin reads <provider> usage (pacer plugin list)` | Plugins run only inside the service natively (S2.11) |
| EXT1-3 | Asks to one non-reentrant plugin run in the order they were made | They enter in that order, but two that become ready together may swap | Each native call runs in its own task. It matters only for which rows of a too-slow plugin make the timeout |
| EXT1-4 | The `notifications` lock is held while notifiers run | It is not (S2.4). A pass waits at most 6 s plus 5 s for each notifier after the first | A slow notifier can't stall other writers of the ledger |
| EXT1-5 | A machine where no notifier could work keeps the item pending | Kept from S2.4: with no installed notifier and no platform command, the handoff is acknowledged. One installed notifier is enough to keep it pending | Existing native choice |
| EXT1-6 | At 10 s a usage read ends as either `Error: usage source <x> timed out` or the call's own `plugin_timeout`, whichever timer fires first | Always the first | The outer timer starts first |
| EXT1-7 | Refusals of `capability.*` requests word each check separately | The broker's texts (S2.12), with the same codes; each refusal is also recorded in the activity log | Shared with every other native plugin call |
| EXT1-8 | A plugin that dies in a call: `usage.read: plugin exited with code 3` or `usage.read: plugin stdout closed`, whichever is seen first | `usage.read: plugin <id> exited with code 3` | The native host's text (S2.11), with the same code `plugin_unavailable` |

`reentrant: true` now has its TypeScript meaning for every call to a folder plugin: its calls overlap on one child, and each carries its own `_meta.capabilityCall` token. Before, the native host ran them one at a time. A plugin that is not reentrant is unchanged and gets no `_meta`.
