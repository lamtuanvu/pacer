/**
 * The token set of a design system and its file format: the Design Tokens format (`$value`, `$type`), groups flattened with
 * dots. A colour is a string (its light value) with an optional dark value in `$extensions.dark`, or `{ light, dark }`.
 * Scales (sizes, weights, spacing, radii) are plain numbers: the board checks ask "is this value in the scale", not its name.
 */
export interface TokenSet {
  color: Record<string, { light: string; dark?: string }>;
  fontFamily: Record<string, string>;
  fontSize: number[];
  fontWeight: number[];
  lineHeight: number[];
  space: number[];
  radius: number[];
  shadow: Record<string, string>;
  motion: Record<string, string>;
}

/** Lengths a source names that are not scales (`control-compact: 28px`): written to tokens.json and tokens.css, never checked against. */
export type Sizes = Record<string, string>;

export class TokenError extends Error {}

export const emptyTokens = (): TokenSet => ({ color: {}, fontFamily: {}, fontSize: [], fontWeight: [], lineHeight: [], space: [], radius: [], shadow: {}, motion: {} });

const TOKENS_MAX = 5000, DEPTH_MAX = 8, ALIAS_DEPTH_MAX = 32, SEGMENT = /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/;
/** Names that mean something to the language: never a token or group name. */
const RESERVED = new Set(["__proto__", "constructor", "prototype", "toString", "valueOf", "hasOwnProperty"]);
/** A token name (dots join groups): every part follows the grammar, and none is reserved. */
export const validName = (name: string): boolean => name.split(".").every(part => SEGMENT.test(part) && !RESERVED.has(part));
/** A value ends up in CSS the board loads: nothing that closes a declaration or a block, opens markup, imports or fetches. */
const UNSAFE_VALUE = /[;{}<>\\\u0000-\u001f]|\/\*|\/\/|@import|https?:|(^|[^a-z0-9_])(-[a-z]+-)?(url|image-set|image|src|cross-fade|expression)\s*\(/i;
const quotesBalanced = (value: string): boolean => {
  let open = "";
  for (const c of value) { if (open) { if (c === open) open = ""; } else if (c === '"' || c === "'") open = c; }
  return open === "";
};
const ALIAS = /^\{([^{}]+)\}$/;

export function safeValue(value: unknown, where: string): string {
  if (typeof value !== "string" || !value.trim() || value.length > 300) throw new TokenError(`${where}: expected a short text value`);
  if (UNSAFE_VALUE.test(value) || !quotesBalanced(value)) throw new TokenError(`${where}: the value contains characters that are not allowed in a token (unbalanced quotes, a url or other fetch, a comment or a block)`);
  return value.trim();
}

const isRecord = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

/** `16`, `"16"`, `"16px"`, `"1rem"` or `{ value: 16, unit: "px" }` as pixels (a unitless line height stays as it is). */
export function toNumber(value: unknown, where: string): number {
  let raw = value;
  if (isRecord(value) && Object.hasOwn(value, "value")) raw = value.unit === "rem" ? `${String(value.value)}rem` : value.value;
  let n: number | null = null;
  if (typeof raw === "number") n = raw;
  else if (typeof raw === "string") {
    const match = /^(-?\d+(?:\.\d+)?)(px|rem)?$/.exec(raw.trim());
    if (match) n = Number(match[1]) * (match[2] === "rem" ? 16 : 1);
  }
  if (n === null || !Number.isFinite(n) || n < 0 || n > 100_000) throw new TokenError(`${where}: expected a non-negative number of pixels`);
  return n;
}

const WEIGHTS: Record<string, number> = { thin: 100, extralight: 200, light: 300, normal: 400, regular: 400, medium: 500, semibold: 600, bold: 700, extrabold: 800, black: 900 };
const toWeight = (value: unknown, where: string): number => {
  if (typeof value === "string" && value.trim().toLowerCase() in WEIGHTS) return WEIGHTS[value.trim().toLowerCase()]!;
  const n = toNumber(value, where);
  if (n < 1 || n > 1000) throw new TokenError(`${where}: a font weight is 1 to 1000`);
  return n;
};

const CATEGORY: Record<string, keyof TokenSet> = {
  color: "color", colour: "color", colors: "color", colours: "color",
  fontfamily: "fontFamily", fontsize: "fontSize", fontweight: "fontWeight", lineheight: "lineHeight",
  space: "space", spacing: "space", radius: "radius", radii: "radius", borderradius: "radius",
  shadow: "shadow", shadows: "shadow", motion: "motion", duration: "motion", transition: "motion",
};
const categoryOf = (group: string): keyof TokenSet | undefined => CATEGORY[group.toLowerCase().replace(/[-_]/g, "")];

interface Raw { value: unknown; dark?: unknown }

function collect(node: unknown, path: string[], out: Map<string, Raw>): void {
  if (path.length > DEPTH_MAX) throw new TokenError(`${path.join(".")}: groups are nested at most ${DEPTH_MAX} deep`);
  if (!isRecord(node)) throw new TokenError(`${path.join(".") || "tokens"}: expected an object`);
  if (Object.hasOwn(node, "$value")) {
    if (!path.length) throw new TokenError("a token needs a group name above it");
    const extensions = isRecord(node.$extensions) ? node.$extensions : {};
    out.set(path.join("."), { value: node.$value, ...(Object.hasOwn(extensions, "dark") ? { dark: extensions.dark } : {}) });
    if (out.size > TOKENS_MAX) throw new TokenError(`more than ${TOKENS_MAX} tokens`);
    return;
  }
  for (const [key, child] of Object.entries(node)) {
    if (key.startsWith("$")) continue;
    if (!SEGMENT.test(key) || RESERVED.has(key)) throw new TokenError(`${[...path, key].join(".")}: names are letters, digits, "-" and "_" (up to 64), and not a reserved word`);
    collect(child, [...path, key], out);
  }
}

/**
 * Follow `{group.name}` aliases to a value, one hop at a time: a chain longer than ALIAS_DEPTH_MAX is an error, so every
 * token costs a bounded number of steps whatever the file holds. An alias to nothing, or a chain that returns to itself, is
 * an error too.
 */
function resolveValue(value: unknown, all: Map<string, Raw>, origin: string, dark: boolean): unknown {
  const seen = [origin];
  let current = value;
  for (;;) {
    if (typeof current !== "string") return current;
    const alias = ALIAS.exec(current.trim());
    if (!alias) return current;
    const target = alias[1]!;
    if (seen.includes(target)) throw new TokenError(`alias cycle: ${[...seen, target].join(" -> ")}`);
    if (seen.length > ALIAS_DEPTH_MAX) throw new TokenError(`${origin}: an alias chain is at most ${ALIAS_DEPTH_MAX} aliases long`);
    const raw = all.get(target);
    if (!raw) throw new TokenError(`${seen[seen.length - 1]}: alias {${target}} names no token`);
    seen.push(target);
    current = raw.value;
    if (dark && raw.dark !== undefined) current = raw.dark;
    else if (isRecord(current) && Object.hasOwn(current, "light")) current = dark && current.dark !== undefined ? current.dark : current.light;
  }
}

const unique = (values: number[]) => [...new Set(values)].sort((a, b) => a - b);

export function parseTokens(json: unknown): TokenSet {
  const all = new Map<string, Raw>();
  collect(json, [], all);
  const tokens = emptyTokens();
  for (const [path, raw] of all) {
    const [group, ...rest] = path.split(".") as [string, ...string[]];
    const category = categoryOf(group);
    if (!category) continue;
    if (!rest.length) throw new TokenError(`${path}: a token sits in a group, as "${group}.name"`);
    const key = rest.join(".");
    const resolve = (value: unknown, dark: boolean) => resolveValue(value, all, path, dark);
    switch (category) {
      case "color": {
        // The light value is a string, or an object holding both; either part may be an alias.
        const pair = isRecord(raw.value) && Object.hasOwn(raw.value, "light") ? raw.value : null;
        const light = safeValue(resolve(pair ? pair.light : raw.value, false), path);
        const darkSource = pair ? pair.dark : raw.dark;
        tokens.color[key] = darkSource === undefined ? { light } : { light, dark: safeValue(resolve(darkSource, true), `${path} (dark)`) };
        break;
      }
      case "fontFamily": case "shadow": case "motion": tokens[category][key] = safeValue(resolve(raw.value, false), path); break;
      case "fontWeight": tokens.fontWeight.push(toWeight(resolve(raw.value, false), path)); break;
      case "fontSize": case "lineHeight": case "space": case "radius": tokens[category].push(toNumber(resolve(raw.value, false), path)); break;
    }
  }
  for (const category of ["fontSize", "fontWeight", "lineHeight", "space", "radius"] as const) tokens[category] = unique(tokens[category]);
  return tokens;
}

/** The `size` group of a tokens file (component lengths, as `serializeTokens` writes them), so a system read back keeps them. */
export function parseSizes(json: unknown): Sizes {
  const all = new Map<string, Raw>();
  collect(json, [], all);
  const sizes: Sizes = Object.create(null);
  for (const [path, raw] of all) {
    const [group, ...rest] = path.split(".") as [string, ...string[]];
    if (group !== "size" || !rest.length) continue;
    sizes[rest.join(".")] = safeValue(resolveValue(raw.value, all, path, false), path);
  }
  return sizes;
}

const sorted = <T>(record: Record<string, T>): [string, T][] => Object.entries(record).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
const px = (n: number) => `${n}px`;

/** The tokens as a Design Tokens document (what `system/tokens.json` holds); `parseTokens` reads it back. */
export function serializeTokens(t: TokenSet, sizes: Sizes = {}): Record<string, unknown> {
  // Null-prototype nodes: a name can never reach `Object.prototype` through them.
  const group = (entries: [string, unknown][]) => {
    const root: Record<string, unknown> = Object.create(null);
    for (const [key, leaf] of entries) {
      const parts = key.split(".");
      let at = root;
      for (const part of parts.slice(0, -1)) at = (at[part] ??= Object.create(null)) as Record<string, unknown>;
      at[parts[parts.length - 1]!] = leaf;
    }
    return root;
  };
  const scale = (values: number[], type: string, format: (n: number) => string | number) => group(values.map(n => [String(n).replace(".", "_"), { $type: type, $value: format(n) }]));
  const text = (record: Record<string, string>, type?: string) => group(sorted(record).map(([key, value]) => [key, { ...(type ? { $type: type } : {}), $value: value }]));
  return {
    color: group(sorted(t.color).map(([key, c]) => [key, { $type: "color", $value: c.light, ...(c.dark === undefined ? {} : { $extensions: { dark: c.dark } }) }])),
    fontFamily: text(t.fontFamily, "fontFamily"),
    fontSize: scale(t.fontSize, "dimension", px),
    fontWeight: scale(t.fontWeight, "fontWeight", n => n),
    lineHeight: scale(t.lineHeight, "dimension", px),
    space: scale(t.space, "dimension", px),
    radius: scale(t.radius, "dimension", px),
    shadow: text(t.shadow, "shadow"),
    motion: text(t.motion),
    // Component geometry of a source (control heights, panel widths): kept for the page, not part of the spacing scale.
    size: text(sizes, "dimension"),
  };
}
