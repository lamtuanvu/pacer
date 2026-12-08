import { z } from "zod";

/** A view of a canvas project: the base, one task's, or a named checkout. */
export const VIEW_PATTERN = /^(?:base|task:[A-Za-z0-9_-]{1,128}|checkout:[A-Za-z0-9_-]{1,32})$/;
export const SEND_MODES = ["batch", "immediate"] as const;
export const FINDING_SEVERITIES = ["block", "warn", "info"] as const;
export const BOARD_STATUSES = ["draft", "ready", "approved"] as const;
export const COMMENT_TEXT_LIMIT = 4000;
export const PROJECT_THREAD_LIMIT = 2000;
export const SELECTOR_MAX = 512;
export const TEXT_MAX = 200;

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

export const projectId = z.string().regex(/^cnv_[a-z2-7]{10}$/);
export const boardId = z.string().regex(/^[a-z0-9][a-z0-9-]{0,63}$/);
export const view = z.string().regex(VIEW_PATTERN);
