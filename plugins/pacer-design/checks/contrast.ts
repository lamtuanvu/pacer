import { colorKind, contrast, hex, leadingColor, over, parseColor, type Rgba } from "./color";
import type { TokenSet } from "../system/tokens";
import type { Finding, Report } from "./types";

const CHAIN_MAX = 200;
const lead = leadingColor;
const hasImage = (s: string) => /(?:gradient|url|image)\(/i.test(s);

/** Parent of each element: by selector path when it is in the report, else the nearest earlier element whose box holds it. */
function parents(report: Report): number[] {
  const index = new Map<string, number>();
  const result: number[] = [], stack: number[] = [];
  const holds = (a: Report["elements"][number]["rect"], b: Report["elements"][number]["rect"]) => a.x - 1 <= b.x && a.y - 1 <= b.y && a.x + a.w + 1 >= b.x + b.w && a.y + a.h + 1 >= b.y + b.h;
  report.elements.forEach((e, i) => {
    while (stack.length && !holds(report.elements[stack[stack.length - 1]!]!.rect, e.rect)) stack.pop();
    let parent = -1, path = e.selector;
    for (let guard = 0; guard < 64 && path.includes(" > "); guard++) {
      path = path.slice(0, path.lastIndexOf(" > "));
      const found = index.get(path);
      if (found !== undefined) { parent = found; break; }
    }
    if (parent < 0 && stack.length) parent = stack[stack.length - 1]!;
    result.push(parent);
    if (e.selector && !index.has(e.selector)) index.set(e.selector, i);
    stack.push(i);
  });
  return result;
}

/** `a11y.contrast`: text against the nearest opaque ancestor background of the report. A background image cannot be measured, so that text is not judged. */
/** Token names that mean the page's own colour, in the order they are tried. */
const CANVAS_TOKENS = ["bg", "background", "surface-page", "page", "canvas", "surface.page", "surface.base", "surface"];

/**
 * What is behind everything the report paints: the page colour the browser rendered for the report's theme when the report
 * measured one and it is opaque; else the root's (`html`, else `body`) opaque background when the report has one, else the
 * token that names the page for the report's theme, else white (a browser paints an iframe's canvas white unless the page
 * says otherwise). Reports made before the page colour was measured have none and use the guess.
 */
export function pageCanvas(report: Report, tokens: TokenSet | null): Rgba {
  const measured = report.pageBackground ? parseColor(lead(report.pageBackground)) : null;
  if (measured && measured[3] >= 1) return measured;
  for (const tag of ["html", "body"]) {
    const root = report.elements.find(e => e.tag === tag);
    const c = root ? parseColor(lead(root.background)) : null;
    if (c && c[3] >= 1) return c;
  }
  if (tokens) for (const name of CANVAS_TOKENS) {
    const token = tokens.color[name];
    const c = token ? parseColor(report.theme === "dark" && token.dark !== undefined ? token.dark : token.light) : null;
    if (c && c[3] >= 1) return c;
  }
  return [255, 255, 255, 1];
}

export function contrastFindings(report: Report, tokens: TokenSet | null = null): Finding[] {
  const out: Finding[] = [];
  const up = parents(report);
  const canvas = pageCanvas(report, tokens);
  report.elements.forEach((e, i) => {
    if (!e.text.trim()) return;
    const fg = parseColor(lead(e.color));
    if (!fg) return; // an unevaluable colour is reported once, as color.unverified
    const layers: Rgba[] = [];
    let base: Rgba | null = canvas, unknown = false;
    for (let at = i, steps = 0; at >= 0 && steps < CHAIN_MAX; at = up[at]!, steps++) {
      const bg = report.elements[at]!.background;
      if (hasImage(bg)) { unknown = true; break; }
      if (colorKind(lead(bg)) === "unverified") { unknown = true; break; }
      const c = parseColor(lead(bg));
      if (!c || c[3] === 0) continue;
      if (c[3] >= 1) { base = c; break; }
      layers.push(c);
    }
    if (unknown) return;
    let under = base!;
    for (let k = layers.length - 1; k >= 0; k--) under = over(layers[k]!, under);
    const paint = fg[3] < 1 ? over(fg, under) : fg;
    const ratio = contrast(paint, under);
    const large = e.fontSize >= 24 || (e.fontSize >= 18.66 && e.fontWeight >= 700);
    const need = large ? 3 : 4.5;
    if (ratio < need) out.push({ rule: "a11y.contrast", severity: "block", message: `contrast ${ratio.toFixed(2)}:1 is below ${need}:1 for ${large ? "large " : ""}text (${hex(paint)} on ${hex(under)})`, ...(e.selector ? { selector: e.selector } : {}) });
  });
  return out;
}
