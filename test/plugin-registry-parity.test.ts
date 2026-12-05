import { afterEach, expect, setSystemTime, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pluginRegistry, shutdownPlugins } from "../src/plugins";
import { fakeCtx } from "./helpers";

const driver = join(import.meta.dir, "..", "target", "debug", "examples", "registry_diff");
const rust = (input: object) => {
  const result = spawnSync(driver, [], { input: `${JSON.stringify(input)}\n`, timeout: 30_000 });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(result.stderr?.toString() || `registry_diff exited ${result.status}`);
  const text = result.stdout?.toString();
  if (!text) throw new Error("registry_diff produced no output");
  return JSON.parse(text);
};
const normalizeGrant = (grant: unknown) => {
  if (!grant || typeof grant !== "object" || Array.isArray(grant)) return grant;
  const out = { ...(grant as Record<string, unknown>) };
  if (Array.isArray(out.surfaces) && out.surfaces.length === 0) delete out.surfaces;
  if (Array.isArray(out.workflows) && out.workflows.length === 0) delete out.workflows;
  return out;
};
const normalize = (rows: Record<string, unknown>[]) =>
  rows.map((r) => ({
    ...r,
    epoch: String(r.epoch).replace(/^[0-9a-f-]{36}:/, "<id>:"),
    grant: normalizeGrant(r.grant),
  }));

afterEach(() => setSystemTime());

const cases: [string, (home: string, pacerHome: string) => void][] = [
  ["bundled only", () => {}],
  [
    "installed granted",
    (_, p) => {
      const id = "acme-x";
      mkdirSync(join(p, "plugins", id), { recursive: true });
      writeFileSync(
        join(p, "plugins", id, "pacer-plugin.json"),
        JSON.stringify({
          id,
          version: "1.0.0",
          publisher: "acme",
          host: ">=1.0.0",
          entry: "main.js",
          contributes: {},
          capabilities: [{ name: "log" }],
        }),
      );
      writeFileSync(
        join(p, "strategy.yaml"),
        `planner: claude-code\nproviders:\n  claude-code: {}\nplugins:\n  installed:\n    ${id}:\n      version: "1.0.0"\n      capabilities:\n        - log\n`,
      );
    },
  ],
  [
    "installed needs grant",
    (_, p) => {
      const id = "acme-x";
      mkdirSync(join(p, "plugins", id), { recursive: true });
      writeFileSync(
        join(p, "plugins", id, "pacer-plugin.json"),
        JSON.stringify({
          id,
          version: "1.0.0",
          publisher: "acme",
          host: ">=1.2.0",
          entry: "main.js",
          contributes: { ui: { status: [{ id: "s", title: "S", view: "text" }] } },
          capabilities: [{ name: "net.http", scopes: ["example.com"] }],
        }),
      );
      writeFileSync(
        join(p, "strategy.yaml"),
        "planner: claude-code\nproviders:\n  claude-code: {}\n",
      );
    },
  ],
  [
    "disabled bundled",
    (_, p) => {
      writeFileSync(
        join(p, "strategy.yaml"),
        "planner: claude-code\nproviders:\n  claude-code: {}\nplugins:\n  disabled:\n    - pacer-notify\n",
      );
    },
  ],
  [
    "shadowed bundled id",
    (_, p) => {
      const id = "pacer-notify";
      mkdirSync(join(p, "plugins", id), { recursive: true });
      writeFileSync(
        join(p, "plugins", id, "pacer-plugin.json"),
        JSON.stringify({
          id,
          version: "9.9.9",
          publisher: "shadow",
          host: ">=1.0.0",
          entry: "main.js",
          contributes: { log: {} },
          capabilities: [],
        }),
      );
    },
  ],
  [
    "manifest id mismatch",
    (_, p) => {
      const folder = "acme-y";
      mkdirSync(join(p, "plugins", folder), { recursive: true });
      writeFileSync(
        join(p, "plugins", folder, "pacer-plugin.json"),
        JSON.stringify({
          id: "other",
          version: "1.0.0",
          publisher: "acme",
          host: ">=1.0.0",
          entry: "main.js",
          contributes: {},
          capabilities: [],
        }),
      );
    },
  ],
  [
    "entry escapes the folder",
    (_, p) => {
      const id = "acme-z";
      mkdirSync(join(p, "plugins", id), { recursive: true });
      writeFileSync(
        join(p, "plugins", id, "pacer-plugin.json"),
        JSON.stringify({
          id,
          version: "1.0.0",
          publisher: "acme",
          host: ">=1.0.0",
          entry: "../x.js",
          contributes: {},
          capabilities: [],
        }),
      );
    },
  ],
  [
    "installed contributes hostRunner",
    (_, p) => {
      const id = "acme-h";
      mkdirSync(join(p, "plugins", id), { recursive: true });
      writeFileSync(
        join(p, "plugins", id, "pacer-plugin.json"),
        JSON.stringify({
          id,
          version: "1.0.0",
          publisher: "acme",
          host: ">=1.7.0",
          entry: "main.js",
          contributes: { hostRunner: { kinds: ["ssh"] } },
          capabilities: [],
        }),
      );
    },
  ],
  [
    "host range not served",
    (_, p) => {
      const id = "acme-old";
      mkdirSync(join(p, "plugins", id), { recursive: true });
      writeFileSync(
        join(p, "plugins", id, "pacer-plugin.json"),
        JSON.stringify({
          id,
          version: "1.0.0",
          publisher: "acme",
          host: ">=99.0.0",
          entry: "main.js",
          contributes: {},
          capabilities: [],
        }),
      );
    },
  ],
];

for (const [name, setup] of cases)
  test(`registry snapshot parity: ${name}`, async () => {
    const ctx = fakeCtx();
    mkdirSync(ctx.pacerHome, { recursive: true });
    if (!setup.toString().includes("strategy.yaml")) {
      writeFileSync(
        join(ctx.pacerHome, "strategy.yaml"),
        "planner: claude-code\nproviders:\n  claude-code: {}\n",
      );
    }
    setup(ctx.home, ctx.pacerHome);
    const ts = normalize(pluginRegistry(ctx).nativeSnapshot(ctx) as never);
    const rs = rust({
      op: "snapshot",
      home: ctx.home,
      pacerHome: ctx.pacerHome,
      env: ctx.env,
    });
    expect(normalize(rs.result)).toEqual(ts);
    await shutdownPlugins(ctx);
  });

test("registry crash ramp parity", async () => {
  const ctx = fakeCtx();
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(
    join(ctx.pacerHome, "strategy.yaml"),
    "planner: claude-code\nproviders:\n  claude-code: {}\n",
  );
  const reg = pluginRegistry(ctx);
  for (const at of [1_000, 2_000, 3_000]) {
    ctx.now = at / 1000;
    reg.nativeCrash(ctx, "pacer-notify", "exited with code 1");
  }
  const rs = rust({
    op: "snapshot",
    home: ctx.home,
    pacerHome: ctx.pacerHome,
    env: ctx.env,
    crashes: [1_000, 2_000, 3_000].map((at) => ({
      id: "pacer-notify",
      reason: "exited with code 1",
      at,
    })),
  });
  expect(normalize(rs.result)).toEqual(normalize(reg.nativeSnapshot(ctx) as never));
  await shutdownPlugins(ctx);
}, 30_000);