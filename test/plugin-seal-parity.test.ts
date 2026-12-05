import { expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pluginRegistry, shutdownPlugins } from "../src/plugins";
import { fakeCtx } from "./helpers";

const driver = join(import.meta.dir, "..", "target", "debug", "examples", "registry_diff");
const rust = (input: object) =>
  JSON.parse(spawnSync(driver, [], { input: `${JSON.stringify(input)}\n` }).stdout.toString());

const normalizeAuthority = (value: unknown) => {
  if (!value || typeof value !== "object" || Array.isArray(value)) return value;
  const out = structuredClone(value) as Record<string, unknown>;
  const observation = out.observation;
  if (observation && typeof observation === "object" && !Array.isArray(observation)) {
    (observation as Record<string, unknown>).callToken = "<token>";
  }
  return out;
};

const baseInput = (ctx: ReturnType<typeof fakeCtx>) => ({
  home: ctx.home,
  pacerHome: ctx.pacerHome,
  env: ctx.env,
});

test("spawn spec parity: bundled pacer-notify", async () => {
  const ctx = fakeCtx();
  ctx.env.PACER_BIN = "/x/pacer";
  const reg = pluginRegistry(ctx);
  const ts = reg.nativeSpawnSpec(ctx, "pacer-notify");
  const rs = rust({ op: "spawn_spec", id: "pacer-notify", ...baseInput(ctx) });
  expect(rs.result).toEqual(ts);
  await shutdownPlugins(ctx);
});

test("spawn spec parity: installed granted", async () => {
  const ctx = fakeCtx();
  ctx.env.PACER_BIN = "/x/pacer";
  const id = "acme-x";
  mkdirSync(join(ctx.pacerHome, "plugins", id), { recursive: true });
  writeFileSync(
    join(ctx.pacerHome, "plugins", id, "pacer-plugin.json"),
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
    join(ctx.pacerHome, "strategy.yaml"),
    `planner: claude-code\nproviders:\n  claude-code: {}\nplugins:\n  installed:\n    ${id}:\n      version: "1.0.0"\n      capabilities:\n        - log\n`,
  );
  const reg = pluginRegistry(ctx);
  const ts = reg.nativeSpawnSpec(ctx, id);
  const rs = rust({ op: "spawn_spec", id, ...baseInput(ctx) });
  expect(rs.result).toEqual(ts);
  await shutdownPlugins(ctx);
});

test("call authority parity for reads commands and http", async () => {
  const ctx = fakeCtx();
  const id = "acme-net";
  mkdirSync(join(ctx.pacerHome, "plugins", id), { recursive: true });
  writeFileSync(
    join(ctx.pacerHome, "plugins", id, "pacer-plugin.json"),
    JSON.stringify({
      id,
      version: "1.0.0",
      publisher: "acme",
      host: ">=1.0.0",
      entry: "main.js",
      contributes: {},
      capabilities: [
        { name: "fs.read" },
        { name: "process.spawn" },
        { name: "net.http", scopes: ["example.com"] },
      ],
    }),
  );
  writeFileSync(
    join(ctx.pacerHome, "strategy.yaml"),
    `planner: claude-code\nproviders:\n  claude-code: {}\nplugins:\n  installed:\n    ${id}:\n      version: "1.0.0"\n      capabilities:\n        - fs.read\n        - process.spawn\n        - net.http\n`,
  );
  const reg = pluginRegistry(ctx);
  const resources = {
    reads: [{ path: "/tmp/read-me", kind: "file" as const }],
    writes: [],
    commands: [{ argv: ["/bin/echo", "hi"], timeoutMs: 1000 }],
    http: { hosts: ["example.com"] },
    stores: [],
  };
  const ts = normalizeAuthority(
    reg.nativeIssueCallAuthority(ctx, id, {
      method: "diagnostic.ping",
      resources,
      ttlMs: 12_000,
    }),
  );
  const rs = normalizeAuthority(
    rust({
      op: "call_authority",
      id,
      method: "diagnostic.ping",
      issue: { resources, ttlMs: 12_000 },
      ...baseInput(ctx),
    }).result,
  );
  expect(rs).toEqual(ts);
  await shutdownPlugins(ctx);
});