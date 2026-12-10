import type { TokenSet } from "../system/tokens";
import { declarations, type HtmlDoc } from "./html";
import { colorKind, COLOR_FUNCTIONS, leadingColor, NAMED_COLORS, parseColor, rgbKey } from "./color";
import type { Finding, Report, ReportElement } from "./types";

/** A colour the checks cannot evaluate: said, not skipped. Without a design system token.color does not apply, so only contrast is named. */
const unverified = (what: string, selector: string, system = true): Finding => ({
  rule: "color.unverified", severity: "warn", message: `${what} is a colour the checks cannot evaluate, so ${system ? "token.color and a11y.contrast were" : "a11y.contrast was"} not checked for this element`, ...(selector ? { selector } : {}),
});
const sel = (selector: string) => (selector ? { selector } : {});
const near = (value: number, scale: readonly number[]) => scale.some(s => Math.abs(s - value) <= 0.5);

/** The colours of a token set, light and dark, as `r,g,b` keys. */
function allowedColors(tokens: TokenSet): Set<string> {
  const keys = new Set<string>();
  for (const c of Object.values(tokens.color)) for (const v of [c.light, c.dark]) { const rgb = v === undefined ? null : parseColor(v); if (rgb) keys.add(rgbKey(rgb)); }
  return keys;
}

const COLOR_PROP = /(^|-)color$|^background$|^border(-[a-z]+)*$|^outline$|^fill$|^stroke$|shadow$|^column-rule$/;
const LITERAL = /#[0-9a-fA-F]{3,8}\b|\b[a-zA-Z][a-zA-Z-]{1,20}\((?:[^()]{0,200}|[^()]{0,100}\([^()]{0,100}\)[^()]{0,100})\)|\b[a-zA-Z]{3,20}\b/g;

/** `token.color`, static: a literal colour in a style attribute or `<style>` block that is not a token value. */
export function staticColorFindings(doc: HtmlDoc, tokens: TokenSet): Finding[] {
  const allowed = allowedColors(tokens), out: Finding[] = [];
  const scan = (css: string, selector: string) => {
    for (const { prop, value } of declarations(css)) {
      if (!COLOR_PROP.test(prop) || prop.startsWith("--")) continue;
      // `var(--x, #fff)` is the token's own: only literals outside var() count.
      const bare = value.replace(/var\([^()]*(?:\([^()]*\)[^()]*)*\)/g, " ").replace(/url\([^)]*\)/gi, " ");
      for (const m of bare.slice(0, 1024).matchAll(LITERAL)) {
        const word = m[0]!;
        const fn = /^([a-zA-Z-]+)\(/.exec(word)?.[1]?.toLowerCase();
        if (fn !== undefined && !COLOR_FUNCTIONS.has(fn)) continue;
        if (fn === undefined && /^[a-zA-Z]+$/.test(word) && !NAMED_COLORS.has(word.toLowerCase())) continue;
        const rgb = parseColor(word);
        if (!rgb && fn !== undefined) { out.push(unverified(`${prop}: ${word.slice(0, 80)}`, selector)); continue; }
        if (!rgb || rgb[3] === 0 || allowed.has(rgbKey(rgb))) continue;
        out.push({ rule: "token.color", severity: "block", message: `${prop}: ${word} is not a colour token; use var(--token) from system/tokens.css`, ...sel(selector) });
      }
    }
  };
  for (const node of doc.nodes) if (node.attrs.style) scan(node.attrs.style, node.selector);
  for (const style of doc.styles) scan(style.text, style.node.selector);
  return out;
}

const text = (e: ReportElement) => e.text.trim() !== "";
const firstColor = (s: string) => parseColor(leadingColor(s));

/** `color.unverified`, computed: painted colours the checks cannot evaluate. With or without a design system, since `a11y.contrast` skips them too. */
export function unverifiedColorFindings(report: Report, system = true): Finding[] {
  const out: Finding[] = [];
  for (const e of report.elements) {
    const fgText = leadingColor(e.color), bgText = leadingColor(e.background);
    if (text(e) && colorKind(fgText) === "unverified") out.push(unverified(`text colour ${fgText.slice(0, 80)}`, e.selector, system));
    if (colorKind(bgText) === "unverified") out.push(unverified(`background ${bgText.slice(0, 80)}`, e.selector, system));
  }
  return out;
}

/** `token.color`, computed: the colours the browser painted. */
export function computedColorFindings(report: Report, tokens: TokenSet): Finding[] {
  const allowed = allowedColors(tokens), out: Finding[] = [];
  if (!allowed.size) return out;
  for (const e of report.elements) {
    const bgText = leadingColor(e.background);
    const fg = text(e) ? firstColor(e.color) : null, bg = firstColor(e.background);
    if (fg && fg[3] > 0 && !allowed.has(rgbKey(fg))) out.push({ rule: "token.color", severity: "block", message: `text colour ${e.color} is not a colour token`, ...sel(e.selector) });
    if (bg && bg[3] > 0 && !allowed.has(rgbKey(bg))) out.push({ rule: "token.color", severity: "block", message: `background ${bgText.slice(0, 80)} is not a colour token`, ...sel(e.selector) });
  }
  return out;
}

/** `token.size`: font size, radius, padding and gap outside the scales. A scale the system does not have is not checked. */
export function sizeFindings(report: Report, tokens: TokenSet): Finding[] {
  const out: Finding[] = [];
  const space = [0, ...tokens.space], radii = [0, ...tokens.radius];
  for (const e of report.elements) {
    const bad: string[] = [];
    if (text(e) && tokens.fontSize.length && !near(e.fontSize, tokens.fontSize)) bad.push(`font size ${e.fontSize}px is not one of ${tokens.fontSize.join(", ")}`);
    if (tokens.radius.length) {
      const half = Math.min(e.rect.w, e.rect.h) / 2;
      const off = e.radius.find(r => !near(r, radii) && !(r >= half && half > 0 && tokens.radius.some(s => s >= half)));
      if (off !== undefined) bad.push(`radius ${off}px is not one of ${tokens.radius.join(", ")}`);
    }
    if (tokens.space.length) {
      const off = e.padding.find(p => !near(p, space));
      if (off !== undefined) bad.push(`padding ${off}px is not one of ${tokens.space.join(", ")}`);
      if (e.gap !== null && !near(e.gap, space)) bad.push(`gap ${e.gap}px is not one of ${tokens.space.join(", ")}`);
    }
    if (bad.length) out.push({ rule: "token.size", severity: "block", message: bad.join("; ").slice(0, 480), ...sel(e.selector) });
  }
  return out;
}

const families = (value: string): string[] => value.slice(0, 1024).split(",").map(f => f.trim().replace(/^["']|["']$/g, "").toLowerCase()).filter(Boolean);

/** `token.font`: the first family of an element's text is not one the tokens name. */
export function fontFindings(report: Report, tokens: TokenSet): Finding[] {
  const allowed = new Set(Object.values(tokens.fontFamily).flatMap(families));
  const out: Finding[] = [];
  if (!allowed.size) return out;
  for (const e of report.elements) {
    if (!text(e)) continue;
    const first = families(e.fontFamily)[0];
    if (first !== undefined && !allowed.has(first)) out.push({ rule: "token.font", severity: "block", message: `font family ${first} is not in the font tokens`, ...sel(e.selector) });
  }
  return out;
}
