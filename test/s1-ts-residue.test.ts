import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { DOC, render } from "../scripts/gate/s1-residue";

test("docs/testing/s1-ts-residue.md is fresh (regenerate: bun scripts/gate/s1-residue.ts)", () => {
  const committed = readFileSync(join(import.meta.dir, "..", DOC), "utf8");
  expect(committed).toBe(render());
});

test("the residue document carries no machine path", () => {
  const committed = readFileSync(join(import.meta.dir, "..", DOC), "utf8");
  expect(committed).not.toMatch(/\/(Users|Volumes|private|home)\//);
});
