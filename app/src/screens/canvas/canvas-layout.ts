/** Canvas geometry: fitting the camera to boards, culling boards outside the view, and placing incoming boards. */
import type { BoardEntry } from "../../../../src/canvas/schema";

export const ZOOM_MIN = 0.1, ZOOM_MAX = 4;
/** Fit may go below ZOOM_MIN so that wide boards on a narrow screen are still all in view (zooming out by hand goes as low as a fit can, so a fitted canvas never jumps in). */
export const FIT_ZOOM_MIN = 0.02;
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

/**
 * The camera a phone settles on: the rows are spaced for their headers in screen pixels, which depend on the zoom the fit
 * chooses, so the fit and the spacing are iterated until they agree. `room` is the viewport less the label room above the top row.
 */
export function phoneFit<T extends { x: number; y: number; w: number; h: number }>(boards: T[], room: { w: number; h: number }, startsSection?: (b: T) => boolean): Camera {
  let c = fitToBoards(boards, room);
  for (let i = 0; i < 4; i++) c = fitToBoards(spaceRows(boards, c.zoom, startsSection), room);
  return c;
}

type Rect = { x: number; y: number; w: number; h: number };
export interface Camera { x: number; y: number; zoom: number }

/** A section's display title: its known title, else its id with dashes and underscores read as spaces. */
export const sectionTitle = (titles: Map<string, string>, id: string): string => titles.get(id) ?? id.replace(/[-_]+/g, " ").trim();

const round = (n: number): number => Math.round(n * 100) / 100;

/**
 * The camera (screen = board * zoom + offset) that shows every board centred with `pad` around it.
 * Zoom stays within FIT_ZOOM_MIN..ZOOM_MAX, so every board, base or incoming, is fully inside the room at any
 * realistic width; when they still do not fit, that axis shows their start.
 */
export function fitToBoards(boards: Rect[], viewport: { w: number; h: number }, pad = FIT_PAD): Camera {
  if (!boards.length || viewport.w <= 0 || viewport.h <= 0) return { x: 0, y: 0, zoom: 1 };
  const minX = Math.min(...boards.map(b => b.x)), minY = Math.min(...boards.map(b => b.y));
  const width = Math.max(...boards.map(b => b.x + b.w)) - minX, height = Math.max(...boards.map(b => b.y + b.h)) - minY;
  const room = { w: Math.max(1, viewport.w - 2 * pad), h: Math.max(1, viewport.h - 2 * pad) };
  const zoom = Math.round(Math.min(ZOOM_MAX, Math.max(FIT_ZOOM_MIN, Math.min(room.w / Math.max(1, width), room.h / Math.max(1, height)))) * 10000) / 10000;
  // Half a pixel of slack keeps a fit that just matches the room centred despite rounding.
  const axis = (size: number, start: number, length: number) => size * zoom > length - 2 * pad + 0.5 ? pad - start * zoom : (length - size * zoom) / 2 - start * zoom;
  return { x: round(axis(width, minX, viewport.w)), y: round(axis(height, minY, viewport.h)), zoom };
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
