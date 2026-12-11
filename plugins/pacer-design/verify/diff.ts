import { colourKey } from "../colour-key";
import type { Report, ReportElement } from "../checks/types";
import type { AcceptFile, AcceptPoint } from "../handoff/accept";
import { matchPoints, normalText } from "./match";

/** Where the element is on the board and on the built screen, in page pixels, for the canvas to outline it in both pictures. */
export type Rects = { board?: Rect; built?: Rect };
type Rect = { x: number; y: number; w: number; h: number };
export type Mismatch =
  | { key: string; selector: string; kind: "missing"; rects?: Rects }
  | { key: string; selector: string; kind: "style"; property: string; expected: string; actual: string; rects?: Rects }
  | { key: string; selector: string; kind: "text"; expected: string; actual: string; rects?: Rects };
export interface VerifyResult { board: string; hash: string; url: string; matched: number; mismatches: Mismatch[]; extraElements: number; at: number; omitted?: number }

/**
 * Cuts a list of differences to `max`, keeping every missing element (the host recounts the matched points from them) and then the
 * others in order; the kept ones stay in their order. `omitted` is how many were left out.
 */
export function capMismatches(list: readonly Mismatch[], max: number): { mismatches: Mismatch[]; omitted: number } {
  if (list.length <= max) return { mismatches: [...list], omitted: 0 };
  const missing = list.filter(m => m.kind === "missing").length;
  let room = Math.max(0, max - missing);
  const mismatches = list.filter(m => m.kind === "missing" || room-- > 0).slice(0, max);
  return { mismatches, omitted: list.length - mismatches.length };
}

/** Lengths are equal within this many pixels. */
export const LENGTH_TOLERANCE_PX = 1;

const near = (a: number, b: number) => Math.abs(a - b) <= LENGTH_TOLERANCE_PX + 1e-9;
const nearList = (a: number[], b: number[]) => a.length === b.length && a.every((v, i) => near(v, b[i]!));
const colour = colourKey;
const family = (text: string) => (text.split(",")[0] ?? "").trim().replace(/^["']|["']$/g, "").toLowerCase();
const list = (v: number[]) => v.join(",");
const num = (v: number) => String(Math.round(v * 100) / 100);

function styleMismatches(p: AcceptPoint, e: ReportElement): { property: string; expected: string; actual: string }[] {
  const x = p.expect, out: { property: string; expected: string; actual: string }[] = [];
  const add = (property: string, expected: string, actual: string) => out.push({ property, expected, actual });
  if (x.color !== undefined && colour(x.color) !== colour(e.color)) add("color", colour(x.color), colour(e.color));
  if (x.background !== undefined && colour(x.background) !== colour(e.background)) add("background", colour(x.background), colour(e.background));
  if (x.fontFamily !== undefined && family(x.fontFamily) !== family(e.fontFamily)) add("fontFamily", family(x.fontFamily), family(e.fontFamily));
  if (x.fontWeight !== undefined && x.fontWeight !== e.fontWeight) add("fontWeight", num(x.fontWeight), num(e.fontWeight));
  const lengths: [string, number | undefined, number | null][] = [["fontSize", x.fontSize, e.fontSize], ["lineHeight", x.lineHeight, e.lineHeight], ["gap", x.gap, e.gap], ["width", x.width, e.rect.w], ["height", x.height, e.rect.h]];
  for (const [property, want, got] of lengths) if (want !== undefined && (got === null || !near(want, got))) add(property, num(want), got === null ? "none" : num(got));
  if (x.radius !== undefined && !nearList(x.radius, e.radius)) add("radius", list(x.radius), list(e.radius));
  if (x.padding !== undefined && !nearList(x.padding, e.padding)) add("padding", list(x.padding), list(e.padding));
  return out;
}

/**
 * Compares a built screen's layout report with the acceptance points. Only the points are compared: other elements of the
 * built screen are counted in `extraElements` and otherwise ignored. Pure: `url` and `at` come from the caller.
 */
export function diffPoints(accept: AcceptFile, built: Report, from: { url?: string; at?: number } = {}): VerifyResult {
  const found = matchPoints(accept, built), mismatches: Mismatch[] = [];
  let matched = 0;
  for (const p of accept.points) {
    const e = found.get(p.key);
    const rects: { rects?: Rects } = p.rect || e ? { rects: { ...(p.rect ? { board: p.rect } : {}), ...(e ? { built: { x: e.rect.x, y: e.rect.y, w: e.rect.w, h: e.rect.h } } : {}) } } : {};
    if (!e) { mismatches.push({ key: p.key, selector: p.selector, kind: "missing", ...rects }); continue; }
    matched++;
    if (p.dynamic !== true && normalText(p.text) !== normalText(e.text)) mismatches.push({ key: p.key, selector: p.selector, kind: "text", expected: p.text, actual: e.text, ...rects });
    for (const m of styleMismatches(p, e)) mismatches.push({ key: p.key, selector: p.selector, kind: "style", ...m, ...rects });
  }
  mismatches.sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0));
  return { board: accept.board, hash: accept.hash, url: from.url ?? "", matched, mismatches, extraElements: built.elements.length - matched, at: from.at ?? 0 };
}

/** At most this many extra elements are named. */
export const EXTRAS_NAMED_MAX = 20;

/**
 * The built screen's elements that no acceptance point matched (`extraElements` counts them), named for a person or an agent: role or tag,
 * then its accessible name or text, then its selector, at most `max` of them. The text is the built page's, cut short and on one line.
 */
export function extraElementNames(accept: AcceptFile, built: Report, max = EXTRAS_NAMED_MAX): { names: string[]; more: number } {
  const used = new Set([...matchPoints(accept, built).values()].filter((e): e is ReportElement => !!e));
  const extras = built.elements.filter(e => !used.has(e));
  const words = (s: string) => s.replace(/\s+/g, " ").trim().slice(0, 60);
  const names = extras.slice(0, max).map(e => {
    const label = words(e.name ?? "") || words(e.text);
    return `${e.role ?? e.tag}${label ? ` "${label}"` : ""} (${e.selector})`;
  });
  return { names, more: Math.max(0, extras.length - max) };
}

/** One line per difference for a person or an agent: the element's label (its selector for a handoff written before labels), then what differs. */
export function describeMismatches(accept: AcceptFile, mismatches: readonly Mismatch[]): string[] {
  const labels = new Map(accept.points.map(p => [p.key, p.label ?? p.selector]));
  return mismatches.map(m => {
    const name = labels.get(m.key) ?? m.selector;
    return m.kind === "missing" ? `${name}: not found on the built screen`
      : m.kind === "text" ? `${name}: text is "${m.actual}", expected "${m.expected}"`
        : `${name}: ${m.property} is ${m.actual}, expected ${m.expected}`;
  });
}
