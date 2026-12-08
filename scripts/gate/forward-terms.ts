// Counts the router terms that hand a v3 operation to the TypeScript core, by structure rather than by name.
//
// Method (the `forward_terms` row of scripts/gate/m3.ts):
//
// 1. Doors. Only the two operation routers are read: crates/server/src/serve/mod.rs (HTTP) and
//    crates/server/src/stdio_proxy.rs (stdio). `#[cfg(test)]` items, comments and string literals are
//    blanked first, keeping offsets, so braces and parentheses can be matched.
// 2. Sinks. A sink is a place where the request leaves for TypeScript: `proxy::forward(`,
//    `proxy::unavailable(` (Core is required but not running), `core.write_all(&line)` (the raw stdio
//    line goes to the Core child), and any call to a function of the same door whose body holds a sink
//    (for example `forward_plugin_read`).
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
// 5. Expansion. A call that resolves to a function defined in crates/server/src/native.rs or under
//    crates/server/src/native/forward/ is replaced by the terms of that function's body; a `static`
//    or `const` table of function paths that the body reads (the per-area `AREAS` table) is expanded
//    the same way. This makes the inline chain on main and the per-area layout of
//    `native::forward::stays_forwarded` produce the same leaves. Calls into other modules and crates
//    are leaves.
// 6. Count. Leaves are keyed by their last two path segments after `use` resolution
//    (`config_writes::config_set_stays_forwarded`), so the two doors count a shared predicate once.
//    Renaming a predicate changes its key but not the count; adding a term anywhere raises it.
//
// 7. Loud failure. When crates/server exists, a missing door file or a door without any sink is an error
//    (GateError), not a lower count. Sinks outside the two doors are listed by `unclassifiedSinks` and
//    ratcheted as `forward_unclassified`, so moving a forward elsewhere cannot make the count fall.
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

const DOORS = ["crates/server/src/serve/mod.rs", "crates/server/src/stdio_proxy.rs"];
const EXPAND = (rel: string) =>
  rel === "crates/server/src/native.rs"
  || rel === "crates/server/src/native/forward.rs"
  || rel.startsWith("crates/server/src/native/forward/");
const SERVER = "crates/server";
const SERVER_SRC = `${SERVER}/src`;

/**
 * Sink patterns of one file: `proxy::forward(`, `proxy::unavailable(`, any `<receiver>.write_all(&line..)`
 * (the raw stdio line to the Core child, whatever the child is called), and the aliases the file's own
 * `use` declarations give them (`use proxy::forward as fwd`, `use crate::serve::proxy as p`).
 */
function sinkPatterns(uses: Uses[], stdio: boolean): RegExp[] {
  const patterns = [/\bproxy::(?:forward|unavailable)\s*\(/g];
  if (stdio) patterns.push(/\b[A-Za-z_]\w*\s*\.\s*write_all\(\s*&line\b/g);
  for (const u of uses) {
    for (const [name, path] of Object.entries(u.names)) {
      const last = path[path.length - 1];
      const prev = path[path.length - 2];
      if (prev === "proxy" && (last === "forward" || last === "unavailable")) {
        patterns.push(new RegExp(`(?<![\\w:.])(?<!\\bfn\\s)${name}\\s*\\(`, "g"));
      } else if (last === "proxy" && name !== "proxy") {
        patterns.push(new RegExp(`(?<![\\w:.])${name}::(?:forward|unavailable)\\s*\\(`, "g"));
      }
    }
  }
  return patterns;
}

function sinkOffsets(text: string, patterns: RegExp[]): number[] {
  const found = new Set<number>();
  for (const re of patterns) for (const m of text.matchAll(re)) found.add(m.index!);
  return [...found].sort((a, b) => a - b);
}

/**
 * Forward and Core-unavailable call sites under crates/server/src outside the two doors, `proxy` aliases
 * included. They hand a request to TypeScript without a door reading the guard, so the count is ratcheted
 * on its own (`forward_unclassified`): moving a forward out of a door raises it instead of lowering
 * `forward_terms`. Empty when the tree has no crates/server.
 */
export function unclassifiedSinks(root: string, strip: (s: string) => string): Term[] {
  const base = join(root, SERVER_SRC);
  if (!existsSync(base)) return [];
  const out: Term[] = [];
  const files = (readdirSync(base, { recursive: true }) as string[])
    .map(f => f.split("\\").join("/"))
    .filter(f => f.endsWith(".rs") && !f.split("/").includes("tests") && !/(^|\/)tests\.rs$/.test(f))
    .map(f => `${SERVER_SRC}/${f}`)
    .filter(rel => !DOORS.includes(rel))
    .sort();
  for (const rel of files) {
    const original = readFileSync(join(root, rel), "utf8");
    const text = maskRust(strip(original));
    const lines = original.split("\n");
    const parsed = parse(rel, text);
    for (const at of sinkOffsets(text, sinkPatterns(parseUses(text), false))) {
      const line = lineOf(parsed, at);
      const code = (lines[line - 1] ?? "").trim();
      out.push({ key: `${rel}:${line}`, file: rel, line, text: code });
    }
  }
  return out;
}
const IF_HEADER = /^\s*(?:else\s+|return\s+|let\s+[^=]+=\s*)?if\b/;
const KEYWORDS = new Set([
  "if", "match", "while", "for", "loop", "return", "let", "in", "as", "fn", "move", "async", "await", "else",
  "mut", "ref", "where", "impl", "dyn", "unsafe", "box",
]);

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

/** Module path of a file under crates/server/src (`native/forward/mod.rs` is `native::forward`). */
function moduleOf(rel: string): string[] {
  const inner = rel.replace(/^crates\/server\/src\//, "").replace(/\.rs$/, "").split("/");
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

  /** The file that holds module `segments` of the server crate, if any. */
  moduleFile(segments: string[]): string | null {
    if (segments.length === 0) return null;
    const base = `crates/server/src/${segments.join("/")}`;
    for (const rel of [`${base}.rs`, `${base}/mod.rs`]) if (this.file(rel)) return rel;
    return null;
  }
}

/** Body of `fn name` in a file: the offset of its `{`, or -1. */
function fnBody(p: Parsed, name: string): number {
  const re = new RegExp(`\\bfn\\s+${name}\\s*[<(]`, "g");
  for (const m of p.text.matchAll(re)) {
    let depth = 0;
    for (let i = m.index! + m[0].length - 1; i < p.text.length; i++) {
      const c = p.text[i];
      if (c === "(" || c === "[" || c === "<") depth++;
      else if (c === ")" || c === "]" || (c === ">" && p.text[i - 1] !== "-")) depth--;
      else if (c === ";" && depth === 0) break;
      else if (c === "{" && depth <= 0) return i;
    }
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

export function forwardTerms(root: string, strip: (s: string) => string): Term[] {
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
    const anchored = (segs: string[]): string[] | null => {
      if (segs[0] === "crate") return segs.slice(1);
      if (segs[0] === "self") return [...file.module, ...segs.slice(1)];
      if (segs[0] === "super") return [...file.module.slice(0, -1), ...segs.slice(1)];
      return null;
    };
    const segs = path.split("::");
    const direct = anchored(segs);
    if (direct) return direct;
    const from = imported(file.uses, segs[0]!, at);
    if (from) {
      const full = [...from, ...segs.slice(1)];
      return anchored(full) ?? ["::", ...full];
    }
    if (segs.length === 1) return fnBody(file.parsed, segs[0]!) >= 0 ? [...file.module, segs[0]!] : null;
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
  for (const rel of DOORS) {
    const file = tree.file(rel);
    if (!file) {
      if (strict) throw new GateError(`forward_terms: door ${rel} is missing from a tree that has ${SERVER}; the count would read lower, not zero`);
      continue;
    }
    const { text, pairs } = file.parsed;
    const sinks = sinkOffsets(text, sinkPatterns(file.uses, rel.endsWith("stdio_proxy.rs")));
    if (strict && sinks.length === 0) {
      throw new GateError(`forward_terms: door ${rel} has no forward sink (proxy::forward, proxy::unavailable or write_all(&line)); the router moved or the sink patterns no longer match it`);
    }
    // Local wrappers: functions of this door whose sinks are all unguarded, so each call is a sink.
    const wrappers = new Set<string>();
    for (let changed = true; changed;) {
      changed = false;
      for (const m of text.matchAll(/\bfn\s+([a-z_][a-z0-9_]*)\s*[<(]/g)) {
        const name = m[1]!;
        if (wrappers.has(name)) continue;
        const open = fnBody(file.parsed, name);
        if (open < 0) continue;
        const close = pairs.get(open)!;
        const inside = sinks.filter(s => s > open && s < close).map(s => walk(file, s, false));
        if (!inside.includes("unguarded") || inside.includes("guarded")) continue;
        wrappers.add(name);
        changed = true;
        for (const call of text.matchAll(new RegExp(`(?<![\\w.:])${name}\\s*\\(`, "g"))) {
          const fnDecl = /\bfn\s+$/.test(text.slice(Math.max(0, call.index! - 4), call.index!));
          if (!fnDecl && !sinks.includes(call.index!)) sinks.push(call.index!);
        }
      }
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

  return [...terms.values()].sort((a, b) => a.key.localeCompare(b.key));
}
