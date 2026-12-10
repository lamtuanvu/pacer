import type { Report, ReportElement } from "../checks/types";
import type { AcceptFile, AcceptPoint } from "../handoff/accept";

export const normalText = (text: string): string => text.trim().replace(/\s+/g, " ");

/** How far (page pixels) the centre of a built element may be from the board's for the same tag or role to be that element. */
export const PLACE_TOLERANCE_PX = 24;

const sameKind = (p: AcceptPoint, x: ReportElement): boolean => p.tag === undefined || x.tag === p.tag || (p.role !== undefined && x.role === p.role);
const centre = (r: { x: number; y: number; w: number; h: number }) => ({ x: r.x + r.w / 2, y: r.y + r.h / 2 });

/**
 * The built element of each acceptance point (by key), or null when there is none. The selector is tried first; then the
 * board's text snippet within the same tag or role, for a point whose text is literal; then, for a point the board placed,
 * the nearest element of the same tag or role whose centre is within PLACE_TOLERANCE_PX of the board's (markup such as an
 * added id changes a selector, and a dynamic point has no text to look for). An element answers one point only.
 */
export function matchPoints(accept: AcceptFile, built: Report): Map<string, ReportElement | null> {
  const bySelector = new Map<string, ReportElement>();
  for (const e of built.elements) if (!bySelector.has(e.selector)) bySelector.set(e.selector, e);
  const found = new Map<string, ReportElement | null>(), used = new Set<ReportElement>();
  for (const p of accept.points) { const e = bySelector.get(p.selector); if (e && !used.has(e)) { found.set(p.key, e); used.add(e); } }
  for (const p of accept.points) {
    if (found.has(p.key)) continue;
    const snippet = p.dynamic === true ? "" : normalText(p.text);
    const e = snippet === "" ? undefined : built.elements.find(x => !used.has(x) && sameKind(p, x) && normalText(x.text) === snippet);
    if (e) { found.set(p.key, e); used.add(e); }
  }
  for (const p of accept.points) {
    if (found.has(p.key)) continue;
    const e = p.rect && (p.tag !== undefined || p.role !== undefined) ? nearest(p, p.rect, built.elements, used) : undefined;
    found.set(p.key, e ?? null);
    if (e) used.add(e);
  }
  return found;
}

/** The unused element of the point's tag or role closest to where the board has it, within the tolerance. */
function nearest(p: AcceptPoint, rect: NonNullable<AcceptPoint["rect"]>, elements: readonly ReportElement[], used: ReadonlySet<ReportElement>): ReportElement | undefined {
  const want = centre(rect);
  let best: ReportElement | undefined, bestDistance = Infinity;
  for (const x of elements) {
    if (used.has(x) || x.rect.w <= 0 || x.rect.h <= 0 || !sameKind(p, x) || (p.tag === undefined && x.role !== p.role)) continue;
    const at = centre(x.rect), dx = Math.abs(at.x - want.x), dy = Math.abs(at.y - want.y);
    if (dx > PLACE_TOLERANCE_PX || dy > PLACE_TOLERANCE_PX) continue;
    const distance = Math.hypot(dx, dy);
    if (distance < bestDistance) { best = x; bestDistance = distance; }
  }
  return best;
}
