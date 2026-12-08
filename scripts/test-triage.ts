#!/usr/bin/env bun
// Classifies the Bun test tree into the five M3 buckets and renders docs/testing/m3-test-triage.md.
// The heuristic is exact and first-match-wins; see docs/testing/m3-test-triage.md for the definitions.
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { basename, join, posix, resolve } from "node:path";

export type Bucket = "binary-e2e" | "src-unit" | "kept" | "parity" | "plugin";
export type Signal = "parity" | "plugin" | "e2e" | "src" | "none";

export interface CodeInput {
  path: string;
  text: string;
  imports: string[];
}

export interface CodeRow {
  path: string;
  kind: "test" | "support";
  bucket: Bucket;
  signal: Signal;
  lines: number;
  src: number;
  transitiveSrc: boolean;
  area: string;
}

export interface DataRow {
  group: string;
  files: number;
  /** Buckets of the test files that reference the group; `outside-test` when only scripts/ or conformance/ do. */
  buckets: Bucket[] | "outside-test" | "unreferenced";
}

export interface TriageResult {
  code: CodeRow[];
  data: DataRow[];
}

export const BUCKETS: readonly Bucket[] = ["binary-e2e", "src-unit", "kept", "parity", "plugin"];

const PARITY_IMPORTS = new Set([
  "test/parity-harness",
  "test/read-model-rust-helpers",
  "test/native-repo-front-door",
  "test/native-plugin-door",
  "test/native-plugin-ops-service",
]);
const PARITY_ENV = /PACER_TEST_NATIVE_FRONT_DOOR|PACER_TEST_FRONT_DOOR|PACER_TEST_RUST_MCP|PACER_TEST_REFERENCE_CORE/;
const SPAWN = /\b(?:Bun\.spawn(?:Sync)?|spawnSync|execFileSync|execFile|spawn|realRun)\s*\(/;
const BINARY = /(?:src\/cli\.ts|dist\/pacer\b|target\/(?:debug|release)\/pacer\b|PACER_TEST_CLI)/;
// `from` may be followed by no whitespace (minified `}from'x'`), which the plan regex missed.
const IMPORT_SOURCE = String.raw`(?:\bfrom\s*|import\s*\(\s*|^import\s*|^export\s*\*\s*from\s*)["']([^"']+)["']`;
const SCANNED_DIRS = ["test", "scripts", "app", "conformance", "packages", "plugins"];
const TREE_ROOT = "test";
// Non-test code that reads fixtures by path; a group referenced only from here is `outside-test`.
const OUTSIDE_REFERENCE_DIRS = ["scripts", "conformance", "crates"];
const isOutsideSourcePath = (p: string) => /\.(?:tsx?|jsx?|mjs|rs)$/.test(p);
export const TRIAGE_DOC = "docs/testing/m3-test-triage.md";

const stripExt = (p: string) => p.replace(/\.(?:tsx?|jsx?|mjs)$/, "");
const isCodePath = (p: string) => /\.tsx?$/.test(p);

/** Pure classification from one file's text and its resolved imports. */
export function classify(input: CodeInput): { bucket: Bucket; signal: Signal } {
  const imports = input.imports.map(stripExt);
  const parity =
    /(?:parity|differential)/.test(basename(input.path)) ||
    imports.some((i) => PARITY_IMPORTS.has(i)) ||
    PARITY_ENV.test(input.text);
  if (parity) return { bucket: "parity", signal: "parity" };
  const plugin = imports.some((i) => i.startsWith("plugins/") && i.slice("plugins/".length).includes("/"));
  if (plugin) return { bucket: "plugin", signal: "plugin" };
  if (SPAWN.test(input.text) && BINARY.test(input.text)) return { bucket: "binary-e2e", signal: "e2e" };
  if (imports.some((i) => i.startsWith("src/"))) return { bucket: "src-unit", signal: "src" };
  return { bucket: "kept", signal: "none" };
}

function isFile(path: string): boolean {
  return existsSync(path) && statSync(path).isFile();
}

/** Repository-relative file for an import specifier; bare specifiers are returned unchanged. */
function resolveSpecifier(root: string, from: string, spec: string): string {
  if (!spec.startsWith(".")) return spec;
  const joined = posix.normalize(posix.join(posix.dirname(from), spec));
  const bare = stripExt(joined);
  for (const candidate of [joined, `${bare}.ts`, `${bare}.tsx`, `${bare}/index.ts`, `${bare}/index.tsx`]) {
    if (isFile(join(root, candidate))) return candidate;
  }
  return joined;
}

function walk(root: string, rel: string, out: string[]): void {
  for (const entry of readdirSync(join(root, rel), { withFileTypes: true })) {
    const child = posix.join(rel, entry.name);
    if (entry.isDirectory()) walk(root, child, out);
    else if (entry.isFile()) out.push(child);
  }
}

function lineCount(text: string): number {
  if (text.length === 0) return 0;
  return text.split("\n").length - (text.endsWith("\n") ? 1 : 0);
}

function areaOf(path: string): string {
  return basename(path).replace(/\.test\.tsx?$/, "").replace(/\.tsx?$/, "").split("-")[0] ?? "";
}

/** Walks `test/`, classifies every code file and groups every data file. */
export function triage(root: string): TriageResult {
  const files: string[] = [];
  walk(root, TREE_ROOT, files);
  files.sort();
  const codeFiles = files.filter(isCodePath);
  const dataFiles = files.filter((f) => !isCodePath(f));

  const texts = new Map<string, string>();
  const importsCache = new Map<string, string[]>();
  const importsOf = (rel: string): string[] => {
    const cached = importsCache.get(rel);
    if (cached) return cached;
    const text = texts.get(rel) ?? readFileSync(join(root, rel), "utf8");
    texts.set(rel, text);
    const resolved = [...text.matchAll(new RegExp(IMPORT_SOURCE, "gm"))].map((m) =>
      resolveSpecifier(root, rel, m[1] ?? ""),
    );
    importsCache.set(rel, resolved);
    return resolved;
  };

  const reachesSrc = (start: string): boolean => {
    const seen = new Set([start]);
    const queue = [start];
    while (queue.length > 0) {
      const current = queue.pop() as string;
      for (const target of importsOf(current)) {
        if (target.startsWith("src/")) return true;
        const scanned = SCANNED_DIRS.includes(target.split("/")[0] ?? "");
        if (scanned && isCodePath(target) && isFile(join(root, target)) && !seen.has(target)) {
          seen.add(target);
          queue.push(target);
        }
      }
    }
    return false;
  };

  const code: CodeRow[] = codeFiles.map((path) => {
    const text = readFileSync(join(root, path), "utf8");
    texts.set(path, text);
    const imports = importsOf(path);
    const { bucket, signal } = classify({ path, text, imports });
    return {
      path,
      kind: /\.test\.tsx?$/.test(path) ? "test" : "support",
      bucket,
      signal,
      lines: lineCount(text),
      src: imports.filter((i) => i.startsWith("src/")).length,
      transitiveSrc: reachesSrc(path),
      area: areaOf(path),
    };
  });
  if (code.length !== codeFiles.length) throw new Error("triage: a code file was not classified");

  const outside: string[] = [];
  for (const dir of OUTSIDE_REFERENCE_DIRS) if (existsSync(join(root, dir))) walk(root, dir, outside);
  const outsideFiles = outside.filter(isOutsideSourcePath).sort();
  for (const path of outsideFiles) texts.set(path, readFileSync(join(root, path), "utf8"));

  return { code, data: groupData(dataFiles, codeFiles, texts, code, outsideFiles) };
}

function escapeRegex(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

interface GroupKey {
  key: string;
  /** Text token that a code file must contain to reference the group (fixtures, root files). */
  token?: string;
  /** Snapshot name (`<test>.test.ts`) that a code file's basename must equal. */
  snapshotOf?: string;
}

function groupKeyOf(rel: string): GroupKey {
  const parts = rel.split("/");
  if (parts[1] === "__snapshots__") {
    return { key: "test/__snapshots__", snapshotOf: (parts[2] ?? "").replace(/\.snap$/, "") };
  }
  if (parts[1] === "fixtures") {
    // Files directly under test/fixtures are often named by literal string (for example rendered("name")).
    if (parts.length > 3) return { key: `test/fixtures/${parts[2]}`, token: `fixtures/${parts[2]}` };
    return { key: rel, token: basename(rel) };
  }
  return { key: rel, token: basename(rel) };
}

function referencePattern(token: string): RegExp {
  // `fixtures/<dir>` paths, or the `fixtures", "<dir>"` form used by join() calls.
  const dir = token.replace(/^fixtures\//, "");
  const alternatives = [escapeRegex(token)];
  if (token.startsWith("fixtures/")) alternatives.push(`["']fixtures["']\\s*,\\s*["']${escapeRegex(dir)}["']`);
  return new RegExp(`(?<![\\w-])(?:${alternatives.join("|")})(?![\\w-])`);
}

function groupData(
  dataFiles: string[],
  codeFiles: string[],
  texts: Map<string, string>,
  code: CodeRow[],
  outsideFiles: string[],
): DataRow[] {
  const bucketByPath = new Map(code.map((row) => [row.path, row.bucket]));
  const groups = new Map<string, { files: number; token?: string; snapshotNames: Set<string> }>();
  for (const file of dataFiles) {
    const key = groupKeyOf(file);
    const group = groups.get(key.key) ?? { files: 0, token: key.token, snapshotNames: new Set<string>() };
    group.files += 1;
    if (key.snapshotOf !== undefined) group.snapshotNames.add(key.snapshotOf);
    groups.set(key.key, group);
  }
  const matches = (group: { token?: string; snapshotNames: Set<string> }, path: string): boolean => {
    if (group.snapshotNames.size > 0) return group.snapshotNames.has(basename(path));
    return group.token !== undefined && referencePattern(group.token).test(texts.get(path) ?? "");
  };
  return [...groups.entries()]
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    .map(([group, entry]) => {
      const buckets = [
        ...new Set(codeFiles.filter((p) => matches(entry, p)).map((p) => bucketByPath.get(p) as Bucket)),
      ].sort((a, b) => BUCKETS.indexOf(a) - BUCKETS.indexOf(b));
      let result: DataRow["buckets"] = buckets.length > 0 ? buckets : "unreferenced";
      if (result === "unreferenced" && outsideFiles.some((p) => matches(entry, p))) result = "outside-test";
      return { group, files: entry.files, buckets: result };
    });
}

const cell = (value: string | number | boolean) =>
  String(value).replace(/\\/g, "\\\\").replace(/\|/g, "\\|");

/** Deterministic markdown: no dates and no machine paths. */
export function render(result: TriageResult): string {
  const { code, data } = result;
  const lines: string[] = [];
  const row = (cells: (string | number | boolean)[]) => lines.push(`| ${cells.map(cell).join(" | ")} |`);
  lines.push("# M3 test triage", "");
  lines.push(
    "<!-- Generated by scripts/test-triage.ts. Regenerate with `bun run test:triage`; do not edit by hand. -->",
    "",
    "A snapshot of every file under `test/`, classified for the M3 program (`docs/specs/` and `.work/plans/` slice plans cite these rows). Each code file falls in exactly one bucket. Data files are grouped by fixture directory or snapshot file. A group's buckets are those of the `test/` code files that reference it; `outside-test` means only `scripts/`, `conformance/` or `crates/` reference it; `unreferenced` means nothing does (a dynamic name built at runtime can still hide a reference).",
    "",
  );
  lines.push("## Buckets", "");
  row(["Bucket", "Meaning", "Fate"]);
  row(["---", "---", "---"]);
  row(["(a) `binary-e2e`", "drives `pacer` as a process over the CLI, stdio or HTTP", "kept; repointed to the Rust binary in D3"]);
  row(["(b) `src-unit`", "imports `src/` to unit-test TypeScript behavior", "deleted in the B or C slice that ports the behavior"]);
  row(["(c) `kept`", "tests `app/`, `packages/`, `conformance/` or `scripts/` without directly importing `src/` (the `Reaches src/` column shows transitive reach)", "kept"]);
  row(["(d) `parity`", "compares TypeScript with Rust (front-door differential, parity harness, Rust goldens)", "deleted in D3; goldens stay as Rust tests"]);
  row(["(e) `plugin`", "tests a bundled TS plugin under `plugins/<id>/`", "moves with C13"]);
  lines.push("");

  lines.push("## Summary", "");
  row(["Bucket", "Code files", "Tests", "Support", "Code lines"]);
  row(["---", "---:", "---:", "---:", "---:"]);
  for (const bucket of BUCKETS) {
    const rows = code.filter((r) => r.bucket === bucket);
    row([
      `\`${bucket}\``,
      rows.length,
      rows.filter((r) => r.kind === "test").length,
      rows.filter((r) => r.kind === "support").length,
      rows.reduce((sum, r) => sum + r.lines, 0),
    ]);
  }
  row([
    "**Total**",
    code.length,
    code.filter((r) => r.kind === "test").length,
    code.filter((r) => r.kind === "support").length,
    code.reduce((sum, r) => sum + r.lines, 0),
  ]);
  const dataFiles = data.reduce((sum, d) => sum + d.files, 0);
  const unreferenced = data.filter((d) => d.buckets === "unreferenced").length;
  const reachingSrc = code.filter((r) => r.transitiveSrc).length;
  const keptReachingSrc = code.filter((r) => r.transitiveSrc && r.bucket === "kept").length;
  const outside = data.filter((d) => d.buckets === "outside-test").length;
  lines.push(
    "",
    `Data files: ${dataFiles} in ${data.length} groups. ${unreferenced} groups have no referencing file; ${outside} group(s) are referenced only from \`scripts/\`, \`conformance/\` or \`crates/\`.`,
    "",
    `Code files that reach \`src/\` transitively: ${reachingSrc}, of which ${keptReachingSrc} are \`kept\` (direct imports only). Check the column before treating a \`kept\` row as src-free.`,
    "",
  );

  lines.push("## Code files", "");
  row(["Path", "Kind", "Bucket", "Signal", "Lines", "Direct `src/` imports", "Reaches `src/`", "Area"]);
  row(["---", "---", "---", "---", "---:", "---:", "---", "---"]);
  for (const r of [...code].sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0))) {
    row([`\`${r.path}\``, r.kind, `\`${r.bucket}\``, r.signal, r.lines, r.src, r.transitiveSrc ? "yes" : "no", r.area]);
  }
  lines.push("");

  lines.push("## Data files", "");
  row(["Group", "Files", "Buckets"]);
  row(["---", "---:", "---"]);
  for (const d of data) {
    const buckets =
      typeof d.buckets === "string" ? d.buckets : d.buckets.map((b) => `\`${b}\``).join(", ");
    row([`\`${d.group}\``, d.files, buckets]);
  }
  lines.push("");
  return lines.join("\n");
}

/** argv: none writes the doc; `--check` exits 1 if it differs; `--root <dir>` picks the repository. */
export function main(argv: string[]): number {
  const rootIndex = argv.indexOf("--root");
  const root = rootIndex >= 0 && argv[rootIndex + 1] ? resolve(argv[rootIndex + 1] as string) : join(import.meta.dir, "..");
  const rendered = render(triage(root));
  const target = join(root, TRIAGE_DOC);
  if (argv.includes("--check")) {
    const current = existsSync(target) ? readFileSync(target, "utf8") : "";
    if (current !== rendered) {
      console.error(`${TRIAGE_DOC} is stale; run bun run test:triage`);
      return 1;
    }
    console.log(`${TRIAGE_DOC} is current`);
    return 0;
  }
  writeFileSync(target, rendered);
  console.log(`wrote ${TRIAGE_DOC}`);
  return 0;
}

if (import.meta.main) process.exit(main(process.argv.slice(2)));

