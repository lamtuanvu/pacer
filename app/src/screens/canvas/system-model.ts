/** The design system as the System tab lists it: token names as the system's own tokens.css writes them, and values as text. */
import type { SystemView } from "../../data/canvas";

/** Names follow `tokens.css`: colours keep their token name, scales are named by value (`--space-8`). */
const ident = (key: string) => key.replace(/[^A-Za-z0-9_-]/g, "-");
const num = (n: number) => String(n).replace(".", "_");
const ascending = (values: readonly number[]) => [...values].sort((a, b) => a - b);

export interface TokenRow { name: string; value: string; /** The dark value of a colour that has one. */ dark?: string; /** Decoration only: the text carries all the information. */ sample?: { colour?: string; size?: number; space?: number } }
export interface TokenGroup { id: "colour" | "type" | "spacing"; title: string; rows: TokenRow[] }

export function tokenGroups(system: SystemView): TokenGroup[] {
  const t = system.tokens;
  const colour = Object.entries(t.color).sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0)
    .map(([key, c]): TokenRow => ({ name: `--${ident(key)}`, value: c.light, ...(c.dark !== undefined ? { dark: c.dark } : {}), sample: { colour: c.light } }));
  const type: TokenRow[] = [
    ...Object.entries(t.fontFamily).sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0).map(([key, value]): TokenRow => ({ name: `--font-${ident(key)}`, value })),
    ...ascending(t.fontSize).map((n): TokenRow => ({ name: `--font-size-${num(n)}`, value: `${n}px`, sample: { size: n } })),
    ...ascending(t.lineHeight).map((n): TokenRow => ({ name: `--line-height-${num(n)}`, value: `${n}px` })),
    ...ascending(t.fontWeight).map((n): TokenRow => ({ name: `--font-weight-${num(n)}`, value: String(n) })),
  ];
  const spacing = ascending(t.space).map((n): TokenRow => ({ name: `--space-${num(n)}`, value: `${n}px`, sample: { space: n } }));
  return [{ id: "colour", title: "Colour", rows: colour }, { id: "type", title: "Type", rows: type }, { id: "spacing", title: "Spacing", rows: spacing }];
}

/** Where a component's example is served: the project's own file, like a board's preview, in the base view. */
export function assetSrc(previewBase: string, view: string, path: string, origin = ""): string {
  return `${origin}${previewBase}${encodeURIComponent(view)}/${path.split("/").map(encodeURIComponent).join("/")}`;
}
/** `system/components/button.html` is listed as `components/button.html`. */
export const examplePath = (example: string): string => example.replace(/^system\//, "");
export const titleCase = (name: string): string => name.charAt(0).toUpperCase() + name.slice(1);
/** The short form of a source hash the board shows. */
export const shortHash = (hash: string): string => hash.slice(0, 12);
