// Comment anchors (phase 2). The types and the pure locator live here so the thread store
// (comments.ts), the host that answers lookups from the rendered frame, and the app share one
// definition. This module imports only zod and types: no node imports.
import { z } from "zod";

/**
 * Where a comment thread points: a board element (selector and/or text) with a relative offset
 * inside it, plus the position on the board as a fallback. `view` is the view the thread was
 * written against ("base", "task:<id>", "checkout:<name>") and `file` the board file in it.
 */
export interface Anchor {
  board: string;
  view: string;
  file: string;
  selector?: string;
  text?: string;
  relX?: number;
  relY?: number;
  boardX: number;
  boardY: number;
}

/** An element found in a rendered board: its selector, its text, and its rectangle in board coordinates. */
export interface ElementHit {
  selector: string;
  text: string;
  rect: { x: number; y: number; w: number; h: number };
}

/**
 * Where a thread resolves to on the board, and which rule found it: `element` (selector and text), `text` (the text
 * elsewhere), `retext` (the element at its selector, where the comment was, with other text: a text change such as
 * the one a comment asks for) or `point` (the saved position: the element is gone).
 */
export interface Located {
  x: number;
  y: number;
  found: "element" | "text" | "retext" | "point";
}

/** How far (board pixels) the saved point may lie outside an element whose text changed for it to still be that element. */
export const RETEXT_SLACK = 24;

export const SELECTOR_MAX = 512;
export const TEXT_MAX = 200;

const unit = z.number().min(0).max(1);

export const anchorSchema: z.ZodType<Anchor> = z.object({
  board: z.string().min(1).max(64),
  view: z.string().min(1).max(160),
  file: z.string().min(1).max(1024),
  selector: z.string().max(SELECTOR_MAX).optional(),
  text: z.string().max(TEXT_MAX).optional(),
  relX: unit.optional(),
  relY: unit.optional(),
  boardX: z.number().finite(),
  boardY: z.number().finite(),
});

/** Whether the point lies in the rectangle, give or take RETEXT_SLACK. */
function covers(rect: ElementHit["rect"], x: number, y: number): boolean {
  return [rect.x, rect.y, rect.w, rect.h, x, y].every(Number.isFinite)
    && x >= rect.x - RETEXT_SLACK && x <= rect.x + rect.w + RETEXT_SLACK && y >= rect.y - RETEXT_SLACK && y <= rect.y + rect.h + RETEXT_SLACK;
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
 * start with the stored snippet), then the snippet alone, then the element at the selector whose text
 * changed but which still covers the saved point (a requested text change keeps its pin), then falls
 * back to the stored board point. Never throws on missing elements.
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

  let retext: ElementHit | null = null;
  if (anchor.selector) {
    const hit = lookup.bySelector(anchor.selector);
    if (hit && (!anchor.text || hit.text.startsWith(anchor.text))) return inside(hit);
    if (hit && covers(hit.rect, anchor.boardX, anchor.boardY)) retext = hit;
  }
  if (anchor.text) {
    const hit = lookup.byText(anchor.text);
    if (hit) {
      return { ...inside(hit), found: "text" };
    }
  }
  if (retext) return { ...inside(retext), found: "retext" };
  return { x: anchor.boardX, y: anchor.boardY, found: "point" };
}
