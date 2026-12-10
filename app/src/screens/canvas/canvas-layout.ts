/** Canvas geometry: fitting the camera to boards, culling boards outside the view, and placing incoming boards. */
import type { BoardEntry } from "../../../../src/canvas/schema";

export const ZOOM_MIN = 0.1, ZOOM_MAX = 4;
/** Fit may go below ZOOM_MIN so that wide boards on a narrow screen are still all in view (zooming out by hand goes as low as a fit can, so a fitted canvas never jumps in). */
export const FIT_ZOOM_MIN = 0.02;
/** Fit on a desktop never goes below this zoom (the phone's floor is PHONE_FIT_MIN): a canvas wider or taller than the stage is reached by panning. */
export const DESKTOP_FIT_MIN = 0.25;
/** Panning stops when the boards' extent has this many screen pixels left inside the stage (it may not be dragged out of reach). */
export const PAN_MARGIN = 48;
/** Space kept around the boards when fitting, in screen pixels. */
export const FIT_PAD = 48;
/** Gap between a base board and an incoming board placed beside it, in board pixels. */
export const INCOMING_GAP = 80;
/** Screen room kept above the top boards for their section label, which sits above the board heading. */
export const LABEL_ROOM = 32;
/** On a phone the board header is a 44 px touch row (board CanvasPhone), so a fit leaves room for it. */
export const LABEL_ROOM_PHONE = 52;
/** A row that starts a section also carries the section label above its header: this much more room, on a phone. */
export const SECTION_LABEL_ROOM = 24;

/** Boards whose tops are this close (board pixels) are one row and move together. */
const ROW_TOLERANCE = 48;
/**
 * On a phone each board's 44 px header sits above its box at screen size, whatever the zoom (board CanvasPhone), so it must
 * not cover a board above it. A row (boards with nearly the same top) moves down, in screen pixels, by whatever its gap to
 * the nearest boards above it (those that share horizontal extent with one of its boards) lacks of LABEL_ROOM_PHONE, on top
 * of how far those boards moved. The shift is applied in board pixels (screen pixels / zoom). A tall board beside a row,
 * with no horizontal overlap, does not hold the rows apart. Returns a new array; desktop never calls this.
 */
export function spaceRows<T extends { x: number; y: number; w: number; h: number }>(boards: T[], zoom: number, startsSection?: (b: T) => boolean): T[] {
  if (boards.length < 2 || !(zoom > 0)) return boards;
  const order = boards.map((b, i) => ({ b, i })).sort((a, c) => a.b.y - c.b.y || a.i - c.i);
  const rows: number[][] = [];
  let rowTop = -Infinity;
  for (const { b, i } of order) { if (rows.length && b.y - rowTop <= ROW_TOLERANCE) rows.at(-1)!.push(i); else { rows.push([i]); rowTop = b.y; } }
  if (rows.length < 2) return boards;
  const shift: number[] = boards.map(() => 0); // screen pixels added to each board
  const out = boards.slice();
  rows.forEach((row, n) => {
    let extra = 0;
    for (const i of row) for (const prev of rows.slice(0, n)) for (const a of prev) {
      const A = boards[a]!, B = boards[i]!;
      if (!(A.x < B.x + B.w && B.x < A.x + A.w) || A.y + A.h > B.y) continue;
      extra = Math.max(extra, shift[a]! + Math.max(0, LABEL_ROOM_PHONE + (startsSection?.(B) ? SECTION_LABEL_ROOM : 0) - (B.y - (A.y + A.h)) * zoom));
    }
    for (const i of row) { shift[i] = extra; if (extra) out[i] = { ...boards[i]!, y: boards[i]!.y + extra / zoom }; }
  });
  return out;
}

/** Fit on a phone (board CanvasPhoneFit): the widest row fills the stage less these gutters, and never shrinks below this zoom. */
export const PHONE_FIT_MIN = 0.3, PHONE_GUTTER = 12;
/** Screen room between the label room above the first row and the first board, on a phone. */
const PHONE_TOP = 8;

/** The rows of boards (tops within ROW_TOLERANCE), each left to right. */
export function rowsOf<T extends { x: number; y: number }>(boards: T[]): T[][] {
  const order = boards.slice().sort((a, c) => a.y - c.y || a.x - c.x);
  const rows: T[][] = [];
  let rowTop = -Infinity;
  for (const b of order) { if (rows.length && b.y - rowTop <= ROW_TOLERANCE) rows.at(-1)!.push(b); else { rows.push([b]); rowTop = b.y; } }
  return rows.map(r => r.sort((a, c) => a.x - c.x));
}
const rowWidth = (row: Rect[]): number => Math.max(...row.map(b => b.x + b.w)) - Math.min(...row.map(b => b.x));
/** The widest row, by its extent in board pixels; null for no boards. */
export function widestRow<T extends Rect>(boards: T[]): T[] | null {
  const rows = rowsOf(boards);
  return rows.length ? rows.reduce((a, c) => rowWidth(c) > rowWidth(a) ? c : a) : null;
}

/**
 * The camera a phone settles on: the zoom at which the canvas's horizontal extent (the widest row, for rows that share a left edge) fills the stage less the gutters, never below PHONE_FIT_MIN
 * (and never above ZOOM_MAX); the first row starts at the left gutter and the rest of the canvas is reached by scrolling down.
 * A row too wide at that floor pans sideways. The row spacing (spaceRows) follows the zoom, which does not depend on it. The
 * camera's y is relative to the label room above the first row, which the caller adds.
 */
export function phoneFit<T extends { x: number; y: number; w: number; h: number }>(boards: T[], room: { w: number }): Camera {
  if (!boards.length || room.w <= 0) return { x: 0, y: 0, zoom: 1 };
  // The width to fill is the whole canvas's horizontal extent, so rows that do not share a left edge fit too.
  const widest = Math.max(...boards.map(b => b.x + b.w)) - Math.min(...boards.map(b => b.x));
  const zoom = Math.round(Math.min(ZOOM_MAX, Math.max(PHONE_FIT_MIN, Math.max(1, room.w - 2 * PHONE_GUTTER) / Math.max(1, widest))) * 10000) / 10000;
  const minX = Math.min(...boards.map(b => b.x)), minY = Math.min(...boards.map(b => b.y));
  return { x: round(PHONE_GUTTER - minX * zoom), y: round(PHONE_TOP - minY * zoom), zoom };
}

/**
 * Where the camera is when the row in view is wider than the stage on a phone. The row in view is the one whose vertical middle
 * is nearest the middle of the stage. Gives which of its boards is in the middle of the stage ("Board 1 of 4"), whether it goes
 * on past either edge (the fades) and the thumb of the position bar, as fractions of the bar. Null when that row is inside the
 * stage horizontally.
 */
export function phoneSideways<T extends Rect>(boards: T[], camera: Camera, stage: { w: number; h: number }): { index: number; count: number; before: boolean; after: boolean; thumb: { left: number; width: number } } | null {
  if (!boards.length || stage.w <= 0) return null;
  const centre = (row: Rect[]) => camera.y + (Math.min(...row.map(b => b.y)) + Math.max(...row.map(b => b.y + b.h))) / 2 * camera.zoom;
  const rows = rowsOf(boards);
  const row = rows.reduce((best, r) => Math.abs(centre(r) - stage.h / 2) < Math.abs(centre(best) - stage.h / 2) ? r : best);
  const left = camera.x + Math.min(...row.map(b => b.x)) * camera.zoom, right = camera.x + Math.max(...row.map(b => b.x + b.w)) * camera.zoom;
  const before = left < -1, after = right > stage.w + 1;
  // A row that fits the stage has nothing to scroll sideways, wherever it was panned to.
  if ((!before && !after) || right - left <= stage.w + 1) return null;
  // The board whose middle is nearest the middle of the stage is the one being looked at.
  const middle = (b: Rect) => camera.x + (b.x + b.w / 2) * camera.zoom;
  const at = row.reduce((best, b, i) => Math.abs(middle(b) - stage.w / 2) < Math.abs(middle(row[best]!) - stage.w / 2) ? i : best, 0);
  const total = right - left, seen = Math.min(stage.w, total);
  return { index: at + 1, count: row.length, before, after, thumb: { left: Math.max(0, Math.min(1 - seen / total, (0 - left) / total)), width: seen / total } };
}

type Rect = { x: number; y: number; w: number; h: number };
export interface Camera { x: number; y: number; zoom: number }

/** A section's display title: its known title, else its id with dashes and underscores read as spaces. */
export const sectionTitle = (titles: Map<string, string>, id: string): string => titles.get(id) ?? id.replace(/[-_]+/g, " ").trim();

const round = (n: number): number => Math.round(n * 100) / 100;

/**
 * The camera (screen = board * zoom + offset) that shows every board centred with `pad` around it.
 * Zoom stays within `minZoom` (FIT_ZOOM_MIN)..ZOOM_MAX, so every board, base or incoming, is fully inside the room at any
 * realistic width; when they still do not fit, that axis shows their start.
 */
export function fitToBoards(boards: Rect[], viewport: { w: number; h: number }, pad = FIT_PAD, minZoom = FIT_ZOOM_MIN): Camera {
  if (!boards.length || viewport.w <= 0 || viewport.h <= 0) return { x: 0, y: 0, zoom: 1 };
  const minX = Math.min(...boards.map(b => b.x)), minY = Math.min(...boards.map(b => b.y));
  const width = Math.max(...boards.map(b => b.x + b.w)) - minX, height = Math.max(...boards.map(b => b.y + b.h)) - minY;
  // Where a fit that is too big for an axis starts: the top-most board, and in its row the left-most one, so a board is always in view (an outlier far to the left or below does not decide it).
  const topRow = boards.filter(b => b.y - minY <= ROW_TOLERANCE), startX = Math.min(...topRow.map(b => b.x));
  const room = { w: Math.max(1, viewport.w - 2 * pad), h: Math.max(1, viewport.h - 2 * pad) };
  const zoom = Math.round(Math.min(ZOOM_MAX, Math.max(minZoom, Math.min(room.w / Math.max(1, width), room.h / Math.max(1, height)))) * 10000) / 10000;
  // Half a pixel of slack keeps a fit that just matches the room centred despite rounding.
  const axis = (size: number, start: number, length: number, anchor = start) => size * zoom > length - 2 * pad + 0.5 ? pad - anchor * zoom : (length - size * zoom) / 2 - start * zoom;
  return { x: round(axis(width, minX, viewport.w, startX)), y: round(axis(height, minY, viewport.h)), zoom };
}

/** Boards whose rectangle, on screen, touches the viewport grown by `margin` on every side. */
export function visibleBoards<T extends Rect>(boards: T[], camera: Camera, viewport: { w: number; h: number }, margin = 200): T[] {
  return boards.filter(b => {
    const left = camera.x + b.x * camera.zoom, top = camera.y + b.y * camera.zoom;
    const right = left + b.w * camera.zoom, bottom = top + b.h * camera.zoom;
    return right >= -margin && left <= viewport.w + margin && bottom >= -margin && top <= viewport.h + margin;
  });
}

const overlaps = (a: Rect, b: Rect): boolean => a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y;

/**
 * Where an incoming board goes: INCOMING_GAP to the right of its base board, moved further right past any
 * board in the way; without a base, right of everything at the top of the canvas. `size` defaults to the base's.
 */
export function placeIncoming(base: BoardEntry | undefined, taken: Rect[], size?: { w: number; h: number }): { x: number; y: number } {
  if (!base) {
    if (!taken.length) return { x: 0, y: 0 };
    return { x: Math.max(...taken.map(t => t.x + t.w)) + INCOMING_GAP, y: Math.min(...taken.map(t => t.y)) };
  }
  const box = { x: base.x + base.w + INCOMING_GAP, y: base.y, w: size?.w ?? base.w, h: size?.h ?? base.h };
  for (let guard = 0; guard <= taken.length; guard++) {
    const hit = taken.filter(t => overlaps(box, t));
    if (!hit.length) break;
    box.x = Math.max(...hit.map(t => t.x + t.w)) + INCOMING_GAP;
  }
  return { x: box.x, y: box.y };
}

/** Screen widths (px) of the parts of a board header, and the room a title keeps before parts are dropped. */
export const HEADER_GAP = 6, HEADER_MARK = 16, HEADER_INCOMING = 72, HEADER_STATUS = 76, HEADER_TITLE_MIN = 40;

/**
 * Which parts of a board header fit in `available` screen pixels (the frame's width times the zoom). The title always
 * stays (it ellipsizes). Decorations drop in order: the Incoming text pill, then the status pill, then the agent mark.
 * Dropped parts stay in the board's accessible name, so nothing is colour-only or lost to assistive technology.
 */
export function headerParts(available: number, incoming: boolean): { mark: boolean; incomingPill: boolean; status: boolean } {
  const fits = (mark: boolean, pill: boolean, status: boolean): boolean => {
    const parts = [HEADER_TITLE_MIN, ...(mark ? [HEADER_MARK] : []), ...(pill ? [HEADER_INCOMING] : []), ...(status ? [HEADER_STATUS] : [])];
    return parts.reduce((a, b) => a + b, 0) + HEADER_GAP * (parts.length - 1) <= available;
  };
  const mark = incoming;
  for (const [pill, status] of [[incoming, true], [false, true], [false, false]] as const) {
    if (fits(mark, pill, status)) return { mark, incomingPill: pill, status };
  }
  return { mark: incoming && fits(true, false, false), incomingPill: false, status: false };
}

/** What the board header's finding pill shows: the words, the count alone, or nothing. The title keeps its minimum first. */
export const HEADER_FINDING_FULL = 104, HEADER_FINDING_SHORT = 44;
export function headerRoom(available: number, parts: { mark: boolean; incomingPill: boolean; status: boolean }, pills = 1): "full" | "short" | "none" {
  const used = [HEADER_TITLE_MIN, ...(parts.mark ? [HEADER_MARK] : []), ...(parts.incomingPill ? [HEADER_INCOMING] : []), ...(parts.status ? [HEADER_STATUS] : [])];
  // With both a finding and a build pill the room is shared: each must fit its own words (or count), not the two together.
  const room = (available - used.reduce((a, b) => a + b, 0) - HEADER_GAP * used.length - HEADER_GAP * (pills - 1)) / pills;
  return room >= HEADER_FINDING_FULL ? "full" : room >= HEADER_FINDING_SHORT ? "short" : "none";
}

/** The extent of the boards, in board pixels; null for none. */
function extentOf(boards: Rect[]): { minX: number; minY: number; maxX: number; maxY: number } | null {
  if (!boards.length) return null;
  return { minX: Math.min(...boards.map(b => b.x)), minY: Math.min(...boards.map(b => b.y)), maxX: Math.max(...boards.map(b => b.x + b.w)), maxY: Math.max(...boards.map(b => b.y + b.h)) };
}

/** How much of a board's box a clamped stage keeps in view: this many screen pixels, or this share of the stage, whichever is smaller (and never more than the board itself). */
export const ROOM_VISIBLE = 160, ROOM_SHARE = 0.25;

/**
 * A panned view held inside the boards.
 * 1. Along each axis the extent (the boards, plus `top` screen pixels above them for their headers) may not be dragged out of the
 *    stage: it stops with PAN_MARGIN pixels of it left on the far side.
 * 2. So a ragged or sparse canvas never pans to an empty stage, each board has a "room": the cameras at which at least
 *    min(ROOM_VISIBLE, ROOM_SHARE of the stage, the board itself) of its box is in the stage on both axes. A pan that gets closer to
 *    some board's room is always allowed (so a gap between boards can be crossed in small steps); one that gets no closer to any
 *    is refused. From inside a room the view stops at its edge; from a view outside every room (a zoom into empty space) it does
 *    not move that way at all, and never jumps: a pan can only fail to go further out.
 * A move that would land between boards is at most half a stage long, so one large wheel delta cannot throw the view across a gap.
 * Returns `next` itself when nothing changes.
 */
export function clampPan(next: Camera2, prev: Camera2, boards: Rect[], stage: { w: number; h: number }, top = 0, margin = PAN_MARGIN): Camera2 {
  const e = extentOf(boards);
  if (!e || stage.w <= 0 || stage.h <= 0) return next;
  const axis = (t: number, was: number, a: number, b: number, size: number): number => {
    const x = size - margin - b, y = margin - a;
    const lo = Math.min(x, y, was), hi = Math.max(x, y, was);
    return Math.min(hi, Math.max(lo, t));
  };
  const bx = axis(next.x, prev.x, e.minX * next.k, e.maxX * next.k, stage.w);
  const by = axis(next.y, prev.y, e.minY * next.k - top, e.maxY * next.k, stage.h);
  const shown = (size: number, len: number) => Math.min(ROOM_VISIBLE, ROOM_SHARE * size, len);
  const rooms = boards.map(b => {
    const vx = shown(stage.w, b.w * next.k), vy = shown(stage.h, b.h * next.k);
    const xlo = vx - (b.x + b.w) * next.k, xhi = stage.w - vx - b.x * next.k;
    const ylo = vy - (b.y + b.h) * next.k, yhi = stage.h - vy - b.y * next.k;
    return { xlo: Math.min(xlo, xhi), xhi: Math.max(xlo, xhi), ylo: Math.min(ylo, yhi), yhi: Math.max(ylo, yhi) };
  });
  type Room = (typeof rooms)[number];
  const inside = (r: Room, x: number, y: number) => x >= r.xlo && x <= r.xhi && y >= r.ylo && y <= r.yhi;
  let x = bx, y = by;
  if (!rooms.some(r => inside(r, x, y))) {
    // Landing in the gap between boards: one event moves at most half the stage, so a huge wheel delta cannot throw the view across the gap.
    const dx = x - prev.x, dy = y - prev.y, len = Math.hypot(dx, dy), cap = Math.max(stage.w, stage.h) / 2;
    if (len > cap) { x = prev.x + dx * cap / len; y = prev.y + dy * cap / len; }
  }
  /**
   * One move along one axis, judged along that axis only: it is allowed when it ends in a room, or gets closer to a room whose range
   * on the other axis already holds the view (so a board is reached along the row or column it is in). A refused move stops at
   * the edge of the room the view was in, and from outside every room it does not move.
   */
  const lost = !rooms.some(r => inside(r, prev.x, prev.y));
  const along = (horizontal: boolean, fromX: number, fromY: number, to: number): number => {
    const from = horizontal ? fromX : fromY, lo = (r: Room) => horizontal ? r.xlo : r.ylo, hi = (r: Room) => horizontal ? r.xhi : r.yhi;
    const other = horizontal ? fromY : fromX, olo = (r: Room) => horizontal ? r.ylo : r.xlo, ohi = (r: Room) => horizontal ? r.yhi : r.xhi;
    const gap = (r: Room, v: number) => Math.max(lo(r) - v, 0, v - hi(r));
    // From a view that already shows no board (a zoom into empty space) any room may be approached: it cannot get emptier.
    const reach = lost ? rooms : rooms.filter(r => other >= olo(r) && other <= ohi(r));
    if (reach.some(r => gap(r, to) === 0 || gap(r, to) < gap(r, from) - 1e-6)) return to;
    if (reach.length && reach.some(r => gap(r, from) === 0)) {
      const stops = reach.filter(r => gap(r, from) === 0).map(r => Math.min(hi(r), Math.max(lo(r), to)));
      return stops.reduce((best, v) => Math.abs(v - to) < Math.abs(best - to) ? v : best, stops[0]!);
    }
    return from;
  };
  if (!rooms.some(r => inside(r, x, y))) {
    const nx = x !== prev.x ? along(true, prev.x, prev.y, x) : prev.x;
    const ny = y !== prev.y ? along(false, nx, prev.y, y) : prev.y;
    x = nx; y = ny;
  }
  return x === next.x && y === next.y ? next : { ...next, x, y };
}
type Camera2 = { x: number; y: number; k: number };

/** Which sides of the stage have boards beyond them: the cue that a fit left more canvas to pan to. `top` is the header room above the boards. */
export function boardsBeyond(boards: Rect[], view: Camera2, stage: { w: number; h: number }, top = 0): { left: boolean; right: boolean; up: boolean; down: boolean } {
  const e = extentOf(boards);
  if (!e || stage.w <= 0) return { left: false, right: false, up: false, down: false };
  return { left: view.x + e.minX * view.k < -1, right: view.x + e.maxX * view.k > stage.w + 1, up: view.y + e.minY * view.k - top < -1, down: view.y + e.maxY * view.k > stage.h + 1 };
}
