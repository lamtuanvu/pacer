#!/usr/bin/env bun
// Counts the TypeScript and bridge dependencies that M3 still has to remove, with file:line evidence.
// Missing source files count as zero, so the gate keeps working after the TypeScript core is deleted.
import { existsSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { Glob } from "bun";

export type RowId =
  | "selective" | "stays_forwarded" | "proxy_forward" | "internal_http" | "internal_stdio"
  | "stdio_ts_methods" | "core_bridge_sync" | "exec_core" | "cli_case" | "cli_extra"
  | "core_child_spawn" | "bundled_ts" | "app_src_imports" | "consumer_src_imports"
  | "build_rs_src" | "release_pacer_core" | "ts_service_timers";

export interface Hit { file: string; line: number; text: string }
export interface Row { id: RowId; label: string; count: number; hits: Hit[] }

const LABELS: Record<RowId, string> = {
  selective: "Selective operations in the M2 ledger",
  stays_forwarded: "distinct *_stays_forwarded router predicates",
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
};

const ROW_IDS: RowId[] = [
  "selective", "stays_forwarded", "proxy_forward", "internal_http", "internal_stdio",
  "stdio_ts_methods", "core_bridge_sync", "exec_core", "cli_case", "cli_extra",
  "core_child_spawn", "bundled_ts", "app_src_imports", "consumer_src_imports",
  "build_rs_src", "release_pacer_core", "ts_service_timers",
];

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const LEDGER = "docs/testing/m2-ledger.md";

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

function staysForwarded(root: string): Counted {
  const file = "crates/server/src/serve/mod.rs";
  const source = readText(root, file);
  if (source === null) return perHit([]);
  const named: Named[] = [];
  eachLine(rustNonTest(source), (line, n) => {
    for (const m of line.matchAll(/\b([a-z_]+_stays_forwarded)\s*\(/g)) {
      named.push({ file, line: n, text: line.trim(), name: m[1]! });
    }
  });
  return distinctByName(named);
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

const COUNTERS: Record<RowId, (root: string) => Counted> = {
  selective,
  stays_forwarded: staysForwarded,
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

const USAGE = "usage: bun scripts/gate/m3.ts [--report | --check | --json] [--verbose] [--root <dir>]";

/** argv: `--report` (default) | `--check` | `--json`, `--verbose`, `--root <dir>`. Returns the exit code. */
export function main(argv: string[]): number {
  const modes = argv.filter(arg => arg === "--report" || arg === "--check" || arg === "--json");
  const known = new Set(["--report", "--check", "--json", "--verbose", "--root"]);
  const rootIndex = argv.indexOf("--root");
  const rootArg = rootIndex >= 0 ? argv[rootIndex + 1] : undefined;
  const rest = rootIndex >= 0 ? argv.filter((_, index) => index !== rootIndex && index !== rootIndex + 1) : argv;
  if (rootIndex >= 0 && (rootArg === undefined || rootArg.startsWith("--"))) { console.error(USAGE); return 2; }
  if (modes.length > 1 || rest.some(arg => !known.has(arg))) { console.error(USAGE); return 2; }

  const root = rootArg !== undefined ? resolve(rootArg) : REPO_ROOT;
  const rows = collect(root);
  const mode = modes[0] ?? "--report";
  if (mode === "--json") {
    console.log(JSON.stringify(rows, null, 2));
  } else {
    console.log(renderReport(rows, argv.includes("--verbose")));
  }
  return mode === "--check" && rows.some(row => row.count !== 0) ? 1 : 0;
}

if (import.meta.main) process.exitCode = main(process.argv.slice(2));
