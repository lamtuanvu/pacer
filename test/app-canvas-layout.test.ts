/** Canvas layout math: fitting, culling and placing incoming boards. */
import { expect, test } from "bun:test";
import { fitToBoards, placeIncoming, sectionTitle, visibleBoards, ZOOM_MAX, ZOOM_MIN } from "../app/src/screens/canvas/canvas-layout";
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
  const huge = fitToBoards([board("a", 0, 0, 100_000, 100_000)], { w: 1000, h: 600 });
  expect(huge.zoom).toBe(ZOOM_MIN);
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
