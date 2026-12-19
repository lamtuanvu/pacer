# M3 A5 pairing divergences

M3 piece A5 answers discovery Pair natively with the core off: Pair is offered to the enabled, granted plugins that contribute `pairing`, through the plugin host of the service itself (`pacer-plugin-registry`), as `src/discovery/handover.ts` offered it through the TypeScript registry. This file lists where the native answer differs from the TypeScript one.

| Area | Native behaviour | TypeScript behaviour | Reason | Closes |
| --- | --- | --- | --- | --- |
| `discovery.respond` `pair` with no pairing plugin, core off | `{ok: true, pairing: {handedOver: false}}`; the prompt stays open and nothing is written | With the core on and no plugin: the same | Before A5 the core-off service answered `unavailable` (`No plugin that provides pairing is installed.`) because it had no handler. With a native handler the answer is the core-on answer; the CLI prints the same sentence for `handedOver: false` | fixed (M3 A5) |
| Pairing plugin error, timeout, crash or malformed answer, in the service log | The plugin's own log (`logs/plugins/<id>`, tag `host`) names only the kind (`plugin is unavailable`, `plugin did not answer in time`, and so on) plus the fixed `invalid pairing.start result: accepted` | The error text of the failed call | A crash message of the host can carry the plugin's last output; the pairing values (name, hints) and anything a plugin said must never reach a log or an event (SEC rules for plugin calls) | accepted |
| Core on | Unchanged: Pair is still handed to the core's registry (`CorePairing`) | Same | D5 switches the core-on wiring; A5 does not edit `serve/mod.rs` | D5 |
