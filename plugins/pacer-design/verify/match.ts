import type { Report, ReportElement } from "../checks/types";
import type { AcceptFile } from "../handoff/accept";

export const normalText = (text: string): string => text.trim().replace(/\s+/g, " ");

/**
 * The built element of each acceptance point (by key), or null when there is none. The selector is tried first; then the
 * board's text snippet within the same tag, for a point whose text is literal. An element answers one point only.
 */
export function matchPoints(accept: AcceptFile, built: Report): Map<string, ReportElement | null> {
  const bySelector = new Map<string, ReportElement>();
  for (const e of built.elements) if (!bySelector.has(e.selector)) bySelector.set(e.selector, e);
  const found = new Map<string, ReportElement | null>(), used = new Set<ReportElement>();
  for (const p of accept.points) { const e = bySelector.get(p.selector); if (e && !used.has(e)) { found.set(p.key, e); used.add(e); } }
  for (const p of accept.points) {
    if (found.has(p.key)) continue;
    const snippet = p.dynamic === true ? "" : normalText(p.text);
    const e = snippet === "" ? undefined : built.elements.find(x => !used.has(x) && (p.tag === undefined || x.tag === p.tag) && normalText(x.text) === snippet);
    found.set(p.key, e ?? null);
    if (e) used.add(e);
  }
  return found;
}
