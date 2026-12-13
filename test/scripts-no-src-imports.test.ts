import { expect, setDefaultTimeout, test } from "bun:test";

// The whole-tree walk is slow under host load.
setDefaultTimeout(60000);
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { findViolations } from "../scripts/check-no-src-imports";

function tree(files: Record<string, string>): string {
  const root = mkdtempSync(join(tmpdir(), "no-src-"));
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), text);
  }
  return root;
}

test("no build, release, dev or live-harness script reaches src/ (P3)", () => {
  expect(findViolations()).toEqual([]);
});

test("the check reports direct, dynamic, transitive, workspace-package and unresolved imports", () => {
  const root = tree({
    "src/thing.ts": "export const x = 1;\n",
    "test/helper.ts": 'export * from "../src/thing";\n',
    "packages/leaky/package.json": JSON.stringify({ name: "@pacer/leaky", exports: { "./*": "./lib/*.ts" } }),
    "packages/leaky/lib/bad.ts": 'import "../../../src/thing";\n',
    "scripts/direct.ts": 'import { x } from "../src/thing";\nconsole.log(x);\n',
    "scripts/dynamic.ts": 'await import("../src/thing");\n',
    "scripts/transitive.ts": 'import "../test/helper";\n',
    "scripts/package.ts": 'import "@pacer/leaky/bad";\n',
    "scripts/typo.ts": 'import "../src/thing.mts";\n',
    "scripts/computed.ts": "const name = './x'; await import(name);\n",
    "scripts/clean.ts": 'import "./lib/ok";\n',
    "scripts/lib/ok.ts": "export const ok = true;\n",
    // Code that only appears inside a string or comment is not an import.
    "scripts/generated.ts": 'const code = `import x from "../src/thing";`;\nconst other = \'import y from "../src/thing"\';\n// import z from "../src/thing";\n',
  });
  try {
    const found = findViolations(root);
    expect(found.map(v => v.split(" -> ")[0]).sort()).toEqual([
      "scripts/computed.ts", "scripts/direct.ts", "scripts/dynamic.ts", "scripts/package.ts", "scripts/transitive.ts", "scripts/typo.ts",
    ]);
    expect(found.find(v => v.startsWith("scripts/typo.ts"))).toContain("unresolved relative specifier");
    expect(found.find(v => v.startsWith("scripts/computed.ts"))).toContain("computed import()");
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test("an allowed edge exempts only that import, not the rest of its file", () => {
  const root = tree({
    "src/a.ts": "export const a = 1;\n",
    "src/b.ts": "export const b = 1;\n",
    "conformance/host.ts": 'import "../src/a";\nimport "../src/b";\n',
    "scripts/gate.ts": 'import "../conformance/host";\n',
  });
  try {
    expect(findViolations(root, undefined, new Set(["conformance/host.ts -> ../src/a", "conformance/host.ts -> ../src/b"]))).toEqual([]);
    const partial = findViolations(root, undefined, new Set(["conformance/host.ts -> ../src/a"]));
    expect(partial).toEqual(["scripts/gate.ts -> conformance/host.ts -> ../src/b".replace("../src/b", "src/b.ts")]);
  } finally { rmSync(root, { recursive: true, force: true }); }
});
