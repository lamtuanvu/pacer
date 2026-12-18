import { emptyTokens, safeValue, toNumber, TokenError, validName, type Sizes, type TokenSet } from "./tokens";
import type { SourceAdapter, SourceFiles, SourceRead } from "./source";

/** pacer's own design system: `tokens.json` in pacer's schema (`app/src/ds/tokens.json`), read as it is, and its `components.css`. */
const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const records = (v: unknown): Record<string, unknown>[] => (Array.isArray(v) ? v.filter(isRecord) : []);

async function load(files: SourceFiles): Promise<Record<string, unknown> | null> {
  const text = await files.read("tokens.json");
  if (text === null) return null;
  try {
    const json: unknown = JSON.parse(text);
    return isRecord(json) && isRecord(json.color) && Array.isArray(json.color.tokens) ? json : null;
  } catch { return null; }
}

/** An absolute pixel size; the relative units (`em`, `rem`), negative offsets and calc() have no place in a scale. */
const pixels = (value: unknown): number | null => {
  try { return typeof value === "string" && /^\d+(\.\d+)?px$/.test(value.trim()) ? toNumber(value, "size") : null; } catch { return null; }
};

export const adapterPacer: SourceAdapter = {
  id: "pacer",
  detect: async files => (await load(files)) !== null,
  async inputs(files) {
    const inputs = ["tokens.json"];
    for (const optional of ["components.css", "RULES.md"]) if (await files.read(optional) !== null) inputs.push(optional);
    return inputs;
  },
  async read(files): Promise<SourceRead> {
    const json = await load(files);
    if (!json) throw new Error("tokens.json is not in pacer's design system schema");
    const tokens: TokenSet = emptyTokens();
    const sizes: Sizes = {};
    const skipped: string[] = [];
    const usage: string[] = [];
    /** A name that is not a legal token name is left out and reported; so is a value that may not be written to CSS. */
    const keep = (name: string, store: (value: unknown) => void, value: unknown): void => {
      if (!validName(name)) { skipped.push(name); return; }
      try { store(value); } catch (error) { if (!(error instanceof TokenError)) throw error; skipped.push(name); }
    };
    for (const token of records((json.color as Record<string, unknown>).tokens)) {
      const name = String(token.name), value = token.value;
      keep(name, v => {
        const [light, dark] = isRecord(v) ? [v.light, v.dark] : [v, undefined];
        tokens.color[name] = dark === undefined ? { light: safeValue(light, name) } : { light: safeValue(light, name), dark: safeValue(dark, `${name} (dark)`) };
        if (typeof token.usage === "string") usage.push(`- \`${name}\`: ${token.usage}`);
      }, value);
    }
    const type = isRecord(json.type) ? json.type : {};
    if (isRecord(type.families)) for (const [name, value] of Object.entries(type.families)) keep(name, v => { tokens.fontFamily[name] = safeValue(v, name); }, value);
    for (const group of records(type.groups)) for (const style of records(group.styles)) {
      const size = pixels(style.fontSize), line = pixels(style.lineHeight);
      if (size !== null) tokens.fontSize.push(size);
      if (line !== null) tokens.lineHeight.push(line);
      if (typeof style.fontWeight === "number") tokens.fontWeight.push(style.fontWeight);
    }
    const scale = (group: unknown, into: number[]) => {
      for (const token of records(isRecord(group) ? group.tokens : [])) { const n = pixels(token.value); if (n !== null) into.push(n); }
    };
    scale(json.spacing, tokens.space); scale(json.radius, tokens.radius);
    for (const [group, into] of [["shadow", tokens.shadow], ["motion", tokens.motion], ["size", sizes]] as const) {
      const section = json[group];
      for (const token of records(isRecord(section) ? section.tokens : [])) { const name = String(token.name); keep(name, v => { into[name] = safeValue(v, name); }, token.value); }
    }
    for (const key of ["fontSize", "fontWeight", "lineHeight", "space", "radius"] as const) tokens[key] = [...new Set(tokens[key])].sort((a, b) => a - b);
    const own = await files.read("RULES.md");
    const generated = usage.length ? `## Colour tokens\n\n${usage.join("\n")}\n` : null;
    const geometry = Object.keys(sizes).length ? `## Component sizes\n\nThese lengths belong to components (control heights, panel widths) and are not part of the spacing scale. Use them through \`--size-<name>\` in tokens.css, only for the component they are named for:\n\n${Object.entries(sizes).map(([name, value]) => `- \`${name}\`: ${value}`).join("\n")}\n` : null;
    return { tokens, sizes, componentsCss: await files.read("components.css"), rules: [own, generated, geometry].filter(Boolean).join("\n\n") || null, skipped };
  },
};
