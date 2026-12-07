/** DOM tests for the Canvas screen (boards 29 and 29b): live previews, states, accessible names and keyboard pan and zoom. */
import { afterEach, beforeEach, expect, test } from "bun:test";
import { act } from "preact/test-utils";
import { renderToString } from "preact-render-to-string";
import { initialState, type StoreState } from "../app/src/data/store";
import { TaskContext } from "../app/src/screens/task-shared";
import { CanvasPage } from "../app/src/screens/canvas/CanvasPage";
import { Rail } from "../app/src/shell/Rail";
import { resolveRoute, type Route } from "../app/src/router";
import { PAN_STEP } from "../app/src/screens/runs/live-board-view";
import type { ApiEvent } from "../src/api/protocol";
import { domText, installDom, mount, tick, until, unmount, type TestDom } from "./app-setup-health-dom";
import { boardState, fakeClient, PROJECT_ID, projectState, type Handler } from "./app-canvas-fixtures";

const query = { repo: null, scope: null };
const CANVAS_OPS = ["canvas.project.list", "canvas.project.open", "canvas.project.get", "canvas.board.set", "canvas.board.revisions", "canvas.board.restore"];

type Node = { childNodes?: Node[]; nodeType: number; tagName?: string; data?: string; attrs?: Record<string, string>; style?: Record<string, unknown>; l?: Record<string, (e: unknown) => void>; _listeners?: Record<string, (e: unknown) => void>; getAttribute?: (n: string) => string | null };
const all = (root: unknown): Node[] => {
  const out: Node[] = [];
  const walk = (n: Node) => { if (n.nodeType === 1) out.push(n); for (const c of n.childNodes ?? []) walk(c); };
  walk(root as Node);
  return out;
};
const text = (n: Node): string => n.nodeType === 3 ? String(n.data ?? "") : (n.childNodes ?? []).map(text).join("");
const attr = (n: Node, name: string) => n.getAttribute?.(name) ?? null;
const must = <T,>(n: T | undefined, what: string): T => { if (!n) throw new Error(`missing ${what}`); return n; };
function fire(node: Node, type: string, props: Record<string, unknown> = {}) {
  const ev = { type, bubbles: true, cancelable: true, defaultPrevented: false, target: node, currentTarget: node, preventDefault() { ev.defaultPrevented = true; }, stopPropagation() {}, ...props };
  const slots = node.l ?? {};
  const key = Object.keys(slots).find(k => k.toLowerCase() === `${type}false` || k.toLowerCase() === `${type}true` || k.toLowerCase() === type);
  const handler = key ? slots[key] : node._listeners?.[type];
  if (!handler) throw new Error(`no ${type} handler on <${node.tagName}>`);
  handler.call(node, ev);
  return ev;
}
const iframes = (root: unknown) => all(root).filter(n => n.tagName === "iframe");
const stage = (root: unknown) => must(all(root).find(n => attr(n, "data-stage") !== null), "stage");
const world = (root: unknown) => must(all(root).find(n => attr(n, "data-world") !== null), "world");
/** The camera: the world layer's offset, and the zoom every preview frame is scaled by. */
function camera(root: unknown) {
  const m = /translate\(([-\d.]+)px, ([-\d.]+)px\)/.exec(String(world(root).style?.transform ?? ""));
  if (!m) throw new Error(`no transform: ${String(world(root).style?.transform)}`);
  const k = /scale\(([-\d.]+)\)/.exec(String(must(iframes(root)[0], "a frame").style?.transform ?? ""));
  return { x: Number(m[1]), y: Number(m[2]), k: Number(k?.[1]) };
}
const boardEl = (root: unknown, key: string) => must(all(root).find(n => attr(n, "data-board") === key), `board ${key}`);

function stateWith(extra: Partial<StoreState> = {}): StoreState {
  const base = initialState();
  return { ...base, connected: true, snapshot: { seq: 1, at: 1000, tasks: [] } as never, features: { ...base.features, ops: new Set(CANVAS_OPS) }, ...extra };
}

let dom: TestDom | null = null;
/** The selection strips measure themselves; the test DOM has no layout, so these are inert stand-ins. */
const g = globalThis as Record<string, unknown>;
const previous = { ResizeObserver: g.ResizeObserver, cancelAnimationFrame: g.cancelAnimationFrame };
beforeEach(() => {
  g.ResizeObserver = class { observe() {} unobserve() {} disconnect() {} };
  g.cancelAnimationFrame = (id: number) => clearTimeout(id);
});
afterEach(async () => {
  if (dom) { await unmount(dom); dom.restore(); dom = null; }
  for (const [key, value] of Object.entries(previous)) { if (value === undefined) delete g[key]; else g[key] = value; }
});

async function open(handlers: Record<string, Handler>, props: { projectId?: string; board?: string } = { projectId: PROJECT_ID }, state = stateWith()) {
  dom = installDom();
  const fake = fakeClient({ "canvas.project.list": () => ({ projects: [] }), "canvas.board.revisions": () => ({ revisions: [] }), ...handlers });
  const render = (s: StoreState) => <TaskContext.Provider value={{ state: s, api: fake.client as never }}><CanvasPage projectId={props.projectId} board={props.board} query={query} /></TaskContext.Provider>;
  await mount(dom, render(state));
  await until(() => /Boards|No canvas project open|could not/i.test(domText(dom!.container as never)), 3000);
  await act(async () => { await tick(); });
  return { ...fake, container: dom.container as unknown, rerender: (s: StoreState) => mount(dom!, render(s)) };
}

/** Two boards near the origin and one far to the right: the far one stays outside the fitted view. */
const spread = () => projectState({ boards: [
  boardState("sign-in-a", { title: "Sign in · A", status: "ready" }),
  boardState("pricing", { title: "Pricing", x: 1280, status: "approved" }),
  boardState("far", { title: "Far away", x: 60_000 }),
] });

test("each visible board renders a sandboxed, no-referrer iframe under preview_base titled with the board", async () => {
  const { container } = await open({ "canvas.project.get": () => spread() });
  const frames = iframes(container);
  expect(frames.map(f => attr(f, "title"))).toEqual(["Sign in · A", "Pricing"]);
  for (const f of frames) {
    expect(attr(f, "sandbox")).toBe("allow-scripts");
    expect(attr(f, "referrerpolicy")).toBe("no-referrer");
    expect(attr(f, "loading")).toBe("lazy");
    expect(attr(f, "src")!.startsWith("/canvas-preview/tok/")).toBe(true);
  }
  expect(attr(frames[0]!, "src")).toBe("/canvas-preview/tok/base/sign-in-a.html");
});

test("a board outside the viewport renders a placeholder, not an iframe", async () => {
  const { container } = await open({ "canvas.project.get": () => spread() });
  const far = boardEl(container, "base/far");
  expect(all(far).some(n => n.tagName === "iframe")).toBe(false);
  expect(all(far).some(n => attr(n, "data-placeholder") !== null)).toBe(true);
  // Its name and status are still there for keyboard and screen reader users.
  expect(text(far)).toContain("Far away");
});

test("an incoming board shows its agent and Incoming in text, not by colour alone", async () => {
  const { container } = await open({ "canvas.project.get": () => projectState({ boards: [
    boardState("sign-in-a", { title: "Sign in · A", status: "ready" }),
    boardState("sign-in-b", { title: "Sign in · B", view: "task:t-1205", incoming: true, author: "codex", variantOf: "sign-in-a" }),
  ] }) });
  const incoming = boardEl(container, "task:t-1205/sign-in-b");
  expect(text(incoming)).toContain("Incoming");
  expect(text(incoming)).toContain("Codex");
  expect(attr(incoming, "aria-label")).toContain("incoming from Codex");
  // The side panel lists it with the same words.
  expect(domText(container as never)).toMatch(/Incoming · Codex/);
});

test("a board with a problem shows the problem in words", async () => {
  const { container } = await open({ "canvas.project.get": () => projectState({ boards: [
    boardState("onboarding", { title: "Onboarding", hash: null, problem: "missing_file" }),
    boardState("checkout", { title: "Checkout", x: 1280, hash: null, problem: "too_large" }),
  ] }) });
  expect(iframes(container)).toEqual([]);
  expect(text(boardEl(container, "base/onboarding"))).toContain("File missing");
  expect(text(boardEl(container, "base/onboarding"))).toContain("onboarding.html");
  expect(text(boardEl(container, "base/checkout"))).toContain("Too large to preview");
});

test("an index error shows the banner with the error", async () => {
  const { container } = await open({ "canvas.project.get": () => projectState({ indexError: "Unexpected token } at line 42, column 3" }) });
  const banner = must(all(container).find(n => attr(n, "data-index-error") !== null), "banner");
  expect(text(banner)).toContain("canvas.json could not be read");
  expect(text(banner)).toContain("Unexpected token } at line 42, column 3");
  // The last good boards stay on screen.
  expect(iframes(container).length).toBe(2);
});

test("a missing view says so and offers to open the folder again", async () => {
  const { container } = await open({ "canvas.project.get": () => projectState({ viewState: "missing" }) });
  expect(domText(container as never)).toContain("This view's folder is missing");
});

test("the empty state names pacer canvas create", async () => {
  const { container } = await open({}, {});
  const t = domText(container as never);
  expect(t).toContain("No canvas project open");
  expect(t).toContain("pacer canvas create");
});

test("every control has an accessible name", async () => {
  const { container } = await open({ "canvas.project.get": () => spread() });
  const controls = all(container).filter(n => ["button", "a", "input", "select", "textarea", "iframe"].includes(n.tagName ?? "") || ["radio", "option", "tab", "checkbox"].includes(attr(n, "role") ?? ""));
  expect(controls.length).toBeGreaterThan(10);
  for (const c of controls) {
    const name = attr(c, "aria-label") ?? attr(c, "aria-labelledby") ?? attr(c, "title") ?? text(c).trim();
    expect({ tag: c.tagName, name: name ?? "" }).not.toEqual({ tag: c.tagName, name: "" });
  }
  // The stage itself is named and says how to use it.
  expect(attr(stage(container), "aria-label")).toMatch(/Arrow keys pan/);
});

test("the rail's Canvas entry carries aria-current on the canvas route", () => {
  const html = renderToString(<TaskContext.Provider value={{ state: stateWith(), api: {} as never }}>
    <Rail route={resolveRoute("#/canvas/cnv_abcdefghij") as Route} counts={null} />
  </TaskContext.Provider>);
  const link = html.match(/<a[^>]*aria-label="Canvas"[^>]*>/)?.[0] ?? "";
  expect(link).toContain('aria-current="page"');
  const other = renderToString(<TaskContext.Provider value={{ state: stateWith(), api: {} as never }}>
    <Rail route={resolveRoute("#/runs") as Route} counts={null} />
  </TaskContext.Provider>).match(/<a[^>]*aria-label="Canvas"[^>]*>/)?.[0] ?? "";
  expect(other).not.toContain("aria-current");
});

test("arrow keys pan, + and - zoom, 0 fits", async () => {
  const { container } = await open({ "canvas.project.get": () => spread() });
  const fitted = camera(container);
  await act(async () => { fire(stage(container), "keydown", { key: "ArrowRight" }); });
  expect(camera(container)).toEqual({ ...fitted, x: fitted.x - PAN_STEP });
  await act(async () => { fire(stage(container), "keydown", { key: "ArrowDown" }); });
  expect(camera(container).y).toBe(fitted.y - PAN_STEP);
  await act(async () => { fire(stage(container), "keydown", { key: "+" }); });
  expect(camera(container).k).toBeGreaterThan(fitted.k);
  await act(async () => { fire(stage(container), "keydown", { key: "-" }); fire(stage(container), "keydown", { key: "-" }); });
  expect(camera(container).k).toBeLessThan(fitted.k + 1e-9);
  await act(async () => { fire(stage(container), "keydown", { key: "0" }); });
  expect(camera(container)).toEqual(fitted);
  expect(domText(container as never)).toContain(`${Math.round(fitted.k * 100)}%`);
});

test("choosing a status writes it with the project revision", async () => {
  const { container, calls } = await open({
    "canvas.project.get": () => spread(),
    "canvas.board.set": () => { const { preview_base: _p, ...s } = spread(); return s; },
  }, { projectId: PROJECT_ID, board: "sign-in-a" });
  const approve = must(all(container).find(n => n.tagName === "button" && text(n).trim() === "Approved"), "Approved");
  await act(async () => { fire(approve, "click"); await tick(); });
  expect(calls.find(c => c.op === "canvas.board.set")?.params).toEqual({ id: PROJECT_ID, board: "sign-in-a", expect_rev: 3, status: "approved" });
});

test("a live canvas_board event updates the board on screen", async () => {
  const { container, rerender } = await open({ "canvas.project.get": () => spread() });
  const event: ApiEvent = { seq: 5, at: 1, type: "canvas_board", data: { projectId: PROJECT_ID, ...boardState("pricing", { title: "Pricing v2", x: 1280, hash: "c".repeat(64) }) } };
  await act(async () => { await rerender(stateWith({ canvas: [event] })); await tick(); });
  expect(iframes(container).map(f => attr(f, "title"))).toEqual(["Sign in · A", "Pricing v2"]);
});
