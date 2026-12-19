import { expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { manifestSchema } from "@pacer/protocol-schema/plugin/protocol";
import { BUNDLED } from "../plugins/bundled";

/** The bundled plugin table is data in crates/plugin-ops/bundled: TS imports it and the Rust host embeds the same files. */
const DIR = join(import.meta.dir, "../crates/plugin-ops/bundled");
const read = (path: string) => JSON.parse(readFileSync(path, "utf8"));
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
