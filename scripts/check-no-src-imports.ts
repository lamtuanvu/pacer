/**
 * Fails when build, release, dev or live-harness tooling reaches the TypeScript service under `src/`,
 * directly or through other files it imports (P3). Run: `bun scripts/check-no-src-imports.ts`.
 *
 * Roots: every .ts/.tsx/.mjs/.js file under `scripts/`, plus `plugins/bundled.ts` and `app/build.ts`.
 * `ALLOWED` lists scripts that still serve the TypeScript service as an oracle. They are recorded, not
 * accepted: each is deleted with `src/`. The list may only shrink.
 */
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, normalize, relative, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const ALLOWED = new Set([
  "scripts/replay-gate/oracle.ts",
  "scripts/replay-gate/replay.ts",
  "scripts/gate/m1.ts", // conformance/host.ts publishes a fixture event through the TypeScript link publisher
]);
const EXTENSIONS = [".ts", ".tsx", ".mjs", ".js", ".json"];
const SPECIFIER = /(?:\bfrom\s*|\bimport\s*\(\s*|\bimport\s+|\brequire\(\s*)(['"])([^'"\n]+)\1/g;

function walk(dir: string, out: string[]): void {
  for (const name of readdirSync(dir)) {
    if (name === "node_modules" || name === ".git") continue;
    const path = join(dir, name);
    if (statSync(path).isDirectory()) walk(path, out);
    else if (/\.(ts|tsx|mjs|js)$/.test(name)) out.push(path);
  }
}

function resolveRelative(from: string, specifier: string): string | null {
  const base = normalize(join(dirname(from), specifier));
  for (const candidate of [base, ...EXTENSIONS.map(e => base + e), ...EXTENSIONS.map(e => join(base, "index" + e))]) {
    if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
  }
  return null;
}

export function importsOf(file: string): string[] {
  const text = readFileSync(file, "utf8");
  const found: string[] = [];
  for (const m of text.matchAll(SPECIFIER)) found.push(m[2]!);
  return found;
}

/** Returns "script -> ... -> src/file" chains for every root that reaches `src/`. */
export function findViolations(root = ROOT, roots?: string[]): string[] {
  const srcDir = join(root, "src") + "/";
  const start = roots ?? (() => {
    const all: string[] = [];
    walk(join(root, "scripts"), all);
    for (const extra of ["plugins/bundled.ts", "app/build.ts"]) if (existsSync(join(root, extra))) all.push(join(root, extra));
    return all;
  })();
  const violations: string[] = [];
  for (const entry of start) {
    const rel = relative(root, entry);
    if (ALLOWED.has(rel)) continue;
    const seen = new Set<string>([entry]);
    const queue: string[][] = [[entry]];
    let hit: string[] | null = null;
    while (queue.length && !hit) {
      const path = queue.shift()!;
      const file = path[path.length - 1]!;
      for (const specifier of importsOf(file)) {
        if (specifier.startsWith("src/")) { hit = [...path, specifier]; break; }
        if (!specifier.startsWith(".")) continue;
        const target = resolveRelative(file, specifier);
        if (target === null) continue;
        if ((target + "/").startsWith(srcDir) || target.startsWith(srcDir)) { hit = [...path, target]; break; }
        if (ALLOWED.has(relative(root, target))) continue; // recorded; its own src/ use is the recorded debt
        if (!seen.has(target) && !target.endsWith(".json")) { seen.add(target); queue.push([...path, target]); }
      }
    }
    if (hit) violations.push(hit.map(p => p.startsWith(root) ? relative(root, p) : p).join(" -> "));
  }
  return violations;
}

if (import.meta.main) {
  const violations = findViolations();
  if (violations.length) {
    console.error(`Tooling must not import src/ (P3). ${violations.length} violation(s):`);
    for (const v of violations) console.error(`  ${v}`);
    process.exit(1);
  }
  console.log(`no tooling file imports src/ (${ALLOWED.size} recorded oracle scripts excluded)`);
}
