import { expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { manifestSchema } from "@pacer/protocol-schema/plugin/protocol";
import { BUNDLED } from "../plugins/bundled";

/** The bundled plugin table is data in crates/plugin-ops/bundled: TS imports it and the Rust host embeds the same files. */
const DIR = join(import.meta.dir, "../crates/plugin-ops/bundled");
const read = (path: string) => JSON.parse(readFileSync(path, "utf8"));
/** The table as the TypeScript host held it before it became data (dumped from f1d48c870, keys sorted). */
const FROZEN: { id: string; offByDefault: boolean; executable: string | null; hasMain: boolean; manifest: unknown }[] = read(join(import.meta.dir, "fixtures/m3-n6/bundled-registry.json"));
const sortKeys = (v: unknown): unknown => Array.isArray(v) ? v.map(sortKeys) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map(k => [k, sortKeys((v as Record<string, unknown>)[k])])) : v;
const plain = (v: unknown) => sortKeys(JSON.parse(JSON.stringify(v)));
const index: { id: string; offByDefault?: true; executable?: string }[] = read(join(DIR, "index.json"));

test("BUNDLED is index.json, in order, with the same flags", () => {
  expect(BUNDLED.map(b => b.manifest.id)).toEqual(index.map(row => row.id));
  expect(BUNDLED.map(b => b.offByDefault === true)).toEqual(index.map(row => row.offByDefault === true));
  expect(BUNDLED.map(b => b.executable)).toEqual(index.map(row => row.executable));
  expect(index.filter(row => row.offByDefault).map(row => row.id)).toEqual(["pacer-design"]);
  expect(new Set(index.map(row => row.id)).size).toBe(index.length);
});

test("every manifest is the JSON file the Rust host embeds, and the folder holds nothing else", () => {
  for (const row of index) {
    const path = row.id === "assistant-pacer" ? join(DIR, "../../assistant-pacer/manifest.json") : join(DIR, `${row.id}.json`);
    const file = manifestSchema.parse(read(path));
    const bundled = BUNDLED.find(b => b.manifest.id === row.id)!;
    expect(JSON.parse(JSON.stringify(bundled.manifest)), row.id).toEqual(JSON.parse(JSON.stringify(file)));
  }
  const files = readdirSync(DIR).filter(f => f !== "index.json").map(f => f.replace(/\.json$/, "")).sort();
  expect(files).toEqual(index.map(row => row.id).filter(id => id !== "assistant-pacer").sort());
});

test("a bundled plugin with a main loads it, and only the native sibling has none", () => {
  for (const b of BUNDLED) expect(typeof b.main === "function", b.manifest.id).toBe(b.executable === undefined);
});

test("the table and every manifest equal the registry as it was before the JSON move", () => {
  expect(BUNDLED.map(b => b.manifest.id)).toEqual(FROZEN.map(f => f.id));
  for (const frozen of FROZEN) {
    const row = index.find(r => r.id === frozen.id)!;
    const b = BUNDLED.find(x => x.manifest.id === frozen.id)!;
    expect(row.offByDefault === true, frozen.id).toBe(frozen.offByDefault);
    expect(row.executable ?? null, frozen.id).toBe(frozen.executable);
    expect(typeof b.main === "function", frozen.id).toBe(frozen.hasMain);
    const path = frozen.id === "assistant-pacer" ? join(DIR, "../../assistant-pacer/manifest.json") : join(DIR, `${frozen.id}.json`);
    expect(plain(manifestSchema.parse(read(path))), frozen.id).toEqual(frozen.manifest);
    expect(plain(b.manifest), frozen.id).toEqual(frozen.manifest);
  }
});
