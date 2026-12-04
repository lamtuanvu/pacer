import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { Glob } from "bun";
import { offenders } from "./protocol-schema-package.test";

const ROOT = join(import.meta.dir, "..");

test("packages/view-model imports only its own files and @pacer/protocol-schema", () => {
  expect(offenders(join(ROOT, "packages", "view-model"), new Set(), ["@pacer/protocol-schema"])).toEqual([]);
});

test("the src view-model paths re-export the package's functions", async () => {
  expect((await import("../src/view-model/words")).taskStatus).toBe((await import("@pacer/view-model/words")).taskStatus);
  expect((await import("../src/link/envelope")).reduce).toBe((await import("@pacer/view-model/link/envelope")).reduce);
  expect((await import("../src/dispatch/tier-select")).selectModel).toBe((await import("@pacer/view-model/dispatch/tier-select")).selectModel);
});

test("app imports no moved module from src", () => {
  // Every src/ shim that re-exports the package is a moved module; derive the list from the shims.
  const moved: string[] = [];
  for (const file of new Glob("**/*.ts").scanSync({ cwd: join(ROOT, "src") })) {
    const text = readFileSync(join(ROOT, "src", file), "utf8").trim();
    if (/^export \* from "@pacer\/view-model\/[^"]+";$/.test(text)) moved.push(file.replace(/\.ts$/, "").replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  }
  expect(moved.length).toBeGreaterThan(40);
  const moved_import = new RegExp(`(\\.\\.\\/)+src\\/(${moved.join("|")})(?=["'])`);
  const bad: string[] = [];
  for (const file of new Glob("src/**/*.{ts,tsx}").scanSync({ cwd: join(ROOT, "app") }))
    if (moved_import.test(readFileSync(join(ROOT, "app", file), "utf8"))) bad.push(file);
  expect(bad).toEqual([]);
});
