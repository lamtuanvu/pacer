import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { fixturePath, render } from "../scripts/gen-messaging-override-cases";

test("the messaging override fixture matches messagingOverrideSchema", () => {
  // Stale: run `bun scripts/gen-messaging-override-cases.ts` and review the diff.
  expect(readFileSync(fixturePath, "utf8")).toBe(render());
});
