// Generates crates/acceptance/tests/support/messaging_override_cases.json: each input below,
// run through `messagingOverrideSchema`, with the Zod issues `task.delegate` words from it
// (`<path>: <message>` joined by "; "). `bun scripts/gen-messaging-override-cases.ts` rewrites
// the fixture; `test/messaging-override-cases.test.ts` fails when the fixture is stale.
import { messagingOverrideSchema } from "../packages/protocol-schema/src/client/params/messaging-types";

/** An input whose key order matters: kept as text, since a JS object reorders integer-like keys. */
class Raw {
  constructor(readonly text: string) {}
}
const raw = (text: string): Raw => new Raw(text);

export const inputs: unknown[] = [
  1,
  null,
  "x",
  [],
  {},
  {"rules": []},
  {"rules": "x"},
  {"rules": [1]},
  {"rules": [{}]},
  {"rules": [{"effect": "maybe"}]},
  {"rules": [{"effect": "allow", "bogus": 1}]},
  {"bogus": 1},
  {"bogus": 1, "other": 2},
  {"max_turns": 0},
  {"max_turns": 1.5},
  {"max_turns": 10001},
  {"max_turns": "3"},
  {"max_turns": -1e+300},
  {"max_turns": 1e+300},
  {"liveness": {"interval_s": 5}},
  {"liveness": {"max_nudges": -1}},
  {"liveness": {"x": 1}},
  {"liveness": 1},
  {"liveness": {"escalate_after_s": 9.5}},
  { rules: Array(51).fill({ effect: "allow" }) },
  {"rules": [{"effect": "allow", "relation": []}]},
  {"rules": [{"effect": "allow", "relation": ["x"]}]},
  {"rules": [{"effect": "allow", "relation": "all"}]},
  {"rules": [{"effect": "allow", "relation": "any"}]},
  {"rules": [{"effect": "allow", "kinds": []}]},
  {"rules": [{"effect": "allow", "kinds": ["zz"]}]},
  {"rules": [{"effect": "allow", "repo": ""}]},
  {"rules": [{"effect": "allow", "executor": 5}]},
  {"rules": [{"effect": "allow", "from_kind": "x", "to_kind": "y", "from_position": "z", "grant": "q"}]},
  {"rules": [{"effect": "allow", "limits": {"per_minute": 0}}]},
  {"rules": [{"effect": "allow", "limits": {"max_bytes": 2000000}}]},
  {"rules": [{"effect": "allow", "limits": {"confirm": 1}}]},
  {"rules": [{"effect": "allow", "limits": {"x": 1}}]},
  {"rules": [{"effect": "allow", "limits": 5}]},
  {"rules": [{"effect": "allow", "limits": {"per_minute": 1.5}}]},
  {"max_turns": 5, "rules": [{"effect": "deny", "kinds": ["nudge"]}], "liveness": {"interval_s": 10, "max_nudges": 0, "escalate_after_s": 10}},
  {"rules": [{}, {"effect": "zz"}], "max_turns": 0},
  {"rules": [{"effect": "allow", "relation": 5}]},
  {"rules": [{"effect": "allow", "relation": [1]}]},
  {"rules": [{"effect": "allow", "relation": ["x", "y"]}]},
  {"rules": [{"effect": "allow", "relation": null}]},
  {"rules": [{"effect": "allow", "relation": {}}]},
  {"rules": [{"effect": "allow", "relation": ["self", "x"]}]},
  {"rules": [{"effect": "allow", "relation": true}]},
  {"rules": [{"effect": "allow", "relation": ["self"]}]},
  {"liveness": {"interval_s": "a"}},
  {"liveness": null},
  {"rules": null},
  {"max_turns": null},
  {"liveness": {"interval_s": 1e+300}},
  {"liveness": {"interval_s": -1e+300}},
  {"liveness": {"max_nudges": -1e+300}},
  {"liveness": {"max_nudges": 1e+300}},
  {"bogus": 1, "max_turns": 0},
  {"rules": [{"bogus": 1, "effect": "x"}]},
  {"rules": [{"effect": "allow", "kinds": "x"}]},
  {"rules": [{"effect": "allow", "kinds": [1]}]},
  {"rules": [{"effect": "allow", "repo": 5}]},
  {"rules": [{"effect": "allow", "from_kind": 5}]},
  {"rules": [{"effect": "allow", "limits": {"per_minute": 1e+300}}]},
  {"rules": [{"effect": "allow", "limits": {"per_minute": -5}}]},
  {"rules": [{"effect": "allow", "limits": {"max_bytes": 0}}]},
  {"rules": [{"effect": 5}]},
  {"rules": [[]]},
  {"rules": [null]},
  {"rules": {}},
  {"rules": [{"effect": "allow", "limits": {"x": 1, "y": 2}}]},
  {"rules": [{"effect": "allow", "a": 1, "b": 2}]},
  {"max_turns": true},
  {"max_turns": null},
  {"max_turns": 1e+300, "bogus": 1},
  { rules: Array(51).fill({ effect: "zz" }) },
  { rules: [...Array(51).fill({ effect: "allow" }), { effect: "zz" }] },
  {"rules": [{"effect": "allow", "relation": []}, {"effect": "allow", "kinds": []}]},
  {"rules": [{"effect": "allow", "relation": [], "kinds": []}]},
  {"max_turns": 0.5},
  {"max_turns": -0.5},
  {"rules": [{"effect": "allow", "limits": {"per_minute": 0.5}}]},
  {"liveness": {"interval_s": 1.5}},
  {"liveness": {"max_nudges": -0.5}},
  // Round 2: Zod wording and order.
  { rules: [{ effect: "allow", limits: { per_minute: 1.5 } }, ...Array(50).fill({ effect: "allow" })] },
  { rules: [{ effect: "zz" }, ...Array(50).fill({ effect: "allow" })] },
  { rules: [{ effect: "allow", repo: [] }] },
  { rules: [{ effect: "allow", executor: [] }] },
  { rules: [{ effect: "allow", executor: ["a"] }] },
  { rules: [{ effect: "allow", repo: {} }] },
  raw('{"b":1,"2":2,"1":3,"a":4}'),
  raw('{"x\\"y":1}'),
  raw('{"line\\nbreak":1,"\\u00e9":2}'),
  raw('{"rules":[{"effect":"allow","z":1,"10":2,"9":3}]}'),
  raw('{"liveness":{"q":1,"0":2}}'),
  raw('{"rules":[{"effect":"allow","limits":{"b":1,"1":2}}]}'),
  raw('{"4294967295":1,"01":2,"-1":3}'),
];

export function cases(): { messaging: unknown; messaging_raw?: string; error: string | null }[] {
  return inputs.map((input) => {
    const messaging = input instanceof Raw ? JSON.parse(input.text) : input;
    const parsed = messagingOverrideSchema.safeParse(messaging);
    const error = parsed.success ? null : parsed.error.issues.map((i) => `${["messaging", ...i.path].join(".")}: ${i.message}`).join("; ");
    return { messaging, ...(input instanceof Raw ? { messaging_raw: input.text } : {}), error };
  });
}

export const fixturePath = new URL("../crates/acceptance/tests/support/messaging_override_cases.json", import.meta.url);

export const render = (): string => JSON.stringify(cases(), null, 1) + "\n";

if (import.meta.main) await Bun.write(fixturePath, render());
