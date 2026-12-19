import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { fixturePath, render } from "../scripts/gen-plugin-load-parity-cases";

test("the plugin load parity fixture matches the TypeScript registry", () => {
  // Stale: run `bun scripts/gen-plugin-load-parity-cases.ts` and review the diff.
  expect(readFileSync(fixturePath, "utf8")).toBe(render());
});
