// Comment anchors (phase 2). Task 2 adds the locating logic; the types live here so the
// thread store (comments.ts) and the locator share one definition.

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

/** An element found in a rendered board, as a rectangle in board coordinates. */
export interface ElementHit {
  x: number;
  y: number;
  w: number;
  h: number;
}
