#!/usr/bin/env bun
// Counts the TypeScript and bridge dependencies that M3 still has to remove, with file:line evidence.
// Missing source files count as zero, so the gate keeps working after the TypeScript core is deleted.
// `--ratchet --against <ref>` measures the merge-base of HEAD and <ref> the same way and fails when a ratcheted
// row is higher on HEAD. There is no baseline file: lower needs no update, a deliberate raise needs a
// `M3-Ratchet-Raise: <row> <n> <reason>` trailer on a commit in base..HEAD.
// The forwarding row is structural, not name based: see scripts/gate/forward-terms.ts.
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { Glob } from "bun";
import { forwardTerms, GateError, maskRust, unclassifiedSinks } from "./forward-terms";

export type RowId =
  | "selective" | "forward_terms" | "forward_unclassified" | "proxy_forward" | "internal_http" | "internal_stdio"
  | "stdio_ts_methods" | "core_bridge_sync" | "exec_core" | "cli_case" | "cli_extra"
  | "core_child_spawn" | "bundled_ts" | "app_src_imports" | "consumer_src_imports"
  | "build_rs_src" | "release_pacer_core" | "ts_service_timers" | "catalog_unregistered" | "src_ts_lines";

/** `key` identifies a hit in a diff (default `file  text`); `weight` is its share of the count (default 1). */
export interface Hit { file: string; line: number; text: string; key?: string; weight?: number }
/** `absent`: the tree has none of the row's inputs. `error`: a gate input is broken; the row is not a count. */
export interface Row { id: RowId; label: string; count: number; hits: Hit[]; absent?: boolean; error?: string }

/** TypeScript rows are reported but only ratcheted with `--ratchet-ts` (a maintainer decision is pending). */
export const TS_ROWS: RowId[] = ["src_ts_lines", "catalog_unregistered"];
/**
 * Rows measured by a Rust text heuristic (name-matched; known to undercount on duplicate fn names, glob imports of
 * `proxy`, Core writers bound via `.lock()`, wrappers of wrappers, closures, fn pointers and fns named `handle`).
 * Reported for visibility, not ratcheted, unless `--ratchet-heuristic`. The enforced forwarding measure is
 * `selective` from the M2 ledger; a behavioural ratchet keyed on the router's area table and forwarding golden is
 * the planned replacement once the router split lands.
 */
export const HEURISTIC_ROWS: RowId[] = ["forward_terms", "forward_unclassified", "proxy_forward"];

const LABELS: Record<RowId, string> = {
  selective: "Selective operations in the M2 ledger",
  forward_terms: "HEURISTIC, reported only: router terms that hand an operation to TypeScript (omissions listed below the table)",
  forward_unclassified: "HEURISTIC, reported only: forward and Core-unavailable sites in crates/server outside the two doors",
  proxy_forward: "HEURISTIC, reported only: proxy::forward( call sites in Rust, plus callers beyond the first of each fn holding one (closures are not followed)",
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
  "selective", "forward_terms", "forward_unclassified", "proxy_forward", "internal_http", "internal_stdio",
  "stdio_ts_methods", "core_bridge_sync", "exec_core", "cli_case", "cli_extra",
  "core_child_spawn", "bundled_ts", "app_src_imports", "consumer_src_imports",
  "build_rs_src", "release_pacer_core", "ts_service_timers", "catalog_unregistered", "src_ts_lines",
];

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const LEDGER = "docs/testing/m2-ledger.md";
const LEDGER_DIR = "docs/testing/m2-ledger";
/** The statuses the generated ledger files use (case-sensitive); anything else is an error, not a skipped operation. */
const LEDGER_STATUSES = ["native", "forwarded", "selective"];

/** What `forward_terms` does not count; printed under the report table. */
export const FORWARD_TERMS_NOTE =
  "`forward_terms` counts the guards of the HTTP and stdio routers only. It does not count scoped_work, AuthKind::Task, "
  + "AuthKind::Preview, forward_events, PACER_FORWARD_OPS, the app-page and unknown-route fallbacks, "
  + "or the `*_bridge` and HttpEffects bridges. Sites outside the two doors are the `forward_unclassified` row. "
  + "All three code-level forwarding rows (`forward_terms`, `forward_unclassified`, `proxy_forward`) are name-matched text heuristics, "
  + "reported for visibility and not enforced (`--ratchet-heuristic` ratchets them). Known undercounts: duplicate fn names, glob imports, "
  + "Core writers bound via `.lock()`, wrappers of wrappers, closures, fn pointers, `pub use` re-exports and fns named `handle`. "
  + "The enforced forwarding measure is `selective` from the M2 ledger; a behavioural ratchet keyed on the router's area table "
  + "and forwarding golden is the planned replacement once the router split lands.";

interface Counted { hits: Hit[]; count: number; absent?: boolean }
interface Named extends Hit { name: string }

const perHit = (hits: Hit[]): Counted => ({ hits, count: hits.length });
const absent = (): Counted => ({ hits: [], count: 0, absent: true });
/** Per-hit counts, absent when the glob matched no file at all. */
const perFileHit = (hits: Hit[], filesSeen: number): Counted => (filesSeen === 0 ? absent() : perHit(hits));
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

const hasLedgerDir = (root: string) => existsSync(join(root, LEDGER_DIR)) && statSync(join(root, LEDGER_DIR)).isDirectory();

/**
 * Selective operations. With the generated layout (`docs/testing/m2-ledger/*.json`, one file per area) it counts
 * `"status": "selective"` operations; otherwise it counts the `Selective operations:` line of m2-ledger.md,
 * whose stated figure is checked by `selectiveMismatch`.
 */
function selective(root: string): Counted {
  if (hasLedgerDir(root)) {
    const hits: Hit[] = [];
    const names = readdirSync(join(root, LEDGER_DIR)).filter(f => f.endsWith(".json")).sort();
    if (names.length === 0) throw new GateError(`selective: ${LEDGER_DIR}/ exists but holds no *.json area files`);
    for (const name of names) {
      const file = `${LEDGER_DIR}/${name}`;
      const source = readFileSync(join(root, file), "utf8");
      let doc: { operations?: unknown };
      try { doc = JSON.parse(source) as { operations?: unknown }; } catch (error) {
        throw new GateError(`selective: ${file} is not valid JSON (${(error as Error).message})`);
      }
      if (!Array.isArray(doc.operations)) throw new GateError(`selective: ${file} has no operations array`);
      const lines = source.split("\n");
      for (const op of doc.operations as { name?: unknown; status?: unknown }[]) {
        if (typeof op.status !== "string" || !LEDGER_STATUSES.includes(op.status)) {
          throw new GateError(`selective: ${file} has operation ${String(op.name)} with unknown status ${JSON.stringify(op.status)}; expected one of ${LEDGER_STATUSES.join(", ")}`);
        }
        if (op.status !== "selective") continue;
        const label = String(op.name);
        const index = lines.findIndex(line => line.includes(`"name": ${JSON.stringify(label)}`));
        hits.push({ file, line: index + 1, text: label });
      }
    }
    const md = readText(root, LEDGER);
    if (md !== null) {
      const declared = selectiveDeclared(root);
      const line = md.split("\n").find(l => l.startsWith("Selective operations:"));
      const listed = line === undefined ? null : [...line.matchAll(/`[^`]+`/g)].length;
      for (const [what, n] of [["states Selective: **N**", declared], ["lists Selective operations", listed]] as const) {
        if (n !== null && n !== hits.length) {
          throw new GateError(`selective: ${LEDGER} ${what} as ${n} but ${LEDGER_DIR}/ holds ${hits.length} selective operations; the two ledger layouts disagree`);
        }
      }
    }
    return perHit(hits);
  }
  const source = readText(root, LEDGER);
  if (source === null) return absent();
  const hits: Hit[] = [];
  eachLine(source, (line, n) => {
    if (!line.startsWith("Selective operations:")) return;
    for (const m of line.matchAll(/`[^`]+`/g)) hits.push({ file: LEDGER, line: n, text: m[0] });
  });
  return perHit(hits);
}

function forwardTermsRow(root: string): Counted {
  if (!existsSync(join(root, "crates/server"))) return absent();
  return perHit(forwardTerms(root, rustNonTest).map(({ key, file, line, text }) => ({ key, file, line, text: `${key}  ${text}` })));
}

function forwardUnclassified(root: string): Counted {
  if (!existsSync(join(root, "crates/server/src"))) return absent();
  return perHit(unclassifiedSinks(root, rustNonTest).map(({ file, line, text }) => ({ file, line, text })));
}

/** Body offsets `[open, close]` of the `{ }` block starting at the first `{` at or after `from`, in masked text. */
function braceBlock(text: string, from: number): [number, number] | null {
  const open = text.indexOf("{", from);
  if (open < 0) return null;
  let depth = 0;
  for (let i = open; i < text.length; i++) {
    if (text[i] === "{") depth++;
    else if (text[i] === "}" && --depth === 0) return [open, i];
  }
  return null;
}

/**
 * The count is the `proxy::forward(` call form, so indirections that would hide a forward are errors, not counts:
 * importing `forward` or `proxy::*` or aliasing `proxy`, a wrapper of `forward` inside proxy.rs, and a
 * `macro_rules!` body naming `proxy::forward`. `masked` is the file with comments, strings and test items blanked.
 */
function proxyIndirections(file: string, masked: string): string | null {
  for (const m of masked.matchAll(/\buse\s+([^;]+);/g)) {
    const use = m[1]!.replace(/\s+/g, " ");
    if (/\bproxy\s*::\s*(?:\*|forward\b|\{[^;]*\b(?:forward|self\s+as)\b)/.test(use) || /\bproxy\s+as\b/.test(use)) {
      return `${file}: \`use ${use}\` imports forward from proxy or aliases the module; call it as \`proxy::forward(\` so the gate can count it`;
    }
  }
  for (const m of masked.matchAll(/\bmacro_rules!\s+\w+/g)) {
    const block = braceBlock(masked, m.index! + m[0].length);
    if (block && /\bproxy\s*::\s*forward\b/.test(masked.slice(block[0], block[1]))) {
      return `${file}: a macro_rules! body names proxy::forward; call it as \`proxy::forward(\` outside macros so the gate can count it`;
    }
  }
  if (/(^|\/)proxy\.rs$/.test(file)) {
    for (const m of masked.matchAll(/\bfn\s+(\w+)/g)) {
      if (m[1] === "forward") continue;
      const block = braceBlock(masked, m.index!);
      if (block && !masked.slice(m.index!, block[0]).includes(";") && /(?<![\w:.])forward\s*\(/.test(masked.slice(block[0], block[1]))) {
        return `${file}: fn ${m[1]} wraps forward; call proxy::forward( at each site so the gate can count it`;
      }
    }
  }
  return null;
}

interface FnDef { name: string; open: number; close: number }

function fnDefs(masked: string): FnDef[] {
  const defs: FnDef[] = [];
  for (const m of masked.matchAll(/\bfn\s+(\w+)/g)) {
    const block = braceBlock(masked, m.index!);
    if (block && !masked.slice(m.index!, block[0]).includes(";")) defs.push({ name: m[1]!, open: block[0], close: block[1] });
  }
  return defs;
}

const innermost = (defs: FnDef[], at: number): FnDef | undefined =>
  defs.filter(d => d.open < at && at < d.close).sort((x, y) => y.open - x.open)[0];

/**
 * Wrapper names that the real tree defines more than once and calls (the route handler `handle`, whose callers
 * cannot be told from other `handle` calls). They are neither counted nor an error: a documented residual.
 */
const AMBIGUOUS_WRAPPERS = new Set(["handle"]);

/**
 * Sites are `proxy::forward(` occurrences. A fn (free or method, by name) whose body holds a site and that is called
 * from c > 1 places adds c - 1: moving the nine forwards of a router behind one wrapper cannot read lower, and a new
 * caller of an existing wrapper raises the row. A wrapper name defined twice with a caller is an error. Closures are
 * not followed (documented residual).
 */
function proxyForward(root: string): Counted {
  const hits: Hit[] = [];
  const files = rustFiles(root, "crates/**/src/**/*.rs");
  const scanned: { file: string; masked: string; lines: string[]; defs: FnDef[] }[] = [];
  const wrappers = new Map<string, { file: string; line: number }>();
  for (const { file, text } of files) {
    const masked = maskRust(text);
    const banned = proxyIndirections(file, masked);
    if (banned) throw new GateError(`proxy_forward: ${banned}`);
    const lines = text.split("\n");
    const defs = fnDefs(masked);
    scanned.push({ file, masked, lines, defs });
    const lineOf = (at: number) => masked.slice(0, at).split("\n").length;
    for (const m of masked.matchAll(/proxy::forward\s*\(/g)) {
      const line = lineOf(m.index!);
      hits.push({ file, line, text: (lines[line - 1] ?? "").trim() });
      const owner = innermost(defs, m.index!);
      if (owner && !wrappers.has(owner.name)) wrappers.set(owner.name, { file, line: lineOf(owner.open) });
    }
  }
  const defCount = new Map<string, number>();
  for (const { defs } of scanned) for (const d of defs) defCount.set(d.name, (defCount.get(d.name) ?? 0) + 1);
  for (const [name, where] of wrappers) {
    const re = new RegExp(`(?<![\\w])(?<!\\bfn\\s+)${name}\\s*\\(`, "g");
    let callers = 0;
    for (const { masked, defs } of scanned) {
      for (const m of masked.matchAll(re)) if (innermost(defs, m.index!)?.name !== name) callers++;
    }
    if (AMBIGUOUS_WRAPPERS.has(name) && where.file === "crates/server/src/serve/mod.rs") continue;
    if (callers > 0 && (defCount.get(name) ?? 0) > 1) {
      throw new GateError(`proxy_forward: fn ${name} holds a proxy::forward( site, is defined more than once and has ${callers} caller(s); rename so the gate can count its callers`);
    }
    for (let i = 1; i < callers; i++) hits.push({ file: where.file, line: where.line, text: `fn ${name} wraps proxy::forward( and has ${callers} callers` });
  }
  return perFileHit(hits, files.length);
}

function internalHttp(root: string): Counted {
  const file = "src/serve/http.ts";
  const source = readText(root, file);
  if (source === null) return absent();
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
  if (source === null) return absent();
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
  if (source === null) return absent();
  const hits: Hit[] = [];
  eachLine(source, (line, n) => {
    for (const _ of line.matchAll(/case\s+"(snapshot|subscribe)"\s*:/g)) hits.push({ file, line: n, text: line.trim() });
  });
  return perHit(hits);
}

function coreBridgeSync(root: string): Counted {
  if (!existsSync(join(root, "crates/core-bridge/src"))) return absent();
  const hits = listFiles(root, ["crates/core-bridge/src/**/*_sync.rs"]).map(file => ({ file, line: 1, text: file.split("/").pop()! }));
  return perHit(hits);
}

function execCore(root: string): Counted {
  const hits: Hit[] = [];
  const files = rustFiles(root, "crates/cli/src/**/*.rs");
  for (const { file, text } of files) {
    eachLine(text, (line, n) => {
      for (const _ of line.matchAll(/(?<!fn\s)\bexec_core\(/g)) hits.push({ file, line: n, text: line.trim() });
    });
  }
  return perFileHit(hits, files.length);
}

function cliCase(root: string): Counted {
  const file = "src/cli.ts";
  const source = readText(root, file);
  if (source === null) return absent();
  const lines = source.split("\n");
  const start = lines.findIndex(line => /^\s*switch \(cmd\) \{/.test(line));
  if (start < 0) return absent();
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
  if (source === null) return absent();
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
  const files = rustFiles(root, "crates/**/src/**/*.rs");
  for (const { file, text } of files) {
    eachLine(text, (line, n) => {
      for (const _ of line.matchAll(/CoreChild::spawn(?:_native)?\(/g)) hits.push({ file, line: n, text: line.trim() });
    });
  }
  return perFileHit(hits, files.length);
}

function bundledTs(root: string): Counted {
  const file = "plugins/bundled.ts";
  const source = readText(root, file);
  if (source === null) return absent();
  const lines = source.split("\n");
  const hits: Hit[] = [];
  for (const m of source.matchAll(/main:\s*(?:async\s*)?\(\)\s*=>\s*(?:await\s+)?import\(/g)) {
    const line = source.slice(0, m.index!).split("\n").length;
    hits.push({ file, line, text: (lines[line - 1] ?? "").trim() });
  }
  return perHit(hits);
}

const SRC_SPECIFIER = /^(\.\.\/)+src\//;
const IMPORT_SPECIFIER = /(?:\bfrom|\bimport\s*\(|^\s*import)\s*["']([^"']+)["']/g;

/** One hit per file: the first line whose import specifier reaches into src/. */
function fileImportsSrc(root: string, patterns: string[]): Counted {
  const hits: Hit[] = [];
  const all = listFiles(root, patterns);
  for (const file of all) {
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
  return perFileHit(hits, all.length);
}

function appSrcImports(root: string): Counted {
  return fileImportsSrc(root, ["app/**/*.{ts,tsx}"]);
}

function consumerSrcImports(root: string): Counted {
  return fileImportsSrc(root, ["scripts/**/*.ts", "conformance/**/*.ts", "plugins/**/*.ts", "packages/**/*.ts"]);
}

function buildRsSrc(root: string): Counted {
  const hits: Hit[] = [];
  const builds = listFiles(root, ["crates/*/build.rs"]);
  for (const file of builds) {
    eachLine(readText(root, file) ?? "", (line, n) => {
      if (line.includes("src/") && !line.trim().startsWith("#[path")) hits.push({ file, line: n, text: line.trim() });
    });
  }
  return perFileHit(hits, builds.length);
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
  return perFileHit(hits, files.length);
}

function tsServiceTimers(root: string): Counted {
  const file = "src/serve/http.ts";
  const source = readText(root, file);
  if (source === null) return absent();
  const hits: Hit[] = [];
  eachLine(source, (line, n) => {
    for (const _ of line.matchAll(/setInterval\(|new Worker\(/g)) hits.push({ file, line: n, text: line.trim() });
  });
  return perHit(hits);
}

const CATALOG = "crates/core-stdio/src/stdio_hello.json";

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
  if (source === null) return absent();
  const ops: unknown = (JSON.parse(source) as { v3?: { ops?: unknown } }).v3?.ops;
  if (!Array.isArray(ops)) return absent();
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

/** One hit per file, weighted by its line count (a final line without a newline counts). Generated files are skipped. */
function srcTsLines(root: string): Counted {
  const hits: Hit[] = [];
  let count = 0;
  const files = listFiles(root, ["src/**/*.ts"]).filter(file => !file.endsWith(".generated.ts"));
  for (const file of files) {
    const text = readText(root, file) ?? "";
    const lines = text === "" ? 0 : text.split("\n").length - (text.endsWith("\n") ? 1 : 0);
    count += lines;
    hits.push({ file, line: 1, text: `${lines} lines`, key: file, weight: lines });
  }
  return files.length === 0 ? absent() : { hits, count };
}

const COUNTERS: Record<RowId, (root: string) => Counted> = {
  selective,
  forward_terms: forwardTermsRow,
  forward_unclassified: forwardUnclassified,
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

/** Pure apart from reading files under `root`; missing inputs count 0 (`absent`), broken ones set `error`. */
export function collect(root: string): Row[] {
  return ROW_IDS.map(id => {
    try {
      const counted = COUNTERS[id](root);
      return { id, label: LABELS[id], count: counted.count, hits: counted.hits, ...(counted.absent ? { absent: true } : {}) };
    } catch (error) {
      if (!(error instanceof GateError)) throw error;
      return { id, label: LABELS[id], count: 0, hits: [], error: error.message };
    }
  });
}

/** Markdown table `| Row | Count |`, a note on what `forward_terms` omits, then with `verbose` one `file:line  text` list per row. */
export function renderReport(rows: Row[], verbose: boolean): string {
  const lines = [
    "| Row | Count |",
    "| --- | ---: |",
    ...rows.map(row => `| \`${row.id}\` ${row.label} | ${row.error ? "ERROR" : row.count} |`),
    "",
    FORWARD_TERMS_NOTE,
  ];
  for (const row of rows) if (row.error) lines.push("", `ERROR \`${row.id}\`: ${row.error}`);
  if (verbose) {
    for (const row of rows) {
      if (row.hits.length === 0) continue;
      lines.push("", `### \`${row.id}\``);
      for (const hit of row.hits) lines.push(`- ${hit.file}:${hit.line}  ${hit.text}`);
    }
  }
  return lines.join("\n") + "\n";
}

const hitKey = (hit: Hit) => hit.key ?? `${hit.file}  ${hit.text}`;

function weights(hits: Hit[]): Record<string, number> {
  const out: Record<string, number> = {};
  for (const hit of hits) out[hitKey(hit)] = (out[hitKey(hit)] ?? 0) + (hit.weight ?? 1);
  return out;
}

/** The figure the ledger states disagrees with its list: a message, or null when they agree, either is absent, or the ledger is the generated directory. */
export function selectiveMismatch(root: string, rows: Row[]): string | null {
  if (hasLedgerDir(root)) return null;
  const declared = selectiveDeclared(root);
  const listed = rows.find(row => row.id === "selective")?.count ?? 0;
  if (declared === null || declared === listed) return null;
  return `${LEDGER} states Selective: **${declared}** but its Selective operations list holds ${listed}`;
}

export interface Raise { row: RowId; max: number; reason: string }

/**
 * Values of `M3-Ratchet-Raise:` git trailers, one per line (`git log --format=%(trailers:key=M3-Ratchet-Raise,valueonly,unfold)`),
 * each `<row> <n> <reason>` with n an integer from 1 to 50. Unknown rows, bad numbers and missing reasons are ignored.
 */
export function parseRaises(values: string): Raise[] {
  const out: Raise[] = [];
  for (const line of values.split("\n")) {
    const m = /^\s*([a-z_]+)[ \t]+(\d+)[ \t]+(\S.*?)\s*$/.exec(line);
    if (!m || !ROW_IDS.includes(m[1] as RowId)) continue;
    const max = Number(m[2]);
    if (max >= 1 && max <= 50) out.push({ row: m[1] as RowId, max, reason: m[3]! });
  }
  return out;
}

export interface RatchetOptions { raises?: Raise[]; includeTs?: boolean; includeHeuristic?: boolean }

export const MAX_RAISE_PER_ROW = 50;

/** The `M3-Ratchet-Raise:` lines anywhere in one commit message (a squash merge can leave a trailer mid-body), as trailer values. */
export function raiseValuesFromBody(message: string): string {
  return message.split("\n").flatMap(l => (/^M3-Ratchet-Raise:[ \t]+(.*)$/.exec(l) ? [l.replace(/^M3-Ratchet-Raise:[ \t]+/, "")] : [])).join("\n");
}

/** Per-hit growth of `row` over `base`, as `+` diagnostic lines (the last hits of a key whose multiplicity rose). */
function growth(row: Row, base: Row): string[] {
  const lines: string[] = [];
  const now = weights(row.hits);
  const before = weights(base.hits);
  const seen = new Map<string, number>();
  for (const hit of row.hits) {
    const key = hitKey(hit);
    const grew = (now[key] ?? 0) - (before[key] ?? 0);
    if (grew <= 0) continue;
    if (hit.weight !== undefined) { lines.push(`  + ${hit.file}: +${grew} (${hit.text})`); continue; }
    const index = (seen.get(key) ?? 0) + 1;
    seen.set(key, index);
    if (index > (before[key] ?? 0)) lines.push(`  + ${hit.file}:${hit.line}  ${hit.text}`);
  }
  return lines;
}

/**
 * Compares `head` with `base` row by row, with no slack: a ratcheted row fails when it is higher on head.
 * A row the base tree cannot measure (`absent` or `error`) is reported as not comparable. A raise trailer allows
 * its row to rise by at most `max`. Per-hit growth is printed as diagnostics only.
 */
export function compareRows(head: Row[], base: Row[], root: string, options: RatchetOptions = {}): { failed: boolean; lines: string[] } {
  const lines: string[] = [];
  let failed = false;
  const raises = options.raises ?? [];
  const enforced = head.map(r => r.id).filter(id =>
    (options.includeTs || !TS_ROWS.includes(id)) && (options.includeHeuristic || !HEURISTIC_ROWS.includes(id)));
  lines.push(`ratcheted rows (${enforced.length}): ${enforced.join(", ")}`);
  for (const row of head) {
    const exempt = (TS_ROWS.includes(row.id) && !options.includeTs) || (HEURISTIC_ROWS.includes(row.id) && !options.includeHeuristic);
    const before = base.find(r => r.id === row.id);
    if (exempt) {
      const heuristic = HEURISTIC_ROWS.includes(row.id) ? " (heuristic)" : "";
      if (row.error) lines.push(`warning \`${row.id}\`${heuristic}: ${row.error}`);
      else lines.push(`reported \`${row.id}\`${heuristic}: ${row.count}${before && !before.error && !before.absent ? ` (base ${before.count})` : ""}, not ratcheted`);
      continue;
    }
    if (row.error) { failed = true; lines.push(`FAIL \`${row.id}\`: ${row.error}`); continue; }
    if (row.id === "selective" && row.absent && before && !before.absent && !before.error) {
      failed = true;
      lines.push("FAIL `selective`: the ledger inputs exist on the base and are missing on HEAD; that is not a lower count");
      continue;
    }
    if (!before || before.error || before.absent) {
      if (row.absent) continue;
      lines.push(`not comparable \`${row.id}\`: ${row.count} on HEAD, ${before?.error ? `base is broken (${before.error})` : "the base tree lacks its inputs"}`);
      continue;
    }
    if (row.count <= before.count) {
      if (row.count < before.count) lines.push(`lower \`${row.id}\`: ${row.count} < base ${before.count}; nothing to update`);
      continue;
    }
    const rise = row.count - before.count;
    const allowed = raises.filter(r => r.row === row.id);
    const max = Math.min(MAX_RAISE_PER_ROW, allowed.reduce((sum, r) => sum + r.max, 0));
    if (rise <= max) {
      lines.push(`accepted raise \`${row.id}\`: +${rise} of at most ${max} (${allowed.map(r => r.reason).join("; ")})`);
    } else {
      failed = true;
      lines.push(`FAIL \`${row.id}\` ${row.label}: ${row.count} > base ${before.count} (+${rise}${max > 0 ? `, raise trailers allow +${max}` : ""})`);
    }
    lines.push(...growth(row, before));
  }
  for (const id of new Set(raises.map(r => r.row))) {
    const mine = raises.filter(r => r.row === id);
    lines.push(`raise trailers \`${id}\`: cumulative +${Math.min(MAX_RAISE_PER_ROW, mine.reduce((sum, r) => sum + r.max, 0))} allowed (cap ${MAX_RAISE_PER_ROW}) (${mine.map(r => `${r.max}: ${r.reason}`).join("; ")})`);
  }
  const mismatch = selectiveMismatch(root, head);
  if (mismatch) { failed = true; lines.push(`FAIL \`selective\`: ${mismatch}`); }
  lines.push(failed ? "ratchet: FAILED" : "ratchet: ok");
  return { failed, lines };
}

function git(root: string, args: string[]): { ok: boolean; out: string; err: string } {
  const r = Bun.spawnSync(["git", "-C", root, ...args], { stdout: "pipe", stderr: "pipe" });
  return { ok: r.exitCode === 0, out: r.stdout.toString().trim(), err: r.stderr.toString().trim() };
}

/** Measures the merge-base of HEAD and `ref` and compares; returns the exit code. */
function ratchetAgainst(root: string, ref: string, rows: Row[], options: RatchetOptions): number {
  const mergeBase = git(root, ["merge-base", "HEAD", ref]);
  if (!mergeBase.ok || mergeBase.out === "") {
    console.error(`gate:m3 --ratchet: no merge-base of HEAD and ${ref} (${mergeBase.err || "unknown ref"}); fetch the base with full history`);
    return 2;
  }
  const dir = mkdtempSync(join(tmpdir(), "m3-base-"));
  try {
    const archive = Bun.spawnSync(["git", "-C", root, "archive", mergeBase.out], { stdout: "pipe", stderr: "pipe" });
    if (archive.exitCode !== 0) { console.error(`gate:m3 --ratchet: git archive failed: ${archive.stderr.toString().trim()}`); return 2; }
    const untar = Bun.spawnSync(["tar", "-x", "-C", dir], { stdin: archive.stdout, stderr: "pipe" });
    if (untar.exitCode !== 0) { console.error(`gate:m3 --ratchet: tar failed: ${untar.stderr.toString().trim()}`); return 2; }
    const base = collect(dir);
    const range = `${mergeBase.out}..HEAD`;
    // On the push path (one commit, a squash merge) a trailer of a non-final commit sits mid-body: accept it anywhere there.
    const single = ref === "HEAD~1" && git(root, ["rev-list", "--count", range]).out === "1";
    const raises = parseRaises(single
      ? raiseValuesFromBody(git(root, ["log", "-1", "--format=%B", "HEAD"]).out)
      : git(root, ["log", "--format=%(trailers:key=M3-Ratchet-Raise,valueonly,unfold)", range]).out);
    const result = compareRows(rows, base, root, { ...options, raises });
    console.log(`base: ${mergeBase.out} (merge-base of HEAD and ${ref})`);
    console.log(result.lines.join("\n"));
    return result.failed ? 1 : 0;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

/** Operations that still reach the TypeScript core, by delivery slice (S1..S7; `meta` is a bucket for the registry ops). */
export interface SliceCount { slice: string; forwarded: number; selective: number; ops: string[] }

const SLICE_TABLE = "crates/server-ops/src/op_slices.json";
export const SLICE_NAMES = ["S1", "S2", "S3", "S4", "S5", "S6", "S7"];

/**
 * Walks every operation in `op_slices.json` (the catalog) and reads its status from the ledger: `forwarded` and
 * `selective` count against the slice. An operation with no ledger row is counted as forwarded, because nothing
 * says it is native. A slice name outside S1..S7 and `meta`, or a ledger operation missing from the table, is a gate error.
 */
export function sliceForwards(root: string): SliceCount[] {
  const table = readText(root, SLICE_TABLE);
  if (table === null) return [];
  const slices = JSON.parse(table) as Record<string, string>;
  const out = new Map<string, SliceCount>(["meta", ...SLICE_NAMES].map(slice => [slice, { slice, forwarded: 0, selective: 0, ops: [] }]));
  const status = new Map<string, string>();
  if (hasLedgerDir(root)) {
    for (const name of readdirSync(join(root, LEDGER_DIR)).filter(f => f.endsWith(".json")).sort()) {
      const doc = JSON.parse(readFileSync(join(root, LEDGER_DIR, name), "utf8")) as { operations: { name: string; status: string }[] };
      for (const op of doc.operations) {
        if (slices[op.name] === undefined) throw new GateError(`slices: ${op.name} (${LEDGER_DIR}/${name}) has no entry in ${SLICE_TABLE}`);
        status.set(op.name, op.status);
      }
    }
  }
  for (const [op, slice] of Object.entries(slices).sort(([a], [b]) => a.localeCompare(b))) {
    const entry = out.get(slice);
    if (entry === undefined) throw new GateError(`slices: ${op} is in "${slice}" in ${SLICE_TABLE}, which is not one of meta, ${SLICE_NAMES.join(", ")}`);
    const state = status.get(op) ?? "forwarded";
    if (state !== "forwarded" && state !== "selective") continue;
    entry[state] += 1;
    entry.ops.push(status.has(op) ? op : `${op} (no ledger row)`);
  }
  return [...out.values()].sort((a, b) => a.slice.localeCompare(b.slice));
}

/** A native operation that still reaches the core in one stated case (the ledger row's `exception`). */
export interface SliceException { slice: string; op: string; reason: string }

/**
 * The ledger rows that are `native` but carry an `exception`: the one input or mode in which the operation still
 * reaches the core. They are listed, never counted, and an exception must name its reason. A row with an exception
 * must not be `forwarded` or `selective` (those already count).
 */
export function sliceExceptions(root: string): SliceException[] {
  const table = readText(root, SLICE_TABLE);
  if (table === null || !hasLedgerDir(root)) return [];
  const slices = JSON.parse(table) as Record<string, string>;
  const out: SliceException[] = [];
  for (const name of readdirSync(join(root, LEDGER_DIR)).filter(f => f.endsWith(".json")).sort()) {
    const doc = JSON.parse(readFileSync(join(root, LEDGER_DIR, name), "utf8")) as { operations: { name: string; status: string; exception?: unknown }[] };
    for (const op of doc.operations) {
      if (op.exception === undefined) continue;
      if (typeof op.exception !== "string" || op.exception.trim() === "") throw new GateError(`slices: ${op.name} (${LEDGER_DIR}/${name}) has an exception with no reason`);
      if (op.status !== "native") throw new GateError(`slices: ${op.name} (${LEDGER_DIR}/${name}) has an exception but is ${op.status}; an exception belongs to a native operation`);
      out.push({ slice: slices[op.name] ?? "?", op: op.name, reason: op.exception });
    }
  }
  return out.sort((a, b) => a.op.localeCompare(b.op));
}

export function renderExceptions(exceptions: SliceException[]): string {
  if (exceptions.length === 0) return "";
  return ["", "Core-on exceptions (listed, not counted):", ...exceptions.map(e => `- ${e.slice} ${e.op}: ${e.reason}`)].join("\n") + "\n";
}

export function renderSlices(counts: SliceCount[], verbose: boolean): string {
  const lines = ["| Slice | Forwarded | Selective |", "| --- | ---: | ---: |"];
  for (const c of counts) lines.push(`| ${c.slice} | ${c.forwarded} | ${c.selective} |`);
  if (verbose) for (const c of counts) lines.push("", `### ${c.slice}`, ...c.ops.map(op => `- ${op}`));
  return lines.join("\n") + "\n";
}

const MODES = ["--report", "--check", "--json", "--ratchet", "--slices"];
const FLAGS = ["--verbose", "--ratchet-ts", "--ratchet-heuristic"];
const USAGE = "usage: bun scripts/gate/m3.ts [--report | --check | --json | --slices [--slice <S1..S7>] | --ratchet --against <ref> [--ratchet-ts] [--ratchet-heuristic]] [--verbose] [--root <dir>]";

/** Removes `flag <value>` from argv; `value` is null when the flag is absent and undefined when its value is missing. */
function takeValue(argv: string[], flag: string): { rest: string[]; value: string | null | undefined } {
  const index = argv.indexOf(flag);
  if (index < 0) return { rest: argv, value: null };
  const value = argv[index + 1];
  if (value === undefined || value.startsWith("--")) return { rest: argv, value: undefined };
  return { rest: argv.filter((_, i) => i !== index && i !== index + 1), value };
}

/**
 * argv: `--report` (default) | `--check` | `--json` | `--ratchet --against <ref>` (`--ratchet-ts` also ratchets the
 * TypeScript rows), `--verbose`, `--root <dir>`. Returns the exit code; a row in error always makes it non-zero.
 */
export function main(argv: string[]): number {
  const root = takeValue(argv, "--root");
  const against = takeValue(root.rest, "--against");
  if (root.value === undefined || against.value === undefined) { console.error(USAGE); return 2; }
  const sliceFlag = takeValue(against.rest, "--slice");
  if (sliceFlag.value === undefined) { console.error(USAGE); return 2; }
  const rest = sliceFlag.rest;
  const modes = rest.filter(arg => MODES.includes(arg));
  if (modes.length > 1 || rest.some(arg => !FLAGS.includes(arg) && !MODES.includes(arg))) { console.error(USAGE); return 2; }
  const mode = modes[0] ?? "--report";
  if ((mode === "--ratchet") !== (against.value !== null) || ((rest.includes("--ratchet-ts") || rest.includes("--ratchet-heuristic")) && mode !== "--ratchet")) {
    console.error(USAGE);
    return 2;
  }

  const rootDir = root.value !== null ? resolve(root.value) : REPO_ROOT;
  if (sliceFlag.value !== null && !SLICE_NAMES.includes(sliceFlag.value)) {
    console.error(`gate:m3: unknown slice ${JSON.stringify(sliceFlag.value)}; expected one of ${SLICE_NAMES.join(", ")}`);
    return 2;
  }
  if (mode === "--slices" || sliceFlag.value !== null) {
    // The per-slice exit gate: `--slices --slice S1` exits 1 while any S1 operation still reaches the core.
    let counts: SliceCount[];
    let exceptions: SliceException[];
    try { counts = sliceForwards(rootDir); exceptions = sliceExceptions(rootDir); } catch (error) {
      if (!(error instanceof GateError)) throw error;
      console.error(error.message);
      return 1;
    }
    const shown = sliceFlag.value === null ? counts : counts.filter(c => c.slice === sliceFlag.value);
    console.log(renderSlices(shown, rest.includes("--verbose")) + renderExceptions(exceptions.filter(e => sliceFlag.value === null || e.slice === sliceFlag.value)));
    return sliceFlag.value !== null && shown.some(c => c.forwarded + c.selective > 0) ? 1 : 0;
  }
  const rows = collect(rootDir);
  if (mode === "--ratchet") {
    return ratchetAgainst(rootDir, against.value!, rows, { includeTs: rest.includes("--ratchet-ts"), includeHeuristic: rest.includes("--ratchet-heuristic") });
  }
  if (mode === "--json") console.log(JSON.stringify(rows, null, 2));
  else console.log(renderReport(rows, rest.includes("--verbose")));
  if (rows.some(row => row.error)) return 1;
  return mode === "--check" && rows.some(row => row.count !== 0) ? 1 : 0;
}

if (import.meta.main) process.exitCode = main(process.argv.slice(2));
