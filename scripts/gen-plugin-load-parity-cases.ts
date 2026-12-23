// Generates crates/acceptance/tests/support/plugin_load_parity_cases.json: each folder manifest below,
// installed in a temporary home and listed by the real TypeScript `PluginRegistry`, with the
// `state` and `error` `plugin.list` shows (a manifest that loads is not `refused`). `bun scripts/gen-plugin-load-parity-cases.ts`
// rewrites the fixture; `test/plugin-load-parity-cases.test.ts` fails when the fixture is stale.
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { BUNDLED } from "../plugins/bundled";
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
  // Every issue the schema finds is joined, in the schema's field order.
  const bad = (name: string, manifest: Record<string, unknown>) => out.push({ name, folder: "fx-case", manifest });
  bad("capability issues join", base("fx-case", { capabilities: [{ name: "run" }, { name: "log" }, { name: "remote" }] }));
  bad("bad version and capability", base("fx-case", { version: "1.0", capabilities: [{ name: "bogus" }] }));
  bad("bad host and version", base("fx-case", { host: "latest", version: "x" }));
  bad("empty publisher", base("fx-case", { publisher: "" }));
  bad("long publisher", base("fx-case", { publisher: "p".repeat(129) }));
  bad("missing id", (() => { const m = base("fx-case"); delete m.id; return m; })());
  bad("numeric version", base("fx-case", { version: 1 }));
  bad("bad id", { ...base("Fx_Case"), entry: "run.sh" });
  bad("reserved id", base("pacer"));
  bad("prerelease version loads", base("fx-case", { version: "1.0.0-rc.1+b5" }));
  bad("leading zero version", base("fx-case", { version: "01.0.0" }));
  bad("range forms load", base("fx-case", { host: "~1.13" }));
  // What a plugin that is not granted yet is told it needs: capabilities, then tool and command names.
  const tool = (name: string) => ({ name, description: "d", inputSchema: { type: "object" } });
  bad("consent names", base("fx-case", { capabilities: [{ name: "log" }], contributes: { mcpTools: [tool("zeta"), tool("alpha")], commands: [{ name: "count", summary: "s" }] } }));
  bad("workflow names", base("fx-case", { contributes: { workflow: { demo: { title: "Demo" }, other: { title: "Other" } } } }));
  bad("array manifest", [] as unknown as Record<string, unknown>);
  bad("capability without a name", base("fx-case", { capabilities: [{}, { name: 5 }, "log"] }));
  bad("capabilities not a list", base("fx-case", { capabilities: null }));
  bad("empty entry and bad capability", base("fx-case", { entry: "", capabilities: [{ name: "run" }] }));
  bad("numeric entry", base("fx-case", { entry: 5 }));
  // Lengths count code points; version numbers have no upper bound.
  bad("publisher of 128 emoji loads", base("fx-case", { publisher: "\u{1F600}".repeat(128) }));
  bad("publisher of 129 emoji", base("fx-case", { publisher: "\u{1F600}".repeat(129) }));
  bad("huge version loads", base("fx-case", { version: "99999999999999999999999.0.0" }));
  bad("leading zero prerelease loads", base("fx-case", { version: "1.0.0-01" }));
  // The entry is judged by its normal form.
  bad("entry with a dot loads", base("fx-case", { entry: "./run.sh" }));
  bad("entry with an inner parent loads", base("fx-case", { entry: "a/../run.sh" }));
  bad("entry climbs out", base("fx-case", { entry: "a/../../run.sh" }));
  bad("entry climbs out after a dot", base("fx-case", { entry: "./../fx-other/run.sh" }));
  bad("entry folder starts with dots", base("fx-case", { entry: "..x/run.sh" }));
  out.push({ name: "plain", folder: "fx-case", manifest: base("fx-case") });
  // A folder whose name is no plugin id is listed with the reason it is refused.
  for (const folder of ["fx case", "fx-caf\u00e9", `fx-${"x".repeat(70)}`]) {
    out.push({ name: `folder name ${folder}`, folder, manifest: base("fx-case") });
    out.push({ name: `folder name ${folder}, same id`, folder, manifest: base(folder) });
  }
  // A folder named like a bundled plugin is never that plugin: the bundled row stays. A plugin with a native
  // executable is left out: its row depends on what is installed beside the binary.
  for (const plugin of BUNDLED.filter(b => !b.executable)) {
    const { id } = plugin.manifest;
    out.push({ name: `shadows ${id}`, folder: id, manifest: base(id, { version: "9.9.9", capabilities: [{ name: "identity.sign", scopes: ["fx-sign"] }] }) });
  }
  return out;
}

export function render(): string {
  const rows: (Case & { state: string | null; error: string | null; bundled: boolean | null; version: string | null })[] = [];
  for (const c of cases()) {
    const home = mkdtempSync(join(tmpdir(), "pacer-load-parity-"));
    try {
      const ctx = fakeCtx({ home, pacerHome: join(home, ".pacer"), env: { PATH: "/usr/bin:/bin" }, now: Date.now() / 1000 });
      mkdirSync(join(ctx.pacerHome, "plugins", c.folder), { recursive: true });
      writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}}\n");
      writeFileSync(join(ctx.pacerHome, "plugins", c.folder, "pacer-plugin.json"), JSON.stringify(c.manifest));
      const registry = new PluginRegistry({ bundled: BUNDLED, spawnBundled: () => { throw Error("no bundle"); }, eventPumpMs: 0 });
      try {
        const info = registry.list(ctx).find(p => p.id === c.folder);
        rows.push({ ...c, state: info?.state ?? null, error: info?.error ?? null, bundled: info?.bundled ?? null, version: info?.version ?? null });
      } finally { void registry.shutdown(); }
    } finally { rmSync(home, { recursive: true, force: true }); }
  }
  return JSON.stringify(rows, null, 2) + "\n";
}

if (import.meta.main) writeFileSync(fixturePath, render());
