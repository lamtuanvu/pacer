// Generate: bun scripts/canvas-preview-assets.ts
// Verify:   bun scripts/canvas-preview-assets.ts --check
// Outputs are byte-identical TS exports/route responses; do not edit them by hand.
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { GUARD_SOURCE } from "../src/canvas/guard";
import { BRIDGE_SOURCE } from "../src/canvas/bridge";
import { canvasPreviewRoute } from "../src/serve/canvas-preview-routes";
import { canvasDatabase, openProject, upsertView } from "../src/canvas/store";
import type { Ctx } from "../src/types";

export const ROOT = resolve(import.meta.dir, "..");

/** Derive every expected byte from the current TS runtime, never from frozen Rust assets. */
export async function previewAssets(): Promise<Map<string, Uint8Array>> {
  const outputs = new Map<string, Uint8Array>([
    ["crates/canvas/assets/guard.js", Buffer.from(GUARD_SOURCE)],
    ["crates/canvas/assets/bridge.js", Buffer.from(BRIDGE_SOURCE)],
  ]);
  const temp = mkdtempSync(join(tmpdir(), "pacer-preview-oracle-"));
  const ctx: Ctx = {
    home: temp, pacerHome: join(temp, "pacer"), now: 1, env: {},
    run: async () => { throw new Error("Preview generation must not execute commands"); },
    which: () => null,
  };
  try {
    const root = join(temp, "design");
    mkdirSync(root);
    mkdirSync(ctx.pacerHome);
    const fixtures = [
      ['doctype', Buffer.from('\ufeff \n<!--lead--!><!DoCtYpE html><html><head><meta http-equiv="refresh" content="0;url=https://remote.invalid"><script src="https://remote.invalid/a.js"></script></head><body>é</body></html>'), 'dark'],
      ['links', Buffer.from('<html><head><link rel="stylesheet" href="system/a.css?x=1&amp;y=2" media="(width > 9px)"><link rel=preconnect href="https://remote.invalid"></head><body><iframe srcdoc="x"></iframe><template shadowrootmode=closed></template><script>let srcdoc = "<link rel=x>";</script></body></html>'), 'light'],
      ['utf16', Buffer.concat([Buffer.from([255,254]), Buffer.from('<!doctype html><body><h1>hello 🌸</h1></body>','utf16le'), Buffer.from([0x00,0xd8,0x00])]), null],
    ] as const;
    const index = { v: 1, name: "Parity", boards: fixtures.map(([id]) => ({
      id, file: id + ".html", title: id, x: 0, y: 0, w: 100, h: 100, status: "draft",
    })) };
    writeFileSync(join(root, "canvas.json"), JSON.stringify(index));
    const project = openProject(ctx, { root, repo: null, relPath: null, name: "Parity" });
    // The route has no nonce; the path token is its only variable secret.
    const token = "ab".repeat(32);
    canvasDatabase(ctx).query("UPDATE canvas_projects SET token=? WHERE id=?").run(token, project.id);
    upsertView(ctx, { projectId: project.id, view: "base", root, taskId: null, state: "ok" });
    for (const [name, bytes, theme] of fixtures) {
      writeFileSync(join(root, name + ".html"), bytes);
      const path = `/canvas-preview/${token}/base/${name}.html${theme ? "?theme=" + theme : ""}`;
      const response = canvasPreviewRoute(new Request("http://127.0.0.1" + path), ctx);
      if (response?.status !== 200) throw new Error(`TS oracle status: ${response?.status}`);
      const dir = "test/fixtures/canvas-preview/";
      outputs.set(dir + name + ".input.html", bytes);
      outputs.set(dir + name + ".body.html", new Uint8Array(await response.arrayBuffer()));
      outputs.set(dir + name + ".headers.json", Buffer.from(JSON.stringify(Object.fromEntries(response.headers), null, 2) + "\n"));
    }
    mkdirSync(join(root, "system"));
    const assets: Record<string, unknown> = {};
    for (const ext of ["html", "css", "js", "json", "svg", "png", "jpg", "jpeg", "gif", "webp", "avif", "ico", "woff", "woff2", "ttf", "otf"]) {
      const input = ext === "svg" ? "<svg><script>alert(1)</script></svg>" : "asset";
      writeFileSync(join(root, "system", "asset." + ext), input);
      const url = `http://127.0.0.1/canvas-preview/${token}/base/system/asset.${ext}`;
      const get = canvasPreviewRoute(new Request(url), ctx);
      const head = canvasPreviewRoute(new Request(url, { method: "HEAD" }), ctx);
      if (get?.status !== 200 || head?.status !== 200) throw new Error(`TS asset oracle failed: ${ext}`);
      assets[ext] = { input, headers: Object.fromEntries(get.headers), headHeaders: Object.fromEntries(head.headers) };
    }
    outputs.set("test/fixtures/canvas-preview/assets.headers.json", Buffer.from(JSON.stringify(assets, null, 2) + "\n"));
    return outputs;
  } finally {
    // The shared task-store cache owns the connection and closes it on eviction.
    rmSync(temp, { recursive: true, force: true });
  }
}

/** Like xtask gen --check: compare without writing, and identify each stale output. */
export function checkPreviewAssets(outputs: Map<string, Uint8Array>, root = ROOT): void {
  const stale = [...outputs].filter(([path, bytes]) => {
    try { return !readFileSync(join(root, path)).equals(bytes); }
    catch { return true; }
  }).map(([path]) => path);
  if (stale.length) throw new Error(`Stale canvas preview assets: ${stale.join(", ")}. Run bun scripts/canvas-preview-assets.ts`);
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  if (args.some(arg => arg !== "--check")) throw new Error("Usage: bun scripts/canvas-preview-assets.ts [--check]");
  const outputs = await previewAssets();
  if (args.includes("--check")) checkPreviewAssets(outputs);
  else for (const [path, bytes] of outputs) {
    mkdirSync(dirname(join(ROOT, path)), { recursive: true });
    writeFileSync(join(ROOT, path), bytes);
  }
  console.log(`Canvas preview assets ${args.includes("--check") ? "fresh" : "generated"}: ${outputs.size} files`);
}
