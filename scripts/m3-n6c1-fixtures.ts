#!/usr/bin/env bun
/**
 * Writes test/fixtures/m3-n6/design-tools.json: what the TypeScript pacer-design plugin answers, call by call, over
 * in-memory project and source folders. crates/design/tests/parity.rs replays each call against the Rust plugin and
 * compares the answers and every file written, byte for byte.
 *
 *   bun scripts/m3-n6c1-fixtures.ts
 */
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";
import { createTrees } from "../packages/plugin-sdk/src/trees";
import { handlers } from "../plugins/pacer-design/index";

type Files = Record<string, string>;
interface Scenario { project: Files; source?: Files; sourcePath?: string; calls: { method: string; params: Record<string, unknown> }[] }

const ROOT = join(import.meta.dir, "..");
const ID = "cnv_abcdefghij";
const folder = (dir: string): Files => Object.fromEntries(readdirSync(dir, { recursive: true, withFileTypes: true })
  .filter(e => e.isFile()).map(e => join(e.parentPath, e.name)).sort().map(p => [relative(dir, p), readFileSync(p, "utf8")]));

/** The host's side of `fs.tree` over maps, with the refusals a tool can meet. */
function host(project: Files, source: Files | undefined, sourcePath: string) {
  const trees: Record<string, { files: Files; name: string; path: string; mode: string }> = {
    t0: { files: project, name: `project-${ID.replace("_", "-")}`, path: "/repo/design", mode: "read-write" },
    ...(source ? { t1: { files: source, name: `source-${ID.replace("_", "-")}`, path: sourcePath, mode: "read" } } : {}),
  };
  const fail = (code: string, message: string): never => { throw Object.assign(new Error(message), { code }); };
  return async (method: string, params: any): Promise<any> => {
    if (method === "capability.fs.tree.roots") return { trees: Object.entries(trees).map(([tree, t]) => ({ tree, name: t.name, path: t.path, mode: t.mode })) };
    const tree = trees[params.tree] ?? fail("capability_denied", "that directory was not granted to this call");
    if (method === "capability.fs.tree.list") {
      const prefix = params.path ? `${params.path}/` : "", seen = new Map<string, string>();
      for (const path of Object.keys(tree.files)) if (path.startsWith(prefix)) {
        const [name, ...rest] = path.slice(prefix.length).split("/") as [string, ...string[]];
        seen.set(name, rest.length ? "directory" : "file");
      }
      if (params.path && !seen.size) fail("not_found", "no such file or directory in the granted directory");
      const all = [...seen].sort(([a], [b]) => (a < b ? -1 : 1)).filter(([name]) => params.after === undefined || name > params.after);
      // Small pages, so paging is part of every answer.
      return { entries: all.slice(0, 3).map(([name, kind]) => ({ name, kind })), skipped: 0, ...(all.length > 3 ? { next: all[2]![0] } : {}) };
    }
    if (method === "capability.fs.tree.read") {
      const text = Object.hasOwn(tree.files, params.path) ? tree.files[params.path]! : fail("not_found", "no such file or directory in the granted directory");
      const bytes = Buffer.from(text), part = bytes.subarray(params.offset, params.offset + Math.min(params.length, 1000));
      return { base64: part.toString("base64"), size: bytes.length, mtimeMs: 1 };
    }
    if (tree.mode !== "read-write") fail("capability_denied", "that directory was granted read-only");
    tree.files[params.path] = Buffer.from(params.base64, "base64").toString("utf8");
    return { bytes: 0 };
  };
}

const tool = (name: string, input: Record<string, unknown> = {}) => ({ method: "mcpTool.call", params: { name, input } });
const command = (name: string, ...argv: string[]) => ({ method: "command.run", params: { name, argv } });
const init = (input: Record<string, unknown>) => tool("system-init", { project: ID, ...input });
const read = tool("system-read", { project: ID });
const canvas = (extra: Record<string, unknown> = {}) => ({ "canvas.json": `${JSON.stringify({ v: 1, name: "Shop", boards: [{ id: "home", x: 1.5, w: 1440 }], ...extra }, null, 2)}\n` });
const tokensFile = (tokens: unknown): Files => ({ "brand.json": JSON.stringify(tokens) });
const imported = (tokens: unknown): Scenario => ({ project: canvas(), source: tokensFile(tokens), sourcePath: "/repo/tokens", calls: [init({ mode: "import", from: "tokens/brand.json" }), read] });
const css = (files: Files): Scenario => ({ project: canvas(), source: files, sourcePath: "/repo/web/styles", calls: [init({ mode: "extract", from: "web/styles" }), read] });

const SCENARIOS: Record<string, Scenario> = {
  "create, read, refuse, force": { project: canvas(), calls: [read, init({ mode: "create" }), read, init({ mode: "create" }), init({ mode: "create", force: true })] },
  "create keeps a kind and the other fields, and clears a source": { project: { ...canvas({ kind: "other", system: { source: "x" }, z: { "2": 1, "1": 2 } }) }, calls: [init({ mode: "create" })] },
  "bad input": { project: canvas(), calls: [tool("system-read"), tool("system-read", { project: 7 }), tool("system-read", { project: "cnv_zzzzzzzzzz" }), init({}), init({ mode: "x" }), init({ mode: "create", force: "yes" }),
    init({ mode: "import" }), init({ mode: "import", from: " " }), init({ mode: "import", from: "a.json" }), init({ mode: "extract" }), init({ mode: "extract", from: "src" })] },
  "no canvas.json": { project: {}, calls: [init({ mode: "create" })] },
  "a system that is not valid": { project: { ...canvas(), "system/tokens.json": JSON.stringify({ color: { a: { $value: "red;" } } }) }, calls: [read] },
  "pacer's own design system": { project: canvas(), source: folder(join(ROOT, "test/fixtures/design/pacer-ds")), sourcePath: "/repo/app/src/ds", calls: [init({ mode: "extract", from: "app/src/ds" }), read] },
  "css variables": { project: canvas(), source: folder(join(ROOT, "test/fixtures/design/css-vars")), sourcePath: "/repo/web/styles", calls: [init({ mode: "extract", from: "./web//styles/" }), read] },
  "extract the linked source again": { project: canvas({ system: { source: "web/styles", sourceHash: "old" } }), source: { "a.css": ":root { --accent: #123456; }" }, sourcePath: "/repo/web/styles", calls: [init({ mode: "extract" })] },
  "from names a file of the source": { project: canvas(), source: { "a.css": ":root { --accent: #123456; }" }, sourcePath: "/repo/web/styles", calls: [init({ mode: "extract", from: "web/styles/a.css" })] },
  "from with dots": { project: canvas(), source: { "a.css": ":root { --accent: #123456; }" }, sourcePath: "/repo/web", calls: [init({ mode: "extract", from: "web/../web" }), init({ mode: "extract", from: "web\\x" })] },
  "a source no adapter knows": { project: canvas(), source: { "tokens.json": "{}", "x.txt": "" }, sourcePath: "/repo/x", calls: [init({ mode: "extract", from: "x" })] },
  "css: names, values and scopes": css({
    "a.css": `/* :root { --no: 1px } */
a { b: c }
:root, .page { --surface-page: #fff; --text-sm: 13px; --font-size-lg: 1.5rem; --fw-bold: 700; --leading: 20px; --space-1: 4px; --gap: 1.5px; --radius-s: 6px;
  --shadow-1: 0 1px 2px rgb(0 0 0 / .1); --ease-in: cubic-bezier(.4, 0, 1, 1); --font-sans: "Inter; x", sans-serif; --brand: var(--surface-page); --lost: var(--none);
  --calc: calc(var(--space-1) * 2); --bad: url(x.png); --bad.name: #000; --empty: ; --12: #121212; --3: #333; --Zed: hsl(1 2% 3%); --loop: var(--loop); }
@media (prefers-color-scheme: dark) { :root { --surface-page: #000; --unknown: #111; } @supports (x: y) { html { --12: #eee } } }
.theme-dark { --Zed: var(--surface-page); }
[data-theme="dark"] body { --3: javascript:url(x) }
@layer base { body { --in-layer: oklch(0.7 0.1 20); } }
@font-face { --skipped: #abc; }
.card { --not-root: #abc; }
.dark { --3: #444 }`,
    "import.css": `@import "x"; :root { --after-import: #abc }`, "deep/b.css": ":root{--deep: 8px; --space-deep: 8px}", "node_modules/c.css": ":root{--node: #abc}", ".hidden/d.css": ":root{--hidden: #abc}", "deep/e/f/g/h/too.css": ":root{--too: #abc}", "deep/e/f/g/ok.CSS": ":root{--ok: #abcdef",
    "RULES.md": "﻿# Ours\n", "components.css": ".x{}", "z.css": "html { --é: #fff; --_x: #fff }",
  }),
  "css: more files than are read": css(Object.fromEntries(Array.from({ length: 25 }, (_, i) => [`f${i}.css`, `:root{--c${i}: #0000${10 + i}}`]))),
  "tokens: groups, aliases, numbers": imported({
    $description: "x", Colors: { page: { $value: "{base.white}" }, ink: { $value: { light: "#111", dark: "{base.white}" } }, dim: { $value: "#222", $extensions: { dark: "#ddd" } }, "10": { $value: "#101010" }, "2": { $value: "#020202" }, nested: { deep: { $value: "{color.nothing}" } } },
    base: { white: { $value: "#fff" } },
  }),
  "tokens: a whole file": imported({
    color: { page: { $value: "{base.white}" }, ink: { $value: { light: "#111", dark: "{base.white}" } }, dim: { $value: "#222", $extensions: { dark: "#ddd" } }, "10": { $value: "#101010" }, "2": { $value: "#020202" }, a: { b: { $value: " red " } } },
    base: { white: { $value: { light: "#fff", dark: "#eee" } } }, "font-family": { sans: { $value: "Inter, 'Segoe UI'" } }, "font_size": { a: { $value: "1.25rem" }, b: { $value: { value: 13, unit: "px" } }, c: { $value: { value: 2, unit: "rem" } }, d: { $value: 13 } },
    fontWeight: { x: { $value: "Semibold" }, y: { $value: 450 } }, lineHeight: { x: { $value: 1.5 } }, spacing: { x: { $value: "8" }, y: { $value: "{spacing.x}" } }, radii: { x: { $value: "999px" } },
    shadows: { sm: { $value: "0 1px" } }, duration: { fast: { $value: "120ms" } }, size: { control: { $value: "28px" }, "a-b": { c: { $value: "{size.control}" } } }, other: { x: { $value: { any: 1 } } },
  }),
  ...Object.fromEntries(([
    ["not an object", []], ["a token at the top", { $value: 1 }], ["a token with no group name", { color: { $value: "#fff" } }], ["a bad name", { color: { "a.b": { $value: "#fff" } } }], ["a reserved name", { color: { constructor: { $value: "#fff" } } }],
    ["a bad node", { color: { a: "#fff" } }], ["too deep", { color: { a: { b: { c: { d: { e: { f: { g: { h: { $value: "1" } } } } } } } } } }], ["a cycle", { color: { a: { $value: "{color.b}" }, b: { $value: "{color.a}" } } }],
    ["a long chain", { color: Object.fromEntries(Array.from({ length: 40 }, (_, i) => [`c${i}`, { $value: i === 39 ? "#fff" : `{color.c${i + 1}}` }])) }],
    ["an unsafe value", { color: { a: { $value: "URL (x)" } } }], ["a quote", { fontFamily: { a: { $value: "'Inter" } } }], ["a comment", { shadow: { a: { $value: "0 /* x" } } }], ["a long value", { shadow: { a: { $value: "x".repeat(301) } } }],
    ["a number for a colour", { color: { a: { $value: 5 } } }], ["a negative size", { fontSize: { a: { $value: -1 } } }], ["a size in em", { fontSize: { a: { $value: "1em" } } }], ["a huge size", { space: { a: { $value: 100001 } } }], ["a weight out of range", { fontWeight: { a: { $value: 0 } } }],
    ["a null dark value", { color: { a: { $value: { light: "#fff", dark: null } } } }], ["a word near a function", { shadow: { a: { $value: "my-image-setter curl (x)" } } }], ["a prefixed fetch", { shadow: { a: { $value: "-webkit-image-set(x)" } } }],
  ] as [string, unknown][]).map(([name, tokens]) => [`tokens: ${name}`, imported(tokens)])),
  "critique-rubric": { project: {}, calls: [tool("critique-rubric"), tool("critique-rubric", { x: 1 }), command("critique-rubric")] },
  "commands": { project: canvas(), calls: [command("system-read", "--project", ID), command("system-init", `--project=${ID}`, "--mode", "create"), command("system-init", "--project", ID, "--mode=create", "--force"), command("system-init", "--project", ID, "--mode=create", "--force=false"),
    command("system-read"), command("system-read", "x\"y"), command("system-read", "--"), command("system-read", "--nope"), command("system-read", "--project"), command("system-read", "--project", "a", "--project", "b"), command("system-read", "--viewport", "3x"), command("system-read", "--viewport", "3x4", "--boards", "a, b,,", "--project", ID)] },
  "workflows": { project: {}, calls: [{}, { after: "" }, { after: "design@1" }, { after: "design-single@1" }, { after: "design-three@1" }, { after: "nope" }].map(params => ({ method: "workflow.definitions", params })) },
};

const out: Record<string, unknown> = {};
for (const [name, s] of Object.entries(SCENARIOS)) {
  const project = { ...s.project }, sourcePath = s.sourcePath ?? "/repo/source";
  const client = { trees: createTrees(host(project, s.source, sourcePath) as never) };
  const calls = [];
  for (const { method, params } of s.calls) {
    const before = { ...project };
    const answer = await (handlers[method] as any)(params, client, new AbortController().signal);
    const files = Object.fromEntries(Object.entries(project).filter(([path, text]) => before[path] !== text));
    calls.push({ method, params, answer, files });
  }
  out[name] = { project: s.project, ...(s.source ? { source: s.source } : {}), sourcePath, calls };
}
writeFileSync(join(ROOT, "test/fixtures/m3-n6/design-tools.json"), `${JSON.stringify(out, null, 1)}\n`);
console.log(`wrote ${Object.keys(out).length} scenarios`);
