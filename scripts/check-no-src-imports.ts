/**
 * Fails when build, release, dev or live-harness tooling reaches the TypeScript service under `src/`,
 * directly or through other files it imports (P3). Run: `bun scripts/check-no-src-imports.ts`.
 *
 * Roots: every .ts/.tsx/.mjs/.js file under `scripts/`, plus `plugins/bundled.ts` and `app/build.ts`.
 * It follows relative imports and `@pacer/*` workspace packages (through their `exports` map). It also fails on
 * a relative specifier that does not resolve to a file (a typo must not hide a `src/` import) and on a computed
 * `import()` or `require()` (the target cannot be checked).
 *
 * `ALLOWED_EDGES` records single import edges that still reach `src/`. Only that edge is exempt, not its file.
 * Each is debt that ends with `src/`; the list may only shrink.
 */
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, normalize, relative, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
/** "<importing file> -> <specifier exactly as written>". */
export const ALLOWED_EDGES = new Set([
  // The M1 gate's plugin conformance run publishes a fixture task event through the TypeScript link publisher; no Rust op does that yet.
  "conformance/host.ts -> ../src/link/publish",
  "conformance/host.ts -> ../src/link/pump",
  "conformance/host.ts -> ../src/tasks/store",
  "conformance/host.ts -> ../src/types",
]);
const EXTENSIONS = [".ts", ".tsx", ".mjs", ".js", ".json"];

function walk(dir: string, out: string[]): void {
  for (const name of readdirSync(dir)) {
    if (name === "node_modules" || name === ".git") continue;
    const path = join(dir, name);
    if (statSync(path).isDirectory()) walk(path, out);
    else if (/\.(ts|tsx|mjs|js)$/.test(name)) out.push(path);
  }
}

function resolveFile(base: string): string | null {
  for (const candidate of [base, ...EXTENSIONS.map(e => base + e), ...EXTENSIONS.map(e => join(base, "index" + e))]) {
    if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
  }
  return null;
}

/** `@pacer/<name>[/sub]` through `packages/*` and each package.json `exports` map ("./*" patterns included). */
function resolveWorkspace(root: string, specifier: string): string | null {
  const packagesDir = join(root, "packages");
  if (!specifier.startsWith("@pacer/") || !existsSync(packagesDir)) return null;
  for (const dir of readdirSync(packagesDir)) {
    const manifest = join(packagesDir, dir, "package.json");
    if (!existsSync(manifest)) continue;
    const pkg = JSON.parse(readFileSync(manifest, "utf8")) as { name?: string; exports?: Record<string, string> };
    if (!pkg.name || !(specifier === pkg.name || specifier.startsWith(pkg.name + "/"))) continue;
    const sub = "." + specifier.slice(pkg.name.length);
    const exports = pkg.exports ?? {};
    const target = exports[sub] ?? (() => {
      for (const [key, value] of Object.entries(exports)) {
        const star = key.indexOf("*");
        if (star < 0 || !sub.startsWith(key.slice(0, star))) continue;
        return value.replace("*", sub.slice(star));
      }
      return undefined;
    })();
    return target === undefined ? null : resolveFile(join(packagesDir, dir, target));
  }
  return null;
}

type Token = { kind: "word" | "punct" | "string" | "template"; text: string; plain?: boolean };

/** A small lexer: comments, string and template contents (including `${}` code) and regex literals are skipped, so
 * code held in a string (a generated fixture) is never mistaken for an import. */
function tokenize(text: string): Token[] {
  const tokens: Token[] = [];
  let i = 0;
  const skipTemplate = (): boolean => { // after the opening backtick; returns whether it had no substitutions
    let plain = true;
    while (i < text.length && text[i] !== "`") {
      if (text[i] === "\\") i += 2;
      else if (text[i] === "$" && text[i + 1] === "{") {
        plain = false; i += 2;
        for (let depth = 1; i < text.length && depth > 0;) {
          const c = text[i]!;
          if (c === "{") { depth++; i++; }
          else if (c === "}") { depth--; i++; }
          else if (c === "`") { i++; skipTemplate(); i++; }
          else if (c === "'" || c === '"') { i++; while (i < text.length && text[i] !== c) i += text[i] === "\\" ? 2 : 1; i++; }
          else i++;
        }
      } else i++;
    }
    return plain;
  };
  const regexAllowed = () => {
    const last = tokens[tokens.length - 1];
    return !last || (last.kind === "punct" && !/^[)\]}]$/.test(last.text)) || (last.kind === "word" && /^(return|typeof|case|in|of|delete|void|throw|new|else|yield|await)$/.test(last.text));
  };
  while (i < text.length) {
    const c = text[i]!;
    if (/\s/.test(c)) { i++; continue; }
    if (c === "/" && text[i + 1] === "/") { while (i < text.length && text[i] !== "\n") i++; continue; }
    if (c === "/" && text[i + 1] === "*") { const end = text.indexOf("*/", i + 2); i = end < 0 ? text.length : end + 2; continue; }
    if (c === "'" || c === '"') {
      let j = i + 1, value = "";
      while (j < text.length && text[j] !== c && text[j] !== "\n") { if (text[j] === "\\") { value += text[j + 1] ?? ""; j += 2; } else value += text[j++]; }
      tokens.push({ kind: "string", text: value }); i = j + 1; continue;
    }
    if (c === "`") { i++; const start = i; const plain = skipTemplate(); tokens.push({ kind: "template", text: text.slice(start, i), plain }); i++; continue; }
    if (c === "/" && regexAllowed()) {
      let j = i + 1, inClass = false;
      while (j < text.length && text[j] !== "\n" && (inClass || text[j] !== "/")) { if (text[j] === "\\") j++; else if (text[j] === "[") inClass = true; else if (text[j] === "]") inClass = false; j++; }
      i = j + 1; while (/[a-z]/i.test(text[i] ?? "")) i++;
      tokens.push({ kind: "punct", text: "/re/" }); continue;
    }
    const word = /^[A-Za-z_$][\w$]*/.exec(text.slice(i, i + 80));
    if (word) { tokens.push({ kind: "word", text: word[0] }); i += word[0].length; continue; }
    tokens.push({ kind: "punct", text: c }); i++;
  }
  return tokens;
}

export function importsOf(file: string): { specifiers: string[]; computed: number } {
  const tokens = tokenize(readFileSync(file, "utf8"));
  const specifiers: string[] = [];
  let computed = 0;
  tokens.forEach((token, at) => {
    const next = tokens[at + 1], after = tokens[at + 2];
    if (token.kind !== "word" || tokens[at - 1]?.text === ".") return;
    if (token.text === "from" && next?.kind === "string") specifiers.push(next.text);
    else if (token.text === "import" && next?.kind === "string") specifiers.push(next.text);
    else if (token.text === "import" && next?.text === "(") {
      if (after?.kind === "string" || (after?.kind === "template" && after.plain)) specifiers.push(after.text);
      else computed++;
    } else if (token.text === "require" && next?.text === "(" && after?.kind === "string") specifiers.push(after.text);
  });
  return { specifiers, computed };
}

/** Returns "script -> ... -> reason" chains for every root that reaches `src/` or cannot be checked. */
export function findViolations(root = ROOT, roots?: string[], allowed: ReadonlySet<string> = ALLOWED_EDGES): string[] {
  const srcDir = join(root, "src") + "/";
  const start = roots ?? (() => {
    const all: string[] = [];
    walk(join(root, "scripts"), all);
    // This checker names the patterns it looks for; its own text is not an import.
    for (const extra of ["plugins/bundled.ts", "app/build.ts"]) if (existsSync(join(root, extra))) all.push(join(root, extra));
    return all;
  })();
  const name = (p: string) => p.startsWith(root + "/") ? relative(root, p) : p;
  const violations = new Set<string>();
  for (const entry of start) {
    const seen = new Set<string>([entry]);
    const queue: string[][] = [[entry]];
    let hit: string[] | null = null;
    while (queue.length && !hit) {
      const path = queue.shift()!;
      const file = path[path.length - 1]!;
      const { specifiers, computed } = importsOf(file);
      if (computed) { hit = [...path, "computed import() or require(): target cannot be checked"]; break; }
      for (const specifier of specifiers) {
        if (allowed.has(`${name(file)} -> ${specifier}`)) continue;
        if (specifier.startsWith("src/")) { hit = [...path, specifier]; break; }
        const relativeSpecifier = specifier.startsWith(".");
        const target = relativeSpecifier ? resolveFile(normalize(join(dirname(file), specifier))) : resolveWorkspace(root, specifier);
        if (target === null) {
          if (relativeSpecifier) { hit = [...path, `unresolved relative specifier "${specifier}"`]; break; }
          continue; // a package outside the workspace
        }
        if (target.startsWith(srcDir)) { hit = [...path, target]; break; }
        if (!seen.has(target) && !target.endsWith(".json")) { seen.add(target); queue.push([...path, target]); }
      }
    }
    if (hit) violations.add(hit.map(p => p.startsWith(root + "/") ? relative(root, p) : p).join(" -> "));
  }
  return [...violations].sort();
}

/** The live harness roots: every file under `scripts/live` (S8.6). Checked with no allowed edges at all. */
export function liveRoots(root = ROOT): string[] {
  const out: string[] = [];
  walk(join(root, "scripts/live"), out);
  return out;
}

if (import.meta.main && process.argv.includes("--live")) {
  const violations = findViolations(ROOT, liveRoots(), new Set());
  if (violations.length) {
    console.error(`The live harness must not reach src/ (S8.6, zero allowed edges). ${violations.length} violation(s):`);
    for (const v of violations) console.error(`  ${v}`);
    process.exit(1);
  }
  console.log("scripts/live reaches no src/ file (0 allowed edges)");
} else if (import.meta.main) {
  const violations = findViolations();
  if (violations.length) {
    console.error(`Tooling must not import src/ (P3). ${violations.length} violation(s):`);
    for (const v of violations) console.error(`  ${v}`);
    process.exit(1);
  }
  console.log(`no tooling file imports src/ (${ALLOWED_EDGES.size} recorded edges exempt)`);
}
