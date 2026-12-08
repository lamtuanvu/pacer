/**
 * Plugin calls that use directory trees, through `PluginRegistry.call`: in process with the TypeScript host, or against
 * the native owner at `PACER_HOST_SOCKET`. Run as a script (by the Rust owner's test) it reads the owner's key from
 * stdin, empty for the TypeScript host, and prints what the plugin saw.
 */
import { spawn } from "node:child_process";
import * as fs from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { holdOwnerKey } from "../../src/plugins/host-bridge";
import { manifestSchema } from "../../src/plugins/protocol";
import { PluginRegistry } from "../../src/plugins/registry";
import { withTrees } from "../../src/plugins/tree-grant";
import type { Ctx } from "../../src/types";

const manifest = manifestSchema.parse({ id: "fx-trees", version: "1.0.0", publisher: "test", host: ">=1.13.0",
  contributes: { diagnostic: {} }, capabilities: [{ name: "fs.tree" }], reentrant: true, tier: "free" });

/** The plugin. It waits for `expected` overlapping calls (the registry strips a bundled plugin's environment, so the count is in the script), uses each one's tree and the others' from each, then answers them one by one. */
function plugin(expected: number) {
  const { appendFileSync } = require("node:fs") as typeof import("node:fs");
  type Call = { id: number; meta: unknown; tree: string; name: string };
  const calls: Call[] = [], waiting = new Map<string, (answer: any) => void>();
  const send = (frame: object) => console.log(JSON.stringify({ jsonrpc: "2.0", ...frame }));
  const note = (line: unknown) => appendFileSync("seen.jsonl", JSON.stringify(line) + "\n");
  let next = 0, settled = false;
  const ask = (meta: unknown, method: string, params: object) => new Promise<any>(done => {
    const id = `ask-${++next}`;
    waiting.set(id, done);
    send({ id, method: `capability.fs.tree.${method}`, params, ...(meta ? { _meta: meta } : {}) });
  });
  const seen = async (label: string, meta: unknown, method: string, params: object) => {
    const { result, error } = await ask(meta, method, params);
    note([label, method, error ? [error.data?.code, error.message] : result.mtimeMs ? { ...result, mtimeMs: 0 } : result]);
  };
  const data = Buffer.from("written").toString("base64");
  async function use(call: Call) {
    await seen(`${call.name} own`, call.meta, "read", { tree: call.tree, path: "file" });
    await seen(`${call.name} own`, call.meta, "list", { tree: call.tree });
    await seen(`${call.name} own`, call.meta, "write", { tree: call.tree, path: "made/out", base64: data });
    for (const path of ["../outside", ".git/config", "link/secret", "missing"]) await seen(`${call.name} ${path}`, call.meta, "read", { tree: call.tree, path });
    await seen(`${call.name} big`, call.meta, "write", { tree: call.tree, path: "big", base64: "x".repeat(800 * 1024) });
    for (const other of calls) if (other !== call) await seen(`${call.name} with ${other.name}'s tree`, call.meta, "read", { tree: other.tree, path: "file" });
  }
  async function ping(id: number, meta: unknown) {
    const { result, error } = await ask(meta, "roots", {});
    if (error) { note(["roots", error.data?.code, error.message]); appendFileSync("finished", ""); return send({ id, result: { ok: true, uptimeS: 0 } }); }
    calls.push({ id, meta, tree: result.trees[0].tree, name: result.trees[0].name });
    note(["roots", result.trees.length, result.trees[0].name, result.trees[0].mode, result.trees[0].path.split("/").pop()]);
    if (calls.length < expected || settled) return;
    settled = true;
    calls.sort((a, b) => a.name.localeCompare(b.name));
    for (const call of calls) await use(call);
    // Each call ends in name order. The plugin goes on only once Core says that call has ended (a flag file written
    // when Core's call returns), so what is tried after it never races the end of the call.
    const total = calls.length;
    while (calls.length) {
      const ended = calls.shift()!;
      send({ id: ended.id, result: { ok: true, uptimeS: 0 } });
      await endedFlag(ended.name);
      for (const other of calls) await seen(`${ended.name}'s tree after its call, from ${other.name}`, other.meta, "read", { tree: ended.tree, path: "file" });
      // The relay of test/fixtures/native-owner-relay.ts, which runs one call, does not answer for a call that has ended.
      if (total === 1) break;
      const late = await ask(ended.meta, "read", { tree: ended.tree, path: "file" });
      note([`${ended.name} after its call`, late.error ? "refused" : late.result]);
    }
    appendFileSync("finished", "");
  }
  const { existsSync } = require("node:fs") as typeof import("node:fs");
  async function endedFlag(name: string) {
    for (let tries = 0; !existsSync(`ended-${name}`); tries++) {
      if (tries > 4000) throw new Error(`call ${name} never ended`);
      await new Promise(done => setTimeout(done, 5));
    }
  }
  void (async () => {
    let text = "";
    const decoder = new TextDecoder();
    for await (const chunk of Bun.stdin.stream()) {
      text += decoder.decode(chunk, { stream: true });
      for (let cut = text.indexOf("\n"); cut >= 0; cut = text.indexOf("\n")) {
        const frame = JSON.parse(text.slice(0, cut));
        text = text.slice(cut + 1);
        if (frame.method === "plugin.hello") send({ id: frame.id, result: { protocol: frame.params.protocol, id: "fx-trees", version: "1.0.0", contributes: ["diagnostic"] } });
        else if (frame.method === "diagnostic.ping") ping(frame.id, frame._meta).catch(e => note(["crash", String(e)]));
        else { waiting.get(frame.id)?.(frame); waiting.delete(frame.id); }
      }
    }
  })();
}

/** `names` overlapping calls, each with its own tree (`a` read-write, the rest read), then one call without. What the plugin saw, in order. */
export async function treeCalls(ctx: Ctx, names: string[]): Promise<{ seen: unknown[]; made: string[] }> {
  const top = fs.realpathSync.native(ctx.home), cwd = join(top, "plugin");
  fs.mkdirSync(cwd);
  fs.writeFileSync(join(top, "outside"), "secret");
  for (const name of names) {
    fs.mkdirSync(join(top, name, ".git"), { recursive: true });
    fs.writeFileSync(join(top, name, ".git", "config"), "config");
    fs.writeFileSync(join(top, name, "file"), `file of ${name}`);
    fs.symlinkSync(top, join(top, name, "link"));
  }
  const registry = new PluginRegistry({ bundled: [{ manifest, main: async () => ({ handlers: {} }) }], eventPumpMs: 0, spawn,
    spawnBundled: () => ({ argv: [process.execPath, "-e", `(${plugin})(${names.length})`], cwd, env: { PATH: process.env.PATH! } }) });
  try {
    await Promise.all(names.map(async name => {
      await registry.call(ctx, "fx-trees", "diagnostic.ping", {}, {
        resources: withTrees(ctx, [{ name, root: join(top, name), mode: name === "a" ? "read-write" : "read" }]) });
      fs.writeFileSync(join(cwd, `ended-${name}`), "");
    }));
    // The plugin has tried everything after the calls ended before the call without a tree. (One call, as in the relay of
    // test/fixtures/native-owner-relay.ts, has nothing to try after it.)
    for (let tries = 0; names.length > 1 && !fs.existsSync(join(cwd, "finished")); tries++) {
      if (tries > 4000) throw new Error("the plugin never finished");
      await new Promise(done => setTimeout(done, 5));
    }
    await registry.call(ctx, "fx-trees", "diagnostic.ping", {}, { resources: { reads: [], commands: [], stores: [] } });
  } finally { await registry.shutdown(); }
  const lines = fs.readFileSync(join(cwd, "seen.jsonl"), "utf8").trim().split("\n").map(line => JSON.parse(line) as unknown[]);
  // Overlapping calls ask for their roots in either order.
  const roots = lines.filter(line => line[0] === "roots" && line[1] === 1).sort((a, b) => JSON.stringify(a) < JSON.stringify(b) ? -1 : 1);
  return { seen: [...roots, ...lines.filter(line => !roots.includes(line))], made: names.filter(name => fs.existsSync(join(top, name, "made", "out"))) };
}

if (import.meta.main) {
  const key = (await Bun.stdin.text()).trim();
  if (key) holdOwnerKey(key);
  const home = fs.mkdtempSync(join(tmpdir(), "pacer-trees-"));
  try {
    const pacerHome = process.env.PACER_HOME!;
    const ctx = { home, pacerHome, now: Date.now() / 1000, env: process.env, run: async () => ({ code: 127, stdout: "", stderr: "" }), which: () => null } as unknown as Ctx;
    if (!key) ctx.env = { PATH: process.env.PATH };
    console.log(JSON.stringify(await treeCalls(ctx, (process.argv[2] ?? "a,b").split(","))));
  } finally { fs.rmSync(home, { recursive: true, force: true }); }
}
