import { colourKey } from "../colour-key";
import type { Report, ReportElement } from "../checks/types";
import type { TokenSet } from "../system/tokens";
import type { AcceptPoint } from "./accept";

export const POINTS_MAX = 80;
const REGIONS = new Set(["header", "nav", "main", "footer", "aside", "section", "article", "form"]);
const LANDMARKS = new Set(["banner", "navigation", "main", "contentinfo", "complementary", "region", "form"]);
const CONTROLS = new Set(["a", "button", "input", "select", "textarea", "summary"]);

const interactive = (e: ReportElement) => e.focusable || CONTROLS.has(e.tag) || e.role === "button" || e.role === "link";
const isRegion = (e: ReportElement) => REGIONS.has(e.tag) || (e.role !== null && LANDMARKS.has(e.role));
const isComponentRoot = (e: ReportElement, components: readonly string[]) => components.some(c => new RegExp(`\\.${c.replace(/[^\w-]/g, "\\$&")}(?![\\w-])`).test(e.selector));
const round = (n: number) => Math.round(n * 100) / 100;
const srgb = (text: string): string | null => { const k = colourKey(text); return k === "transparent" ? null : k; };
const firstFamily = (family: string) => (family.split(",")[0] ?? "").trim().replace(/^["']|["']$/g, "").toLowerCase();
const zero = (list: number[]) => list.every(v => v === 0);

/** Priority when there are more candidates than points: controls, then component roots, then regions, then text. */
const rank = (e: ReportElement, components: readonly string[]) => (interactive(e) ? 0 : isComponentRoot(e, components) ? 1 : isRegion(e) ? 2 : 3);

function tokensOf(e: ReportElement, theme: Report["theme"], set: TokenSet): string[] {
  const out: string[] = [];
  for (const [name, value] of Object.entries(set.color)) {
    const at = srgb(theme === "dark" ? value.dark ?? value.light : value.light);
    if (at !== null && (at === srgb(e.color) || at === srgb(e.background))) out.push(`color.${name}`);
  }
  const family = firstFamily(e.fontFamily);
  for (const [name, value] of Object.entries(set.fontFamily)) if (family && firstFamily(value) === family) out.push(`fontFamily.${name}`);
  if (set.fontSize.includes(e.fontSize)) out.push(`fontSize.${e.fontSize}`);
  if (set.fontWeight.includes(e.fontWeight)) out.push(`fontWeight.${e.fontWeight}`);
  if (set.lineHeight.includes(e.lineHeight)) out.push(`lineHeight.${e.lineHeight}`);
  for (const r of new Set(e.radius)) if (r > 0 && set.radius.includes(r)) out.push(`radius.${r}`);
  for (const s of new Set([...e.padding, ...(e.gap === null ? [] : [e.gap])])) if (s > 0 && set.space.includes(s)) out.push(`space.${s}`);
  return [...new Set(out)];
}

/**
 * The acceptance points of a board's layout report, in document order: elements that carry text, controls, roots of the
 * system's components and the board's regions. With more than `max`, controls are kept first. Pure and deterministic.
 */
/** The most characters of text a label quotes. */
const LABEL_TEXT_MAX = 40;
const quoted = (text: string): string => `"${text.length > LABEL_TEXT_MAX ? `${text.slice(0, LABEL_TEXT_MAX - 1).trimEnd()}…` : text}"`;

/**
 * Names each point for a person: its role or tag with its text or accessible name (`button "Sign up"`), else with the nearest
 * enclosing point that has text (`textbox in label "Email"`), else the role or tag alone. The board's text is quoted even when
 * the point is dynamic: a label is only a name and is never compared.
 */
function labelPoints(points: AcceptPoint[], elements: ReportElement[]): AcceptPoint[] {
  const own = new Map<string, string>();
  return points.map((p, i) => {
    const e = elements[i]!, what = e.role ?? e.tag, text = e.text.trim().replace(/\s+/g, " ") || (e.name ?? "").trim().replace(/\s+/g, " ");
    if (text) own.set(p.selector, `${e.tag} ${quoted(text)}`);
    const around = text ? undefined : points.slice(0, i).reverse().find(q => own.has(q.selector) && p.selector.startsWith(`${q.selector} > `));
    return { ...p, label: text ? `${what} ${quoted(text)}` : around ? `${what} in ${own.get(around.selector)}` : what };
  });
}

export function selectPoints(report: Report, tokens: TokenSet, max = POINTS_MAX, components: readonly string[] = []): AcceptPoint[] {
  const chosen = report.elements.map((e, at) => ({ e, at, rank: rank(e, components) }))
    .filter(({ e, rank }) => e.rect.w > 0 && e.rect.h > 0 && (rank < 3 || e.text.trim() !== ""))
    .sort((a, b) => a.rank - b.rank || a.at - b.at).slice(0, Math.max(0, max)).sort((a, b) => a.at - b.at);
  return labelPoints(chosen.map(({ e }, i): AcceptPoint => {
    const background = srgb(e.background) ?? undefined;
    const text = e.text.trim().replace(/\s+/g, " "), dynamic = text === "" || /\d/.test(text);
    return {
      key: `p${String(i + 1).padStart(3, "0")}`,
      selector: e.selector,
      text: dynamic ? "any" : text,
      ...(dynamic ? { dynamic: true as const } : {}),
      tag: e.tag,
      ...(e.role ? { role: e.role } : {}),
      rect: { x: round(e.rect.x), y: round(e.rect.y), w: round(e.rect.w), h: round(e.rect.h) },
      expect: {
        color: colourKey(e.color), ...(background ? { background } : {}), fontFamily: e.fontFamily, fontSize: e.fontSize, fontWeight: e.fontWeight, lineHeight: e.lineHeight,
        ...(zero(e.radius) ? {} : { radius: e.radius }), ...(zero(e.padding) ? {} : { padding: e.padding }), ...(e.gap === null ? {} : { gap: e.gap }),
        width: round(e.rect.w), height: round(e.rect.h),
      },
      tokens: tokensOf(e, report.theme, tokens),
    };
  }), chosen.map(c => c.e));
}
