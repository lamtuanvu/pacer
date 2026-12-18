import type { Sizes, TokenSet } from "./tokens";

const ident = (key: string) => key.replace(/[^A-Za-z0-9_-]/g, "-");
const ascending = (values: number[]) => [...values].sort((a, b) => a - b);
/** A fractional pixel value has no `.` in a custom property name: 1.5 is `1_5`. */
const num = (n: number) => String(n).replace(".", "_");
const byKey = <T>(record: Record<string, T>): [string, T][] => Object.entries(record).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));

/**
 * `system/tokens.css`: every token as a custom property on `:root`. Colours keep their token name (`--surface-page`); the
 * scales are named by value (`--space-8`, `--radius-12`, `--font-size-13`). Dark values apply under
 * `prefers-color-scheme: dark` (unless the page is `.theme-light`) and under `.theme-dark`. The output depends only on the
 * tokens, never on the order they were read in.
 */
export function tokensCss(t: TokenSet, sizes: Sizes = {}): string {
  const colors = byKey(t.color);
  const dark = colors.filter(([, c]) => c.dark !== undefined);
  const lines: string[] = ["/* Generated from tokens.json. Edit tokens.json, not this file. */", ":root {"];
  if (dark.length) lines.push("  color-scheme: light dark;");
  for (const [key, c] of colors) lines.push(`  --${ident(key)}: ${c.light};`);
  for (const [key, value] of byKey(t.fontFamily)) lines.push(`  --font-${ident(key)}: ${value};`);
  for (const n of ascending(t.fontSize)) lines.push(`  --font-size-${num(n)}: ${n}px;`);
  for (const n of ascending(t.fontWeight)) lines.push(`  --font-weight-${num(n)}: ${n};`);
  for (const n of ascending(t.lineHeight)) lines.push(`  --line-height-${num(n)}: ${n}px;`);
  for (const n of ascending(t.space)) lines.push(`  --space-${num(n)}: ${n}px;`);
  for (const n of ascending(t.radius)) lines.push(`  --radius-${num(n)}: ${n}px;`);
  for (const [key, value] of byKey(t.shadow)) lines.push(`  --shadow-${ident(key)}: ${value};`);
  for (const [key, value] of byKey(t.motion)) lines.push(`  --motion-${ident(key)}: ${value};`);
  for (const [key, value] of byKey(sizes)) lines.push(`  --size-${ident(key)}: ${value};`);
  lines.push("}");
  if (dark.length) {
    const block = (selector: string, pick: (c: { light: string; dark?: string }) => string, only = dark) =>
      [`${selector} {`, ...only.map(([key, c]) => `  --${ident(key)}: ${pick(c)};`), "}"];
    lines.push("@media (prefers-color-scheme: dark) {", ...block(":root:not(.theme-light)", c => c.dark!).map(l => `  ${l}`), "}");
    lines.push(...block(".theme-dark", c => c.dark!));
    lines.push(...block(".theme-light", c => c.light));
  }
  return `${lines.join("\n")}\n`;
}
