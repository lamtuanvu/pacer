import { describe, expect, test } from "bun:test";
import { stringifyStrategyYaml } from "../src/strategy/yaml";

// Literal bytes, independent of the Bun release running the test. The native core
// (`stringify_yaml_bun`, crates/config/src/doc.rs) writes the same layout.
describe("stringifyStrategyYaml", () => {
  const cases: Array<[string, unknown, string]> = [
    ["nested maps and an empty map", { accounts: { claude: { kind: "claude" } }, runners: { "claude-code": {} } },
      "accounts: \n  claude: \n    kind: claude\nrunners: \n  claude-code: \n    {}\n"],
    ["empty collections as map values", { a: [], b: {} }, "a: \n  []\nb: \n  {}\n"],
    ["sequence items of every shape", { a: [1, [2, 3], { b: 1 }, [], {}] },
      "a: \n  - 1\n  - - 2\n    - 3\n  - b: 1\n  - []\n  - {}\n"],
    ["maps inside sequences", [{ a: 1, b: [1] }, [1, 2], [], {}], "- a: 1\n  b: \n    - 1\n- - 1\n  - 2\n- []\n- {}\n"],
    ["deep nesting", { a: { b: { c: [{ d: {} }] } } }, "a: \n  b: \n    c: \n      - d: \n          {}\n"],
    ["quoted keys and scalars", { "-k": [{}], "key with space": { x: "true" }, none: null, f: false, s: "a: b" },
      "\"-k\": \n  - {}\nkey with space: \n  x: \"true\"\nnone: null\nf: false\ns: \"a: b\"\n"],
    ["integer-like keys first", { b: 2, "1": 1, "0": 0 }, "\"0\": 0\n\"1\": 1\nb: 2\n"],
    ["empty top-level mapping", {}, "{}\n"],
  ];
  for (const [name, value, yaml] of cases) test(name, () => expect(stringifyStrategyYaml(value)).toBe(yaml));

  test("special numbers and escaped strings", () => {
    expect(stringifyStrategyYaml({ z: -0, nan: NaN, inf: Infinity, ninf: -Infinity, big: 1e21, ml: "a\nb", u: "x\u2028y" }))
      .toBe("z: -0\nnan: .nan\ninf: .inf\nninf: -.inf\nbig: 1e+21\nml: \"a\\nb\"\nu: \"x\\Ly\"\n");
  });

  test("round-trips through the parser", () => {
    for (const [, value] of cases) expect(Bun.YAML.parse(stringifyStrategyYaml(value))).toEqual(value);
  });
});
