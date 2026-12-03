import { expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { TRIAGE_DOC, classify, main, render, triage } from "../scripts/test-triage";

const c = (path: string, text: string, imports: string[] = []) => classify({ path, text, imports });

test("parity wins over everything", () => {
  expect(c("test/native-x-parity.test.ts", "", ["src/api/ops.ts"])).toEqual({ bucket: "parity", signal: "parity" });
  expect(c("test/a.test.ts", "", ["test/parity-harness.ts", "plugins/pacer-ssh/index.ts"]).bucket).toBe("parity");
  expect(c("test/a.test.ts", "if (process.env.PACER_TEST_NATIVE_FRONT_DOOR) {}").bucket).toBe("parity");
});

test("plugin source imports are plugin tests; bundled.ts alone is not", () => {
  expect(c("test/plugins-ssh.test.ts", "", ["plugins/pacer-ssh/index.ts", "src/plugins/registry.ts"]).bucket).toBe("plugin");
  expect(c("test/plugins-bundled.test.ts", "", ["plugins/bundled.ts", "src/plugins/registry.ts"]).bucket).toBe("src-unit");
});

test("spawning the CLI or binary is e2e", () => {
  expect(c("test/cli-x.test.ts", 'Bun.spawnSync([process.execPath, "src/cli.ts", "status"])', ["src/types.ts"]).bucket).toBe(
    "binary-e2e",
  );
  expect(c("test/bin.test.ts", 'spawnSync(join(root, "target/debug/pacer"), ["--version"])').bucket).toBe("binary-e2e");
  expect(c("test/no.test.ts", 'const s = "src/cli.ts";').bucket).toBe("kept");
});

test("src imports are unit tests; everything else is kept", () => {
  expect(c("test/tasks-store.test.ts", "", ["src/tasks/store.ts"])).toEqual({ bucket: "src-unit", signal: "src" });
  expect(c("test/app-x.test.tsx", "", ["app/src/app.tsx", "packages/view-model/src/words.ts"])).toEqual({
    bucket: "kept",
    signal: "none",
  });
});

function fixtureTree(): string {
  const root = mkdtempSync(join(tmpdir(), "m3-triage-"));
  const write = (rel: string, text: string) => {
    mkdirSync(dirname(join(root, rel)), { recursive: true });
    writeFileSync(join(root, rel), text);
  };
  write("src/tasks/store.ts", "export const x = 1;\n");
  write("test/tasks-store.test.ts", 'import { x } from "../src/tasks/store";\nexport { x };\n');
  write("test/cli-run.test.ts", 'Bun.spawnSync(["src/cli.ts"]);\n');
  write("test/fixtures/orca/a.json", "{}\n");
  write("test/fixtures/orphan/b.json", "{}\n");
  write("test/__snapshots__/tasks-store.test.ts.snap", "snap\n");
  write("test/__snapshots__/gone.test.ts.snap", "snap\n");
  write("test/app-ui.test.tsx", 'import { y } from "../app/src/y";\nexport { y };\n');
  write("app/src/y.ts", "export const y = 1;\n");
  write("test/loads-orca.test.ts", 'const p = "fixtures/orca/a.json";\nexport { p };\n');
  return root;
}

test("triage groups data by fixture directory and marks orphan groups unreferenced", () => {
  const root = fixtureTree();
  try {
    const result = triage(root);
    const byPath = new Map(result.code.map((r) => [r.path, r]));
    expect(byPath.get("test/tasks-store.test.ts")).toMatchObject({ bucket: "src-unit", transitiveSrc: true, src: 1 });
    expect(byPath.get("test/cli-run.test.ts")?.bucket).toBe("binary-e2e");
    expect(byPath.get("test/app-ui.test.tsx")).toMatchObject({ bucket: "kept", transitiveSrc: false });
    const groups = new Map(result.data.map((d) => [d.group, d.buckets]));
    expect(groups.get("test/fixtures/orca")).toEqual(["kept"]);
    expect(groups.get("test/fixtures/orphan")).toBe("unreferenced");
    expect(groups.get("test/__snapshots__")).toEqual(["src-unit"]);
    expect(result.data.reduce((sum, d) => sum + d.files, 0)).toBe(4);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("main --check fails on a stale doc and passes after a write (CT-4 negative)", () => {
  const root = fixtureTree();
  try {
    mkdirSync(join(root, "docs/testing"), { recursive: true });
    expect(main(["--root", root, "--check"])).toBe(1);
    expect(main(["--root", root])).toBe(0);
    expect(existsSync(join(root, TRIAGE_DOC))).toBe(true);
    expect(main(["--root", root, "--check"])).toBe(0);
    writeFileSync(join(root, TRIAGE_DOC), "stale\n");
    expect(main(["--root", root, "--check"])).toBe(1);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("render is deterministic and free of machine paths", () => {
  const root = fixtureTree();
  try {
    const first = render(triage(root));
    expect(render(triage(root))).toBe(first);
    expect(first).not.toMatch(/\/Users\/|\/Volumes\//);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("the committed triage doc is current and classifies every test file once", () => {
  const repo = join(import.meta.dir, "..");
  const result = triage(repo);
  const paths = result.code.map((r) => r.path);
  expect(new Set(paths).size).toBe(paths.length);
  for (const row of result.code) expect(["binary-e2e", "src-unit", "kept", "parity", "plugin"]).toContain(row.bucket);
  expect(readFileSync(join(repo, TRIAGE_DOC), "utf8")).toBe(render(result));
});
