// Generates crates/acceptance/tests/support/plugin_load_parity_cases.json: each folder manifest below,
// installed in a temporary home and listed by the real TypeScript `PluginRegistry`, with the
// `state` and `error` `plugin.list` shows (a manifest that loads is not `refused`). `bun scripts/gen-plugin-load-parity-cases.ts`
// rewrites the fixture; `test/plugin-load-parity-cases.test.ts` fails when the fixture is stale.
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { CAPABILITIES } from "../packages/protocol-schema/src/plugin/protocol";
import { PluginRegistry } from "../src/plugins/registry";
import { fakeCtx } from "../test/helpers";

export const fixturePath = join(import.meta.dir, "../crates/acceptance/tests/support/plugin_load_parity_cases.json");

interface Case { name: string; folder: string; manifest: Record<string, unknown> }

const base = (id: string, extra: Record<string, unknown> = {}): Record<string, unknown> =>
  ({ id, version: "1.0.0", publisher: "test", host: "^1.13", entry: "run.sh", ...extra });

const POINTS: Record<string, unknown> = {
  diagnostic: {}, agentSession: {}, observation: {}, decision: {}, assistant: {}, pairing: {}, usage: {},
  classifier: {}, notifier: {}, endpoint: {}, planner: {}, policy: {}, hostRunner: { kinds: ["ssh"] },
  remoteCaller: {}, executor: { backends: ["direct"] },
};
const CAPABILITY_EXTRA: Record<string, Record<string, unknown>> = {
  "identity.sign": { scopes: ["fx-sign"] },
};

export function cases(): Case[] {
  const out: Case[] = [];
  for (const [point, value] of Object.entries(POINTS)) {
    const extra: Record<string, unknown> = { contributes: { [point]: value } };
    if (point === "pairing") extra.capabilities = [{ name: "net.p2p" }];
    out.push({ name: `point ${point}`, folder: "fx-case", manifest: base("fx-case", extra) });
  }
  for (const name of CAPABILITIES) {
    const capabilities: Record<string, unknown>[] = [{ name, ...(CAPABILITY_EXTRA[name] ?? {}) }];
    if (name === "canvas.projects") capabilities.push({ name: "fs.tree" });
    out.push({ name: `capability ${name}`, folder: "fx-case", manifest: base("fx-case", { capabilities }) });
  }
  for (const name of ["run", "remote", "duplex", "bundle", "bogus"]) {
    out.push({ name: `capability ${name}`, folder: "fx-case", manifest: base("fx-case", { capabilities: [{ name }] }) });
  }
  // Check order: id match, folder name, entry, assistant, hostRunner/remoteCaller, host range.
  const assistant = { assistant: {} }, runner = { hostRunner: { kinds: ["ssh"] } }, caller = { remoteCaller: {} };
  out.push({ name: "id mismatch before assistant", folder: "fx-case", manifest: base("fx-other", { contributes: assistant }) });
  out.push({ name: "entry before assistant (absolute)", folder: "fx-case", manifest: base("fx-case", { entry: "/bin/sh", contributes: assistant }) });
  out.push({ name: "entry before assistant (parent)", folder: "fx-case", manifest: base("fx-case", { entry: "../x.sh", contributes: assistant }) });
  out.push({ name: "entry before hostRunner (absolute)", folder: "fx-case", manifest: base("fx-case", { entry: "/bin/sh", contributes: runner }) });
  out.push({ name: "assistant before hostRunner", folder: "fx-case", manifest: base("fx-case", { contributes: { ...assistant, ...runner } }) });
  out.push({ name: "assistant before remoteCaller", folder: "fx-case", manifest: base("fx-case", { contributes: { ...caller, ...assistant } }) });
  out.push({ name: "hostRunner and remoteCaller", folder: "fx-case", manifest: base("fx-case", { contributes: { ...runner, ...caller } }) });
  out.push({ name: "assistant before host range", folder: "fx-case", manifest: base("fx-case", { host: ">=99.0.0", contributes: assistant }) });
  out.push({ name: "hostRunner before host range", folder: "fx-case", manifest: base("fx-case", { host: ">=99.0.0", contributes: runner }) });
  out.push({ name: "host range alone", folder: "fx-case", manifest: base("fx-case", { host: ">=99.0.0" }) });
  out.push({ name: "executor and agentSession together load", folder: "fx-case", manifest: base("fx-case", { contributes: { executor: { backends: ["orca"] }, agentSession: {} } }) });
  out.push({ name: "plain", folder: "fx-case", manifest: base("fx-case") });
  return out;
}

export function render(): string {
  const rows: (Case & { state: string | null; error: string | null })[] = [];
  for (const c of cases()) {
    const home = mkdtempSync(join(tmpdir(), "pacer-load-parity-"));
    try {
      const ctx = fakeCtx({ home, pacerHome: join(home, ".pacer"), env: { PATH: "/usr/bin:/bin" }, now: Date.now() / 1000 });
      mkdirSync(join(ctx.pacerHome, "plugins", c.folder), { recursive: true });
      writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}}\n");
      writeFileSync(join(ctx.pacerHome, "plugins", c.folder, "pacer-plugin.json"), JSON.stringify(c.manifest));
      const registry = new PluginRegistry({ bundled: [], spawnBundled: () => { throw Error("no bundle"); }, eventPumpMs: 0 });
      try {
        const info = registry.list(ctx).find(p => p.id === c.folder);
        rows.push({ ...c, state: info?.state ?? null, error: info?.error ?? null });
      } finally { void registry.shutdown(); }
    } finally { rmSync(home, { recursive: true, force: true }); }
  }
  return JSON.stringify(rows, null, 2) + "\n";
}

if (import.meta.main) writeFileSync(fixturePath, render());
