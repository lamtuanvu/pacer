import type { TokenSet } from "../system/tokens";
import { normalizeCss, parseHtml } from "./html";
import type { ComponentSignature, Finding, Report } from "./types";

/** One length of a component rule as pixels: `8px`, `0`, or `var(--space-8)` / `var(--radius-12)` of the generated tokens.css. */
function length(value: string, tokens: TokenSet): number | null {
  const v = value.trim();
  let m = /^(-?\d+(?:\.\d+)?)(?:px)?$/.exec(v);
  if (m) return Number(m[1]);
  m = /^var\(--(space|radius)-(\d+(?:_\d+)?)\s*\)$/.exec(v);
  if (!m) return null;
  const n = Number(m[2]!.replace("_", "."));
  return (m[1] === "space" ? tokens.space : tokens.radius).includes(n) ? n : null;
}
/** CSS shorthand of one to four lengths as four sides (`corners` clockwise from the top left, same order as sides). */
function four(value: string, tokens: TokenSet): number[] | null {
  const parts = value.trim().split(/\s+/);
  if (parts.length < 1 || parts.length > 4) return null;
  const px = parts.map(p => length(p, tokens));
  if (px.some(p => p === null)) return null;
  const [a, b = a, c = a, d = b] = px as number[];
  return [a!, b!, c!, d!];
}

/**
 * The components a system offers: a rule `.name { ... }` of its component stylesheets that sets a radius or padding, and the
 * tag of the element that carries `name` in an example file. Rules without both are not signatures.
 */
export function componentSignatures(css: readonly string[], examples: readonly string[], tokens: TokenSet): ComponentSignature[] {
  const tags = new Map<string, string>();
  for (const html of examples) for (const node of parseHtml(html).nodes) for (const cls of node.classes) if (!tags.has(cls)) tags.set(cls, node.tag);
  const out: ComponentSignature[] = [], seen = new Set<string>();
  for (const sheet of css) {
    for (const m of normalizeCss(sheet).slice(0, 500_000).matchAll(/(?:^|\})\s*\.([A-Za-z_][\w-]{0,63})\s*\{([^{}]{0,4000})\}/g)) {
      const cls = m[1]!, tag = tags.get(cls);
      if (!tag || seen.has(cls)) continue;
      let radius: number[] | undefined, padding: number[] | undefined;
      for (const decl of m[2]!.split(";")) {
        const colon = decl.indexOf(":");
        if (colon < 0) continue;
        const prop = decl.slice(0, colon).trim().toLowerCase(), value = decl.slice(colon + 1);
        if (prop === "border-radius") radius = four(value, tokens) ?? undefined;
        else if (prop === "padding") padding = four(value, tokens) ?? undefined;
      }
      if (!radius && !padding) continue;
      if (![...(radius ?? []), ...(padding ?? [])].some(v => v > 0)) continue;
      seen.add(cls);
      out.push({ name: cls, cls, tag, ...(radius ? { radius } : {}), ...(padding ? { padding } : {}) });
    }
  }
  return out;
}

const same = (a: readonly number[], b: readonly number[]) => a.length === b.length && a.every((v, i) => Math.abs(v - b[i]!) <= 0.5);

/** `component.duplicate`: an element shaped like a component (its tag, radius and padding) that does not carry the component's class. */
export function duplicateFindings(report: Report, byNode: ReadonlyMap<string, ReadonlySet<string>>, components: readonly ComponentSignature[]): Finding[] {
  const out: Finding[] = [];
  if (!components.length) return out;
  for (const e of report.elements) {
    const classes = byNode.get(e.selector);
    if (!e.selector || !classes) continue;
    for (const c of components) {
      if (e.tag !== c.tag || classes.has(c.cls)) continue;
      if (c.radius && !same(e.radius, c.radius)) continue;
      if (c.padding && !same(e.padding, c.padding)) continue;
      out.push({ rule: "component.duplicate", severity: "warn", message: `looks like the ${c.name} component (same ${[c.radius ? "radius" : "", c.padding ? "padding" : ""].filter(Boolean).join(" and ")}) but does not use class "${c.cls}"; copy its markup from system/components/`, selector: e.selector });
      break;
    }
  }
  return out;
}
