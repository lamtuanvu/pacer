#!/usr/bin/env bun
/**
 * Generates `docs/testing/s1-ts-residue.md`: the S1 TypeScript that is still in the tree after the S1.18 exit,
 * with its size and its importers grouped by the slice that owns each importer. Nothing here is deleted by
 * S1.18; each row names who removes it.
 *
 *   bun scripts/gate/s1-residue.ts           write the document
 *   bun scripts/gate/s1-residue.ts --check   exit 1 when the committed document is stale
 *
 * Importers come from relative `import`/`export ... from`/`import()` specifiers (and `new URL("./x.ts", ...)`) in
 * `src`, `test`, `scripts`, `plugins`, `packages`, `conformance` and `app`. A path built from a string at run time
 * is not seen; a root-relative `"src/x.ts"` string is, because tests build scripts from it.
 */
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, normalize, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "../..");
export const DOC = "docs/testing/s1-ts-residue.md";
const ROOTS = ["src", "test", "scripts", "plugins", "packages", "conformance", "app"];

/** The files the S1 pieces own (scope audit 2.1): whole directories and single files. */
const S1_DIRS = ["src/tasks/", "src/supervisor/", "src/link/", "src/usage/", "src/pace/", "src/engine/", "src/classify/",
  "src/tokens/", "src/executors/", "src/dispatch/", "src/config/", "src/strategy/", "src/exec/", "plugins/pacer-exec-direct/"];
const S1_FILES = ["src/commands/accounts.ts", "src/serve/background-worker.ts", "src/api/caller-policy.ts", "src/api/dispatch-parts-bridge.ts",
  "src/plugins/executor-production.ts", "src/plugins/executor-launch-plan.ts"];
const S1_CORE = ["tasks", "config", "pause", "mode-hold", "routing", "dispatch", "project-policy", "work", "task-detail", "attention",
  "dispatch-explain", "dispatch-explain-ranked", "routing-config", "tier-targets", "project-strategies", "runners-config", "runner-check",
  "accounts", "limits", "runner-models", "executor-settings", "notification-health", "task-attention"].map(n => `src/core/${n}.ts`);

/** Who owns an importer, by path. First match wins. */
const OWNERS: [string, RegExp][] = [
  ["tests", /^test\//],
  ["scripts", /^scripts\//],
  ["S1 (TS doors)", /^src\/(cli|api\/ops|serve\/http)\.ts$|^src\/commands\/index\.ts$/],
  ["S6 workflow", /^src\/(workflow|run|canvas)\//],
  ["S5 sessions, hosts, messaging", /^src\/(session|sessions|hosts|messaging|mcp|terminal|worktree)\//],
  ["S4 install, update, setup", /^src\/(install|update|setup|service|apps|agents|integrations)\//],
  ["assistant", /^src\/assistant\//],
  ["plugins", /^(src\/plugins\/|plugins\/|conformance\/)/],
  ["app and packages", /^(app|packages)\//],
  ["S1 (same slice)", /^src\/(tasks|supervisor|link|usage|pace|engine|classify|tokens|executors|dispatch|config|strategy|exec)\//],
  ["TS core", /^src\/(core|api|commands|dashboard|attention|guard|render|serve)\//],
];

function git(...args: string[]): string {
  const run = Bun.spawnSync(["git", ...args], { cwd: ROOT });
  if (run.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${run.stderr.toString()}`);
  return run.stdout.toString();
}

function owner(path: string): string {
  return OWNERS.find(([, pattern]) => pattern.test(path))?.[0] ?? "other";
}

const SPEC = /(?:from\s+|import\s*\(\s*|import\s+|new URL\(\s*)["'](\.{1,2}\/[^"']+)["']/g;

function resolveSpec(from: string, spec: string, files: Set<string>): string | null {
  const base = normalize(join(dirname(from), spec)).replace(/\.(js|ts)$/, "");
  for (const candidate of [`${base}.ts`, `${base}.tsx`, join(base, "index.ts"), base]) if (files.has(candidate)) return candidate;
  return null;
}

export function render(): string {
  const all = git("ls-files", "-z", "--", ...ROOTS).split("\0").filter(f => /\.(ts|tsx|mjs|js)$/.test(f) && existsSync(join(ROOT, f)));
  const files = new Set(all);
  const owned = all.filter(f => S1_DIRS.some(d => f.startsWith(d)) || S1_FILES.includes(f) || S1_CORE.includes(f)).sort();
  const importers = new Map<string, Set<string>>(owned.map(f => [f, new Set()]));
  for (const file of all) {
    const text = readFileSync(join(ROOT, file), "utf8");
    for (const m of text.matchAll(SPEC)) {
      const target = resolveSpec(file, m[1]!, files);
      if (target && target !== file && importers.has(target)) importers.get(target)!.add(file);
    }
    // A path written from the repository root in a string (a script a test builds, `join(root, "src/x.ts")`).
    for (const m of text.matchAll(/["'`](src\/[A-Za-z0-9_\-/]+\.tsx?)["'`]/g)) {
      if (m[1] !== file && importers.has(m[1]!)) importers.get(m[1]!)!.add(file);
    }
  }
  const loc = (f: string) => readFileSync(join(ROOT, f), "utf8").split("\n").length - (readFileSync(join(ROOT, f), "utf8").endsWith("\n") ? 1 : 0);
  const rows = owned.map(file => {
    const groups = new Map<string, number>();
    for (const imp of importers.get(file)!) groups.set(owner(imp), (groups.get(owner(imp)) ?? 0) + 1);
    return { file, lines: loc(file), groups };
  });
  const total = rows.reduce((n, r) => n + r.lines, 0);
  const out = [
    "<!-- Generated by scripts/gate/s1-residue.ts. Regenerate with `bun scripts/gate/s1-residue.ts`; do not edit by hand. -->",
    "# S1 TypeScript residue",
    "",
    `${rows.length} files, ${total} lines of S1-owned TypeScript remain after the S1.18 exit. The native services answer every S1 operation; these files stay because a TypeScript importer outside S1 (or a core-on exception, S1-X*) still reaches them. Each row's importers are counted by the slice that owns the importing file. A file whose only importers are \`tests\` or the TS doors is held by tests that still use it as an oracle.`,
    "",
    "| File | Lines | Importers by owner |",
    "| --- | ---: | --- |",
    ...rows.map(r => `| \`${r.file}\` | ${r.lines} | ${[...r.groups].sort((a, b) => a[0].localeCompare(b[0])).map(([g, n]) => `${g} ${n}`).join(", ") || "none"} |`),
    "",
  ];
  return out.join("\n");
}

if (import.meta.main) {
  const text = render();
  const path = join(ROOT, DOC);
  if (process.argv.includes("--check")) {
    const current = existsSync(path) ? readFileSync(path, "utf8") : "";
    if (current !== text) { console.error(`${DOC} is stale. Run: bun scripts/gate/s1-residue.ts`); process.exit(1); }
  } else writeFileSync(path, text);
}
