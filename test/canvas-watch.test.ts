import { afterEach, expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, tmpDir } from "./helpers";
import { listRevisions, openProject } from "../src/canvas/store";
import { activeCanvasWatchResources, pokeCanvas, SCAN_DEBOUNCE_MS, startCanvasWatcher, type CanvasEvent } from "../src/canvas/watch";
import { eventsSince } from "../src/api/events";

const sleep = (ms: number) => new Promise(r => setTimeout(r, ms));
const stops: (() => void)[] = [];
afterEach(() => { while (stops.length) stops.pop()!(); });

function setup() {
  const ctx = fakeCtx();
  const root = join(tmpDir(), "design", "app");
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [{ id: "a", file: "a.html", title: "A", x: 0, y: 0, w: 1, h: 1, status: "draft" }] }));
  writeFileSync(join(root, "a.html"), "<p>start</p>");
  const project = openProject(ctx, { root, repo: null, relPath: null, name: "App" });
  return { ctx, root, project };
}

async function until(check: () => boolean, ms: number): Promise<boolean> {
  const end = Date.now() + ms;
  while (Date.now() < end) { if (check()) return true; await sleep(20); }
  return check();
}

test("the debounce is 150 ms", () => {
  expect(SCAN_DEBOUNCE_MS).toBe(150);
});

test("fifty writes of five contents in one burst yield at most five revisions and one batch", async () => {
  const { ctx, root, project } = setup();
  const batches: CanvasEvent[][] = [];
  const w = startCanvasWatcher(() => ctx, events => { batches.push(events()); });
  stops.push(() => w.stop());
  expect(await until(() => batches.length > 0, 2000)).toBe(true);
  const startBatches = batches.length;
  const startRevs = listRevisions(ctx, project.id, "a.html").length;
  expect(startRevs).toBe(1);

  // All fifty writes and pokes happen in one tick: the trailing debounce sees one burst
  // however loaded the machine is, so the outcome does not depend on wall-clock timing.
  for (let i = 0; i < 50; i++) {
    writeFileSync(join(root, "a.html"), `<p>v${i % 5}</p>`);
    w.poke(project.id);
  }
  expect(await until(() => batches.length > startBatches, 5000)).toBe(true);
  // Anything a second batch would need has already happened; give it a chance to show.
  await sleep(SCAN_DEBOUNCE_MS * 2);

  const revs = listRevisions(ctx, project.id, "a.html").length - startRevs;
  expect(revs).toBeGreaterThanOrEqual(1);
  expect(revs).toBeLessThanOrEqual(5);
  expect(batches.length - startBatches).toBe(1);
  const batch = batches.at(-1)!;
  expect(batch.every(e => e.type === "entity")).toBe(true);
  expect(batch.some(e => e.data.kind === "canvas_board")).toBe(true);
});

test("a file write alone is picked up without a poke", async () => {
  const { ctx, root, project } = setup();
  const batches: CanvasEvent[][] = [];
  const w = startCanvasWatcher(() => ctx, events => { batches.push(events()); });
  stops.push(() => w.stop());
  expect(await until(() => batches.length > 0, 2000)).toBe(true);
  await sleep(SCAN_DEBOUNCE_MS * 2);
  const before = batches.length;
  writeFileSync(join(root, "a.html"), "<p>edited by an agent</p>");
  // fs.watch normally fires within the debounce; the 5 s poll is the fallback.
  expect(await until(() => batches.length > before, 7000)).toBe(true);
  expect(listRevisions(ctx, project.id, "a.html")).toHaveLength(2);
}, 10_000);

test("stop() clears every timer and watch handle, and nothing is published afterwards", async () => {
  const { ctx, root, project } = setup();
  const batches: CanvasEvent[][] = [];
  const w = startCanvasWatcher(() => ctx, events => { batches.push(events()); });
  expect(await until(() => batches.length > 0, 2000)).toBe(true);
  expect(activeCanvasWatchResources().handles).toBeGreaterThan(0);
  writeFileSync(join(root, "a.html"), "<p>pending</p>");
  w.poke(project.id);
  w.stop();
  expect(activeCanvasWatchResources()).toEqual({ timers: 0, handles: 0 });
  const after = batches.length;
  w.poke(project.id);
  await sleep(SCAN_DEBOUNCE_MS * 3);
  expect(batches.length).toBe(after);
  expect(activeCanvasWatchResources()).toEqual({ timers: 0, handles: 0 });
});

test("pokeCanvas with no running watcher scans and publishes entity events to the event stream", async () => {
  const { ctx, root, project } = setup();
  await pokeCanvas(ctx, project.id);
  const first = eventsSince(ctx, 0, 3).events;
  expect(first.some(e => e.type === "canvas_board")).toBe(true);
  expect(first.some(e => e.type === "canvas_project")).toBe(true);
  // canvas events are v3-only
  expect(eventsSince(ctx, 0, 2).events.some(e => String(e.type).startsWith("canvas_"))).toBe(false);

  const last = eventsSince(ctx, 0, 3).last;
  writeFileSync(join(root, "a.html"), "<p>changed</p>");
  await pokeCanvas(ctx, project.id);
  const next = eventsSince(ctx, last, 3).events;
  expect(next.filter(e => e.type === "canvas_board")).toHaveLength(1);
  expect(next.filter(e => e.type === "canvas_project")).toHaveLength(0);
});

test("pokeCanvas forwards to a registered watcher for the same data home", async () => {
  const { ctx, root, project } = setup();
  const batches: CanvasEvent[][] = [];
  const w = startCanvasWatcher(() => ctx, events => { batches.push(events()); });
  stops.push(() => w.stop());
  expect(await until(() => batches.length > 0, 2000)).toBe(true);
  await sleep(SCAN_DEBOUNCE_MS * 2);
  const before = batches.length;
  writeFileSync(join(root, "a.html"), "<p>poked</p>");
  await pokeCanvas(ctx, project.id);
  expect(await until(() => batches.length > before, 2000)).toBe(true);
  // The watcher's publish received the events; pokeCanvas did not scan and publish itself.
  expect(eventsSince(ctx, 0, 3).events.some(e => String(e.type).startsWith("canvas_"))).toBe(false);
});

test("a failed publish loses nothing: the next scan re-emits the change", async () => {
  const { ctx, root, project } = setup();
  const batches: CanvasEvent[][] = [];
  let fail = false;
  const w = startCanvasWatcher(() => ctx, events => {
    if (fail) { fail = false; throw new Error("outbox locked"); }
    batches.push(events());
  });
  stops.push(() => w.stop());
  expect(await until(() => batches.length > 0, 2000)).toBe(true);
  await sleep(SCAN_DEBOUNCE_MS * 2);
  const before = batches.length;
  fail = true;
  writeFileSync(join(root, "a.html"), "<p>lost?</p>");
  w.poke(project.id);
  expect(await until(() => !fail, 2000)).toBe(true);
  await sleep(SCAN_DEBOUNCE_MS * 2);
  const delivered = batches.length;
  // No file change since: only the undelivered diff makes this poke publish.
  w.poke(project.id);
  expect(await until(() => batches.length > delivered, 2000)).toBe(true);
  const again = batches.slice(before).flat();
  expect(again.some(e => e.data.kind === "canvas_board" && (e.data.value as { hash?: string })?.hash === listRevisions(ctx, project.id, "a.html").at(-1)!.hash)).toBe(true);
});

test("a publish report with errors counts as a failure too", async () => {
  const { ctx, project } = setup();
  const batches: CanvasEvent[][] = [];
  let calls = 0;
  const w = startCanvasWatcher(() => ctx, async events => {
    calls++;
    if (calls === 1) return { seq: 0, transports: [], errors: ["outbox: timeout"] };
    batches.push(events());
    return { seq: 1, transports: ["outbox"], errors: [] };
  });
  stops.push(() => w.stop());
  expect(await until(() => calls === 1, 2000)).toBe(true);
  await sleep(SCAN_DEBOUNCE_MS);
  w.poke(project.id);
  expect(await until(() => batches.length === 1, 2000)).toBe(true);
  expect(batches[0]!.some(e => e.data.kind === "canvas_board")).toBe(true);
});
