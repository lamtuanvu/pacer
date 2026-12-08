#!/usr/bin/env bun
// Counts the TypeScript and bridge dependencies that M3 still has to remove, with file:line evidence.
// Missing source files count as zero, so the gate keeps working after the TypeScript core is deleted.
// `--ratchet` compares the counts with scripts/gate/m3-baseline.json and fails when a row rises.
// The forwarding row is structural, not name based: see scripts/gate/forward-terms.ts.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { Glob } from "bun";
import { forwardTerms } from "./forward-terms";

export type RowId =
  | "selective" | "forward_terms" | "proxy_forward" | "internal_http" | "internal_stdio"
  | "stdio_ts_methods" | "core_bridge_sync" | "exec_core" | "cli_case" | "cli_extra"
  | "core_child_spawn" | "bundled_ts" | "app_src_imports" | "consumer_src_imports"
  | "build_rs_src" | "release_pacer_core" | "ts_service_timers" | "catalog_unregistered" | "src_ts_lines";

/** `key` identifies a hit in the baseline (default `file  text`); `weight` is its share of the count (default 1). */
export interface Hit { file: string; line: number; text: string; key?: string; weight?: number }
export interface Row { id: RowId; label: string; count: number; hits: Hit[] }

const LABELS: Record<RowId, string> = {
  selective: "Selective operations in the M2 ledger",
  forward_terms: "router terms that hand an operation to TypeScript",
  proxy_forward: "proxy::forward call sites in Rust",
  internal_http: "distinct /_internal HTTP routes in src/serve/http.ts",
  internal_stdio: "distinct _internal stdio methods in src/api/stdio.ts",
  stdio_ts_methods: "stdio snapshot and subscribe answered in TypeScript",
  core_bridge_sync: "crates/core-bridge *_sync.rs files",
  exec_core: "exec_core call sites in crates/cli",
  cli_case: "command case labels in src/cli.ts",
  cli_extra: "extra commands from src/commands",
  core_child_spawn: "CoreChild spawn call sites in Rust",
  bundled_ts: "bundled plugins that still run TypeScript",
  app_src_imports: "app files importing src/",
  consumer_src_imports: "scripts, conformance, plugins and packages files importing src/",
  build_rs_src: "build.rs lines that read src/",
  release_pacer_core: "release, install and desktop lines naming pacer-core",
  ts_service_timers: "setInterval and Worker sites in src/serve/http.ts",
  catalog_unregistered: "v3 catalog operations without a native registration",
  src_ts_lines: "lines of src/**/*.ts",
};

const ROW_IDS: RowId[] = [
  "selective", "forward_terms", "proxy_forward", "internal_http", "internal_stdio",
  "stdio_ts_methods", "core_bridge_sync", "exec_core", "cli_case", "cli_extra",
  "core_child_spawn", "bundled_ts", "app_src_imports", "consumer_src_imports",
  "build_rs_src", "release_pacer_core", "ts_service_timers", "catalog_unregistered", "src_ts_lines",
];

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const LEDGER = "docs/testing/m2-ledger.md";
export const BASELINE = "scripts/gate/m3-baseline.json";

interface Counted { hits: Hit[]; count: number }
interface Named extends Hit { name: string }

const perHit = (hits: Hit[]): Counted => ({ hits, count: hits.length });
function distinctByName(named: Named[]): Counted {
  const seen = new Set<string>();
  const hits: Hit[] = [];
  for (const { file, line, text, name } of named) {
    if (seen.has(name)) continue;
    seen.add(name);
    hits.push({ file, line, text });
  }
  return { hits, count: seen.size };
}

function readText(root: string, rel: string): string | null {
  const path = join(root, rel);
  return existsSync(path) ? readFileSync(path, "utf8") : null;
}

function listFiles(root: string, patterns: string[]): string[] {
  const found = new Set<string>();
  for (const pattern of patterns) {
    for (const rel of new Glob(pattern).scanSync({ cwd: root, onlyFiles: true })) {
      if (!rel.split("/").includes("node_modules")) found.add(rel);
    }
  }
  return [...found].sort();
}

function eachLine(source: string, fn: (line: string, n: number) => void): void {
  source.split("\n").forEach((line, index) => fn(line, index + 1));
}

/** Blanks `#[cfg(test)]` items so line numbers still match the file. Exported for the test. */
export function rustNonTest(source: string): string {
  const lines = source.split("\n");
  const drop = new Array<boolean>(lines.length).fill(false);
  for (let i = 0; i < lines.length; i++) {
    if (!lines[i]!.trim().startsWith("#[cfg(test)]")) continue;
    drop[i] = true;
    let j = i + 1;
    while (j < lines.length && lines[j]!.trim().startsWith("#[")) { drop[j] = true; j++; }
    let depth = 0;
    let opened = false;
    let k = j;
    for (; k < lines.length; k++) {
      const line = lines[k]!;
      drop[k] = true;
      for (const ch of line) {
        if (ch === "{") { depth++; opened = true; } else if (ch === "}") depth--;
      }
      if (opened ? depth <= 0 : /[;,]\s*$/.test(line)) break;
    }
    i = k;
  }
  return lines.map((line, index) => (drop[index] ? "" : line)).join("\n");
}

function rustFiles(root: string, pattern: string): { file: string; text: string }[] {
  return listFiles(root, [pattern])
    .filter(file => !/(^|\/)tests\//.test(file) && !/(^|\/)tests\.rs$/.test(file))
    .map(file => ({ file, text: rustNonTest(readFileSync(join(root, file), "utf8")) }));
}

/** The number the ledger states in `Selective: **N**`, or null when the ledger or the figure is missing. */
export function selectiveDeclared(root: string): number | null {
  const m = /\bSelective: \*\*(\d+)\*\*/.exec(readText(root, LEDGER) ?? "");
  return m ? Number(m[1]) : null;
}

/** Counts the `Selective operations:` list itself; the stated figure is checked by `selectiveMismatch`. */
function selective(root: string): Counted {
  const source = readText(root, LEDGER);
  if (source === null) return perHit([]);
  const hits: Hit[] = [];
  eachLine(source, (line, n) => {
    if (!line.startsWith("Selective operations:")) return;
    for (const m of line.matchAll(/`[^`]+`/g)) hits.push({ file: LEDGER, line: n, text: m[0] });
  });
  return perHit(hits);
}

function forwardTermsRow(root: string): Counted {
  return perHit(forwardTerms(root, rustNonTest).map(({ key, file, line, text }) => ({ key, file, line, text: `${key}  ${text}` })));
}

function proxyForward(root: string): Counted {
  const hits: Hit[] = [];
  for (const { file, text } of rustFiles(root, "crates/**/src/**/*.rs")) {
    eachLine(text, (line, n) => {
      for (const _ of line.matchAll(/proxy::forward\(/g)) hits.push({ file, line: n, text: line.trim() });
    });
  }
  return perHit(hits);
}

function internalHttp(root: string): Counted {
  const file = "src/serve/http.ts";
  const source = readText(root, file);
  if (source === null) return perHit([]);
  const named: Named[] = [];
  eachLine(source, (line, n) => {
    for (const m of line.matchAll(/["'`](\/_internal\/[a-z0-9\/_.-]+)/g)) {
      named.push({ file, line: n, text: line.trim(), name: m[1]! });
    }
  });
  return distinctByName(named);
}

function internalStdio(root: string): Counted {
  const file = "src/api/stdio.ts";
  const source = readText(root, file);
  if (source === null) return perHit([]);
  const named: Named[] = [];
  eachLine(source, (line, n) => {
    for (const m of line.matchAll(/["'`](_internal\.[a-z0-9_.-]+)["'`]/g)) {
      named.push({ file, line: n, text: line.trim(), name: m[1]! });
    }
  });
  return distinctByName(named);
}

function stdioTsMethods(root: string): Counted {
  const file = "src/api/stdio.ts";
  const source = readText(root, file);
  if (source === null) return perHit([]);
  const hits: Hit[] = [];
  eachLine(source, (line, n) => {
    for (const _ of line.matchAll(/case\s+"(snapshot|subscribe)"\s*:/g)) hits.push({ file, line: n, text: line.trim() });
  });
  return perHit(hits);
}

function coreBridgeSync(root: string): Counted {
  const hits = listFiles(root, ["crates/core-bridge/src/*_sync.rs"]).map(file => ({ file, line: 1, text: file.split("/").pop()! }));
  return perHit(hits);
}

function execCore(root: string): Counted {
  const hits: Hit[] = [];
  for (const { file, text } of rustFiles(root, "crates/cli/src/**/*.rs")) {
    eachLine(text, (line, n) => {
      for (const _ of line.matchAll(/(?<!fn\s)\bexec_core\(/g)) hits.push({ file, line: n, text: line.trim() });
    });
  }
  return perHit(hits);
}

function cliCase(root: string): Counted {
  const file = "src/cli.ts";
  const source = readText(root, file);
  if (source === null) return perHit([]);
  const lines = source.split("\n");
  const start = lines.findIndex(line => /^\s*switch \(cmd\) \{/.test(line));
  if (start < 0) return perHit([]);
  const hits: Hit[] = [];
  lines.forEach((line, index) => {
    if (index <= start) return;
    for (const _ of line.matchAll(/case\s+["'][^"']*["']\s*:/g)) hits.push({ file, line: index + 1, text: line.trim() });
  });
  return perHit(hits);
}

function cliExtra(root: string): Counted {
  const index = "src/commands/index.ts";
  const source = readText(root, index);
  if (source === null) return perHit([]);
  const files = [index];
  for (const m of source.matchAll(/from\s+["'](\.\/[^"']+)["']/g)) {
    const base = join("src/commands", m[1]!.replace(/\.ts$/, ""));
    for (const candidate of [`${base}.ts`, join(base, "index.ts")]) {
      if (existsSync(join(root, candidate))) { files.push(candidate); break; }
    }
  }
  const named: Named[] = [];
  for (const file of files) {
    eachLine(readText(root, file) ?? "", (line, n) => {
      for (const m of line.matchAll(/\bname:\s*["']([a-z][a-z0-9-]*)["']/g)) {
        named.push({ file, line: n, text: line.trim(), name: m[1]! });
      }
    });
  }
  return distinctByName(named);
}

function coreChildSpawn(root: string): Counted {
  const hits: Hit[] = [];
  for (const { file, text } of rustFiles(root, "crates/**/src/**/*.rs")) {
    eachLine(text, (line, n) => {
      for (const _ of line.matchAll(/CoreChild::spawn(?:_native)?\(/g)) hits.push({ file, line: n, text: line.trim() });
    });
  }
  return perHit(hits);
}

function bundledTs(root: string): Counted {
  const file = "plugins/bundled.ts";
  const source = readText(root, file);
  if (source === null) return perHit([]);
  const hits: Hit[] = [];
  eachLine(source, (line, n) => {
    for (const _ of line.matchAll(/main:\s*\(\)\s*=>\s*import\(/g)) hits.push({ file, line: n, text: line.trim() });
  });
  return perHit(hits);
}

const SRC_SPECIFIER = /^(\.\.\/)+src\//;
const IMPORT_SPECIFIER = /(?:\bfrom|\bimport\s*\(|^\s*import)\s*["']([^"']+)["']/g;

/** One hit per file: the first line whose import specifier reaches into src/. */
function fileImportsSrc(root: string, patterns: string[]): Counted {
  const hits: Hit[] = [];
  for (const file of listFiles(root, patterns)) {
    if (file.startsWith("app/dist/")) continue;
    const source = readText(root, file) ?? "";
    let found: Hit | null = null;
    eachLine(source, (line, n) => {
      if (found) return;
      for (const m of line.matchAll(IMPORT_SPECIFIER)) {
        if (SRC_SPECIFIER.test(m[1]!)) { found = { file, line: n, text: line.trim() }; return; }
      }
    });
    if (found) hits.push(found);
  }
  return perHit(hits);
}

function appSrcImports(root: string): Counted {
  return fileImportsSrc(root, ["app/**/*.{ts,tsx}"]);
}

function consumerSrcImports(root: string): Counted {
  return fileImportsSrc(root, ["scripts/**/*.ts", "conformance/**/*.ts", "plugins/**/*.ts", "packages/**/*.ts"]);
}

function buildRsSrc(root: string): Counted {
  const hits: Hit[] = [];
  for (const file of listFiles(root, ["crates/*/build.rs"])) {
    eachLine(readText(root, file) ?? "", (line, n) => {
      if (line.includes("src/") && !line.trim().startsWith("#[path")) hits.push({ file, line: n, text: line.trim() });
    });
  }
  return perHit(hits);
}

function releasePacerCore(root: string): Counted {
  const files = listFiles(root, [
    "scripts/release/**/*.ts", "install.sh", "desktop/scripts/*.sh", "desktop/src-tauri/tauri.conf.json", "npm/**/*",
  ]);
  const hits: Hit[] = [];
  for (const file of files) {
    eachLine(readText(root, file) ?? "", (line, n) => {
      if (line.includes("pacer-core")) hits.push({ file, line: n, text: line.trim() });
    });
  }
  return perHit(hits);
}

function tsServiceTimers(root: string): Counted {
  const file = "src/serve/http.ts";
  const source = readText(root, file);
  if (source === null) return perHit([]);
  const hits: Hit[] = [];
  eachLine(source, (line, n) => {
    for (const _ of line.matchAll(/setInterval\(|new Worker\(/g)) hits.push({ file, line: n, text: line.trim() });
  });
  return perHit(hits);
}

const CATALOG = "crates/server/src/stdio_hello.json";

/** Names Rust registers: `NativeOp { name: ".." }` literals and the plugin operation lists. */
function nativeNames(root: string): Set<string> {
  const names = new Set<string>();
  for (const { text } of rustFiles(root, "crates/*/src/**/*.rs")) {
    for (const m of text.matchAll(/NativeOp\s*\{\s*name:\s*"([^"]+)"/g)) names.add(m[1]!);
  }
  for (const file of ["crates/plugin-ops/src/public.rs", "crates/plugin-ops/src/mutations.rs"]) {
    const text = rustNonTest(readText(root, file) ?? "");
    for (const m of text.matchAll(/\bconst\s+(?:MUTATION_)?OPERATIONS\s*:\s*&\[&str\]\s*=\s*&\[([^\]]*)\]/g)) {
      for (const name of m[1]!.matchAll(/"([^"]+)"/g)) names.add(name[1]!);
    }
  }
  return names;
}

/** v3 operations in the hello catalog that no Rust registration names: they reach TypeScript whole. */
function catalogUnregistered(root: string): Counted {
  const source = readText(root, CATALOG);
  if (source === null) return perHit([]);
  const ops: unknown = (JSON.parse(source) as { v3?: { ops?: unknown } }).v3?.ops;
  if (!Array.isArray(ops)) return perHit([]);
  const native = nativeNames(root);
  const lines = source.split("\n");
  const hits: Hit[] = [];
  for (const op of ops) {
    if (typeof op !== "string" || native.has(op)) continue;
    const index = lines.findIndex(line => line.includes(`"${op}"`));
    hits.push({ file: CATALOG, line: index + 1, text: op });
  }
  return perHit(hits);
}

/** One hit per file, weighted by its line count (a final line without a newline counts). */
function srcTsLines(root: string): Counted {
  const hits: Hit[] = [];
  let count = 0;
  for (const file of listFiles(root, ["src/**/*.ts"])) {
    const text = readText(root, file) ?? "";
    const lines = text === "" ? 0 : text.split("\n").length - (text.endsWith("\n") ? 1 : 0);
    count += lines;
    hits.push({ file, line: 1, text: `${lines} lines`, key: file, weight: lines });
  }
  return { hits, count };
}

const COUNTERS: Record<RowId, (root: string) => Counted> = {
  selective,
  forward_terms: forwardTermsRow,
  proxy_forward: proxyForward,
  internal_http: internalHttp,
  internal_stdio: internalStdio,
  stdio_ts_methods: stdioTsMethods,
  core_bridge_sync: coreBridgeSync,
  exec_core: execCore,
  cli_case: cliCase,
  cli_extra: cliExtra,
  core_child_spawn: coreChildSpawn,
  bundled_ts: bundledTs,
  app_src_imports: appSrcImports,
  consumer_src_imports: consumerSrcImports,
  build_rs_src: buildRsSrc,
  release_pacer_core: releasePacerCore,
  ts_service_timers: tsServiceTimers,
  catalog_unregistered: catalogUnregistered,
  src_ts_lines: srcTsLines,
};

/** Pure apart from reading files under `root`; missing files count 0. */
export function collect(root: string): Row[] {
  return ROW_IDS.map(id => {
    const counted = COUNTERS[id](root);
    return { id, label: LABELS[id], count: counted.count, hits: counted.hits };
  });
}

/** Markdown table `| Row | Count |`, then with `verbose` one `file:line  text` list per row. */
export function renderReport(rows: Row[], verbose: boolean): string {
  const lines = [
    "| Row | Count |",
    "| --- | ---: |",
    ...rows.map(row => `| \`${row.id}\` ${row.label} | ${row.count} |`),
  ];
  if (verbose) {
    for (const row of rows) {
      if (row.hits.length === 0) continue;
      lines.push("", `### \`${row.id}\``);
      for (const hit of row.hits) lines.push(`- ${hit.file}:${hit.line}  ${hit.text}`);
    }
  }
  return lines.join("\n") + "\n";
}

export interface BaselineRow { count: number; hits: Record<string, number> }
export interface Baseline { note: string; rows: Partial<Record<RowId, BaselineRow>> }

const hitKey = (hit: Hit) => hit.key ?? `${hit.file}  ${hit.text}`;

function weights(hits: Hit[]): Record<string, number> {
  const out: Record<string, number> = {};
  for (const hit of hits) out[hitKey(hit)] = (out[hitKey(hit)] ?? 0) + (hit.weight ?? 1);
  return out;
}

/** The baseline for `rows`: counts plus per-key weights, keys sorted so diffs stay small. */
export function toBaseline(rows: Row[]): Baseline {
  const out: Baseline = {
    note: "M3 ratchet baseline. gate:m3 --ratchet fails when a row rises above it. Lower it with gate:m3 --write-baseline; raise it only with a named owner.",
    rows: {},
  };
  for (const row of rows) {
    const w = weights(row.hits);
    out.rows[row.id] = { count: row.count, hits: Object.fromEntries(Object.keys(w).sort().map(k => [k, w[k]!])) };
  }
  return out;
}

/** The figure the ledger states disagrees with its list: a message, or null when they agree or either is absent. */
export function selectiveMismatch(root: string, rows: Row[]): string | null {
  const declared = selectiveDeclared(root);
  const listed = rows.find(row => row.id === "selective")?.count ?? 0;
  if (declared === null || declared === listed) return null;
  return `${LEDGER} states Selective: **${declared}** but its Selective operations list holds ${listed}`;
}

/** Compares `rows` with `baseline`. Returns the messages and whether the ratchet fails. */
export function ratchet(rows: Row[], baseline: Baseline, root: string): { failed: boolean; lines: string[] } {
  const lines: string[] = [];
  let failed = false;
  for (const row of rows) {
    const base = baseline.rows[row.id];
    if (!base) {
      failed = true;
      lines.push(`FAIL \`${row.id}\`: no baseline; run bun run gate:m3 --write-baseline and commit ${BASELINE}`);
      continue;
    }
    if (row.count > base.count) {
      failed = true;
      lines.push(`FAIL \`${row.id}\` ${row.label}: ${row.count} > baseline ${base.count} (+${row.count - base.count})`);
      const now = weights(row.hits);
      const seen = new Map<string, number>();
      for (const hit of row.hits) {
        const key = hitKey(hit);
        const grew = (now[key] ?? 0) - (base.hits[key] ?? 0);
        if (grew <= 0) continue;
        if (hit.weight !== undefined) { lines.push(`  + ${hit.file}: +${grew} (${hit.text})`); continue; }
        // Report the last `grew` hits of a key whose multiplicity rose.
        const index = (seen.get(key) ?? 0) + 1;
        seen.set(key, index);
        if (index > (base.hits[key] ?? 0)) lines.push(`  + ${hit.file}:${hit.line}  ${hit.text}`);
      }
    } else if (row.count < base.count) {
      lines.push(`lower \`${row.id}\`: ${row.count} < baseline ${base.count}; run bun run gate:m3 --write-baseline and commit ${BASELINE}`);
    }
  }
  const mismatch = selectiveMismatch(root, rows);
  if (mismatch) { failed = true; lines.push(`FAIL \`selective\`: ${mismatch}`); }
  lines.push(failed ? "ratchet: FAILED" : `ratchet: ok, ${rows.length} rows at or below ${BASELINE}`);
  return { failed, lines };
}

const MODES = ["--report", "--check", "--json", "--ratchet", "--write-baseline"];
const USAGE = "usage: bun scripts/gate/m3.ts [--report | --check | --json | --ratchet | --write-baseline] [--verbose] [--root <dir>] [--baseline <file>]";

/** Removes `flag <value>` from argv; `value` is null when the flag is absent and undefined when its value is missing. */
function takeValue(argv: string[], flag: string): { rest: string[]; value: string | null | undefined } {
  const index = argv.indexOf(flag);
  if (index < 0) return { rest: argv, value: null };
  const value = argv[index + 1];
  if (value === undefined || value.startsWith("--")) return { rest: argv, value: undefined };
  return { rest: argv.filter((_, i) => i !== index && i !== index + 1), value };
}

/**
 * argv: `--report` (default) | `--check` | `--json` | `--ratchet` | `--write-baseline`, `--verbose`,
 * `--root <dir>`, `--baseline <file>` (default `<root>/scripts/gate/m3-baseline.json`). Returns the exit code.
 */
export function main(argv: string[]): number {
  const root = takeValue(argv, "--root");
  const base = takeValue(root.rest, "--baseline");
  if (root.value === undefined || base.value === undefined) { console.error(USAGE); return 2; }
  const rest = base.rest;
  const modes = rest.filter(arg => MODES.includes(arg));
  if (modes.length > 1 || rest.some(arg => arg !== "--verbose" && !MODES.includes(arg))) { console.error(USAGE); return 2; }

  const rootDir = root.value !== null ? resolve(root.value) : REPO_ROOT;
  const baselinePath = base.value !== null ? resolve(base.value) : join(rootDir, BASELINE);
  const rows = collect(rootDir);
  const mode = modes[0] ?? "--report";
  if (mode === "--json") {
    console.log(JSON.stringify(rows, null, 2));
  } else if (mode === "--write-baseline") {
    writeFileSync(baselinePath, JSON.stringify(toBaseline(rows), null, 2) + "\n");
    console.log(`wrote ${baselinePath}`);
  } else if (mode === "--ratchet") {
    if (!existsSync(baselinePath)) { console.error(`gate:m3 --ratchet: missing baseline ${baselinePath}`); return 2; }
    const result = ratchet(rows, JSON.parse(readFileSync(baselinePath, "utf8")) as Baseline, rootDir);
    console.log(result.lines.join("\n"));
    return result.failed ? 1 : 0;
  } else {
    console.log(renderReport(rows, rest.includes("--verbose")));
  }
  return mode === "--check" && rows.some(row => row.count !== 0) ? 1 : 0;
}

if (import.meta.main) process.exitCode = main(process.argv.slice(2));
