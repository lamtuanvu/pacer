// Comment anchors (phase 2). The types and the pure locator live here so the thread store
// (comments.ts), the host that answers lookups from the rendered frame, and the app share one
// definition. This module imports only zod and types: no node imports.
import { anchorSchema, SELECTOR_MAX, TEXT_MAX, type Anchor } from "@pacer/protocol-schema/client/params/canvas";
export { anchorSchema, SELECTOR_MAX, TEXT_MAX, type Anchor };

/** An element found in a rendered board: its selector, its text, and its rectangle in board coordinates. */
export interface ElementHit {
  selector: string;
  text: string;
  rect: { x: number; y: number; w: number; h: number };
}

/** Where a thread resolves to on the board, and which rule found it. */
export interface Located {
  x: number;
  y: number;
  found: "element" | "text" | "point";
}

function clamp01(n: number): number {
  return Number.isFinite(n) ? Math.min(1, Math.max(0, n)) : 0;
}

/**
 * Build an anchor for a comment placed at `point` (board coordinates). When `hit` is an element,
 * the point is stored relative to that element (0 to 1 on each axis) together with its selector
 * and a text snippet; otherwise only the board point is kept.
 */
export function anchorFromHit(
  where: { view: string; file: string; board: string },
  hit: ElementHit | null,
  point: { x: number; y: number },
): Anchor {
  const base: Anchor = { ...where, boardX: point.x, boardY: point.y };
  if (!hit) return base;
  const { rect } = hit;
  const relX = rect.w > 0 ? clamp01((point.x - rect.x) / rect.w) : 0;
  const relY = rect.h > 0 ? clamp01((point.y - rect.y) / rect.h) : 0;
  // A selector over the limit is dropped, never truncated: a cut selector would be invalid or wrong.
  return {
    ...base,
    ...(hit.selector.length <= SELECTOR_MAX ? { selector: hit.selector } : {}),
    text: hit.text.slice(0, TEXT_MAX),
    relX,
    relY,
  };
}

/**
 * Resolve an anchor against the current frame. Tries the selector first (the element must still
 * start with the stored snippet), then the snippet alone, then falls back to the stored board point.
 * Never throws on missing elements.
 */
export function locate(
  anchor: Anchor,
  lookup: { bySelector(s: string): ElementHit | null; byText(t: string): ElementHit | null },
): Located {
  const inside = (hit: ElementHit): Located => ({
    x: hit.rect.x + (anchor.relX ?? 0) * hit.rect.w,
    y: hit.rect.y + (anchor.relY ?? 0) * hit.rect.h,
    found: "element",
  });

  if (anchor.selector) {
    const hit = lookup.bySelector(anchor.selector);
    if (hit && (!anchor.text || hit.text.startsWith(anchor.text))) return inside(hit);
  }
  if (anchor.text) {
    const hit = lookup.byText(anchor.text);
    if (hit) {
      return { ...inside(hit), found: "text" };
    }
  }
  return { x: anchor.boardX, y: anchor.boardY, found: "point" };
}
