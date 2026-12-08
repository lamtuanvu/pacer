import { expect, test } from "bun:test";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { buildApp } from "../app/build";

// The app bundle runs in a browser: it must never pull a module that loads bun:sqlite or another server API.
const root = resolve(import.meta.dir, "..");
function files(dir: string): string[] {
  return readdirSync(dir).flatMap((n) => {
    const p = join(dir, n);
    return statSync(p).isDirectory() ? files(p) : /\.tsx?$/.test(n) ? [p] : [];
  });
}

test("the app bundle builds and contains no bun: or node:sqlite import", async () => {
  const built = await buildApp();
  for (const f of built.filter((x) => x.path.endsWith(".js"))) expect({ file: f.path, server: /["'](bun:[a-z]+|node:sqlite)["']/.test(f.text) }).toEqual({ file: f.path, server: false });
});

test("app code takes findings rows from the storage-free module, never findings.ts", () => {
  for (const f of files(join(root, "app", "src"))) expect({ f, bad: /canvas\/findings["']/.test(readFileSync(f, "utf8")) }).toEqual({ f, bad: false });
});
