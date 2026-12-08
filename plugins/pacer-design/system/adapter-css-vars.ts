import { emptyTokens, safeValue, toNumber, TokenError, validName, type TokenSet } from "./tokens";
import type { SourceAdapter, SourceFiles, SourceRead } from "./source";

/** Any folder of CSS files that declares design tokens as custom properties on `:root`. */
const FILES_MAX = 20;
const COLOR = /^(#[0-9a-f]{3,8}|(?:rgb|rgba|hsl|hsla|hwb|lab|lch|oklab|oklch|color|color-mix)\(.+\)|transparent|white|black|currentcolor)$/i;

interface Block { prelude: string; declarations: [string, string][]; children: Block[] }

const stripComments = (css: string) => css.replace(/\/\*[\s\S]*?\*\//g, "");

function declarations(body: string): [string, string][] {
  const out: [string, string][] = [];
  let depth = 0, quote = "", start = 0;
  const flush = (end: number) => {
    const part = body.slice(start, end), colon = part.indexOf(":");
    if (colon > 0) out.push([part.slice(0, colon).trim(), part.slice(colon + 1).trim()]);
    start = end + 1;
  };
  for (let i = 0; i < body.length; i++) {
    const c = body[i]!;
    if (quote) { if (c === quote) quote = ""; continue; }
    if (c === '"' || c === "'") quote = c;
    else if (c === "(") depth++;
    else if (c === ")") depth = Math.max(0, depth - 1);
    else if (c === ";" && depth === 0) flush(i);
  }
  flush(body.length);
  return out;
}

/** Blocks of a stylesheet. Only the at-rules that hold rules (`@media`, `@supports`, `@layer`) are entered. */
function parseBlocks(css: string, depthLeft = 4): Block[] {
  const blocks: Block[] = [];
  let i = 0;
  while (i < css.length) {
    const open = css.indexOf("{", i);
    if (open < 0) break;
    let depth = 1, j = open + 1;
    while (j < css.length && depth > 0) { if (css[j] === "{") depth++; else if (css[j] === "}") depth--; j++; }
    const prelude = css.slice(i, open).replace(/^[\s;}]+/, "").trim(), body = css.slice(open + 1, depth === 0 ? j - 1 : j);
    const nests = /^@(media|supports|layer)\b/i.test(prelude);
    blocks.push({ prelude, declarations: nests ? [] : declarations(body), children: nests && depthLeft > 0 ? parseBlocks(body, depthLeft - 1) : [] });
    i = j;
  }
  return blocks;
}

const isDarkSelector = (s: string) => /\.theme-dark|\.dark\b|\[data-theme=["']?dark["']?\]/i.test(s);
const isRootSelector = (s: string) => s.split(",").some(part => /^(:root|html|body)\b/i.test(part.trim()) || isDarkSelector(part));

interface Found { light: Map<string, string>; dark: Map<string, string> }

function walk(blocks: Block[], dark: boolean, found: Found): void {
  for (const block of blocks) {
    const inDark = dark || /prefers-color-scheme\s*:\s*dark/i.test(block.prelude);
    if (block.children.length) { walk(block.children, inDark, found); continue; }
    if (block.prelude.startsWith("@") || !isRootSelector(block.prelude)) continue;
    const target = inDark || isDarkSelector(block.prelude) ? found.dark : found.light;
    for (const [name, value] of block.declarations) if (name.startsWith("--") && value) target.set(name.slice(2), value);
  }
}

/** `var(--other)` followed within the same scope (a few hops); anything still unresolved is dropped. */
function resolveVar(value: string, own: Map<string, string>, fallback: Map<string, string>): string | null {
  let current = value;
  for (let hop = 0; hop < 5; hop++) {
    const match = /^var\(\s*--([A-Za-z0-9_-]+)\s*\)$/.exec(current);
    if (!match) return /var\(/.test(current) ? null : current;
    const next = own.get(match[1]!) ?? fallback.get(match[1]!);
    if (next === undefined) return null;
    current = next;
  }
  return null;
}

const dimension = (value: string): number | null => { try { return toNumber(value, "value"); } catch { return null; } };

function classify(name: string, value: string, tokens: TokenSet, skipped: string[]): void {
  const named = <T>(record: Record<string, T>, key: string, entry: T) => { if (validName(key)) record[key] = entry; else skipped.push(name); };
  const lower = name.toLowerCase();
  const number = dimension(value);
  if (/font-?size|^text-(xs|sm|md|base|lg|xl|\d)|^fs-/.test(lower) && number !== null) tokens.fontSize.push(number);
  else if (/font-?weight|^fw-/.test(lower) && number !== null) tokens.fontWeight.push(number);
  else if (/line-?height|leading/.test(lower) && number !== null) tokens.lineHeight.push(number);
  else if (/^(space|spacing|gap|sp)(-|$)|-(space|spacing|gap)$/.test(lower) && number !== null) tokens.space.push(number);
  else if (/radius|rounded/.test(lower) && number !== null) tokens.radius.push(number);
  else if (/shadow|elevation/.test(lower)) named(tokens.shadow, name, value);
  else if (/motion|duration|ease|timing|transition/.test(lower)) named(tokens.motion, name, value);
  else if (/font|family/.test(lower) && number === null) named(tokens.fontFamily, name.replace(/^font-/, ""), value);
  else if (COLOR.test(value) && number === null) named(tokens.color, name, { light: value });
}

/** How far below the source folder css is read, and how many folders are looked into. Links, dot folders and node_modules are not entered. */
const DEPTH_MAX = 4, FOLDERS_MAX = 100;
const SKIPPED_FOLDERS = /^(\.|node_modules$)/;

/** The css files of the source, in subfolders too, as paths below it, sorted, at most `FILES_MAX`. */
async function cssFiles(files: SourceFiles): Promise<string[]> {
  const found: string[] = [];
  let looked = 0;
  const visit = async (dir: string, depth: number): Promise<void> => {
    if (looked++ >= FOLDERS_MAX) return;
    const entries = [...await files.list(dir)].sort((a, b) => a.name < b.name ? -1 : a.name > b.name ? 1 : 0);
    for (const entry of entries) {
      const path = dir ? `${dir}/${entry.name}` : entry.name;
      if (entry.kind === "file" && entry.name.toLowerCase().endsWith(".css")) found.push(path);
      else if (entry.kind === "directory" && depth < DEPTH_MAX && !SKIPPED_FOLDERS.test(entry.name)) await visit(path, depth + 1);
    }
  };
  await visit("", 0);
  return found.sort().slice(0, FILES_MAX);
}

async function declared(files: SourceFiles): Promise<Found> {
  const found: Found = { light: new Map(), dark: new Map() };
  for (const path of await cssFiles(files)) walk(parseBlocks(stripComments(await files.read(path) ?? "")), false, found);
  return found;
}

export const adapterCssVars: SourceAdapter = {
  id: "css-vars",
  detect: async files => (await declared(files)).light.size > 0,
  async inputs(files) {
    const inputs = await cssFiles(files);
    if (await files.read("RULES.md") !== null) inputs.push("RULES.md");
    return inputs;
  },
  async read(files): Promise<SourceRead> {
    const found = await declared(files);
    if (!found.light.size) throw new TokenError("no custom properties on :root in the css files of this folder");
    const tokens = emptyTokens();
    const skipped: string[] = [];
    for (const [name, raw] of found.light) {
      const value = resolveVar(raw, found.light, found.light);
      if (value !== null) try { classify(name, safeValue(value, name), tokens, skipped); } catch (error) { if (!(error instanceof TokenError)) throw error; skipped.push(name); }
    }
    for (const [name, raw] of found.dark) {
      const base = Object.hasOwn(tokens.color, name) ? tokens.color[name] : undefined;
      const value = base ? resolveVar(raw, found.dark, found.light) : null;
      if (base && value !== null) try { base.dark = safeValue(value, `${name} (dark)`); } catch (error) { if (!(error instanceof TokenError)) throw error; }
    }
    for (const key of ["fontSize", "fontWeight", "lineHeight", "space", "radius"] as const) tokens[key] = [...new Set(tokens[key])].sort((a, b) => a - b);
    return { tokens, sizes: {}, componentsCss: await files.read("components.css"), rules: await files.read("RULES.md"), skipped: [...new Set(skipped)].sort() };
  },
};
