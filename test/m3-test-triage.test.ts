import { expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { TRIAGE_DOC, classify, main, render, triage } from "../scripts/test-triage";

const c = (path: string, text: string, imports: string[] = []) => classify({ path, text, imports });

test("parity wins over everything", () => {
  expect(c("test/native-x-parity.test.ts", "", ["src/api/ops.ts"])).toEqual({ bucket: "parity", signal: "parity" });
  expect(c("test/a.test.ts", "", ["test/parity-harness.ts", "plugins/pacer-ssh/index.ts"]).bucket).toBe("parity");
  const marker = ["PACER", "TEST", "NATIVE", "FRONT", "DOOR"].join("_");
  expect(c("test/a.test.ts", `if (process.env.${marker}) {}`).bucket).toBe("parity");
});

test("other parity markers and the dist binary are covered", () => {
  expect(c("test/a.test.ts", "", ["test/read-model-rust-helpers"]).bucket).toBe("parity");
  expect(c("test/a.test.ts", "", ["test/native-plugin-door"]).bucket).toBe("parity");
  expect(c("test/a.test.ts", `if (process.env.${["PACER", "TEST", "RUST", "MCP"].join("_")}) {}`).bucket).toBe("parity");
  expect(c("test/a.test.ts", `if (process.env.${["PACER", "TEST", "REFERENCE", "CORE"].join("_")}) {}`).bucket).toBe("parity");
  expect(c("test/differential-x.test.ts", "").bucket).toBe("parity");
  // Literals are joined at runtime so this file's own text is not classified as an e2e test.
  const dist = ["dist", "pacer"].join("/");
  const release = ["target", "release", "pacer"].join("/");
  expect(c("test/bin.test.ts", `Bun.spawnSync(["${dist}", "x"])`).bucket).toBe("binary-e2e");
  expect(c("test/bin.test.ts", `execFile("${release}", [])`).bucket).toBe("binary-e2e");
  expect(c("test/bin.test.ts", `spawn(process.env.${["PACER", "TEST", "CLI"].join("_")})`).bucket).toBe("binary-e2e");
});

test("plugin source imports are plugin tests; bundled.ts alone is not", () => {
  expect(c("test/plugins-ssh.test.ts", "", ["plugins/pacer-ssh/index.ts", "src/plugins/registry.ts"]).bucket).toBe("plugin");
  expect(c("test/plugins-bundled.test.ts", "", ["plugins/bundled.ts", "src/plugins/registry.ts"]).bucket).toBe("src-unit");
});

test("spawning the CLI or binary is e2e", () => {
  const cliEntry = ["src", "cli.ts"].join("/");
  const debugBin = ["target", "debug", "pacer"].join("/");
  expect(c("test/cli-x.test.ts", `Bun.spawnSync([process.execPath, "${cliEntry}", "status"])`, ["src/types.ts"]).bucket).toBe(
    "binary-e2e",
  );
  expect(c("test/bin.test.ts", `spawnSync(join(root, "${debugBin}"), ["--version"])`).bucket).toBe("binary-e2e");
  expect(c("test/no.test.ts", `const s = "${cliEntry}";`).bucket).toBe("kept");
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
  write("test/tasks-store.test.ts", `import { x } ${"from"} "../src/tasks/store";\nexport { x };\n`);
  write("test/cli-run.test.ts", `Bun.spawnSync(["${["src", "cli.ts"].join("/")}"]);\n`);
  write("test/fixtures/orca/a.json", "{}\n");
  write("test/fixtures/orphan/b.json", "{}\n");
  write("test/__snapshots__/tasks-store.test.ts.snap", "snap\n");
  write("test/__snapshots__/gone.test.ts.snap", "snap\n");
  write("test/app-ui.test.tsx", `import { y } ${"from"} "../app/src/y";\nexport { y };\n`);
  write("app/src/y.ts", "export const y = 1;\n");
  write("test/loads-orca.test.ts", 'const p = "fixtures/orca/a.json";\nexport { p };\n');
  write("test/compact.test.ts", `import{x}${"from"}'../src/tasks/store';\nexport { x };\n`);
  write("app/src/z.ts", `import { x } ${"from"} "../../src/tasks/store";\nexport { x };\n`);
  write("test/app-chain.test.ts", `import { z } ${"from"} "../app/src/z";\nexport { z };\n`);
  write("test/fixtures/scripted/x.json", "{}\n");
  write("scripts/tool.ts", 'const f = "../../test/fixtures/scripted/x.json";\nexport { f };\n');
  write("test/fixtures/joined/f.json", "{}\n");
  write("crates/demo/src/lib.rs", 'const G: &str = "../../../test/fixtures/rustonly/g.json";\n');
  write("test/fixtures/rustonly/g.json", "{}\n");
  write("test/fixtures/root-golden.json", "{}\n");
  write("test/literal-name.test.ts", 'const text = rendered("root-golden.json");\nexport { text };\n');
  write("test/fixtures/nospace-dir/n.json", "{}\n");
  write("test/nospace.test.ts", 'const n = join(import.meta.dir,"fixtures","nospace-dir","n.json");\nexport { n };\n');
  write("test/join-form.test.ts", 'import { join } from "node:path";\nconst f = join(import.meta.dir, "fixtures", "joined", "f.json");\nexport { f };\n');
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
    expect(groups.get("test/fixtures/scripted")).toBe("outside-test");
    expect(groups.get("test/fixtures/joined")).toEqual(["kept"]);
    expect(groups.get("test/fixtures/rustonly")).toBe("outside-test");
    expect(groups.get("test/fixtures/nospace-dir")).toEqual(["kept"]);
    expect(groups.get("test/fixtures/root-golden.json")).toEqual(["kept"]);
    expect(byPath.get("test/compact.test.ts")).toMatchObject({ bucket: "src-unit", src: 1 });
    expect(byPath.get("test/app-chain.test.ts")).toMatchObject({ bucket: "kept", src: 0, transitiveSrc: true });
    expect(result.data.reduce((sum, d) => sum + d.files, 0)).toBe(9);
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
