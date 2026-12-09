/** Check plugins for the canvas tests: speaks the protocol without the SDK so each board id can break a different rule. */
import { mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pluginRegistry } from "../../src/plugins";
import type { Ctx } from "../../src/types";
import { fakeCtx, tmpDir } from "../helpers";

export const CHECK_KIND = "fx-kind";

/** Behaviour follows the board: its id picks the misbehaviour, its text picks the finding ("FAIL" blocks, "WARN" warns). */
function checker(self: string) {
  const say = (frame: object) => process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...frame })}\n`);
  async function check(id: number, params: any) {
    const board: string = params.board.id;
    if (board.startsWith("slow")) return;
    if (board.startsWith("exit")) process.exit(1);
    if (board.startsWith("throw")) return say({ id, error: { code: -32000, message: `${self} broke`, data: { code: "plugin_refused" } } });
    if (board.startsWith("malformed")) return say({ id, result: { findings: [{ rule: "x", severity: "bogus", message: "m" }] } });
    if (board.startsWith("flood")) return say({ id, result: { findings: Array.from({ length: 201 }, (_, i) => ({ rule: `r${i}`, severity: "info", message: "m" })) } });
    if (board.startsWith("echo")) {
      return say({ id, result: { findings: [{ rule: "echo", severity: "info", message: JSON.stringify({ assetsPath: params.assetsPath, boardPath: params.boardPath, reports: params.reports.length, kind: params.project.kind ?? null }) }] } });
    }
    let text = "";
    try { text = await Bun.file(params.boardPath).text(); } catch { /* an unreadable board is checked as empty */ }
    const findings: object[] = [];
    if (text.includes("FAIL")) findings.push({ rule: `${self}.fail`, severity: "block", message: `${self}: fails\u001b[31m here`, selector: "#hero", viewport: "phone", theme: "dark" });
    if (text.includes("WARN")) findings.push({ rule: `${self}.warn`, severity: "warn", message: `${self}: warns` });
    // The same finding twice, as a plugin that reports an element once per match would.
    if (text.includes("DUP")) { const dup = { rule: `${self}.dup`, severity: "warn", message: `${self}: twice`, selector: "#same" }; findings.push(dup, dup); }
    say({ id, result: { findings } });
  }
  void (async () => {
    let buffer = "";
    const decoder = new TextDecoder();
    for await (const chunk of Bun.stdin.stream()) {
      buffer += decoder.decode(chunk, { stream: true });
      for (let cut = buffer.indexOf("\n"); cut >= 0; cut = buffer.indexOf("\n")) {
        const frame = JSON.parse(buffer.slice(0, cut));
        buffer = buffer.slice(cut + 1);
        if (frame.method === "plugin.hello") say({ id: frame.id, result: { protocol: frame.params.protocol, id: self, version: "1.0.0", contributes: ["canvasCheck"] } });
        else if (frame.method === "diagnostic.ping") say({ id: frame.id, result: { ok: true, uptimeS: 0 } });
        else if (frame.method === "canvas.check") void check(frame.id, frame.params);
      }
    }
  })();
}

const manifest = (id: string, kind: string) => ({
  id, version: "1.0.0", publisher: "test", host: ">=1.13.0", entry: "main.ts",
  contributes: { canvasCheck: { kind: { id: kind, title: "Fixture kind" } } },
  capabilities: [], reentrant: false, tier: "free",
});

/** Installs a check plugin of this id into the home's plugins folder; enable it with `enableChecker`. */
export function installChecker(ctx: Ctx, id: string, kind = CHECK_KIND): void {
  const dir = join(ctx.pacerHome, "plugins", id);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "pacer-plugin.json"), JSON.stringify(manifest(id, kind)));
  writeFileSync(join(dir, "main.ts"), `#!/usr/bin/env bun\n(${checker})(${JSON.stringify(id)});\n`, { mode: 0o755 });
}
export const enableChecker = (ctx: Ctx, id: string) => pluginRegistry(ctx).enable(ctx, id, true);
export const disableChecker = (ctx: Ctx, id: string) => pluginRegistry(ctx).disable(ctx, id);

/** A home with no plugin yet. */
export function checkHome(): Ctx {
  const ctx = fakeCtx({ home: realpathSync(tmpDir()), now: Date.now() / 1000, which: () => null, env: { PATH: process.env.PATH } });
  mkdirSync(join(ctx.pacerHome, "plugins"), { recursive: true, mode: 0o700 });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  return ctx;
}
