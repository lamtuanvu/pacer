import { expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { findViolations } from "../scripts/check-no-src-imports";

test("no build, release, dev or live-harness script reaches src/ (P3)", () => {
  expect(findViolations()).toEqual([]);
});

test("the check reports direct, dynamic and transitive src/ imports", () => {
  const root = mkdtempSync(join(tmpdir(), "no-src-"));
  try {
    for (const dir of ["src", "scripts/lib", "test"]) mkdirSync(join(root, dir), { recursive: true });
    writeFileSync(join(root, "src/thing.ts"), "export const x = 1;\n");
    writeFileSync(join(root, "test/helper.ts"), 'export * from "../src/thing";\n');
    writeFileSync(join(root, "scripts/direct.ts"), 'import { x } from "../src/thing";\nconsole.log(x);\n');
    writeFileSync(join(root, "scripts/dynamic.ts"), 'await import("../src/thing");\n');
    writeFileSync(join(root, "scripts/transitive.ts"), 'import "../test/helper";\n');
    writeFileSync(join(root, "scripts/clean.ts"), 'import "./lib/ok";\n');
    writeFileSync(join(root, "scripts/lib/ok.ts"), "export const ok = true;\n");
    const found = findViolations(root);
    expect(found.map(v => v.split(" -> ")[0]).sort()).toEqual(["scripts/direct.ts", "scripts/dynamic.ts", "scripts/transitive.ts"]);
  } finally { rmSync(root, { recursive: true, force: true }); }
});
