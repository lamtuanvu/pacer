// Counts the router terms that hand a v3 operation to the TypeScript core, by structure rather than by name.
//
// HEURISTIC, REPORTED ONLY. This is a name-matched text heuristic over Rust source, not a parser. It is known to
// undercount on duplicate fn names, glob imports of `proxy` (`use proxy::*`) and Core writers bound via `.lock()`,
// so `forward_terms` and `forward_unclassified` are not ratcheted in CI (`--ratchet-heuristic` ratchets them).
// The enforced forwarding measure is the `selective` row of scripts/gate/m3.ts (`proxy_forward` is a heuristic too).
//
// Method (the `forward_terms` row of scripts/gate/m3.ts):
//
// 1. Doors. Only the two operation routers are read: crates/server/src/serve/mod.rs (HTTP) and
//    crates/core-stdio/src/stdio_proxy.rs (stdio). `#[cfg(test)]` items, comments and string literals are
//    blanked first, keeping offsets, so braces and parentheses can be matched.
// 2. Sinks. A primitive sink is a place where the request leaves for TypeScript: `proxy::forward(`,
//    `proxy::unavailable(` (Core is required but not running; `use .. as` aliases of `proxy` and of both
//    functions included; inside serve/proxy.rs its own unqualified helpers), and in `stdio*.rs` files every
//    `.write_all(` on the Core writer, whatever the buffer expression is. The Core writer is told from the
//    output side by its binding: `out`, `output`, `stdout`, `stderr` and `let x = ..lock()` bindings are
//    output, every other receiver is Core; if none is Core the gate errors. A sink function is a fn, method
//    or `macro_rules!` of any server-crate file that holds a primitive, or a call of another sink function,
//    on a path no guard names (a fixed point, matched by name: `f(`, `x::f(`, `.f(`, `f!(`). Every call of a
//    sink function in a door is a sink there. A name defined more than once in the crate never propagates
//    (it cannot be told from std and tokio functions such as `spawn` or `drop`).
// 3. Guards. From each sink the enclosing blocks are walked outwards. The first guard that names
//    something decides the hand-off: an `if`/`else if` condition, a `match` arm pattern with its `if`
//    guard, or for `else` the condition it negates. A guard that names nothing (`Ok(())`,
//    `if auth == ..`) is skipped and the walk continues outwards; a `let .. else` block is the Core
//    availability fallback and is ignored; a `fn` ends the walk. An `if` without `else` whose
//    condition negates calls (`!pred(..) && !(..)`) and is followed later in the function by a sink
//    in an enclosing block is a fall-through gate: the stdio door hands everything it does not
//    answer to Core this way.
// 4. Terms. A guard contributes each free-function call at the top level of its expression,
//    whatever the function is called (method calls, macros, closures and tuple constructors such as
//    `Some(..)` are not predicates), each `module::SCREAMING_CONSTANT` it compares against
//    (`FORWARD_TO_CORE`), and each `Enum::Core` arm (`Admission::Core`), keyed by the module the
//    enum is imported from.
// 5. Expansion. A call that resolves to a function defined in crates/server-ops/src/native.rs or under
//    crates/server-ops/src/native/forward/ is replaced by the terms of that function's body; a `static`
//    or `const` table of function paths that the body reads (the per-area `AREAS` table) is expanded
//    the same way. This makes the inline chain on main and the per-area layout of
//    `native::forward::stays_forwarded` produce the same leaves. Calls into other modules and crates
//    are leaves.
// 6. Count. Leaves are keyed by their last two path segments after `use` resolution
//    (`config_writes::config_set_stays_forwarded`), so the two doors count a shared predicate once.
//    Renaming a predicate changes its key but not the count; adding a term anywhere raises it.
//
// 7. Loud failure. When crates/server exists, a missing door file or a door without any sink is an error
//    (GateError), not a lower count. Sinks outside the two doors (primitives and calls of sink functions)
//    are listed by `unclassifiedSinks` and ratcheted as `forward_unclassified`, so moving a forward
//    elsewhere cannot make the count fall. Not followed: function pointers (`.fallback(handle)`), `pub use`
//    re-exports, duplicate function names, Core writes outside `stdio*.rs` files.
//    Not counted at all: scoped_work, AuthKind::Task, Preview, forward_events, forward_log_follow,
//    PACER_FORWARD_OPS, the app-page and unknown-route fallbacks, and the `*_bridge`/HttpEffects bridges.
//
// Known limits: merging two leaf predicates into one function in another crate lowers the count
// (review catches that, the ratchet cannot); generic code in a guard that is not a predicate still
// counts, which errs towards a higher count.
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

/** A gate input is missing or unreadable: the row is an error, never a lower count. */
export class GateError extends Error {}

export interface Term { key: string; file: string; line: number; text: string }

const HTTP_DOOR = "crates/server/src/serve/mod.rs";
const STDIO_DOOR = "crates/core-stdio/src/stdio_proxy.rs";
/** Parent-layout fixtures still place the stdio door under crates/server. */
const STDIO_DOOR_FIXTURE = "crates/server/src/stdio_proxy.rs";
const doorsOf = (root: string): string[] => {
  const stdio = existsSync(join(root, STDIO_DOOR))
    ? STDIO_DOOR
    : existsSync(join(root, STDIO_DOOR_FIXTURE))
      ? STDIO_DOOR_FIXTURE
      : STDIO_DOOR;
  return [HTTP_DOOR, stdio];
};
const EXPAND = (rel: string) =>
  rel === "crates/server-ops/src/native.rs"
  || rel === "crates/server-ops/src/native/forward.rs"
  || rel.startsWith("crates/server-ops/src/native/forward/")
  || rel === "crates/server/src/native.rs"
  || rel === "crates/server/src/native/forward.rs"
  || rel.startsWith("crates/server/src/native/forward/");
const SERVER = "crates/server";
const SERVER_SRC = `${SERVER}/src`;
const SRC_ROOTS = [SERVER_SRC, "crates/server-ops/src", "crates/core-stdio/src"];
const LOCAL_CRATES = /^(pacer_server_ops|pacer_server|pacer_core_stdio)$/;

const IF_HEADER = /^\s*(?:else\s+|return\s+|let\s+[^=]+=\s*)?if\b/;
const KEYWORDS = new Set([
  "if", "match", "while", "for", "loop", "return", "let", "in", "as", "fn", "move", "async", "await", "else",
  "mut", "ref", "where", "impl", "dyn", "unsafe", "box",
]);
const isStdioFile = (rel: string) => /(^|\/)stdio[^/]*\.rs$/.test(rel);
const isProxyFile = (rel: string) => rel === `${SERVER_SRC}/serve/proxy.rs`;
const OUTPUT_WRITERS = new Set(["out", "output", "stdout", "stderr"]);
const PRIMITIVES = new Set(["forward", "unavailable"]);

/** Server-crate `.rs` files outside tests directories, as paths relative to the root. */
function crateSrcFiles(root: string, src: string): string[] {
  const base = join(root, src);
  if (!existsSync(base)) return [];
  return (readdirSync(base, { recursive: true }) as string[])
    .map(f => f.split("\\").join("/"))
    .filter(f => f.endsWith(".rs") && !f.split("/").includes("tests") && !/(^|\/)tests\.rs$/.test(f))
    .map(f => `${src}/${f}`);
}

/** Server, native-ops and stdio crate `.rs` files outside tests directories. */
function serverFiles(root: string): string[] {
  const found = [
    ...crateSrcFiles(root, SERVER_SRC),
    ...crateSrcFiles(root, "crates/server-ops/src"),
    ...crateSrcFiles(root, "crates/core-stdio/src"),
  ];
  return [...new Set([...found, ...doorsOf(root).filter(d => existsSync(join(root, d)))])].sort();
}

interface Def { name: string; open: number; close: number }

/** fn, method and `macro_rules!` bodies of a file. */
function defsOf(p: Parsed): Def[] {
  const defs: Def[] = [];
  for (const m of p.text.matchAll(/\bfn\s+([A-Za-z_]\w*)\s*[<(]/g)) {
    const open = bodyAfter(p, m.index! + m[0].length - 1);
    const close = open < 0 ? undefined : p.pairs.get(open);
    if (close !== undefined) defs.push({ name: m[1]!, open, close });
  }
  for (const m of p.text.matchAll(/\bmacro_rules!\s+([A-Za-z_]\w*)\s*([{(\[])/g)) {
    const open = m.index! + m[0].length - 1;
    const close = p.pairs.get(open);
    if (close !== undefined) defs.push({ name: m[1]!, open, close });
  }
  return defs;
}

/** The innermost def whose body holds `at`. */
function defAt(defs: Def[], at: number): Def | undefined {
  let best: Def | undefined;
  for (const d of defs) if (d.open < at && at < d.close && (!best || d.open > best.open)) best = d;
  return best;
}

/**
 * Primitive sinks of a file: `proxy::forward(` and `proxy::unavailable(` with their `use` aliases; inside
 * serve/proxy.rs the unqualified calls of its own helpers; in `stdio*.rs` files every `.write_all(` on a
 * writer that is not the output side (a `let x = ..lock()` binding or `out`, `output`, `stdout`, `stderr`),
 * whatever its argument is. Returns the offsets and the number of `.write_all(` calls seen.
 */
function primitiveSites(rel: string, file: SourceFile, defs: Def[]): { sites: number[]; writes: number } {
  const text = file.parsed.text;
  const found = new Set<number>();
  const patterns = [/\bproxy::(?:forward|unavailable)\s*\(/g];
  for (const u of file.uses) {
    for (const [name, path] of Object.entries(u.names)) {
      const last = path[path.length - 1];
      const prev = path[path.length - 2];
      if (prev === "proxy" && PRIMITIVES.has(last!)) {
        patterns.push(new RegExp(`(?<![\\w:.])(?<!\\bfn\\s)${name}\\s*\\(`, "g"));
      } else if (last === "proxy" && name !== "proxy") {
        patterns.push(new RegExp(`(?<![\\w:.])${name}::(?:forward|unavailable)\\s*\\(`, "g"));
      }
    }
  }
  if (isProxyFile(rel)) patterns.push(/(?<![\w:.])(?<!\bfn\s)(?:forward|unavailable)\s*\(/g);
  for (const re of patterns) {
    for (const m of text.matchAll(re)) {
      const owner = defAt(defs, m.index!);
      if (isProxyFile(rel) && owner && PRIMITIVES.has(owner.name)) continue;
      found.add(m.index!);
    }
  }
  let writes = 0;
  if (isStdioFile(rel)) {
    const locked = new Set<string>();
    for (const m of text.matchAll(/\blet\s+(?:mut\s+)?(\w+)\s*=\s*[^;]*\.lock\(\)/g)) locked.add(m[1]!);
    for (const m of text.matchAll(/\b([A-Za-z_]\w*)\s*\.\s*write_all\s*\(/g)) {
      writes++;
      if (!OUTPUT_WRITERS.has(m[1]!) && !locked.has(m[1]!)) found.add(m.index!);
    }
  }
  return { sites: [...found].sort((a, b) => a - b), writes };
}

/** Calls of any of `names` in a file (free, path, method and macro calls), outside the recursion of a def of that name. */
function callSites(file: SourceFile, defs: Def[], names: Set<string>): number[] {
  const found = new Set<number>();
  for (const name of names) {
    const re = new RegExp(`(?<![\\w])(?<!\\bfn\\s+)${name}\\s*(?:!\\s*[({\\[]|(?:::<[^>(]*>\\s*)?\\()`, "g");
    for (const m of file.parsed.text.matchAll(re)) {
      if (defAt(defs, m.index!)?.name === name) continue;
      found.add(m.index!);
    }
  }
  return [...found].sort((a, b) => a - b);
}

/** Blanks comments, string and char literals with spaces, keeping newlines and offsets. Exported for the test. */
export function maskRust(source: string): string {
  const out = source.split("");
  const blank = (from: number, to: number) => {
    for (let k = from; k < to; k++) if (out[k] !== "\n") out[k] = " ";
  };
  const n = source.length;
  let i = 0;
  while (i < n) {
    const c = source[i]!;
    const next = source[i + 1];
    if (c === "/" && next === "/") {
      const end = source.indexOf("\n", i);
      const stop = end < 0 ? n : end;
      blank(i, stop);
      i = stop;
    } else if (c === "/" && next === "*") {
      let depth = 1;
      let j = i + 2;
      while (j < n && depth > 0) {
        const pair = source.slice(j, j + 2);
        if (pair === "/*") depth++;
        else if (pair === "*/") depth--;
        j += pair === "/*" || pair === "*/" ? 2 : 1;
      }
      blank(i, j);
      i = j;
    } else if (/^b?r#*"/.test(source.slice(i, i + 40)) && !/[A-Za-z0-9_]/.test(source[i - 1] ?? "")) {
      const open = /^b?r(#*)"/.exec(source.slice(i, i + 40))!;
      const close = `"${open[1]}`;
      const start = i + open[0].length;
      const end = source.indexOf(close, start);
      const stop = end < 0 ? n : end;
      blank(start, stop);
      i = stop + close.length;
    } else if (c === '"') {
      let j = i + 1;
      while (j < n && source[j] !== '"') j += source[j] === "\\" ? 2 : 1;
      blank(i + 1, j);
      i = j + 1;
    } else if (c === "'" && charLiteralEnd(source, i) > 0) {
      const end = charLiteralEnd(source, i);
      blank(i + 1, end);
      i = end + 1;
    } else {
      i++;
    }
  }
  return out.join("");
}

/** The closing quote of a char literal at `i` (`'a'`, `'\\n'`, `'\\u{..}'`), or -1 for a lifetime. */
function charLiteralEnd(source: string, i: number): number {
  if (source[i + 1] === "\\") return source.indexOf("'", i + 2);
  const cp = source.codePointAt(i + 1);
  const width = cp !== undefined && cp > 0xffff ? 2 : 1;
  return source[i + 1 + width] === "'" ? i + 1 + width : -1;
}

interface Parsed { rel: string; text: string; pairs: Map<number, number>; opens: number[]; lineStarts: number[] }

function parse(rel: string, text: string): Parsed {
  const pairs = new Map<number, number>();
  const stack: number[] = [];
  const opens: number[] = [];
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === "{" || c === "(" || c === "[") stack.push(i);
    else if (c === "}" || c === ")" || c === "]") {
      const o = stack.pop();
      if (o === undefined) continue;
      pairs.set(o, i);
      if (text[o] === "{") opens.push(o);
    }
  }
  opens.sort((a, b) => a - b);
  const lineStarts = [0];
  for (let i = 0; i < text.length; i++) if (text[i] === "\n") lineStarts.push(i + 1);
  return { rel, text, pairs, opens, lineStarts };
}

function lineOf(p: Parsed, at: number): number {
  let lo = 0;
  let hi = p.lineStarts.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (p.lineStarts[mid]! <= at) lo = mid;
    else hi = mid - 1;
  }
  return lo + 1;
}

/** Innermost first: the `{` blocks that contain `at`. */
function enclosing(p: Parsed, at: number): number[] {
  return p.opens.filter(o => o < at && (p.pairs.get(o) ?? -1) > at).reverse();
}

/** Start of the header ending at `end` (exclusive): back to `;`, `{`, `}` or `,` outside brackets. */
function headerStart(text: string, end: number): number {
  let depth = 0;
  for (let i = end - 1; i >= 0; i--) {
    const c = text[i]!;
    if (c === ")" || c === "]") depth++;
    else if (c === "(" || c === "[") depth--;
    else if (depth === 0 && (c === ";" || c === "{" || c === "}" || c === ",")) return i + 1;
    else if (depth > 0 && c === "}") {
      // A block inside brackets (closure body): skip to its `{`.
      let inner = 1;
      while (i > 0 && inner > 0) {
        i--;
        if (text[i] === "}") inner++;
        else if (text[i] === "{") inner--;
      }
    }
  }
  return 0;
}

const collapse = (s: string) => s.replace(/\s+/g, " ").trim();

interface Use { [name: string]: string[] }
interface Uses { at: number; names: Use }

/** `use` declarations of one file in source order. Glob imports are ignored. */
function parseUses(text: string): Uses[] {
  const uses: Uses[] = [];
  for (const m of text.matchAll(/(?:^|[;{}\s])(?:pub(?:\([a-z: ]+\))?\s+)?use\s+([^;]+);/g)) {
    const names: Use = {};
    expandTree(collapse(m[1]!).replace(/\s*(::|\{|\}|,)\s*/g, "$1"), [], names);
    uses.push({ at: m.index!, names });
  }
  return uses;
}

/** The path `name` is imported from at offset `at`: the nearest `use` before it, else any later one. */
function imported(uses: Uses[], name: string, at: number): string[] | undefined {
  let found: string[] | undefined;
  for (const u of uses) if (u.at < at && u.names[name]) found = u.names[name];
  return found ?? uses.find(u => u.names[name])?.names[name];
}

function splitTop(text: string, sep: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === "{" || c === "(" || c === "[") depth++;
    else if (c === "}" || c === ")" || c === "]") depth--;
    else if (depth === 0 && text.startsWith(sep, i)) {
      parts.push(text.slice(start, i));
      start = i + sep.length;
      i += sep.length - 1;
    }
  }
  parts.push(text.slice(start));
  return parts;
}

function expandTree(tree: string, prefix: string[], uses: Use): void {
  const brace = tree.indexOf("{");
  if (brace >= 0 && tree.endsWith("}")) {
    const head = tree.slice(0, brace).replace(/::$/, "");
    const base = head ? [...prefix, ...head.split("::")] : prefix;
    for (const part of splitTop(tree.slice(brace + 1, -1), ",")) if (part) expandTree(part, base, uses);
    return;
  }
  const [path, alias] = tree.split(" as ");
  const segments = [...prefix, ...path!.split("::").filter(Boolean)];
  const last = segments[segments.length - 1];
  if (!last || last === "*") return;
  if (last === "self") segments.pop();
  const name = alias ?? segments[segments.length - 1];
  if (name) uses[name] = segments;
}

interface SourceFile { parsed: Parsed; uses: Uses[]; module: string[] }

/** Module path of a file under a door crate src root (`native/forward/mod.rs` is `native::forward`). */
function moduleOf(rel: string): string[] {
  let inner = rel.replace(/\.rs$/, "").split("/");
  for (const src of SRC_ROOTS) {
    if (rel.startsWith(`${src}/`)) {
      inner = rel.slice(src.length + 1).replace(/\.rs$/, "").split("/");
      break;
    }
  }
  if (["mod", "lib", "main"].includes(inner[inner.length - 1]!)) inner.pop();
  return inner;
}

class Tree {
  private files = new Map<string, SourceFile | null>();
  constructor(private root: string, private strip: (s: string) => string) {}

  file(rel: string): SourceFile | null {
    if (this.files.has(rel)) return this.files.get(rel)!;
    const path = join(this.root, rel);
    let value: SourceFile | null = null;
    if (existsSync(path)) {
      const text = maskRust(this.strip(readFileSync(path, "utf8")));
      value = { parsed: parse(rel, text), uses: parseUses(text), module: moduleOf(rel) };
    }
    this.files.set(rel, value);
    return value;
  }

  /** The file that holds module `segments` under a door crate src root, if any. */
  moduleFile(segments: string[]): string | null {
    if (segments.length === 0) return null;
    for (const src of SRC_ROOTS) {
      const base = `${src}/${segments.join("/")}`;
      for (const rel of [`${base}.rs`, `${base}/mod.rs`]) if (this.file(rel)) return rel;
    }
    return null;
  }
}

/** Offset of the `{` of the fn whose header match ends at `headerEnd` (the `(` or `<` after the name), or -1 for a declaration. */
function bodyAfter(p: Parsed, headerEnd: number): number {
  let depth = 0;
  for (let i = headerEnd; i < p.text.length; i++) {
    const c = p.text[i];
    if (c === "(" || c === "[" || c === "<") depth++;
    else if (c === ")" || c === "]" || (c === ">" && p.text[i - 1] !== "-")) depth--;
    else if (c === ";" && depth === 0) return -1;
    else if (c === "{" && depth <= 0) return i;
  }
  return -1;
}

/** Body of `fn name` in a file: the offset of its `{`, or -1. */
function fnBody(p: Parsed, name: string): number {
  const re = new RegExp(`\\bfn\\s+${name}\\s*[<(]`, "g");
  for (const m of p.text.matchAll(re)) {
    const open = bodyAfter(p, m.index! + m[0].length - 1);
    if (open >= 0) return open;
  }
  return -1;
}

interface Found { kind: "call" | "const" | "core"; path: string; at: number }

/** Top-level predicate calls, SCREAMING constants and `Enum::Core` arms in `text[from, to)`. */
function termsIn(text: string, from: number, to: number, withConstants: boolean): Found[] {
  const found: Found[] = [];
  const stack: boolean[] = []; // true when the open paren belongs to a call
  const pathRe = /(?:[A-Za-z_][A-Za-z0-9_]*::)*[A-Za-z_][A-Za-z0-9_]*/y;
  for (let i = from; i < to; i++) {
    const c = text[i]!;
    if (c === "(") { stack.push(false); continue; }
    if (c === ")") { stack.pop(); continue; }
    if (!/[A-Za-z_]/.test(c) || /[A-Za-z0-9_]/.test(text[i - 1] ?? "")) continue;
    pathRe.lastIndex = i;
    const m = pathRe.exec(text);
    if (!m) continue;
    const path = m[0];
    const end = i + path.length;
    let k = i - 1;
    while (k >= from && /\s/.test(text[k]!)) k--;
    const method = text[k] === ".";
    const segs = path.split("::");
    const last = segs[segs.length - 1]!;
    let j = end;
    while (j < to && /\s/.test(text[j]!)) j++;
    const insideCall = stack.includes(true);
    if (text[j] === "(") {
      const isCall = !method && !KEYWORDS.has(path) && /^[a-z_]/.test(last) && text[end] !== "!";
      if (isCall && !insideCall) found.push({ kind: "call", path, at: i });
      stack.push(isCall);
      i = j;
      continue;
    }
    if (withConstants && segs.length >= 2 && /^[A-Z][A-Z0-9_]+$/.test(last) && text[j] !== ":") {
      found.push({ kind: "const", path, at: i });
    } else if (withConstants && segs.length >= 2 && last === "Core" && /^[A-Z]/.test(segs[segs.length - 2]!)) {
      found.push({ kind: "core", path, at: i });
    }
    i = end - 1;
  }
  return found;
}

/** Calls inside `!`-negated top-level `&&` terms of a condition. */
function negatedTerms(text: string, from: number, to: number): Found[] {
  const cond = text.slice(from, to);
  const found: Found[] = [];
  let offset = 0;
  for (const part of splitTop(cond, "&&")) {
    const lead = part.length - part.trimStart().length;
    if (part.trimStart().startsWith("!")) {
      const start = from + offset + lead + 1;
      found.push(...termsIn(text, start, from + offset + part.length, false).filter(f => f.kind === "call"));
    }
    offset += part.length + 2;
  }
  return found;
}

const keyOf = (segments: string[]) => segments.slice(-2).join("::");

function analyze(root: string, strip: (s: string) => string): { terms: Term[]; unclassified: Term[] } {
  const tree = new Tree(root, strip);
  const terms = new Map<string, Term>();
  const visiting = new Set<string>();
  const sources = new Map<string, string[]>();
  const originals = (rel: string) => {
    if (!sources.has(rel)) sources.set(rel, readFileSync(join(root, rel), "utf8").split("\n"));
    return sources.get(rel)!;
  };

  const record = (key: string, file: SourceFile, at: number) => {
    if (terms.has(key)) return;
    const line = lineOf(file.parsed, at);
    const original = originals(file.parsed.rel)[line - 1] ?? "";
    terms.set(key, { key, file: file.parsed.rel, line, text: original.trim() });
  };

  /**
   * Resolves `path` as written in `file` to a full path. Server-crate paths start at the crate root;
   * external ones start with "::". Null for a local variable or closure (`area(ctx, ..)`).
   */
  const resolve = (file: SourceFile, path: string, at: number): string[] | null => {
    const localize = (segs: string[]): string[] =>
      segs[0] && LOCAL_CRATES.test(segs[0]) ? segs.slice(1) : segs;
    const anchored = (segs: string[]): string[] | null => {
      if (segs[0] === "crate") return segs.slice(1);
      if (segs[0] === "self") return [...file.module, ...segs.slice(1)];
      if (segs[0] === "super") return [...file.module.slice(0, -1), ...segs.slice(1)];
      return null;
    };
    const segs = path.split("::");
    const direct = anchored(segs);
    if (direct) return localize(direct);
    const from = imported(file.uses, segs[0]!, at);
    if (from) {
      const full = [...from, ...segs.slice(1)];
      const anchoredFull = anchored(full);
      if (anchoredFull) return localize(anchoredFull);
      const local = localize(full);
      return local === full ? ["::", ...full] : local;
    }
    if (segs.length === 1) return fnBody(file.parsed, segs[0]!) >= 0 ? [...file.module, segs[0]!] : null;
    if (LOCAL_CRATES.test(segs[0]!)) return segs.slice(1);
    if (/^(pacer_\w+|std|core|tokio|serde\w*)$/.test(segs[0]!)) return ["::", ...segs];
    return [...file.module, ...segs];
  };

  /** Adds the leaves of one call: expands it when it is defined in the router's predicate layer. */
  const leaf = (file: SourceFile, found: Found) => {
    if (found.kind !== "call") {
      if (found.kind === "core") {
        const segs = found.path.split("::");
        const enumName = segs[segs.length - 2]!;
        const from = imported(file.uses, enumName, found.at);
        const owner = from ? from[from.length - 2] : segs[segs.length - 3];
        record(`${owner ?? "?"}::${enumName}::Core`, file, found.at);
      } else record(keyOf(found.path.split("::")), file, found.at);
      return;
    }
    const full = resolve(file, found.path, found.at);
    if (full === null) return;
    if (full[0] !== "::") {
      const fn = full[full.length - 1]!;
      const rel = full.length === 1 ? null : tree.moduleFile(full.slice(0, -1));
      const target = rel ? tree.file(rel) : null;
      if (rel && target && EXPAND(rel)) {
        const body = fnBody(target.parsed, fn);
        if (body >= 0) { expandBody(target, fn, body); return; }
        const reexport = imported(target.uses, fn, Infinity);
        if (reexport) {
          const next = reexport[0] === "crate" ? reexport.slice(1) : reexport;
          record(keyOf(next), file, found.at);
          return;
        }
      }
    }
    record(keyOf(full.filter(s => s !== "::")), file, found.at);
  };

  const expandBody = (file: SourceFile, fn: string, open: number) => {
    const id = `${file.parsed.rel}#${fn}`;
    if (visiting.has(id)) return;
    visiting.add(id);
    const close = file.parsed.pairs.get(open)!;
    for (const found of termsIn(file.parsed.text, open + 1, close, false)) leaf(file, found);
    // Static tables of function paths read by the body (`AREAS.iter().any(..)`).
    for (const m of file.parsed.text.slice(open, close).matchAll(/\b([A-Z][A-Z0-9_]+)\b/g)) {
      const decl = new RegExp(`\\b(?:static|const)\\s+${m[1]}\\s*:[^=]*=`).exec(file.parsed.text);
      if (!decl) continue;
      const start = decl.index + decl[0].length;
      const end = file.parsed.text.indexOf(";", start);
      const init = file.parsed.text.slice(start, end < 0 ? undefined : end);
      for (const p of init.matchAll(/(?<![.\w:])((?:[a-z_][a-z0-9_]*::)+[a-z_][a-z0-9_]*)(?!\s*[(\w:])/g)) {
        leaf(file, { kind: "call", path: p[1]!, at: start + p.index! });
      }
    }
    visiting.delete(id);
  };

  /** Guard terms (calls, constants, Core arms) of `text[from, to)`; with `apply` the calls are expanded and recorded. */
  const guard = (file: SourceFile, from: number, to: number, apply: boolean): boolean => {
    const found = termsIn(file.parsed.text, from, to, true);
    if (apply) for (const f of found) leaf(file, f);
    return found.length > 0;
  };

  type Walked = "guarded" | "unguarded" | "ignored";

  /** Walks out from a sink to the first guard that names something (see step 3 of the method). */
  const walk = (file: SourceFile, sink: number, apply: boolean): Walked => {
    const { text, pairs } = file.parsed;
    let at = sink;
    for (const open of enclosing(file.parsed, sink)) {
      const start = headerStart(text, open);
      const header = text.slice(start, open);
      const trimmed = collapse(header);
      if (/^let\b.*\belse$/.test(trimmed)) return "ignored";
      if (/(?:^|\s)fn\s+[a-z_]/.test(trimmed)) return "unguarded";
      const cond = IF_HEADER.exec(header);
      if (cond) {
        if (guard(file, start + cond[0].length, open, apply)) return "guarded";
      } else if (trimmed.endsWith("=>")) {
        if (guard(file, start, start + header.lastIndexOf("=>"), apply)) return "guarded";
      } else if (trimmed === "else") {
        // The `}` before `else` closes the `if` block whose condition this branch negates.
        const prevClose = text.lastIndexOf("}", start - 1);
        const prevOpen = [...pairs].find(([, c]) => c === prevClose)?.[0];
        if (prevOpen !== undefined) {
          const ps = headerStart(text, prevOpen);
          const pc = IF_HEADER.exec(text.slice(ps, prevOpen));
          if (pc && guard(file, ps + pc[0].length, prevOpen, apply)) return "guarded";
        }
      } else if (/(?:^|[\s=(])match\b/.test(trimmed)) {
        // A non-brace arm: find `pattern =>` before `at` at the top level of this match block.
        let depth = 0;
        for (let i = at - 1; i > open; i--) {
          const c = text[i]!;
          if (c === ")" || c === "]" || c === "}") depth++;
          else if (c === "(" || c === "[" || c === "{") depth--;
          else if (depth === 0 && c === ">" && text[i - 1] === "=") {
            if (guard(file, headerStart(text, i - 1), i - 1, apply)) return "guarded";
            break;
          }
        }
      }
      at = open;
    }
    return "unguarded";
  };

  const strict = existsSync(join(root, SERVER));
  const doors = doorsOf(root);
  const doorFiles = new Map<string, SourceFile>();
  for (const rel of doors) {
    const file = tree.file(rel);
    if (file) doorFiles.set(rel, file);
    else if (strict) throw new GateError(`forward_terms: door ${rel} is missing from a tree that has ${SERVER}; the count would read lower, not zero`);
  }

  // Sink functions: a fn, method or macro_rules! of the server crate that reaches Core on a path no guard names,
  // either through a primitive sink or by calling another sink function. Matched by name (a fixed point).
  const all = serverFiles(root).map(rel => tree.file(rel)).filter((f): f is SourceFile => f !== null);
  const info = new Map<string, { file: SourceFile; defs: Def[]; prims: number[] }>();
  for (const file of all) {
    const rel = file.parsed.rel;
    const defs = defsOf(file.parsed);
    const { sites, writes } = primitiveSites(rel, file, defs);
    if (strict && doors.includes(rel) && isStdioFile(rel) && writes > 0 && sites.length === 0) {
      throw new GateError(`forward_terms: ${rel} writes to a writer but none of them is identified as the Core writer (only out, output, stdout, stderr and lock() bindings are the output side)`);
    }
    info.set(rel, { file, defs, prims: sites });
  }
  // A name defined more than once (`spawn`, `drain`, `drop`, ...) cannot be told apart from the std and tokio
  // functions it shares it with, so it never propagates: its own primitives still count where they are.
  const defCount = new Map<string, number>();
  for (const { defs } of info.values()) for (const d of defs) defCount.set(d.name, (defCount.get(d.name) ?? 0) + 1);
  const sinkNames = new Set<string>();
  for (let changed = true; changed;) {
    changed = false;
    for (const { file, defs, prims } of info.values()) {
      const calls = callSites(file, defs, sinkNames);
      for (const def of defs) {
        if (sinkNames.has(def.name) || PRIMITIVES.has(def.name) || defCount.get(def.name)! > 1) continue;
        const inside = [...prims, ...calls].filter(at => defAt(defs, at) === def);
        if (inside.some(at => walk(file, at, false) === "unguarded")) { sinkNames.add(def.name); changed = true; }
      }
    }
  }
  const sitesOf = (rel: string): number[] => {
    const { file, defs, prims } = info.get(rel)!;
    return [...new Set([...prims, ...callSites(file, defs, sinkNames)])].sort((x, y) => x - y);
  };

  for (const [rel, file] of doorFiles) {
    const { text, pairs } = file.parsed;
    const sinks = sitesOf(rel);
    if (strict && sinks.length === 0) {
      throw new GateError(`forward_terms: door ${rel} has no forward sink (proxy::forward, proxy::unavailable, a Core write, or a call of a function that holds one); the router moved or the sink model no longer matches it`);
    }
    for (const sink of sinks) walk(file, sink, true);
    // Fall-through gates: `if !a && !b { .. }` without `else`, then a sink in an enclosing block.
    for (const open of file.parsed.opens) {
      const start = headerStart(text, open);
      const m = IF_HEADER.exec(text.slice(start, open));
      if (!m) continue;
      const close = pairs.get(open)!;
      if (/^\s*else\b/.test(text.slice(close + 1, close + 40))) continue;
      const negated = negatedTerms(text, start + m[0].length, open);
      if (negated.length === 0) continue;
      const blocks = enclosing(file.parsed, open);
      const fnBlock = blocks.find(o => /\bfn\s+[a-z_]/.test(text.slice(headerStart(text, o), o)));
      const fnEnd = fnBlock === undefined ? text.length : pairs.get(fnBlock)!;
      const later = sinks.some(s => s > close && s < fnEnd && enclosing(file.parsed, s).every(o => blocks.includes(o)));
      if (later) for (const f of negated) leaf(file, f);
    }
  }

  const unclassified: Term[] = [];
  for (const rel of info.keys()) {
    if (doors.includes(rel)) continue;
    const { file } = info.get(rel)!;
    for (const at of sitesOf(rel)) {
      const line = lineOf(file.parsed, at);
      unclassified.push({ key: `${rel}:${line}`, file: rel, line, text: (originals(rel)[line - 1] ?? "").trim() });
    }
  }
  return { terms: [...terms.values()].sort((a, b) => a.key.localeCompare(b.key)), unclassified };
}

/** The `forward_terms` row: guard terms of the two doors. */
export function forwardTerms(root: string, strip: (s: string) => string): Term[] {
  return analyze(root, strip).terms;
}

/**
 * Sink sites outside the two doors (primitives and calls of sink functions); empty without crates/server.
 * They are ratcheted as `forward_unclassified`, so a forward moved out of a door raises a number.
 */
export function unclassifiedSinks(root: string, strip: (s: string) => string): Term[] {
  return existsSync(join(root, SERVER_SRC)) ? analyze(root, strip).unclassified : [];
}
