import { expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { checkPreviewAssets, previewAssets } from "../scripts/canvas-preview-assets";

test("Rust preview assets and goldens are fresh from the actual TS exports and route", async () => {
  checkPreviewAssets(await previewAssets());
});

test("freshness check rejects one stale byte in assets and goldens in a temp copy", async () => {
  const outputs = await previewAssets();
  const temp = mkdtempSync(join(tmpdir(), "pacer-preview-freshness-"));
  try {
    for (const [path, bytes] of outputs) {
      mkdirSync(dirname(join(temp, path)), { recursive: true });
      writeFileSync(join(temp, path), bytes);
    }
    checkPreviewAssets(outputs, temp);
    for (const path of [
      "crates/canvas/assets/guard.js",
      "crates/canvas/assets/bridge.js",
      "test/fixtures/canvas-preview/doctype.body.html",
      "test/fixtures/canvas-preview/doctype.headers.json",
      "test/fixtures/canvas-preview/assets.headers.json",
    ]) {
      const bytes = outputs.get(path)!;
      const stale = Buffer.from(bytes);
      stale[0] = stale[0]! ^ 1;
      writeFileSync(join(temp, path), stale);
      expect(() => checkPreviewAssets(outputs, temp)).toThrow(`Stale canvas preview assets: ${path}.`);
      console.log(`Expected stale-byte rejection: ${path}`);
      writeFileSync(join(temp, path), bytes);
      checkPreviewAssets(outputs, temp);
    }
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
});
