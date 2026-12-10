/** DOM tests for the Canvas screen (boards 29 and 29b): live previews, states, accessible names and keyboard pan and zoom. */
import { afterEach, beforeEach, expect, test } from "bun:test";
import { act } from "preact/test-utils";
import { renderToString } from "preact-render-to-string";
import { initialState, type StoreState } from "../app/src/data/store";
import { TaskContext } from "../app/src/screens/task-shared";
import { CanvasPage } from "../app/src/screens/canvas/CanvasPage";
import { Rail } from "../app/src/shell/Rail";
import { pageOwnsTitle, resolveRoute, type Route } from "../app/src/router";
import { generateTokensCss, readTokens } from "../app/tokens-gen";
import { SECTION_LABEL_ROOM } from "../app/src/screens/canvas/canvas-layout";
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
  // Read the zoom from where the board at index x=1280 sits: its frame can be culled when the view is far out.
  const at = /translate\(([-\d.e]+)px/.exec(String(boardEl(root, "base/pricing").style?.transform ?? ""));
  return { x: Number(m[1]), y: Number(m[2]), k: Number(at?.[1]) / 1280 };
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

async function open(handlers: Record<string, Handler>, props: { projectId?: string; board?: string } = { projectId: PROJECT_ID }, state = stateWith(), narrow = false, appDark = false) {
  dom = installDom();
  if (appDark) (globalThis as unknown as { window: Record<string, unknown> }).window.matchMedia = (q: string) => ({ matches: /dark/.test(q), addEventListener() {}, removeEventListener() {} });
  if (narrow) (globalThis as unknown as { window: Record<string, unknown> }).window.matchMedia = (q: string) => ({ matches: /<=|max-width/.test(q), addEventListener() {}, removeEventListener() {} });
  const fake = fakeClient({ "canvas.project.list": () => ({ projects: [] }), "canvas.board.revisions": () => ({ revisions: [] }), ...handlers });
  const render = (s: StoreState) => <TaskContext.Provider value={{ state: s, api: fake.client as never }}><CanvasPage projectId={props.projectId} board={props.board} query={query} /></TaskContext.Provider>;
  await mount(dom, render(state));
  await until(() => /Boards|Agents draw screen designs here|could not/i.test(domText(dom!.container as never)), 3000);
  await act(async () => { await tick(); });
  return { ...fake, container: dom.container as unknown, rerender: (s: StoreState) => mount(dom!, render(s)) };
}

/** Two boards near the origin and one far to the right: the far one stays outside the fitted view. */
const spread = () => projectState({ boards: [
  boardState("sign-in-a", { title: "Sign in · A", status: "ready" }),
  boardState("pricing", { title: "Pricing", x: 1280, status: "approved" }),
  boardState("far", { title: "Far away", x: 1_000_000 }),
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
  const pick = must(all(incoming).find(n => n.tagName === "button" && attr(n, "aria-pressed") !== null), "board button");
  expect(attr(pick, "aria-label")).toContain("incoming from Codex");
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

test("an unreadable index with no boards does not claim a last good version", async () => {
  const { container } = await open({ "canvas.project.get": () => projectState({ boards: [], indexError: "unsupported canvas index version 3; expected 1" }) });
  const banner = must(all(container).find(n => attr(n, "data-index-error") !== null), "banner");
  expect(text(banner)).toContain("canvas.json could not be read");
  expect(text(banner)).not.toContain("last good version");
  // The empty state does not promise boards from an agent: the file must be fixed first.
  expect(domText(container as never)).toContain("can't be read, so no boards are listed");
  expect(domText(container as never)).not.toContain("as soon as an agent adds them");
});

test("a missing view says so and offers to open the folder again", async () => {
  const { container } = await open({ "canvas.project.get": () => projectState({ viewState: "missing" }) });
  expect(domText(container as never)).toContain("This view's folder is missing");
});

test("the empty state names no terminal command, and neither does the project picker", async () => {
  const { container } = await open({}, {});
  const t = domText(container as never);
  expect(t).toContain("Agents draw screen designs here");
  expect(t).not.toMatch(/pacer canvas|canvas\.json/);
  await act(async () => { fire(button(container, /^Project: none open/), "click"); await tick(); });
  expect(domText(container as never)).not.toContain("pacer canvas create");
  expect(domText(container as never)).toContain("Open a design folder…");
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

const button = (root: unknown, name: string | RegExp) => must(all(root).find(n => n.tagName === "button" && (typeof name === "string"
  ? (attr(n, "aria-label") ?? text(n).trim()) === name : name.test(attr(n, "aria-label") ?? text(n).trim()))), `button ${String(name)}`);

test("the board is a toggle button that reports its selection", async () => {
  const { container } = await open({ "canvas.project.get": () => spread() });
  const pick = button(boardEl(container, "base/pricing"), /^Pricing/);
  expect(attr(pick, "aria-pressed")).toBe("false");
  await act(async () => { fire(pick, "click"); await tick(); });
  expect(attr(button(boardEl(container, "base/pricing"), /^Pricing/), "aria-pressed")).toBe("true");
  // The side panel rows are toggle buttons too, not listbox options.
  expect(all(container).some(n => attr(n, "role") === "listbox" || attr(n, "role") === "option")).toBe(false);
  expect(attr(must(all(container).find(n => n.tagName === "button" && attr(n, "aria-pressed") === "true" && /pricing\.html/.test(text(n))), "Pricing row"), "aria-pressed")).toBe("true");
});

test("the canvas theme stays as chosen whatever the app's theme is", async () => {
  const { container } = await open({ "canvas.project.get": () => spread() });
  const root = (globalThis as unknown as { document: { documentElement: { setAttribute(n: string, v: string): void } } }).document.documentElement;
  root.setAttribute("data-theme", "dark");
  expect(attr(stage(container), "data-theme")).toBe("light");
  await act(async () => { fire(button(container, "Dark"), "click"); await tick(); });
  expect(attr(stage(container), "data-theme")).toBe("dark");
  await act(async () => { fire(button(container, "Light"), "click"); await tick(); });
  expect(attr(stage(container), "data-theme")).toBe("light");
  // The token sets apply to any element that carries data-theme, so the stage's attribute wins over the root's.
  const css = generateTokensCss(readTokens("app/src/ds"));
  expect(css).toContain('\n[data-theme="dark"] {');
  expect(css).toContain(':root [data-theme="light"] {');
});

test("canvas_project events update the empty screen's project list live", async () => {
  const { container, rerender } = await open({}, {});
  expect(domText(container as never)).not.toContain("Pricing pages");
  const opened: ApiEvent = { seq: 4, at: 1, type: "canvas_project", data: { kind: "canvas_project", id: "cnv_pricingpage", value: { id: "cnv_pricingpage", name: "Pricing pages", root: "/tmp/p", rev: 1, index_error: null, boards: 2, views: [] } } };
  await act(async () => { await rerender(stateWith({ canvas: [opened] })); await tick(); });
  expect(domText(container as never)).toContain("Pricing pages2 boards");
  const closed: ApiEvent = { seq: 5, at: 1, type: "canvas_project", data: { kind: "canvas_project", id: "cnv_pricingpage", removed: true } };
  await act(async () => { await rerender(stateWith({ canvas: [opened, closed] })); await tick(); });
  expect(domText(container as never)).not.toContain("Pricing pages");
});

test("a failed project list says so instead of claiming no projects are open", async () => {
  const { container } = await open({ "canvas.project.list": () => { throw new Error("service is restarting"); } }, {});
  expect(domText(container as never)).toContain("Your projects could not be listed");
  // A list that failed does not claim there are none.
  expect(domText(container as never)).not.toContain("Projects you start will be listed here.");
  await act(async () => { fire(button(container, /^Project: none open/), "click"); await tick(); });
  const t = domText(container as never);
  expect(t).toContain("Projects could not be listed: service is restarting");
  expect(t).not.toContain("No projects are open yet.");
});

test("a resized stage re-culls the frames", async () => {
  const observed: (() => void)[] = [];
  g.ResizeObserver = class { constructor(cb: () => void) { observed.push(cb); } observe() {} unobserve() {} disconnect() {} };
  const { container } = await open({ "canvas.project.get": () => spread() });
  expect(iframes(container).length).toBe(2);
  // The window grows wide enough to show the far board at the current zoom.
  (stage(container) as unknown as { getBoundingClientRect: () => unknown }).getBoundingClientRect = () => ({ left: 0, top: 0, width: 1_000_000, height: 800 });
  await act(async () => { for (const cb of observed) cb(); await tick(); });
  expect(iframes(container).length).toBe(3);
});

test("the viewport toggle and the frame width agree with the board's own viewport", async () => {
  const { container } = await open({ "canvas.project.get": () => projectState({ boards: [boardState("sign-in-a", { title: "Sign in · A", viewport: "phone", w: 390 })] }) },
    { projectId: PROJECT_ID, board: "sign-in-a" });
  expect(attr(must(iframes(container)[0], "frame"), "width")).toBe("375");
  expect(attr(button(container, "Phone"), "aria-pressed")).toBe("true");
  await act(async () => { fire(button(container, "Tablet"), "click"); await tick(); });
  expect(attr(must(iframes(container)[0], "frame"), "width")).toBe("768");
});

test("only the page has an h1 on the canvas route", () => {
  expect(pageOwnsTitle(resolveRoute("#/canvas") as Route)).toBe(true);
  expect(pageOwnsTitle(resolveRoute("#/canvas/cnv_abcdefghij/sign-in-a") as Route)).toBe(true);
});

const REVS = [
  { projectId: PROJECT_ID, view: "base", file: "sign-in-a.html", hash: "1".repeat(64), author: "file", at: Date.now() - 3_600_000 },
  { projectId: PROJECT_ID, view: "base", file: "sign-in-a.html", hash: "2".repeat(64), author: "codex", at: Date.now() - 600_000 },
  { projectId: PROJECT_ID, view: "base", file: "sign-in-a.html", hash: "1".repeat(64), author: "restore", at: Date.now() - 240_000 },
];

test("the selected board says when it last changed and who changed it; a restore names its revision", async () => {
  const revs = [REVS[0]!, { ...REVS[1]!, at: Date.now() - 240_000 }];
  const first = await open({ "canvas.project.get": () => spread(), "canvas.board.revisions": () => ({ revisions: revs }) }, { projectId: PROJECT_ID, board: "sign-in-a" });
  await until(() => domText(first.container as never).includes("Last change"), 3000);
  expect(domText(first.container as never)).toMatch(/Last change 4m ago by Codex/);
  await unmount(dom!); dom!.restore(); dom = null;
  const { container } = await open({ "canvas.project.get": () => spread(), "canvas.board.revisions": () => ({ revisions: REVS }) }, { projectId: PROJECT_ID, board: "sign-in-a" });
  await until(() => domText(container as never).includes("3 revisions"), 3000);
  await act(async () => { fire(button(container, /^Revisions/), "click"); await tick(); });
  expect(domText(container as never)).toContain("Restored from revision 1");
});

test("closing a compare returns focus to Compare selected", async () => {
  const { container } = await open({ "canvas.project.get": () => spread(), "canvas.board.revisions": () => ({ revisions: REVS }) }, { projectId: PROJECT_ID, board: "sign-in-a" });
  await until(() => domText(container as never).includes("3 revisions"), 3000);
  await act(async () => { fire(button(container, /^Revisions/), "click"); await tick(); });
  const boxes = all(container).filter(n => n.tagName === "input" && attr(n, "type") === "checkbox");
  await act(async () => { fire(boxes[0]!, "change"); fire(boxes[1]!, "change"); await tick(); });
  await act(async () => { fire(button(container, "Compare selected"), "click"); await tick(); });
  expect(domText(container as never)).toContain("comparing revision");
  await act(async () => { fire(button(container, "Close compare"), "click"); await tick(); });
  const doc = (globalThis as unknown as { document: { activeElement: unknown } }).document;
  expect(doc.activeElement).toBe(button(container, "Compare selected"));
});

test("a compare names when each revision was made as the app writes times everywhere (UI-17), not as a locale date string", async () => {
  const { container } = await open({ "canvas.project.get": () => spread(), "canvas.board.revisions": () => ({ revisions: REVS }) }, { projectId: PROJECT_ID, board: "sign-in-a" });
  await until(() => domText(container as never).includes("3 revisions"), 3000);
  await act(async () => { fire(button(container, /^Revisions/), "click"); await tick(); });
  const boxes = all(container).filter(n => n.tagName === "input" && attr(n, "type") === "checkbox");
  await act(async () => { fire(boxes[0]!, "change"); fire(boxes[1]!, "change"); await tick(); });
  await act(async () => { fire(button(container, "Compare selected"), "click"); await tick(); });
  const captions = all(container).filter(n => /cv-compare__caption/.test(attr(n, "class") ?? "")).map(text);
  expect(captions.length).toBe(2);
  for (const c of captions) { expect(c).not.toMatch(/\d+\/\d+\/\d+|AM|PM/); expect(c).toMatch(/\d{2}:\d{2}|Yesterday|\d{1,2} \w{3}/); }
});

test("section labels use the index's titles and count the incoming boards with them; the toolbar names the branch", async () => {
  const { container } = await open({ "canvas.project.get": () => projectState({ branch: "design/signup", sections: [{ id: "sign-in", title: "Sign in" }], boards: [
    boardState("sign-in-a", { title: "Sign in · A", section: "sign-in" }),
    boardState("sign-in-a", { title: "Sign in · A", section: "sign-in", view: "task:t-1", incoming: true, author: "codex" }),
  ] }) });
  const label = must(all(container).find(n => /cv-section__label/.test(attr(n, "class") ?? "")), "section label");
  expect(text(label)).toBe("Sign in · 2 boards");
  expect(domText(container as never)).toContain("design/signup");
});

test("on a phone the top row gets section-label room only when it starts a section", async () => {
  const fitted = async (sections: { top?: string; second?: string }) => {
    const boards = [boardState("a", { title: "A", y: 0, ...(sections.top ? { section: sections.top } : {}) }), boardState("b", { title: "B", y: 1000, ...(sections.second ? { section: sections.second } : {}) })];
    const { container } = await open({ "canvas.project.get": () => projectState({ boards, sections: [{ id: "s1", title: "One" }] }) }, { projectId: PROJECT_ID }, stateWith(), true);
    const cam = Number(/, ([-\d.]+)px\)/.exec(String(world(container).style?.transform))?.[1]);
    await unmount(dom!); dom!.restore(); dom = null;
    return cam;
  };
  const none = await fitted({}), onSecond = await fitted({ second: "s1" }), onFirst = await fitted({ top: "s1" });
  // The camera's vertical offset is the label room plus the fit's padding: a section on row 2 adds none, one on row 1 adds SECTION_LABEL_ROOM.
  expect(Math.abs(onSecond - none)).toBeLessThan(1);
  expect(Math.round(onFirst - none)).toBe(SECTION_LABEL_ROOM);
});

const phoneObs: (() => void)[] = [];
/** A phone stage 375 px wide (the test DOM has no layout), then Fit width from the View menu. */
async function fitWidth(container: unknown, width = 375) {
  (stage(container) as unknown as { getBoundingClientRect: () => unknown }).getBoundingClientRect = () => ({ left: 0, top: 0, width, height: 292 });
  await act(async () => { for (const cb of phoneObs) cb(); await tick(); });
  await act(async () => { fire(button(container, "View"), "click"); await tick(); });
  await act(async () => { fire(button(container, "Fit width (0)"), "click"); await tick(); });
}
const chip = (container: unknown) => all(container).map(text).find(t => /scroll sideways/.test(t) && t.length < 60);

test("on a phone Fit width fills the stage with the widest row (351 of 375 px), and a row that fits has no sideways chip", async () => {
  const boards = [boardState("a", { title: "A", x: 0, y: 0, w: 1000, h: 700 }), boardState("b", { title: "B", x: 0, y: 900, w: 390, h: 800 }), boardState("c", { title: "C", x: 470, y: 900, w: 390, h: 800 })];
  phoneObs.length = 0;
  g.ResizeObserver = class { constructor(cb: () => void) { phoneObs.push(cb); } observe() {} unobserve() {} disconnect() {} };
  const { container } = await open({ "canvas.project.get": () => projectState({ boards }) }, { projectId: PROJECT_ID }, stateWith(), true);
  await fitWidth(container);
  // Board c sits at x = 470 board px: its screen offset is 470 * zoom.
  const k = Number(/translate\(([-\d.e]+)px/.exec(String(boardEl(container, "base/c").style?.transform))?.[1]) / 470;
  expect(k).toBeCloseTo(351 / 1000, 3);
  expect(chip(container)).toBeUndefined();
  // The View menu reads the percent, offers Fit width and says what it does.
  expect(domText(container as never)).toContain("fills the screen with the widest row; never below 30%");
  expect(domText(container as never)).toContain("30%");
});

test("on a phone a row too wide at 30% pans sideways: the chip names the board and follows the pan; desktop has no chip", async () => {
  const boards = [0, 1, 2, 3].map(i => boardState(`w${i}`, { title: `W${i}`, x: i * 1250, y: 0, w: 1170, h: 780 }));
  phoneObs.length = 0;
  g.ResizeObserver = class { constructor(cb: () => void) { phoneObs.push(cb); } observe() {} unobserve() {} disconnect() {} };
  const { container } = await open({ "canvas.project.get": () => projectState({ boards }) }, { projectId: PROJECT_ID }, stateWith(), true);
  await fitWidth(container);
  expect(chip(container)).toBe("Board 1 of 4 · scroll sideways");
  // Fit says what it did on a phone; the board in the middle is said politely only once the person pans, not after a Fit.
  const said = () => all(container).filter(n => attr(n, "role") === "status").map(text);
  expect(said()).toContain("Fitted to the width; scroll down for more rows");
  expect(said().some(t => /^Board \d/.test(t))).toBe(false);
  expect(all(container).some(n => /cv-fade--right/.test(attr(n, "class") ?? ""))).toBe(true);
  expect(all(container).some(n => /cv-fade--left/.test(attr(n, "class") ?? ""))).toBe(false);
  for (let i = 0; i < 10; i++) await act(async () => { fire(stage(container), "keydown", { key: "ArrowRight" }); });
  expect(chip(container)).toBe("Board 2 of 4 · scroll sideways");
  expect(said()).toContain("Board 2 of 4");
  expect(all(container).some(n => /cv-fade--left/.test(attr(n, "class") ?? ""))).toBe(true);
  for (let i = 0; i < 10; i++) await act(async () => { fire(stage(container), "keydown", { key: "ArrowLeft" }); });
  expect(said()).toContain("Board 1 of 4");
  // A Fit from board 2 back to board 1 is said by the Fit message alone.
  for (let i = 0; i < 10; i++) await act(async () => { fire(stage(container), "keydown", { key: "ArrowRight" }); });
  await act(async () => { fire(stage(container), "keydown", { key: "0" }); await tick(); });
  expect(chip(container)).toBe("Board 1 of 4 · scroll sideways");
  expect(said().some(t => /^Board \d/.test(t))).toBe(false);
  await unmount(dom!); dom!.restore(); dom = null;
  const desktop = await open({ "canvas.project.get": () => projectState({ boards }) });
  expect(chip(desktop.container)).toBeUndefined();
});

test("a drag that starts on a board pans after 4 px; a click without movement selects it", async () => {
  const { container } = await open({ "canvas.project.get": () => spread() });
  const board = boardEl(container, "base/pricing");
  const onBoard = { closest: (sel: string) => sel === "[data-board]" ? board : null };
  const fitted = camera(container);
  await act(async () => {
    fire(stage(container), "pointerdown", { target: onBoard, button: 0, pointerId: 1, clientX: 100, clientY: 100 });
    fire(stage(container), "pointermove", { pointerId: 1, clientX: 102, clientY: 101 });
  });
  expect(camera(container)).toEqual(fitted);
  await act(async () => { fire(stage(container), "pointermove", { pointerId: 1, clientX: 80, clientY: 100 }); });
  expect(camera(container).x).toBe(fitted.x - 20);
  await act(async () => { fire(stage(container), "pointerup", { pointerId: 1 }); });
  // The click that ends the pan does not select the board.
  let stopped = false;
  fire(stage(container), "click", { stopPropagation() { stopped = true; } });
  expect(stopped).toBe(true);
  // A press and release without movement leaves the click to the board.
  await act(async () => {
    fire(stage(container), "pointerdown", { target: onBoard, button: 0, pointerId: 2, clientX: 100, clientY: 100 });
    fire(stage(container), "pointerup", { pointerId: 2 });
  });
  let swallowed = false;
  fire(stage(container), "click", { stopPropagation() { swallowed = true; } });
  expect(swallowed).toBe(false);
  await act(async () => { fire(board, "click"); await tick(); });
  expect(attr(button(boardEl(container, "base/pricing"), /^Pricing/), "aria-pressed")).toBe("true");
});

test("a preview frame remounts on a new hash and not when the board moves", async () => {
  const { container, rerender } = await open({ "canvas.project.get": () => spread() });
  const before = iframes(container)[1];
  const moved: ApiEvent = { seq: 6, at: 1, type: "canvas_board", data: { projectId: PROJECT_ID, ...boardState("pricing", { title: "Pricing", x: 1300, y: 10, status: "approved" }) } };
  await act(async () => { await rerender(stateWith({ canvas: [moved] })); await tick(); });
  expect(iframes(container)[1]).toBe(before);
  const edited: ApiEvent = { seq: 7, at: 1, type: "canvas_board", data: { projectId: PROJECT_ID, ...boardState("pricing", { title: "Pricing", x: 1300, y: 10, status: "approved", hash: "d".repeat(64) }) } };
  await act(async () => { await rerender(stateWith({ canvas: [moved, edited] })); await tick(); });
  expect(iframes(container)[1]).not.toBe(before);
  expect(attr(must(iframes(container)[1], "frame"), "title")).toBe("Pricing");
});

test("a restore names the latest earlier revision with the same content, in any list order", async () => {
  const { restoredFrom } = await import("../app/src/screens/canvas/SidePanel");
  const rev = (n: number, hash: string, author = "codex") => ({ projectId: PROJECT_ID, view: "base", file: "a.html", hash, author, at: n, n });
  const list = [rev(1, "x"), rev(2, "y"), rev(3, "x"), rev(4, "z"), rev(5, "x", "restore")];
  expect(restoredFrom(list[4]!, list)).toBe(3);
  expect(restoredFrom(list[4]!, [...list].reverse())).toBe(3);
  expect(restoredFrom(list[1]!, list)).toBeNull();
});

const stageTheme = (container: unknown) => attr(stage(container), "data-theme");
const mediaOf = (dark: boolean) => (q: string) => ({ matches: /dark/.test(q) ? dark : false, addEventListener() {}, removeEventListener() {} });

test("the preview theme starts as the app's own, and what the person chose for the project wins", async () => {
  const w = () => (globalThis as unknown as { window: Record<string, unknown> }).window;
  const dark = await open({ "canvas.project.get": () => spread() });
  expect(stageTheme(dark.container)).toBe("light");
  await unmount(dom!); dom!.restore(); dom = null;
  const d2 = await open({ "canvas.project.get": () => spread() }, { projectId: PROJECT_ID }, stateWith(), false, true);
  expect(stageTheme(d2.container)).toBe("dark");
  // The person picks Light: it holds although the app is dark.
  await act(async () => { fire(button(d2.container, "Light"), "click"); await tick(); });
  expect(stageTheme(d2.container)).toBe("light");
  expect(w().matchMedia).toBeDefined();
});

/** A localStorage that remembers, installed for one test. */
function withStorage(initial: Record<string, string> = {}) {
  const store = new Map(Object.entries(initial));
  const g2 = globalThis as unknown as Record<string, unknown>, before = g2.localStorage;
  g2.localStorage = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => { store.set(k, v); }, removeItem: (k: string) => { store.delete(k); } };
  return { store, restore: () => { if (before === undefined) delete g2.localStorage; else g2.localStorage = before; } };
}

test("a theme chosen on an earlier visit wins over the app's theme, and picking the app's own theme forgets the choice", async () => {
  const ls = withStorage({ "pacer.canvas.theme": JSON.stringify({ [PROJECT_ID]: "light" }) });
  try {
    // The app is dark, the saved choice is light: the stage is light.
    const { container } = await open({ "canvas.project.get": () => spread() }, { projectId: PROJECT_ID }, stateWith(), false, true);
    expect(stageTheme(container)).toBe("light");
    // Picking Dark (the app's own theme) is not kept: the saved choice goes and the stage follows the app.
    await act(async () => { fire(button(container, "Dark"), "click"); await tick(); });
    expect(stageTheme(container)).toBe("dark");
    expect(JSON.parse(ls.store.get("pacer.canvas.theme") ?? "{}")[PROJECT_ID]).toBeUndefined();
    // Picking Light (not the app's) is kept for this project.
    await act(async () => { fire(button(container, "Light"), "click"); await tick(); });
    expect(JSON.parse(ls.store.get("pacer.canvas.theme")!)[PROJECT_ID]).toBe("light");
  } finally { ls.restore(); }
});

test("without a choice the stage follows a live change of the app's theme (the system scheme)", async () => {
  let dark = false; const listeners: (() => void)[] = [];
  dom = installDom();
  (globalThis as unknown as { window: Record<string, unknown> }).window.matchMedia = (q: string) => ({ matches: /dark/.test(q) ? dark : false, addEventListener: (_: string, f: () => void) => { listeners.push(f); }, removeEventListener() {} });
  const fake = fakeClient({ "canvas.project.list": () => ({ projects: [] }), "canvas.board.revisions": () => ({ revisions: [] }), "canvas.project.get": () => spread() });
  await mount(dom, <TaskContext.Provider value={{ state: stateWith(), api: fake.client as never }}><CanvasPage projectId={PROJECT_ID} query={query} /></TaskContext.Provider>);
  const root = dom.container as unknown;
  await until(() => all(root).some(n => attr(n, "data-stage") !== null), 3000);
  expect(stageTheme(root)).toBe("light");
  expect(listeners.length).toBeGreaterThan(0);
  dark = true;
  await act(async () => { for (const f of listeners) f(); await tick(); });
  expect(stageTheme(root)).toBe("dark");
  dark = false;
  await act(async () => { for (const f of listeners) f(); await tick(); });
  expect(stageTheme(root)).toBe("light");
});

test("a desktop fit stops at 25% and says which way more boards are; panning is held inside the boards by keys", async () => {
  const { container } = await open({ "canvas.project.get": () => spread() });
  // spread() has a board a million pixels away: the fit is at the floor, starts at the left edge and says there is more to the right.
  expect(camera(container).k).toBeCloseTo(0.25, 3);
  expect(domText(container as never)).toContain("More boards right · drag, scroll or use the arrow keys");
  expect(all(container).some(n => /cv-fade--right/.test(attr(n, "class") ?? ""))).toBe(true);
  await unmount(dom!); dom!.restore(); dom = null;
  const row = () => projectState({ boards: [0, 1, 2, 3, 4, 5].map(i => boardState(i === 1 ? "pricing" : `b${i}`, { title: `B${i}`, x: i * 1280, w: 1200 })) });
  const wide = await open({ "canvas.project.get": () => row() });
  const x0 = camera(wide.container).x;
  // Left (content moves right) stops with the first board 48 px in; right stops with the last board's edge 48 px from the far side (1200 px fallback stage).
  for (let i = 0; i < 60; i++) await act(async () => { fire(stage(wide.container), "keydown", { key: "ArrowLeft" }); });
  expect(camera(wide.container).x).toBeCloseTo(48, 1);
  for (let i = 0; i < 120; i++) await act(async () => { fire(stage(wide.container), "keydown", { key: "ArrowRight" }); });
  const end = camera(wide.container).x, k = camera(wide.container).k;
  expect(end).toBeCloseTo(1200 - 48 - (5 * 1280 + 1200) * k, 1);
  await act(async () => { fire(stage(wide.container), "keydown", { key: "ArrowRight" }); });
  expect(camera(wide.container).x).toBe(end);
  // Fit is unchanged by the clamp.
  await act(async () => { fire(stage(wide.container), "keydown", { key: "0" }); });
  expect(camera(wide.container).x).toBeCloseTo(x0, 1);
  await unmount(dom!); dom!.restore(); dom = null;
  const small = await open({ "canvas.project.get": () => projectState() });
  expect(domText(small.container as never)).not.toContain("More boards");
});

test("on a phone the stage is the Canvas phone board's ~380 px, not a short strip", () => {
  const css = require("node:fs").readFileSync("app/src/screens/canvas/canvas.css", "utf8") as string;
  expect(css).toContain(".cv-stage { min-height: min(calc(var(--size-360) + var(--size-20)), 50dvh); }");
  expect(css).not.toMatch(/\.cv-stage \{ min-height: var\(--size-240\)/);
});

test("the stage scopes color-scheme with its theme", () => {
  const css = require("node:fs").readFileSync("app/src/screens/canvas/canvas.css", "utf8") as string;
  expect(css).toContain('.cv-stage[data-theme="light"] { color-scheme: light; }');
  expect(css).toContain('.cv-stage[data-theme="dark"] { color-scheme: dark; }');
});

test("no author rule sets the width or height of the board sizer, so WebKit relays out the board when its attributes change", () => {
  // Source guard, not a layout test: there is no WebKit engine in the suite. A `width: auto` (or an icon size) on
  // .cv-sizer overrides its width/height attributes; WebKit then keeps the shrink-to-fit board at its first width when
  // zoom changes (boxes stay 100% wide and cover their neighbours). Verified live in WKWebView, 2026-12-07.
  const css = require("node:fs").readFileSync("app/src/screens/canvas/canvas.css", "utf8") as string;
  const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map(m => ({ sel: m[1]!.trim(), body: m[2]! }));
  const sizing = (body: string) => /(^|[;\s])(width|height|min-width|max-width|inline-size|block-size)\s*:/.test(body);
  for (const { sel, body } of rules) {
    if (!sizing(body)) continue;
    const parts = sel.split(",").map(p => p.trim());
    for (const part of parts) {
      // Only a rule that can match <svg class="cv-sizer"> matters: the sizer itself, or a bare `svg` selector without :not(.cv-sizer).
      expect(/\.cv-sizer\b/.test(part) && !/:not\(\.cv-sizer\)/.test(part)).toBe(false);
      if (/\bsvg\b/.test(part) && !/\.cv-[a-z_-]*icon|:not\(\.cv-sizer\)/.test(part)) expect(part).toContain(":not(.cv-sizer)");
    }
  }
  expect(css).toContain(".cv svg:where(:not(.cv-sizer))");
});

test("previewSrc stays relative in the browser and uses the shell's loopback origin in the desktop app", async () => {
  const { previewSrc, previewOrigin } = await import("../app/src/screens/canvas/BoardFrame");
  const board = { view: "task:t-1", file: "flows/sign in.html" };
  expect(previewSrc("/canvas-preview/tok/", board, "b".repeat(64), "", "dark")).toBe(`/canvas-preview/tok/task%3At-1/flows/sign%20in.html?rev=${"b".repeat(64)}&theme=dark`);
  expect(previewSrc("/canvas-preview/tok/", board)).toBe("/canvas-preview/tok/task%3At-1/flows/sign%20in.html");
  expect(previewOrigin(false, "http://127.0.0.1:52835")).toBe("");
  expect(previewOrigin(true, null)).toBe("");
  expect(previewOrigin(true, "http://localhost:52835")).toBe("");
  expect(previewOrigin(true, "http://evil.example")).toBe("");
  const origin = previewOrigin(true, "http://127.0.0.1:52835");
  expect(previewSrc("/canvas-preview/tok/", board, "a".repeat(64), origin)).toBe(`http://127.0.0.1:52835/canvas-preview/tok/task%3At-1/flows/sign%20in.html?rev=${"a".repeat(64)}`);
});

test("hello keeps a loopback desktopServiceOrigin and drops anything else", async () => {
  const { reduceStore } = await import("../app/src/data/store");
  const hello = (desktopServiceOrigin: unknown) => reduceStore(initialState(), { type: "hello", hello: { protocol: "3.0", pacer: "1", ops: [], events: [], desktopServiceOrigin } }).desktopServiceOrigin;
  expect(hello("http://127.0.0.1:52835")).toBe("http://127.0.0.1:52835");
  expect(hello("http://127.0.0.1:52835/app")).toBeNull();
  expect(hello("https://example.com")).toBeNull();
  expect(hello(undefined)).toBeNull();
});

test("in the desktop app the board frames load from the service origin", async () => {
  g.__TAURI__ = { core: { invoke: async () => null } };
  try {
    const { container } = await open({ "canvas.project.get": () => spread() }, { projectId: PROJECT_ID }, stateWith({ desktopServiceOrigin: "http://127.0.0.1:52835" }));
    expect(iframes(container).map(f => attr(f, "src"))).toEqual(["http://127.0.0.1:52835/canvas-preview/tok/base/sign-in-a.html", "http://127.0.0.1:52835/canvas-preview/tok/base/pricing.html"]);
  } finally { delete g.__TAURI__; }
});

test("in the browser the frames stay relative even if a hello claimed an origin", async () => {
  const { container } = await open({ "canvas.project.get": () => spread() }, { projectId: PROJECT_ID }, stateWith({ desktopServiceOrigin: "http://127.0.0.1:52835" }));
  expect(attr(must(iframes(container)[0], "frame"), "src")).toBe("/canvas-preview/tok/base/sign-in-a.html");
});

// ---- Final-review fix wave ----

test("the project picker stays open when focus leaves for nowhere, so a click in Safari and WKWebView lands (UA-1)", async () => {
  const g2 = globalThis as { document: { addEventListener: (type: string, fn: (e: unknown) => void, capture?: unknown) => void; removeEventListener: (...a: unknown[]) => void } };
  const listeners: Record<string, (e: unknown) => void> = {};
  const { container } = await open({
    "canvas.project.get": () => spread(),
    "canvas.project.list": () => ({ projects: [{ id: PROJECT_ID, name: "Sign-up flow", root: "/tmp/a", rev: 3, boards: 2, index_error: null }, { id: "cnv_bbbbbbbbbb", name: "Pricing", root: "/tmp/p", rev: 1, boards: 1, index_error: null }] }),
  });
  const add = g2.document.addEventListener, remove = g2.document.removeEventListener;
  g2.document.addEventListener = (type, fn) => { listeners[type] = fn; };
  g2.document.removeEventListener = () => {};
  try {
    const trigger = button(container, /^Project: /);
    const menu = () => all(container).find(n => attr(n, "id") === "cv-project-menu");
    await act(async () => { fire(trigger, "click"); await tick(); });
    expect(menu()).toBeDefined();
    // A mouse press on an item in WebKit: focus leaves the search box with no related target.
    const picker = must(all(container).find(n => /\bcv-picker\b/.test(attr(n, "class") ?? "")), "picker");
    await act(async () => { fire(picker, "focusout", { relatedTarget: null }); await tick(); });
    expect(menu()).toBeDefined();
    location.hash = "";
    await act(async () => { fire(button(container, /^Pricing, /), "click"); await tick(); });
    expect(location.hash).toContain("cnv_bbbbbbbbbb");
    expect(menu()).toBeUndefined();
    // A press outside closes it.
    await act(async () => { fire(trigger, "click"); await tick(); });
    expect(menu()).toBeDefined();
    const outsideNode = { nodeType: 1 };
    const wrap = must(all(container).find(n => /\bcv-picker\b/.test(attr(n, "class") ?? "")), "picker") as unknown as { contains?: (n: unknown) => boolean };
    wrap.contains = n => n !== outsideNode;
    await act(async () => { listeners.pointerdown!({ target: outsideNode }); await tick(); });
    expect(menu()).toBeUndefined();
  } finally {
    g2.document.addEventListener = add;
    g2.document.removeEventListener = remove;
  }
});

test("frames load again when canvas.json becomes readable again (BUG-1)", async () => {
  const { container, rerender } = await open({ "canvas.project.get": () => projectState({ indexError: "Unexpected token" }) });
  const before = iframes(container)[0];
  const fixed: ApiEvent = { seq: 8, at: 1, type: "canvas_project", data: { id: PROJECT_ID, name: "Sign-up flow", root: "/tmp/acme/design/signup-flow", rev: 4, index_error: null, boards: 2, views: projectState().views } };
  await act(async () => { await rerender(stateWith({ canvas: [fixed] })); await tick(); });
  expect(all(container).some(n => attr(n, "data-index-error") !== null)).toBe(false);
  expect(iframes(container)[0]).not.toBe(before);
});

test("a board shown as ready because its approval is not the person's says why (R20)", async () => {
  const { container } = await open({ "canvas.project.get": () => projectState({ boards: [
    boardState("pricing", { title: "Pricing", status: "ready", status_note: "approved in file, not by a person" }),
  ] }) });
  const pick = button(boardEl(container, "base/pricing"), /^Pricing/);
  expect(attr(pick, "aria-label")).toContain("approved in file, not by a person");
  await act(async () => { fire(pick, "click"); await tick(); });
  expect(text(must(all(container).find(n => attr(n, "data-status-note") !== null), "note"))).toContain("approved in file, not by a person");
});

test("a task view whose canvas.json is unreadable says so (I2)", async () => {
  const views = [...projectState().views, { projectId: PROJECT_ID, view: "task:t-1205", root: "/tmp/wt/design/signup-flow", taskId: "t-1205", state: "ok" as const, indexError: "canvas.json is not valid JSON" }];
  const { container } = await open({ "canvas.project.get": () => ({ ...projectState(), views }) });
  const banner = must(all(container).find(n => attr(n, "data-view-index-error") === "task:t-1205"), "view banner");
  expect(text(banner)).toContain("task t-1205");
  expect(text(banner)).toContain("canvas.json is not valid JSON");
});

test("the page offers layout reports for the project it shows, from its load until it is left", async () => {
  const handlers = { "canvas.project.get": () => spread(), "client.control.enroll": () => ({ client_id: "c", worker_token: "t" }), "client.control.claim": () => null };
  const ops = new Set([...CANVAS_OPS, "canvas.board.report"]);
  const state = (control: number) => stateWith({ features: { ...initialState().features, ops }, invalidations: { control } });
  const page = await open(handlers, undefined, state(0));
  const claims = () => page.calls.filter(c => c.op === "client.control.claim").length;
  await until(() => claims() === 1, 3000);
  expect(page.calls.filter(c => c.op === "client.control.enroll").map(c => c.params)).toEqual([{ kind: "app", window: "main", features: [`canvas.report:${PROJECT_ID}`] }]);
  await page.rerender(state(1));
  await until(() => claims() === 2, 3000);
  await unmount(dom!); dom!.restore(); dom = null;
  expect(claims()).toBe(2);
  for (const [props, with_] of [[{}, handlers], [{ projectId: PROJECT_ID }, { ...handlers, "canvas.project.get": () => { throw Error("could not"); } }]] as const) {
    const other = await open(with_, props, state(2));
    expect(other.calls.map(c => c.op)).not.toContain("client.control.enroll");
    await unmount(dom!); dom!.restore(); dom = null;
  }
  // An older service has no reports.
  const old = await open(handlers);
  expect(old.calls.map(c => c.op)).not.toContain("client.control.enroll");
});
