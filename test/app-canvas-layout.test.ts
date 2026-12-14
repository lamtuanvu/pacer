/** Canvas layout math: fitting, culling and placing incoming boards. */
import { expect, test } from "bun:test";
import { ROOM_SHARE, ROOM_VISIBLE, boardsBeyond, clampPan, DESKTOP_FIT_MIN, PAN_MARGIN, FIT_ZOOM_MIN, LABEL_ROOM_PHONE, PHONE_FIT_MIN, phoneFit as phoneCamera, phoneSideways, rowsOf as rowGroups, SECTION_LABEL_ROOM, spaceRows, fitToBoards, headerParts, HEADER_GAP, HEADER_INCOMING, HEADER_MARK, HEADER_STATUS, HEADER_TITLE_MIN, placeIncoming, sectionTitle, visibleBoards, ZOOM_MAX, ZOOM_MIN } from "../app/src/screens/canvas/canvas-layout";
import type { BoardEntry } from "../src/canvas/schema";

const board = (id: string, x: number, y: number, w = 400, h = 300): BoardEntry => ({ id, file: `${id}.html`, title: id, x, y, w, h, status: "draft" });

test("fitToBoards centres two boards with 48 px padding", () => {
  // Content 0..880 x 0..300; the viewport's room is 1000-96 by 600-96, so width limits the zoom.
  const fit = fitToBoards([board("a", 0, 0), board("b", 480, 0)], { w: 1000, h: 600 });
  expect(fit.zoom).toBeCloseTo(904 / 880, 3);
  // Centred on both axes: equal space left and right, top and bottom.
  const left = fit.x, right = 1000 - (fit.x + 880 * fit.zoom);
  const top = fit.y, bottom = 600 - (fit.y + 300 * fit.zoom);
  expect(left).toBeCloseTo(48, 1);
  expect(left).toBeCloseTo(right, 1);
  expect(top).toBeCloseTo(bottom, 1);
  // Boards that do not start at the origin are still centred.
  const moved = fitToBoards([board("a", 1000, 2000), board("b", 1480, 2000)], { w: 1000, h: 600 });
  expect(moved.zoom).toBeCloseTo(fit.zoom, 6);
  expect(moved.x + 1000 * moved.zoom).toBeCloseTo(fit.x, 1);
  expect(moved.y + 2000 * moved.zoom).toBeCloseTo(fit.y, 1);
});

test("fitToBoards clamps zoom to the range", () => {
  const tiny = fitToBoards([board("a", 0, 0, 10, 10)], { w: 1000, h: 600 });
  expect(tiny.zoom).toBe(ZOOM_MAX);
  const huge = fitToBoards([board("a", 0, 0, 1_000_000, 1_000_000)], { w: 1000, h: 600 });
  expect(huge.zoom).toBe(FIT_ZOOM_MIN);
  // Content larger than the room at the smallest zoom shows its start, padded, instead of its middle.
  expect(huge.x).toBe(48);
  expect(huge.y).toBe(48);
  expect(fitToBoards([], { w: 1000, h: 600 })).toEqual({ x: 0, y: 0, zoom: 1 });
});

test("visibleBoards drops boards fully outside the viewport plus margin", () => {
  const boards = [board("in", 100, 100), board("edge", 1050, 100), board("right", 2000, 100), board("above", 100, -900), board("partly", -300, 100)];
  const camera = { x: 0, y: 0, zoom: 1 };
  expect(visibleBoards(boards, camera, { w: 1000, h: 600 }, 100).map(b => b.id)).toEqual(["in", "edge", "partly"]);
  expect(visibleBoards(boards, camera, { w: 1000, h: 600 }, 0).map(b => b.id)).toEqual(["in", "partly"]);
  // Zooming out brings the right-hand board in.
  expect(visibleBoards(boards, { x: 0, y: 0, zoom: 0.4 }, { w: 1000, h: 600 }, 0).map(b => b.id)).toContain("right");
});

test("placeIncoming puts a variant 80 px to the right of its base board", () => {
  const base = board("a", 100, 50);
  expect(placeIncoming(base, [base])).toEqual({ x: 580, y: 50 });
});

test("placeIncoming never overlaps a board already there", () => {
  const base = board("a", 0, 0);
  const taken = [base, board("b", 480, 0), board("c", 960, 100)];
  const at = placeIncoming(base, taken);
  const overlaps = (p: { x: number; y: number }) => taken.some(t => p.x < t.x + t.w && p.x + base.w > t.x && p.y < t.y + t.h && p.y + base.h > t.y);
  expect(overlaps(at)).toBe(false);
  expect(at.y).toBe(0);
  expect(at.x).toBe(1440);
});

test("placeIncoming without a base goes right of everything", () => {
  const taken = [board("a", 0, 40), board("b", 600, 10, 200, 100)];
  expect(placeIncoming(undefined, taken)).toEqual({ x: 880, y: 10 });
  expect(placeIncoming(undefined, [])).toEqual({ x: 0, y: 0 });
});

test("sectionTitle uses a known title, else reads the id's dashes and underscores as spaces", () => {
  expect(sectionTitle(new Map([["sign-in", "Sign in"]]), "sign-in")).toBe("Sign in");
  expect(sectionTitle(new Map(), "sign-in")).toBe("sign in");
  expect(sectionTitle(new Map(), "plans__v2")).toBe("plans v2");
});

test("a board widened by a viewport preset pushes the boards to its right in the same row, not other rows (R23)", async () => {
  const { layoutBoards, sectionAnchors } = await import("../app/src/screens/canvas/CanvasStage");
  const state = (b: BoardEntry) => ({ ...b, view: "base", hash: null, incoming: false });
  const boards = [state({ ...board("a", 10, 0), section: "s1" }), state({ ...board("b", 460, 0), section: "s2" }), state(board("c", 460, 600))];
  const laid = layoutBoards(boards, b => b.id === "a" ? 1440 : b.w);
  const at = (id: string) => laid.find(b => b.id === id)!;
  expect(at("a")).toMatchObject({ x: 10, w: 1440 });
  // b was 50 px right of a's 400 px box; it stays 50 px right of the 1440 px frame.
  expect(at("b").x).toBe(460 + 1040);
  expect(at("b").x).toBeGreaterThanOrEqual(at("a").x + at("a").w);
  // c is in another row: it does not move.
  expect(at("c").x).toBe(460);
  // b's section label moves with it, clear of a.
  const s2 = sectionAnchors(laid, new Map()).find(s => s.id === "s2")!;
  expect(s2.x).toBeGreaterThanOrEqual(at("a").x + at("a").w);
});

test("fitToBoards keeps the widest and rightmost frame inside the stage at phone width", () => {
  // Three 1440 px frames and an incoming one placed 80 px right of the third: 5840 px wide, far past what ZOOM_MIN fits in 375 px.
  const boards = [board("a", 0, 0, 1440, 900), board("b", 1520, 0, 1440, 900), board("c", 3040, 0, 1440, 900), board("c2", 4560, 0, 1440, 900)];
  for (const w of [375, 768, 1440]) {
    const fit = fitToBoards(boards, { w, h: 700 });
    const right = fit.x + 6000 * fit.zoom, left = fit.x;
    expect(left).toBeGreaterThanOrEqual(47.9);
    expect(right).toBeLessThanOrEqual(w - 47.9 + 0.6);
    expect(fit.zoom).toBeGreaterThanOrEqual(FIT_ZOOM_MIN);
  }
  expect(fitToBoards(boards, { w: 375, h: 700 }).zoom).toBeLessThan(ZOOM_MIN);
});

test("headerParts drops the Incoming pill, then the status pill, then the mark as the frame narrows", () => {
  const all = HEADER_TITLE_MIN + HEADER_MARK + HEADER_INCOMING + HEADER_STATUS + 3 * HEADER_GAP;
  expect(headerParts(all, true)).toEqual({ mark: true, incomingPill: true, status: true });
  expect(headerParts(all - 1, true)).toEqual({ mark: true, incomingPill: false, status: true });
  const noPill = HEADER_TITLE_MIN + HEADER_MARK + HEADER_STATUS + 2 * HEADER_GAP;
  expect(headerParts(noPill, true)).toEqual({ mark: true, incomingPill: false, status: true });
  expect(headerParts(noPill - 1, true)).toEqual({ mark: true, incomingPill: false, status: false });
  expect(headerParts(HEADER_TITLE_MIN + HEADER_MARK + HEADER_GAP - 1, true)).toEqual({ mark: false, incomingPill: false, status: false });
  expect(headerParts(0, true)).toEqual({ mark: false, incomingPill: false, status: false });
});

test("headerParts never shows an agent mark or Incoming pill on a base board, and the shown parts always fit", () => {
  expect(headerParts(1000, false)).toEqual({ mark: false, incomingPill: false, status: true });
  expect(headerParts(HEADER_TITLE_MIN + HEADER_STATUS + HEADER_GAP - 1, false).status).toBe(false);
  for (let w = 0; w < 400; w++) for (const incoming of [false, true]) {
    const p = headerParts(w, incoming);
    const parts = [HEADER_TITLE_MIN, ...(p.mark ? [HEADER_MARK] : []), ...(p.incomingPill ? [HEADER_INCOMING] : []), ...(p.status ? [HEADER_STATUS] : [])];
    if (parts.length > 1) expect(parts.reduce((a, b) => a + b, 0) + HEADER_GAP * (parts.length - 1)).toBeLessThanOrEqual(w);
  }
});

// --- Phone rows: each row's 44 px header sits above its own boards, never over the row above ----------------------

const HEADER = 44;
/** The fit a phone settles on: the same function CanvasPage calls. */
function phoneFit<T extends { x: number; y: number; w: number; h: number }>(rects: T[], viewport: { w: number; h?: number }) {
  const c = phoneCamera(rects, viewport);
  return { c, laid: spaceRows(rects, c.zoom) };
}
const rowsOf = (n: number) => Array.from({ length: n }, (_, r) => [board(`r${r}a`, 0, r * 420, 640, 400), board(`r${r}b`, 720, r * 420, 640, 400)]).flat();

for (const n of [2, 3, 4]) {
  test(`phone fit with ${n} rows: the zoom is the widest row's, the rows' 44 px headers clear the row above, and the canvas runs on below the stage`, () => {
    const rects = rowsOf(n);
    const { c, laid } = phoneFit(rects, { w: 375, h: 380 });
    const k = c.zoom;
    // The rows are 1360 px wide: 351 / 1360 = 0.2581, so the floor (30%) holds and the widest row pans sideways.
    expect(k).toBe(PHONE_FIT_MIN);
    for (let r = 1; r < n; r++) {
      const above = laid.filter(b => b.id.startsWith(`r${r - 1}`)), here = laid.filter(b => b.id.startsWith(`r${r}`));
      const aboveBottom = Math.max(...above.map(b => (b.y + b.h) * k));
      for (const b of here) expect(b.y * k - HEADER).toBeGreaterThanOrEqual(aboveBottom - 1e-6);
      expect(new Set(here.map(b => b.y)).size).toBe(1);
    }
    // Fit no longer squeezes the whole canvas into the height: from three rows on it runs below the stage.
    if (n >= 3) expect(Math.max(...laid.map(b => c.y + (b.y + b.h) * k))).toBeGreaterThan(380);
  });
}

test("phone fit: the widest row fills the stage less 12 px gutters, from the left gutter, and the zoom is never above 4", () => {
  // Rows of 1170 (desktop board) and 390 + 390 + 80 gap: the 1170 row is the widest.
  const rects = [board("a", 0, 0, 1170, 780), board("b", 0, 900, 390, 800), board("c", 470, 900, 390, 800)];
  const c = phoneCamera(rects, { w: 375 });
  expect(c.zoom).toBeCloseTo(351 / 1170, 4);
  expect(c.x).toBeCloseTo(12, 1);
  // The widest row spans the stage less the gutters.
  expect(1170 * c.zoom).toBeCloseTo(351, 0);
  // A single narrow row does not shrink: 390 wide at 351 is 0.9.
  expect(phoneCamera([board("p", 0, 0, 390, 800)], { w: 375 }).zoom).toBeCloseTo(351 / 390, 4);
  expect(phoneCamera([board("t", 0, 0, 40, 40)], { w: 375 }).zoom).toBe(4);
  // A row's width counts from its own first board, not from the canvas origin.
  expect(phoneCamera([board("s", 5000, 0, 351, 500)], { w: 375 }).zoom).toBe(1);
  expect(phoneCamera([], { w: 375 })).toEqual({ x: 0, y: 0, zoom: 1 });
});

test("phone fit: a single very wide row clamps at 30% and pans sideways", () => {
  const row = [0, 1, 2, 3].map(i => board(`w${i}`, i * 1250, 0, 1170, 780));
  const c = phoneCamera(row, { w: 375 });
  expect(c.zoom).toBe(PHONE_FIT_MIN);
  // The row is 4 * 1250 - 80 = 4920 wide: 1476 px at 30%, far past the stage.
  expect(rowGroups(row).length).toBe(1);
  const at = (x: number) => phoneSideways(row, { x, y: 0, zoom: c.zoom }, { w: 375, h: 292 });
  const start = at(c.x)!;
  expect(start).toMatchObject({ index: 1, count: 4, before: false, after: true });
  expect(start.thumb.left).toBe(0);
  expect(start.thumb.width).toBeCloseTo(375 / (4920 * 0.3), 3);
  // Panned by 1.2 boards: board 2 is the one in the middle, the canvas goes on both ways.
  const mid = at(c.x - 1250 * 0.3 * 1.2)!;
  expect(mid).toMatchObject({ index: 2, before: true, after: true });
  const end = at(375 - 4920 * 0.3 - 12)!;
  expect(end).toMatchObject({ index: 4, before: true, after: false });
  expect(end.thumb.left + end.thumb.width).toBeCloseTo(1, 3);
});

test("phone fit: nothing to scroll sideways when the canvas is inside the stage", () => {
  const rows = rowsOf(3).filter(b => b.id.endsWith("a"));
  const c = phoneCamera(rows, { w: 375 });
  expect(phoneSideways(rows, { x: c.x, y: 0, zoom: c.zoom }, { w: 375, h: 292 })).toBeNull();
  expect(phoneSideways([], { x: 0, y: 0, zoom: 1 }, { w: 375, h: 292 })).toBeNull();
});

test("desktop fit is unchanged: everything in view, centred, whatever the rows", () => {
  const rects = rowsOf(3);
  const c = fitToBoards(rects, { w: 1440, h: 800 });
  expect(c.zoom).toBeLessThan(1);
  for (const b of rects) { expect(c.x + b.x * c.zoom).toBeGreaterThanOrEqual(0); expect(c.x + (b.x + b.w) * c.zoom).toBeLessThanOrEqual(1440); expect(c.y + (b.y + b.h) * c.zoom).toBeLessThanOrEqual(800); }
});

test("phone row spacing at any zoom: the shortfall is made up in screen pixels, a roomy gap is left alone, one row is untouched", () => {
  const two = rowsOf(2);
  for (const k of [0.05, 0.1, 0.3, 1]) {
    const laid = spaceRows(two, k);
    const gap = (laid[2]!.y - (laid[0]!.y + laid[0]!.h)) * k;
    expect(gap).toBeGreaterThanOrEqual(LABEL_ROOM_PHONE - 1e-6);
  }
  // At zoom 4 the 20 px gap is 80 screen px: no change.
  expect(spaceRows(two, 4).map(b => b.y)).toEqual(two.map(b => b.y));
  const one = rowsOf(1);
  expect(spaceRows(one, 0.1)).toBe(one);
});

test("phone rows: a tall board beside the rows does not merge them, and a board with nothing above it is not moved", () => {
  // The fixture that failed live: two boards on top (one tall on the right), a board below the left one.
  const boards = [board("home", 0, 0, 640, 420), board("pricing", 720, 0, 640, 420), board("tall", 1440, 0, 375, 600), board("clean", 0, 520, 640, 420)];
  const k = 0.07;
  const laid = spaceRows(boards, k);
  expect(laid[0]!.y).toBe(0);
  expect(laid[2]!.y).toBe(0);
  const home = laid[0]!, clean = laid[3]!;
  expect(clean.y * k - 44).toBeGreaterThanOrEqual((home.y + home.h) * k - 1e-6);
});

test("phone: a row that starts a section gets the label room more, and the label clears the 44 px header", () => {
  const rows = rowsOf(3);
  const k = 0.07;
  const starts = (b: { y: number }) => b.y === 420; // the second row starts a section
  const plain = spaceRows(rows, k), labelled = spaceRows(rows, k, starts);
  const gap = (laid: typeof rows, r: number) => (laid[r * 2]!.y - (laid[(r - 1) * 2]!.y + laid[(r - 1) * 2]!.h)) * k;
  expect(gap(labelled, 1) - gap(plain, 1)).toBeCloseTo(SECTION_LABEL_ROOM, 5);
  // The third row keeps its own plain gap above it, on top of the row moved before it.
  expect(gap(labelled, 2)).toBeCloseTo(gap(plain, 2), 5);
  const css = require("node:fs").readFileSync("app/src/screens/canvas/canvas.css", "utf8") as string;
  const phone = css.slice(css.indexOf("Canvas on a phone (board CanvasPhone)"));
  expect(phone).toMatch(/\.cv-section__label \{ bottom: calc\(var\(--size-44\) \+ var\(--space-1\)\); \}/);
});

test("phone: a canvas panned off-centre that still fits the stage has no sideways state", () => {
  const rows = [board("only", 0, 0, 1000, 600)];
  expect(phoneSideways(rows, { x: -300, y: 0, zoom: 0.3 }, { w: 375, h: 292 })).toBeNull();
});

test("phone fit: rows that do not share a left edge fill the width by the whole canvas's extent", () => {
  // Row 1: x 0..400. Row 2: x 500..1500. The canvas is 1500 wide, so the floor holds, and row 2 is the widest row.
  const offset = [board("a", 0, 0, 400, 300), board("b", 500, 900, 1000, 600)];
  expect(phoneCamera(offset, { w: 375 }).zoom).toBe(PHONE_FIT_MIN);
  // Where the whole canvas fits at the zoom it chooses, nothing runs past the right edge: 351 / 1000 with row 2 at 500..1500 is not it, so use narrower rows.
  const fits = [board("a", 0, 0, 100, 300), board("b", 200, 900, 400, 600)];
  const c = phoneCamera(fits, { w: 375 });
  expect(c.zoom).toBeCloseTo(351 / 600, 4);
  expect(c.x + 600 * c.zoom).toBeCloseTo(375 - 12, 1);
  expect(phoneSideways(fits, { x: c.x, y: c.y, zoom: c.zoom }, { w: 375, h: 292 })).toBeNull();
});

test("phone: the sideways state follows the row nearest the vertical middle of the stage, not the widest row", () => {
  // A wide row (4 boards) on top, a one-board row below it, 1000 board px apart.
  const rows = [...[0, 1, 2, 3].map(i => board(`w${i}`, i * 1250, 0, 1170, 780)), board("solo", 0, 1000, 390, 800)];
  const k = 0.3, stage = { w: 375, h: 292 };
  // Top row in view: it is the wide one.
  expect(phoneSideways(rows, { x: 12, y: 60, zoom: k }, stage)).toMatchObject({ index: 1, count: 4, after: true });
  // Scrolled down to the one-board row: it fits, so there is no sideways state at all.
  expect(phoneSideways(rows, { x: 12, y: 60 - 1000 * k, zoom: k }, stage)).toBeNull();
});

// --- Desktop fit floor, pan clamp and the beyond cue (maintainer decisions F2, F7) -----------------------------------

test("a desktop fit never goes below 25%: a canvas wider than the stage starts at its left edge and the rest is panned to", () => {
  const wide = [board("a", 0, 0, 1200, 800), board("b", 14000, 0, 1200, 800)];
  const low = fitToBoards(wide, { w: 1000, h: 600 });
  expect(low.zoom).toBeLessThan(0.1);
  const fit = fitToBoards(wide, { w: 1000, h: 600 }, 48, DESKTOP_FIT_MIN);
  expect(fit.zoom).toBe(DESKTOP_FIT_MIN);
  // The first board starts at the padding; the far one is beyond the stage.
  expect(fit.x).toBe(48);
  expect(boardsBeyond(wide, { x: fit.x, y: fit.y, k: fit.zoom }, { w: 1000, h: 600 })).toEqual({ left: false, right: true, up: false, down: false });
  // A canvas that fits the stage keeps fitting above the floor and has nothing beyond.
  const small = [board("a", 0, 0), board("b", 480, 0)];
  const ok = fitToBoards(small, { w: 1000, h: 600 }, 48, DESKTOP_FIT_MIN);
  expect(ok.zoom).toBeCloseTo(904 / 880, 3);
  expect(boardsBeyond(small, { x: ok.x, y: ok.y, k: ok.zoom }, { w: 1000, h: 600 })).toEqual({ left: false, right: false, up: false, down: false });
});

test("a tall canvas has boards below the stage after a fit at the floor", () => {
  const tall = [board("a", 0, 0, 1000, 800), board("b", 0, 5000, 1000, 800)];
  const fit = fitToBoards(tall, { w: 1000, h: 600 }, 48, DESKTOP_FIT_MIN);
  expect(fit.zoom).toBe(DESKTOP_FIT_MIN);
  expect(boardsBeyond(tall, { x: fit.x, y: fit.y, k: fit.zoom }, { w: 1000, h: 600 }).down).toBe(true);
});

test("clampPan holds a pan inside the boards, with PAN_MARGIN left in the stage, and never pulls a view that started outside", () => {
  const boards = [board("a", 0, 0, 1000, 800), board("b", 2000, 0, 1000, 800)]; // 0..3000 wide
  const stage = { w: 600, h: 400 }, k = 0.5;
  const at = (x: number, y = 0) => ({ x, y, k });
  // Content (1500 px on screen) is wider than the stage: dragging right stops with its left edge PAN_MARGIN in; left, with its right edge PAN_MARGIN from the far side.
  expect(clampPan(at(500), at(0), boards, stage).x).toBe(PAN_MARGIN);
  expect(clampPan(at(-5000), at(0), boards, stage).x).toBe(600 - PAN_MARGIN - 1500);
  // Inside the range nothing moves, and the very same object comes back.
  const inside = at(-100);
  expect(clampPan(inside, at(0), boards, stage)).toBe(inside);
  // A view that began outside (a fit with its padding) may move back in but not further out.
  expect(clampPan(at(80), at(80), boards, stage).x).toBe(80);
  expect(clampPan(at(100), at(80), boards, stage).x).toBe(80);
  expect(clampPan(at(40), at(80), boards, stage).x).toBe(40);
  // Content narrower than the stage stays inside it, margins kept, on both axes.
  const one = [board("a", 0, 0, 200, 200)], start = at(100, 100);
  expect(clampPan(at(900), start, one, stage).x).toBe(600 - PAN_MARGIN - 100);
  expect(clampPan(at(100, -900), start, one, stage).y).toBe(PAN_MARGIN);
  // Header room above the boards counts as part of the extent.
  expect(clampPan(at(100, -900), start, one, stage, 52).y).toBe(PAN_MARGIN + 52);
  // No boards, no stage: nothing to hold.
  const loose = at(9999);
  expect(clampPan(loose, at(0), [], stage)).toBe(loose);
});

test("clampPan on a ragged canvas never leaves the stage without a board: one long row and one short row, panned to every corner", () => {
  // A long first row (0..9000) and a short second row (0..1200): the bounding box's bottom-right corner is empty.
  const boards = [...[0, 1, 2, 3, 4, 5, 6].map(i => board(`r${i}`, i * 1300, 0, 1200, 800)), board("s0", 0, 1000, 1200, 800)];
  const stage = { w: 800, h: 500 }, k = 0.5;
  const inView = (v: { x: number; y: number; k: number }) => boards.some(b => {
    const l = v.x + b.x * v.k, r = l + b.w * v.k, t = v.y + b.y * v.k, bt = t + b.h * v.k;
    return r >= PAN_MARGIN && l <= stage.w - PAN_MARGIN && bt >= PAN_MARGIN && t <= stage.h - PAN_MARGIN; // the box, not its header
  });
  for (const [x, y] of [[-99999, -99999], [-99999, 99999], [99999, -99999], [99999, 99999], [-99999, 0], [0, -99999]]) {
    const v = clampPan({ x, y, k }, { x: 0, y: 0, k }, boards, stage);
    expect(inView(v), `${x},${y} -> ${v.x},${v.y}`).toBe(true);
  }
  // With the head-room above the boards (a phone) the same holds.
  expect(inView(clampPan({ x: -99999, y: -99999, k }, { x: 0, y: 0, k }, boards, stage, 52))).toBe(true);
  // A pan inside what is allowed is untouched.
  const ok = { x: -300, y: 20, k };
  expect(clampPan(ok, { x: 0, y: 0, k }, boards, stage)).toBe(ok);
});

// --- Round 3: stepwise pans, views outside every room, the room's size ------------------------------------------------

const SHOP = [board("a", 0, 0, 1200, 800), board("b", 1300, 0, 1200, 800), board("c", 0, 900, 1200, 800), board("d", 1300, 900, 1200, 800), board("far", 14000, 0, 1200, 800)];
const SHOP_STAGE = { w: 1076, h: 790 };
const visible = (v: { x: number; y: number; k: number }, b: BoardEntry, stage = SHOP_STAGE) => {
  const l = v.x + b.x * v.k, t = v.y + b.y * v.k, w = b.w * v.k, h = b.h * v.k;
  const vx = Math.min(l + w, stage.w) - Math.max(l, 0), vy = Math.min(t + h, stage.h) - Math.max(t, 0);
  return vx >= Math.min(ROOM_VISIBLE, ROOM_SHARE * stage.w, w) - 1e-6 && vy >= Math.min(ROOM_VISIBLE, ROOM_SHARE * stage.h, h) - 1e-6;
};

test("stepwise pans in 40 px steps from the 25% Fit reach every board of a shop-like canvas, with keys and with drag-style deltas", () => {
  const fit = fitToBoards(SHOP, SHOP_STAGE, 48, DESKTOP_FIT_MIN);
  expect(fit.zoom).toBe(DESKTOP_FIT_MIN);
  const start = { x: fit.x, y: fit.y, k: fit.zoom };
  for (const target of SHOP) for (const delta of [40, 7]) {
    let v = start, steps = 0;
    // Step toward the board's centre, one axis at a time as the arrow keys do, or both at once as a drag does.
    while (!visible(v, target) && steps++ < 20000) {
      const cx = v.x + (target.x + target.w / 2) * v.k - SHOP_STAGE.w / 2, cy = v.y + (target.y + target.h / 2) * v.k - SHOP_STAGE.h / 2;
      const dx = Math.abs(cx) > delta ? -Math.sign(cx) * delta : -cx, dy = Math.abs(cy) > delta ? -Math.sign(cy) * delta : -cy;
      const asKeys = delta === 40;
      const move = asKeys ? (Math.abs(cx) > 1 ? { x: v.x + dx, y: v.y } : { x: v.x, y: v.y + dy }) : { x: v.x + dx, y: v.y + dy };
      const next = clampPan({ ...v, ...move }, v, SHOP, SHOP_STAGE);
      if (next.x === v.x && next.y === v.y) break;
      v = next;
    }
    expect(visible(v, target), `${target.id} with ${delta}px steps stopped at ${v.x},${v.y}`).toBe(true);
  }
});

test("a clamped stage shows a meaningful part of a board: min(160 px, 25% of the stage) of its box", () => {
  const stage = { w: 800, h: 500 }, k = 0.5;
  const v = clampPan({ x: -99999, y: -99999, k }, { x: 0, y: 0, k }, SHOP, stage);
  const seen = SHOP.some(b => visible(v, b, stage));
  expect(seen).toBe(true);
  expect(Math.min(ROOM_VISIBLE, ROOM_SHARE * stage.w)).toBe(160);
  expect(Math.min(ROOM_VISIBLE, ROOM_SHARE * stage.h)).toBe(125);
});

test("a view outside every room (a zoom into empty space) never jumps: a pan only cannot go further out", () => {
  // Zoomed in on empty space between the far board and the others, none of them in the stage.
  const k = 1, outside = { x: -6000, y: -1500, k };
  expect(SHOP.some(b => visible(outside, b))).toBe(false);
  // A step toward a board is allowed and moves by exactly the step; a step away does not move; nothing jumps.
  const toward = clampPan({ ...outside, x: outside.x - 40 }, outside, SHOP, SHOP_STAGE);
  expect(toward.x).toBe(outside.x - 40);
  const away = clampPan({ ...outside, x: outside.x + 40 }, outside, SHOP, SHOP_STAGE);
  expect(Math.abs(away.x - outside.x)).toBeLessThanOrEqual(40);
  expect(away.y).toBe(outside.y);
  const further = clampPan({ ...outside, y: outside.y - 400 }, outside, SHOP, SHOP_STAGE);
  expect(Math.abs(further.y - outside.y)).toBeLessThanOrEqual(400);
});

test("from Fit, a pan along one axis to its limit (down, up, left, right) always leaves a board in view; a refused move never leaves the stage empty", () => {
  const fit = fitToBoards(SHOP, SHOP_STAGE, 48, DESKTOP_FIT_MIN);
  const start = { x: fit.x, y: fit.y, k: fit.zoom };
  for (const [name, dx, dy] of [["down", 0, -40], ["up", 0, 40], ["left", 40, 0], ["right", -40, 0]] as const) {
    let v = start;
    for (let i = 0; i < 5000; i++) {
      const next = clampPan({ ...v, x: v.x + dx, y: v.y + dy }, v, SHOP, SHOP_STAGE);
      if (next.x === v.x && next.y === v.y) break;
      v = next; // crossing the gap to the far board shows none for a while: only where the pan stops must a board be in view
    }
    expect(SHOP.some(b => visible(v, b)), `${name} limit at ${v.x},${v.y}`).toBe(true);
  }
});

test("a board below and to the right does not pull a down-only pan past the boards that are in view (empty stage at the limit)", () => {
  const boards = [board("a", 0, 0, 1200, 800), board("b", 1300, 0, 1200, 800), board("c", 8000, 3000, 1200, 800)];
  const fit = fitToBoards(boards.slice(0, 2), SHOP_STAGE, 48, DESKTOP_FIT_MIN);
  const start = { x: fit.x, y: fit.y, k: fit.zoom };
  expect(boards.slice(0, 2).some(b => visible(start, b))).toBe(true);
  for (const [name, dx, dy] of [["down", 0, -40], ["up", 0, 40], ["left", 40, 0], ["right", -40, 0]] as const) {
    let v = start;
    for (let i = 0; i < 5000; i++) {
      const next = clampPan({ ...v, x: v.x + dx, y: v.y + dy }, v, boards, SHOP_STAGE);
      if (next.x === v.x && next.y === v.y) break;
      v = next;
    }
    expect(boards.some(b => visible(v, b)), `${name} limit at ${v.x},${v.y}`).toBe(true);
  }
});

test("a fit at the 25% floor starts at the top-most board, and in its row the left-most, even with an outlier far left and below", () => {
  const boards = [board("a", 0, 0, 1200, 800), board("b", 1300, 0, 1200, 800), board("c", 2600, 0, 1200, 800), board("out", -5000, 4000, 1200, 800)];
  const stage = { w: 1076, h: 790 };
  const fit = fitToBoards(boards, stage, 48, DESKTOP_FIT_MIN);
  expect(fit.zoom).toBe(DESKTOP_FIT_MIN);
  // Board a starts at the padding; the outlier is off to the left and below the stage.
  expect(fit.x).toBe(48);
  expect(fit.y).toBe(48);
  const seen = (b: BoardEntry) => fit.x + (b.x + b.w) * fit.zoom > 0 && fit.x + b.x * fit.zoom < stage.w && fit.y + (b.y + b.h) * fit.zoom > 0 && fit.y + b.y * fit.zoom < stage.h;
  expect(boards.filter(seen).map(b => b.id)).toEqual(["a", "b", "c"]);
  // Without an outlier the fit is what it was.
  expect(fitToBoards(boards.slice(0, 3), stage, 48, DESKTOP_FIT_MIN).x).toBeCloseTo(48, 1);
});
