/** DOM tests for comments on the canvas: picking by mouse and keyboard, pins, the composer, threads and the send bar. */
import { STARTING as serverStarting } from "../src/canvas/deliver";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { act } from "preact/test-utils";
import { initialState, type StoreState } from "../app/src/data/store";
import { TaskContext } from "../app/src/screens/task-shared";
import { CanvasPage } from "../app/src/screens/canvas/CanvasPage";
import { STARTING, agentStatus, composerPosition, groupThreads, numberThreads, numberWords, placePins, sendPlan } from "../app/src/screens/canvas/comment-model";
import { fromFrameSchema } from "../src/canvas/bridge-protocol";
import { outlineRect } from "../app/src/screens/canvas/comment-model";
import { forgetText } from "../app/src/screens/canvas/use-comments";
import type { ElementHit } from "../src/canvas/anchor";
import type { Thread } from "../src/canvas/comments";
import type { ApiEvent } from "../src/api/protocol";
import { domText, installDom, mount, tick, until, unmount, type TestDom } from "./app-setup-health-dom";
import { attachment, boardState, fakeClient, OTHER_ID, PROJECT_ID, projectState, thread, type Handler } from "./app-canvas-fixtures";

type Ev = Record<string, unknown>;
type Node = { childNodes: Node[]; nodeType: number; tagName: string; data?: string; style: Record<string, unknown>; l?: Record<string, (e: unknown) => void>; _listeners: Record<string, (e: unknown) => void>; getAttribute(n: string): string | null; value?: unknown; disabled?: unknown; contentWindow?: unknown; getBoundingClientRect?: () => unknown };
const all = (root: unknown): Node[] => { const out: Node[] = []; const walk = (n: Node) => { if (n.nodeType === 1) out.push(n); n.childNodes.forEach(walk); }; walk(root as Node); return out; };
const text = (n: unknown): string => domText(n as never);
const attr = (n: Node, name: string) => n.getAttribute(name);
const must = <T,>(n: T | undefined, what: string): T => { if (!n) throw new Error(`missing ${what}`); return n; };
async function fire(node: Node, type: string, props: Ev = {}) {
  const ev: Ev = { type, target: node, currentTarget: node, defaultPrevented: false, preventDefault() { ev.defaultPrevented = true; }, stopPropagation() { ev.stopped = true; }, ...props };
  const slot = Object.keys(node.l ?? {}).find(k => [`${type}false`, `${type}true`].includes(k.toLowerCase()));
  if (!slot) throw new Error(`no ${type} handler on <${node.tagName}>`);
  await act(async () => { node.l![slot]!.call(node, ev); await tick(); });
  return ev;
}

const button = (root: unknown, name: RegExp) => must(all(root).find(n => n.tagName === "button" && name.test(attr(n, "aria-label") ?? text(n))), `button ${name}`);
const hasButton = (root: unknown, name: RegExp) => all(root).some(n => n.tagName === "button" && name.test(attr(n, "aria-label") ?? text(n)));
const boardEl = (root: unknown, key: string) => must(all(root).find(n => attr(n, "data-board") === key), `board ${key}`);
const stage = (root: unknown) => must(all(root).find(n => attr(n, "data-stage") !== null), "stage");
const pins = (root: unknown) => all(root).filter(n => attr(n, "data-pin") !== null);
const field = (root: unknown, label = "Comment") => all(root).find(n => n.tagName === "textarea" && attr(n, "aria-label") === label);
const write = (node: Node, value: string) => fire(node, "input", { target: { value }, currentTarget: { value } });
const at = (n: Node) => { const m = /translate\(([-\d.e]+)px, ([-\d.e]+)px\)/.exec(String(n.style.transform)); return { x: Number(m?.[1]), y: Number(m?.[2]) }; };
/** The zoom, read from where the board at index x=1280 sits. */
const zoomOf = (root: unknown) => at(boardEl(root, "base/pricing")).x / 1280;
const alerts = (root: unknown) => all(root).filter(n => attr(n, "role") === "alert").map(text).join(" ");

const OPS = ["canvas.project.list", "canvas.project.get", "canvas.comment.list"];
function stateWith(extra: Partial<StoreState> = {}): StoreState {
  const base = initialState();
  return { ...base, connected: true, snapshot: { seq: 1, at: 1000, tasks: [] } as never, features: { ...base.features, ops: new Set(OPS) }, ...extra };
}

/** A board's document: it answers the page's questions from `elements`, as the bridge script does. */
interface FakeBoard { port: MessagePort; heard: Ev[]; say(m: unknown): Promise<void> }
async function load(root: unknown, title: string, elements: ElementHit[] = []): Promise<FakeBoard> {
  const frame = must(all(root).find(n => n.tagName === "iframe" && attr(n, "title") === title), `frame ${title}`);
  let port: MessagePort | null = null;
  // One window for as long as the frame stays in the page, as in a browser.
  const inbox = (frame.contentWindow ??= { take: (_: MessagePort) => {}, postMessage(_m: unknown, _o: string, ports: MessagePort[]) { (this as any).take(ports[0]!); } } as never) as unknown as { take: (p: MessagePort) => void };
  inbox.take = p => { port = p; };
  await act(async () => { frame._listeners.load!({}); });
  const heard: Ev[] = [], p = port as unknown as MessagePort;
  const find = (s: unknown) => elements.find(e => e.selector === s) ?? null;
  if (!p) return { port: p, heard, say: async () => {} };
  p.onmessage = e => {
    const m = e.data as Ev;
    heard.push(m);
    if (m.t === "probe") p.postMessage({ t: "element", id: m.id, hit: elements.find(h => Number(m.x) >= h.rect.x && Number(m.x) <= h.rect.x + h.rect.w && Number(m.y) >= h.rect.y && Number(m.y) <= h.rect.y + h.rect.h) ?? null });
    if (m.t === "step") p.postMessage({ t: "element", id: m.id, hit: elements[elements.findIndex(x => x.selector === m.from) + Number(m.by)] ?? null });
    if (m.t === "locate") p.postMessage({ t: "located", id: m.id, items: (m.anchors as Ev[]).map(a => ({ key: a.key, bySelector: find(a.selector), byText: elements.find(x => x.text === a.text) ?? null })) });
  };
  const say = async (m: unknown) => { await act(async () => { p.postMessage(m); await new Promise(r => setTimeout(r, 60)); }); };
  await say({ t: "ready", v: 1, size: { w: 1200, h: 800 } });
  return { port: p, heard, say };
}
const EMAIL: ElementHit = { selector: "form > input:nth-of-type(1)", text: "Your work email", rect: { x: 600, y: 300, w: 400, h: 40 } };
const SUBMIT: ElementHit = { selector: "form > button:nth-of-type(1)", text: "Sign in", rect: { x: 600, y: 400, w: 200, h: 40 } };

let dom: TestDom | null = null;
/** Takes the page's own event listeners, which the test DOM would drop. */
let listening: ((type: string, f: (e: unknown) => void) => void) | null = null;
/** Shows another project in the mounted page. */
let show: (id: string) => Promise<void>;
const g = globalThis as Record<string, unknown>;
const previous = { ResizeObserver: g.ResizeObserver, cancelAnimationFrame: g.cancelAnimationFrame };
beforeEach(() => {
  g.ResizeObserver = class { observe() {} unobserve() {} disconnect() {} };
  g.cancelAnimationFrame = (id: number) => clearTimeout(id);
});
afterEach(async () => {
  if (dom) { await unmount(dom); dom.restore(); dom = null; }
  forgetText();
  listening = null;
  for (const [key, value] of Object.entries(previous)) { if (value === undefined) delete g[key]; else g[key] = value; }
});

async function open({ threads = [], handlers = {}, project = projectState(), narrow = false, state = stateWith() }: { threads?: Thread[]; handlers?: Record<string, Handler>; project?: ReturnType<typeof projectState>; narrow?: boolean; state?: StoreState } = {}) {
  dom = installDom();
  if (listening) { (dom.doc as unknown as Ev).addEventListener = listening; (g.window as Ev).addEventListener = listening; }
  if (narrow) (g.window as Ev).matchMedia = (q: string) => ({ matches: /<=|max-width/.test(q), addEventListener() {}, removeEventListener() {} });
  // A little service: the thread list is whatever the writes left.
  const server = [...threads];
  const fake = fakeClient({
    "canvas.project.list": () => ({ projects: [] }), "canvas.board.revisions": () => ({ revisions: [] }), "canvas.project.get": () => project,
    "canvas.comment.list": () => ({ threads: [...server], more: false }),
    "canvas.comment.add": p => { const t = thread(`cth_${server.length + 1}`, String(p.text), { anchor: p.anchor as never }); server.push(t); return { thread: t }; },
    ...handlers,
  });
  const ui = (s: StoreState, id = PROJECT_ID) => <TaskContext.Provider value={{ state: s, api: fake.client as never }}><CanvasPage projectId={id} query={{ repo: null, scope: null }} /></TaskContext.Provider>;
  show = async id => { await mount(dom!, ui(state, id)); await act(async () => { await tick(); }); };
  await mount(dom, ui(state));
  const root = dom.container as unknown;
  await until(() => all(root).some(n => attr(n, "data-stage") !== null), 3000);
  await act(async () => { await tick(); });
  return { ...fake, root, server, render: async (s: StoreState) => { await mount(dom!, ui(s)); await act(async () => { await tick(); }); } };
}
const comments = async (root: unknown) => fire(must(all(root).find(n => attr(n, "role") === "tab" && /Comments/.test(text(n))), "Comments tab"), "click");
// On a phone the toolbar's Comment mode is a switch in the View menu.
const commentMode = async (root: unknown) => {
  const chip = all(root).find(n => n.tagName === "button" && /^Comment mode$/.test(attr(n, "aria-label") ?? ""));
  if (chip) return fire(chip, "click");
  await fire(button(root, /^View$/), "click");
  const sw = must(all(root).find(n => attr(n, "role") === "switch" && attr(n, "aria-label") === "Comment mode"), "Comment mode switch");
  return fire(sw, "change", { currentTarget: { checked: attr(sw, "aria-checked") !== "true" } });
};
/** Click the board at a point of its own pixels. */
async function clickBoard(root: unknown, key: string, x: number, y: number) {
  const el = boardEl(root, key), k = zoomOf(root);
  el.getBoundingClientRect = () => ({ left: 0, top: 0, width: 1200 * k, height: 800 * k });
  await fire(el, "click", { clientX: x * k, clientY: y * k, detail: 1 });
  await act(async () => { await new Promise(r => setTimeout(r, 30)); });
}
const called = (calls: { op: string; params: Ev }[], op: string) => calls.filter(c => c.op === op).map(c => c.params);

// --- Picking and the composer ------------------------------------------------

test("comment mode puts the boards in pick mode; a click on an element opens the composer there and saves a draft", async () => {
  const { root, calls } = await open();
  const board = await load(root, "Sign in · A", [EMAIL, SUBMIT]);
  await commentMode(root);
  expect(board.heard).toContainEqual({ t: "pick", on: true });
  expect(text(root)).toContain("Comment mode");
  // Every frame lets the pointer through to the canvas, so dragging still pans and no board gets the keyboard.
  expect(all(root).filter(n => n.tagName === "iframe").map(n => n.getAttribute("tabIndex") ?? n.getAttribute("tabindex") ?? (n as unknown as { tabIndex: number }).tabIndex).map(Number)).toEqual([-1, -1]);
  await clickBoard(root, "base/sign-in-a", 700, 320);
  const input = must(field(root), "composer");
  expect(text(root)).toContain("input “Your work email”");
  expect(dom!.doc.activeElement as unknown).toBe(input);
  await write(input, "Add a visible label.");
  await fire(button(root, /^Save draft$/), "click");
  expect(called(calls, "canvas.comment.add")).toEqual([{ id: PROJECT_ID, request_id: expect.any(String), text: "Add a visible label.", anchor: { board: "sign-in-a", view: "base", file: "sign-in-a.html", selector: EMAIL.selector, text: EMAIL.text, relX: 0.25, relY: 0.5, boardX: 700, boardY: 320 } }]);
  expect(field(root)).toBeUndefined();
  expect(pins(root).map(p => attr(p, "aria-label"))).toEqual(["Comment 1, draft. Add a visible label."]);
});

test("a board that never answers still takes a comment, at the point", async () => {
  const { root, calls } = await open();
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 300, 200);
  await write(must(field(root), "composer"), "Here");
  await fire(button(root, /^Save draft$/), "click");
  expect(called(calls, "canvas.comment.add")[0]!.anchor).toEqual({ board: "sign-in-a", view: "base", file: "sign-in-a.html", boardX: 300, boardY: 200 });
});

test("outside comment mode a click selects the board and opens nothing; leaving comment mode tells the boards", async () => {
  const { root } = await open();
  const board = await load(root, "Sign in · A", [EMAIL]);
  await clickBoard(root, "base/sign-in-a", 700, 320);
  expect(field(root)).toBeUndefined();
  await commentMode(root);
  await fire(stage(root), "keydown", { key: "Escape" });
  expect(attr(button(root, /^Comment mode$/), "aria-pressed")).toBe("false");
  expect(board.heard.filter(m => m.t === "pick")).toEqual([{ t: "pick", on: true }, { t: "pick", on: false }]);
});

test("nothing a board says by itself opens the composer, writes, moves focus or becomes markup", async () => {
  const evil: ElementHit = { selector: "h1", text: "<img src=x onerror=alert(1)>", rect: { x: 0, y: 0, w: 1200, h: 800 } };
  const { root, calls } = await open();
  const board = await load(root, "Sign in · A", [evil]);
  await commentMode(root);
  const before = calls.length, focus = dom!.doc.activeElement;
  for (const m of [{ t: "hit", hit: evil, point: { x: 5, y: 5 } }, { t: "element", id: 1, hit: evil }, { t: "element", id: 999, hit: evil }, { t: "located", id: 7, items: [{ key: "x", bySelector: evil, byText: null }] }, { t: "send" }, "x", null]) await board.say(m);
  expect(field(root)).toBeUndefined();
  expect(calls.length).toBe(before);
  expect(dom!.doc.activeElement).toBe(focus);
  // Asked about an element, its text is shown as text.
  await clickBoard(root, "base/sign-in-a", 10, 10);
  expect(text(root)).toContain("h1 “<img src=x onerror=alert(1)>”");
  expect(all(root).some(n => n.tagName === "img")).toBe(false);
});

test("a new board revision mounts a new frame with a new port; the old one is closed and unheard, and the comment being written stays", async () => {
  const { root, render } = await open({ threads: [thread("cth_a", "Headline", { anchor: { selector: SUBMIT.selector, text: SUBMIT.text, boardX: 100, boardY: 100 } })] });
  const first = await load(root, "Sign in · A", [SUBMIT]);
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 300, 200);
  await write(must(field(root), "composer"), "Half a thou");
  const hash = "b".repeat(64);
  await render(stateWith({ canvas: [{ seq: 5, at: 1, type: "canvas_board", data: { ...boardState("sign-in-a", { title: "Sign in · A", hash }), projectId: PROJECT_ID } } as unknown as ApiEvent] }));
  const second = await load(root, "Sign in · A", [SUBMIT]);
  expect(second.port).not.toBe(first.port);
  await act(async () => { await new Promise(r => setTimeout(r, 350)); });
  const place = at(pins(root)[0]!);
  await first.say({ t: "scrolled", x: 0, y: 300 });
  expect(at(pins(root)[0]!)).toEqual(place);
  expect(field(root)!.value).toBe("Half a thou");
  expect(second.heard).toContainEqual({ t: "pick", on: true });
});

test("text being written survives an incoming comment, a refetch and a reconnect", async () => {
  const t = thread("cth_a", "Headline is long", { delivery: "read" });
  const { root, render, server } = await open({ threads: [t] });
  await comments(root);
  await fire(button(root, /^Comment 1, read by agent\. Headline/), "click");
  await write(must(field(root, "Reply"), "reply"), "My reply");
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 300, 200);
  await write(must(field(root), "composer"), "A new one");
  const answered = { ...t, rev: 4, comments: [...t.comments, { id: "ccm_2", threadId: t.id, author: "external:codex:s1", text: "Done in revision 3.", at: 2000 }] };
  server[0] = answered;
  await render(stateWith({ canvas: [{ seq: 6, at: 1, type: "canvas_comment", data: { ...answered, comments: undefined } } as unknown as ApiEvent], connectionRevision: 9 }));
  expect(text(root)).toContain("Done in revision 3.");
  expect(field(root, "Reply")!.value).toBe("My reply");
  expect(field(root)!.value).toBe("A new one");
});

test("a failed save keeps the text and says why; Escape keeps it for the next comment and Cancel drops it", async () => {
  const { root } = await open({ handlers: { "canvas.comment.add": () => { throw new Error("The disk is full."); } } });
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 300, 200);
  await write(must(field(root), "composer"), "Keep me");
  await fire(button(root, /^Save draft$/), "click");
  expect(field(root)!.value).toBe("Keep me");
  expect(alerts(root)).toContain("The disk is full.");
  const ev = await fire(field(root)!, "keydown", { key: "Escape" }).catch(() => null) ?? await fire(must(all(root).find(n => attr(n, "data-composer") !== null), "composer box"), "keydown", { key: "Escape" });
  expect(ev.stopped).toBe(true);
  expect(field(root)).toBeUndefined();
  await clickBoard(root, "base/sign-in-a", 400, 200);
  expect(field(root)!.value).toBe("Keep me");
  await fire(button(root, /^Cancel$/), "click");
  await clickBoard(root, "base/sign-in-a", 400, 200);
  expect(field(root)!.value).toBe("");
  await write(field(root)!, "x".repeat(4001));
  expect(button(root, /^Save draft$/).getAttribute("disabled") ?? button(root, /^Save draft$/).disabled).toBeTruthy();
  expect(text(root)).toContain("4,000 characters");
});

test("a reply to a thread that changed keeps the text and says so", async () => {
  const t = thread("cth_a", "Headline", { delivery: "read" });
  const { root, calls, server } = await open({ threads: [t], handlers: { "canvas.comment.reply": () => { throw Object.assign(new Error("stale"), { code: "conflict" }); } } });
  await comments(root);
  await fire(button(root, /^Comment 1,/), "click");
  await write(field(root, "Reply")!, "But why?");
  server[0] = { ...t, rev: 2 };
  await fire(button(root, /^Reply$/), "click");
  expect(field(root, "Reply")!.value).toBe("But why?");
  expect(alerts(root)).toContain("your text is kept");
  await fire(button(root, /^Reply$/), "click");
  expect(called(calls, "canvas.comment.reply").map(p => p.expect_rev)).toEqual([0, 2]);
});

test("keyboard only: C, Enter on a board, arrows to an element, Enter, write, Ctrl+Enter saves a draft", async () => {
  const { root, calls } = await open();
  await load(root, "Sign in · A", [EMAIL, SUBMIT]);
  await fire(stage(root), "keydown", { key: "c" });
  expect(attr(button(root, /^Comment mode$/), "aria-pressed")).toBe("true");
  const title = () => button(boardEl(root, "base/sign-in-a"), /^Sign in · A/);
  await fire(title(), "click", { detail: 0 });
  expect(text(root)).toContain("Whole board");
  const key = async (k: string) => { const ev = await fire(stage(root), "keydown", { key: k }); await act(async () => { await new Promise(r => setTimeout(r, 30)); }); return ev; };
  const before = at(must(all(root).find(n => attr(n, "data-world") !== null), "world"));
  expect((await key("ArrowDown")).defaultPrevented).toBe(true);
  expect(text(root)).toContain("Your work email");
  await key("ArrowDown"); await key("ArrowDown");
  expect(text(root)).toContain("Sign in");
  // The arrows picked; they did not pan.
  expect(at(must(all(root).find(n => attr(n, "data-world") !== null), "world"))).toEqual(before);
  await key("ArrowUp"); await key("ArrowDown");
  await fire(title(), "click", { detail: 0 });
  const input = must(field(root), "composer");
  expect(dom!.doc.activeElement as unknown).toBe(input);
  await write(input, "Use the primary style");
  await fire(must(all(root).find(n => attr(n, "data-composer") !== null), "composer box"), "keydown", { key: "Enter", ctrlKey: true });
  expect(called(calls, "canvas.comment.add")[0]).toMatchObject({ text: "Use the primary style", anchor: { selector: SUBMIT.selector, relX: 0.5, relY: 0.5, boardX: 700, boardY: 420 } });
});

test("keyboard: a board without elements, or the whole board, takes a comment too; Escape steps back", async () => {
  const { root, calls } = await open();
  await fire(stage(root), "keydown", { key: "c" });
  const title = () => button(boardEl(root, "base/sign-in-a"), /^Sign in · A/);
  await fire(title(), "click", { detail: 0 });
  await fire(stage(root), "keydown", { key: "Escape" });
  expect(text(root)).not.toContain("Whole board");
  expect(attr(button(root, /^Comment mode$/), "aria-pressed")).toBe("true");
  await fire(title(), "click", { detail: 0 });
  await fire(title(), "click", { detail: 0 });
  await write(must(field(root), "composer"), "All of it");
  await fire(button(root, /^Save draft$/), "click");
  expect(called(calls, "canvas.comment.add")[0]!.anchor).toEqual({ board: "sign-in-a", view: "base", file: "sign-in-a.html", boardX: 0, boardY: 0 });
});

test("at 375 the composer is a dialog, not a popover on the canvas", async () => {
  const { root } = await open({ narrow: true });
  await commentMode(root);
  expect(text(root)).toContain("Tap an element.");
  await clickBoard(root, "base/sign-in-a", 300, 200);
  const dialog = must(all(root).find(n => n.tagName === "dialog"), "dialog");
  expect(attr(dialog, "aria-label")).toBe("New comment");
  expect(all(dialog)).toContain(field(root)!);
  expect(all(stage(root)).some(n => n.tagName === "textarea")).toBe(false);
});

// --- Pins --------------------------------------------------------------------

test("pins sit where the board found the element, follow its scroll, and say when the element changed", async () => {
  const { root } = await open({ threads: [
    thread("cth_a", "Primary style, please", { delivery: "read", anchor: { selector: SUBMIT.selector, text: SUBMIT.text, relX: 0.5, relY: 0.5, boardX: 50, boardY: 60 } }),
    thread("cth_b", "Label missing", { delivery: "delivered", anchor: { selector: "gone", text: "Gone", relX: 0, relY: 0, boardX: 100, boardY: 700 } }),
  ] });
  const board = await load(root, "Sign in · A", [SUBMIT]);
  await act(async () => { await new Promise(r => setTimeout(r, 350)); });
  const k = zoomOf(root), pin = (n: number) => must(pins(root).find(p => attr(p, "aria-label")!.startsWith(`Comment ${n},`)), `pin ${n}`);
  expect(at(pin(1)).x).toBeCloseTo(700 * k, 3);
  expect(at(pin(1)).y).toBeCloseTo(420 * k - 24, 3);
  expect(attr(pin(2), "aria-label")).toBe("Comment 2, delivered, element changed. Label missing");
  await comments(root);
  expect(text(root)).toContain("element changed");
  await board.say({ t: "scrolled", x: 0, y: 100 });
  expect(at(pin(1)).y).toBeCloseTo(320 * k - 24, 3);
});

test("a board that lies about where things are cannot move a pin out of its own box", () => {
  const list = numberThreads([thread("a", "One", { anchor: { selector: "x" } }), thread("b", "Two", { anchor: { selector: "y" } })]);
  const found = "element" as const;
  const { pins } = placePins(list, { w: 1200, h: 800 }, 0.5, { at: { a: { x: -1e9, y: -1e9, found }, b: { x: 1e9, y: Number.NaN, found } }, scroll: { x: 0, y: 0 } }, null);
  for (const p of pins) { expect(p.left).toBeGreaterThanOrEqual(0); expect(p.left).toBeLessThanOrEqual(576); expect(p.top).toBeGreaterThanOrEqual(0); expect(p.top).toBeLessThanOrEqual(376); }
});

test("at low zoom pins that would overlap become one; the selected one stays apart", () => {
  const list = numberThreads([thread("a", "One"), thread("b", "Two", { anchor: { boardX: 160 } }), thread("c", "Far", { anchor: { boardX: 1100 } })]);
  const board = { w: 1200, h: 800 }, g = { at: {}, scroll: { x: 0, y: 0 } };
  const numbers = (zoom: number, sel: string | null) => placePins(list, board, zoom, g, sel).pins.map(p => p.threads.map(t => t.n));
  expect(numbers(1, null)).toEqual([[1], [2], [3]]);
  expect(numbers(0.1, null)).toEqual([[1, 2], [3]]);
  expect(numbers(0.1, "b")).toEqual([[1], [2], [3]]);
  expect(numberWords([6, 7, 8])).toBe("6 to 8");
});

test("a comment with neither its element nor a place on the board is listed at the board's corner and opens its thread", async () => {
  const { root } = await open({ threads: [thread("cth_a", "Footer overlaps", { anchor: { boardX: 5000, boardY: 100 } })] });
  expect(pins(root)).toEqual([]);
  await fire(button(root, /1 not placed/), "click");
  expect(text(root)).toContain("not on the board");
  expect(field(root, "Reply")).toBeDefined();
});

test("a pin is a button named with its number and first words; it opens its thread", async () => {
  const { root } = await open({ threads: [thread("cth_a", "Headline is too long for the left panel and it wraps badly on small laptop screens"), thread("cth_b", "Second", { anchor: { boardX: 900, boardY: 600 } }), thread("cth_c", "Done", { state: "resolved", delivery: "addressed", anchor: { boardX: 500 } })] });
  expect(pins(root).map(p => [p.tagName, attr(p, "aria-label")])).toEqual([["button", "Comment 1, draft. Headline is too long for the left panel and it wraps badly…"], ["button", "Comment 2, draft. Second"]]);
  await fire(pins(root)[1]!, "click");
  expect(attr(must(all(root).find(n => attr(n, "role") === "tab" && /Comments/.test(text(n))), "tab"), "aria-selected")).toBe("true");
  expect(attr(button(must(all(root).find(n => attr(n, "data-threads") !== null), "list"), /^Comment 2/), "aria-expanded")).toBe("true");
  // Resolved ones show with All.
  await fire(button(root, /^All$/), "click");
  expect(pins(root).map(p => attr(p, "aria-label"))).toContain("Comment 3, resolved. Done");
});

// --- The list, the agent and the send bar ------------------------------------

test("each thread shows one delivery word", async () => {
  const states = ["draft", "queued", "delivered", "read"] as const;
  const { root } = await open({ threads: [...states.map((delivery, i) => thread(`cth_${i}`, `Text ${i}`, { delivery })), thread("cth_x", "Text x", { delivery: "addressed", state: "addressed" })] });
  await comments(root);
  const list = must(all(root).find(n => attr(n, "data-threads") !== null), "list");
  for (const [n, word] of [[1, "Draft"], [2, "Queued"], [3, "Delivered"], [4, "Read by agent"], [5, "Addressed"]] as const) expect(text(button(list, new RegExp(`^Comment ${n},`)))).toContain(word);
});

test("the top of the Comments tab says whether an agent listens", async () => {
  const project = { ...projectState(), attachments: [attachment({ waiting: true })] };
  const { root } = await open({ project });
  await comments(root);
  expect(text(root)).toContain("Codex is waiting for comments");
});
test("with no agent the tab says so, and an agent that stopped renewing is not waiting", async () => {
  const { root } = await open();
  await comments(root);
  expect(text(root)).toContain("No agent is listening");
  const seen = { ...attachment({ waiting: true }), seenMs: 0 };
  expect(agentStatus([seen], "base", 30_000, () => undefined).tone).toBe("waiting");
  expect(agentStatus([seen], "base", 59_000, () => undefined).tone).toBe("waiting");
  // A session says nothing when it ends: one not heard of lately is not said to be there.
  expect(agentStatus([seen], "base", 3_601_000, () => undefined)).toMatchObject({ tone: "idle", title: "Codex is not waiting", detail: "No word from it lately. It reads comments at its next turn, if it has one." });
  expect(agentStatus([{ ...seen, participant: "external:opencode:s1" }], "base", 3_601_000, () => undefined).detail).toBe("No word from it lately. It gets comments if it waits for them again.");
  expect(agentStatus([{ ...seen, waiting: false }], "base", 30_000, () => undefined)).toMatchObject({ title: "Codex is attached, not waiting", detail: "It reads comments at its next turn." });
  expect(agentStatus([{ ...seen, kind: "task", taskId: "t-1", participant: "task:t-1", holder: { taskState: "done", worktreeExists: true } }], "base", 3_601_000, () => "codex").title).toBe("Codex is attached, not waiting");
});

test("a design run's finished critique is not offered as the place comments go; the run's revision is", async () => {
  const { stripModel } = await import("../app/src/screens/canvas/run-strip-model");
  const def = { entry: "system", edges: [["system", "variants"], ["variants", "critique"], ["critique", "review"], ["review", "revise"], ["revise", "review"]].map(([from, to]) => ({ from: from!, to: to! })),
    steps: { system: { type: "agent" }, variants: { type: "fanout", branches: ["a"] }, critique: { type: "agent" }, review: { type: "human" }, revise: { type: "agent" } } };
  let at = 0;
  const row = (stepId: string, status: string, over: Record<string, unknown> = {}) => ({ stepId, attempt: 1, status, startedAt: ++at, ...over });
  const m = stripModel({ steps: [row("system", "done", { taskId: "t-sys" }), row("variants", "done", { branch: "a", taskId: "t-a" }), row("variants", "done"), row("critique", "done", { taskId: "t-crit" }), row("review", "waiting")], definition: def, questions: [], runStatus: "waiting" });
  expect(m.stepsOver).toEqual(["t-sys", "t-crit"]);
  const over = (task: string) => m.stepsOver.includes(task);
  expect(agentStatus([], "task:t-crit", 0, () => "claude-code", over)).toMatchObject({ tone: "idle", detail: "Its step is over. Comments you send go to the run's revision, which starts when you ask for a revise." });
  expect(agentStatus([], "task:t-crit", 0, () => "claude-code", over).detail).not.toContain("its task");
  // A task whose step is still at work keeps its words.
  expect(agentStatus([], "task:t-live", 0, () => "codex", over).detail).toBe("Comments you send go to its task.");
  expect(stripModel({ steps: [row("critique", "done", { taskId: "t-crit" })], definition: def, questions: [], runStatus: "done" }).stepsOver).toEqual([]);
  // The run's own view (its worktree) is the run's: comments there go to its revision, never to a new agent.
  expect(agentStatus([], "checkout:run-run_abcdefghij", 0, () => undefined)).toMatchObject({ title: "The run's chosen boards", detail: "Comments you send go to the run's revision, which starts when you ask for a revise." });
  expect(sendPlan([{ id: "cth_1", n: 1, anchor: { view: "checkout:run-run_abcdefghij" }, state: "open", delivery: "draft", comments: [] } as never], []).startViews).toBeNull();
});

test("the send bar sends the drafts, and has nothing to send without one", async () => {
  const project = { ...projectState(), attachments: [attachment()] };
  const threads = [thread("cth_a", "One"), thread("cth_b", "Two")];
  const { root, calls } = await open({ project, threads, handlers: { "canvas.comment.send": () => ({ batches: [], threads: threads.map(t => ({ ...t, rev: 1, delivery: "delivered" })) }) } });
  await comments(root);
  expect(text(root)).toContain("2 drafts, not sent yet");
  await fire(button(root, /^Send 2 comments$/), "click");
  expect(called(calls, "canvas.comment.send")).toEqual([{ id: PROJECT_ID, threads: ["cth_a", "cth_b"] }]);
  const send = button(root, /^Send comments$/);
  expect(send.getAttribute("disabled") ?? send.disabled).toBeTruthy();
});

test("a failed send keeps the drafts and says why", async () => {
  const { root } = await open({ project: { ...projectState(), attachments: [attachment()] }, threads: [thread("cth_a", "One")], handlers: { "canvas.comment.send": () => { throw new Error("The task is gone."); } } });
  await comments(root);
  await fire(button(root, /^Send 1 comment$/), "click");
  expect(alerts(root)).toContain("The task is gone.");
  expect(hasButton(root, /^Send 1 comment$/)).toBe(true);
});

let gate: ReturnType<typeof later<unknown>> | null = null;
test("a send error comes up directly above the button that was pressed, once, each time, and leaves focus alone", async () => {
  const { root } = await open({ project: { ...projectState(), attachments: [attachment()] }, threads: [thread("cth_a", "One", { delivery: "queued" })], handlers: { "canvas.comment.send": () => { if (gate) return gate.promise; throw new Error("Stop its task first."); } } });
  await comments(root);
  const newTask = () => button(root, /^Send to a new task instead$/);
  // The test DOM has no layout: elements made from here on note when they are scrolled to or focused.
  const doc = dom!.doc as unknown as Record<"createElement" | "createElementNS", (...a: unknown[]) => object>, seen: unknown[] = [];
  for (const how of ["createElement", "createElementNS"] as const) {
    const make = doc[how].bind(doc);
    doc[how] = (...a) => Object.assign(make(...a), { scrollIntoView() { seen.push("scroll"); }, focus() { seen.push("focus"); } });
  }
  const found = () => all(root).filter(n => attr(n, "role") === "alert");
  const parent = (n: Node) => must(all(root).find(p => p.childNodes.includes(n)), "parent");
  /** The node right after this one among its siblings. */
  const after = (n: Node) => { const sib = parent(n).childNodes.filter(c => c.nodeType === 1); return sib[sib.indexOf(n) + 1]; };
  for (let i = 0; i < 2; i++) {
    await fire(newTask(), "click");
    expect(found().length).toBe(1);
    expect(text(found()[0])).toBe("Stop its task first.");
    // In the new-task notice, directly above the button's row, not up by the Send button.
    expect(after(found()[0]!)).toBe(parent(newTask()));
    expect(newTask().disabled).toBeFalsy();
    // A second click of a double click can land on the error, which has moved the button down: focus stays where it was.
    expect((await fire(found()[0]!, "mousedown")).defaultPrevented).toBe(true);
  }
  // Pressed again, the error stays where it is while the request is out, so the button does not move under a double click.
  const shown = found()[0]!;
  gate = later<unknown>();
  await fire(newTask(), "click");
  expect(found()).toEqual([shown]);
  // The same words again are a new error: a new element, which is announced again.
  await act(async () => { gate!.done(Promise.reject(new Error("Stop its task first."))); await tick(); });
  gate = null;
  expect(found().length).toBe(1);
  expect(found()[0]).not.toBe(shown);
  expect(seen).toEqual([]);
});

test("the Send button's own error sits directly above it", async () => {
  const { root } = await open({ project: { ...projectState(), attachments: [attachment()] }, threads: [thread("cth_a", "One")], handlers: { "canvas.comment.send": () => { throw new Error("The task is gone."); } } });
  await comments(root);
  await fire(button(root, /^Send 1 comment$/), "click");
  const found = all(root).filter(n => attr(n, "role") === "alert");
  expect(found.length).toBe(1);
  const host = must(all(root).find(p => p.childNodes.includes(found[0]!)), "parent"), sib = host.childNodes.filter(c => c.nodeType === 1);
  expect(sib[sib.indexOf(found[0]!) + 1]).toBe(button(root, /^Send 1 comment$/));
});

test("with no agent attached the send bar offers to start one, once per view", async () => {
  const { root, calls } = await open({ threads: [thread("cth_a", "One"), thread("cth_b", "Two", { anchor: { view: "checkout:x" } })], handlers: { "canvas.comment.send": () => ({ batches: [], threads: [] }) } });
  await comments(root);
  await fire(button(root, /^Send to an agent$/), "click");
  expect(called(calls, "canvas.comment.send")).toEqual([{ id: PROJECT_ID, view: "base", threads: ["cth_a"], new_agent: true }, { id: PROJECT_ID, view: "checkout:x", threads: ["cth_b"], new_agent: true }]);
  // Boards of a running task reach that task.
  expect(sendPlan(numberThreads([thread("a", "x", { anchor: { view: "task:t-1" } })]), []).startViews).toBeNull();
});

test("comments not picked up say so with the service's reason, and can go to a new task instead", async () => {
  const t = thread("cth_a", "One");
  const { root, calls } = await open({ project: { ...projectState(), attachments: [attachment()] }, threads: [t], handlers: {
    "canvas.comment.send": () => ({ batches: [{ id: "cb_1", projectId: PROJECT_ID, view: "base", threadIds: ["cth_a"], path: null, target: null, at: 1, error: "Codex has not confirmed them." }], threads: [{ ...t, rev: 1, delivery: "queued" }] }) } });
  await comments(root);
  await fire(button(root, /^Send 1 comment$/), "click");
  expect(text(root)).toContain("Queued, not picked up");
  expect(text(root)).toContain("Codex has not confirmed them.");
  expect(text(root)).not.toContain("Delivered, not confirmed");
  await fire(button(root, /^Send to a new task instead$/), "click");
  expect(called(calls, "canvas.comment.send").at(-1)).toEqual({ id: PROJECT_ID, view: "base", threads: ["cth_a"], new_agent: true });
});

test("while the agent's turn starts the send bar says so, with no way to a second agent, until it does not", async () => {
  const now = Date.now() / 1000, item = { id: `canvas_delivery:${PROJECT_ID}/base`, kind: "canvas_delivery", detail: "" };
  const cases: [string, string | null, unknown[], number, boolean][] = [
    [STARTING, "queued", [], 100, true], [STARTING, "running", [], 100, true],
    [STARTING, "done", [], 5, true], // the task's state is not here yet
    [STARTING, "failed", [], 100, false], [STARTING, "stopped", [], 5, false], [STARTING, null, [], 100, false], // never claimed
    [STARTING, "queued", [item], 400, false], // nor after minutes, whatever the task says
    ["The task is waiting for an answer to its question.", "running", [], 5, false],
  ];
  for (const [error, state, attention, age, starting] of cases) {
    const t = thread("cth_a", "One", { updatedAt: now - age });
    const { root } = await open({
      state: stateWith({ snapshot: { seq: 1, at: 1, tasks: state ? [{ id: "t-1", state }] : [], attention } as never }),
      project: { ...projectState(), attachments: [attachment({ kind: "task", participant: "task:t-1" })] }, threads: [t],
      handlers: { "canvas.comment.send": () => ({ batches: [{ id: "cb_1", projectId: PROJECT_ID, view: "base", threadIds: ["cth_a"], path: "queued", target: "task:t-1", at: 1, error }], threads: [{ ...t, rev: 1, delivery: "queued" }] }) } });
    await comments(root);
    await fire(button(root, /^Send 1 comment$/), "click");
    const seen = text(root);
    expect([error, state, age, seen.includes("Sent. The agent is starting."), seen.includes("Queued, not picked up"), hasButton(root, /^Send to a new task instead$/)]).toEqual([error, state, age, starting, !starting, !starting]);
    if (!starting) expect(seen).not.toContain(STARTING);
    await unmount(dom!); dom!.restore(); dom = null;
  }
  expect(STARTING).toBe(serverStarting);
});

test("times: the service gives a comment's in seconds", async () => {
  const at = Date.now() / 1000 - 360, t = thread("cth_a", "One", { delivery: "queued", updatedAt: at });
  t.comments[0]!.at = at;
  const { root } = await open({ threads: [t] });
  await comments(root);
  expect(text(root)).toContain("1 comment sent 6m ago. They wait until an agent picks them up.");
  await fire(button(root, /^Comment 1,/), "click");
  expect(text(root)).not.toContain("1970");
});

test("queued comments after a reload do not count twice", async () => {
  const state = stateWith({ snapshot: { seq: 1, at: 1, tasks: [], attention: [{ id: `canvas_delivery:${PROJECT_ID}/base`, kind: "canvas_delivery", detail: "The agent has not picked up 4 comments on “Checkout” yet. pacer keeps trying." }] } as never });
  const { root } = await open({ state, threads: [thread("cth_a", "One", { delivery: "queued" })] });
  await comments(root);
  expect(text(root)).toMatch(/1 comment sent .* ago\. pacer keeps trying\./);
  expect(text(root)).not.toContain("4 comments");
});

test("Send as I write is a switch for the project, in words; saving then sends", async () => {
  const project = projectState();
  const { root, calls } = await open({ project, handlers: {
    "canvas.project.set": p => ({ ...project, project: { ...project.project, sendMode: p.send_mode } }),
    "canvas.comment.add": p => ({ thread: thread("cth_a", String(p.text), { delivery: "delivered" }), batch: { id: "cb", view: "base", threadIds: ["cth_a"], at: 1 } }) } });
  await comments(root);
  const sw = () => must(all(root).find(n => attr(n, "role") === "switch"), "switch");
  await fire(sw(), "change", { target: { checked: true }, currentTarget: { checked: true } });
  expect(called(calls, "canvas.project.set")).toEqual([{ id: PROJECT_ID, send_mode: "immediate" }]);
  expect(attr(sw(), "aria-checked")).toBe("true");
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 300, 200);
  await write(field(root)!, "Now");
  await fire(button(root, /^Save and send$/), "click");
  expect(text(root)).toContain("Comment sent");
});

test("a send-mode change that fails says why and leaves the switch", async () => {
  const { root } = await open({ handlers: { "canvas.project.set": () => { throw new Error("Not now."); } } });
  await comments(root);
  const sw = must(all(root).find(n => attr(n, "role") === "switch"), "switch");
  await fire(sw, "change", { target: { checked: true }, currentTarget: { checked: true } });
  expect(alerts(root)).toContain("Not now.");
  expect(attr(must(all(root).find(n => attr(n, "role") === "switch"), "switch"), "aria-checked")).toBe("false");
});

test("Resolve is offered on an open or addressed thread, Reopen on a resolved one, and neither once the service refused", async () => {
  const threads = [thread("cth_a", "One", { delivery: "read" }), thread("cth_b", "Two", { delivery: "addressed", state: "addressed" }), thread("cth_c", "Three", { delivery: "addressed", state: "resolved" })];
  const { root, calls } = await open({ threads, handlers: { "canvas.comment.setState": () => { throw Object.assign(new Error("Only the person can resolve."), { code: "not_allowed" }); } } });
  await comments(root);
  await fire(button(root, /^All$/), "click");
  const list = () => must(all(root).find(n => attr(n, "data-threads") !== null), "list");
  for (const [n, offered, not] of [[1, /^Resolve$/, /^Reopen$/], [3, /^Reopen$/, /^Resolve$/], [2, /^Resolve$/, /^Reopen$/]] as const) {
    await fire(button(list(), new RegExp(`^Comment ${n},`)), "click");
    expect(hasButton(root, offered)).toBe(true);
    expect(hasButton(root, not)).toBe(false);
  }
  await fire(button(root, /^Resolve$/), "click");
  expect(called(calls, "canvas.comment.setState")).toEqual([{ thread: "cth_b", state: "resolved", expect_rev: 0 }]);
  expect(hasButton(root, /^Resolve$/)).toBe(false);
  expect(text(root)).toContain("Only the person can resolve.");
  // M10: the refusal belongs to that thread: another one still offers Resolve.
  await fire(button(list(), /^Comment 1,/), "click");
  expect(hasButton(root, /^Resolve$/)).toBe(true);
});

test("an addressed thread names the revision and compares it with the one before", async () => {
  const hash = (c: string) => c.repeat(64);
  const { root } = await open({ threads: [thread("cth_a", "One", { delivery: "addressed", state: "addressed", addressedBy: "external:codex:s1", addressedRevision: hash("b") })],
    handlers: { "canvas.board.revisions": () => ({ revisions: [{ hash: hash("a"), at: 1, author: "file" }, { hash: hash("b"), at: 2, author: "codex" }] }) } });
  await comments(root);
  await fire(button(root, /^Comment 1,/), "click");
  await act(async () => { await tick(); });
  expect(text(root)).toContain("Addressed in revision 2");
  await fire(button(root, /^Compare with revision 1$/), "click");
  expect(text(root)).toContain("Revision 1");
});

test("threads are grouped by whose turn it is; the composer stays inside the stage", () => {
  const agentLast = thread("b", "Two", { delivery: "read" });
  agentLast.comments.push({ id: "x", threadId: "b", author: "task:t-1", text: "Which one?", at: 2 });
  expect(groupThreads(numberThreads([thread("a", "One"), agentLast, thread("c", "Three", { delivery: "queued" }), thread("d", "Four", { state: "resolved" })])).map(x => [x.id, x.threads.map(t => t.n)])).toEqual([["drafts", [1]], ["you", [2]], ["agent", [3]], ["resolved", [4]]]);
  for (const point of [{ x: 0, y: 0 }, { x: 1000, y: 700 }, { x: -400, y: 5000 }]) {
    const p = composerPosition(point, { width: 1000, height: 700 });
    expect(p.x).toBeGreaterThanOrEqual(8); expect(p.x + 288).toBeLessThanOrEqual(1000); expect(p.y).toBeGreaterThanOrEqual(8); expect(p.y + 260).toBeLessThanOrEqual(700);
  }
});

// --- Review round 1 ------------------------------------------------------------

const settle = (ms = 30) => act(async () => { await new Promise(r => setTimeout(r, ms)); });
const isDisabled = (n: Node) => !!(n.getAttribute("disabled") ?? n.disabled);
const composerBox = (root: unknown) => must(all(root).find(n => attr(n, "data-composer") !== null), "composer box");
function later<T>() { let done!: (v: T) => void; return { promise: new Promise<T>(r => { done = r; }), done: (v: T) => done(v) }; }
const event = (seq: number, type: string, data: unknown) => ({ seq, at: 1, type, data } as unknown as ApiEvent);
const agentReply = (t: Thread, rev = 2): Thread => ({ ...t, rev, comments: [...t.comments, { id: `ccm_r${rev}`, threadId: t.id, author: "external:codex:s1", text: "Which one?", at: 2000 }] });
async function openRow(root: unknown, n: number) { await comments(root); await fire(button(must(all(root).find(x => attr(x, "data-threads") !== null), "list"), new RegExp(`^Comment ${n},`)), "click"); }

test("I6: the helper's messages are ones a board could really send", () => {
  for (const m of [{ t: "ready", v: 1, size: { w: 1, h: 1 } }, { t: "hit", hit: EMAIL, point: { x: 5, y: 5 } }]) expect(fromFrameSchema.safeParse(m).success).toBe(true);
});

test("I1: a sent reply is cleared at once, though its thread changes group, and cannot be sent twice", async () => {
  const t = agentReply(thread("cth_a", "One", { delivery: "read" }));
  const gate = later<unknown>();
  const { root, calls } = await open({ threads: [t], handlers: { "canvas.comment.reply": () => gate.promise } });
  await openRow(root, 1);
  await write(field(root, "Reply")!, "The second one");
  await fire(button(root, /^Reply$/), "click");
  await fire(button(root, /^Reply$/), "click").catch(() => {});
  await fire(field(root, "Reply")!, "keydown", { key: "Enter", metaKey: true });
  // Outside act, so the store's update and the component's own are not drawn together.
  gate.done({ thread: { ...t, rev: 3, delivery: "queued", comments: [...t.comments, { id: "ccm_x", threadId: t.id, author: "human", text: "The second one", at: 3000 }] } });
  await new Promise(r => setTimeout(r, 60));
  expect(called(calls, "canvas.comment.reply")).toHaveLength(1);
  expect(field(root, "Reply")!.value).toBe("");
  expect(isDisabled(button(root, /^Reply$/))).toBe(true);
  expect(dom!.doc.activeElement as unknown).toBe(field(root, "Reply"));
});

test("I1: an agent's reply while the person writes keeps the same text box, focused, with its text", async () => {
  const t = thread("cth_a", "One", { delivery: "read" });
  const { root, render, server } = await open({ threads: [t, thread("cth_b", "Two", { delivery: "read" })] });
  await openRow(root, 1);
  const box = field(root, "Reply")!;
  await write(box, "Typing");
  (dom!.doc as unknown as { activeElement: unknown }).activeElement = box;
  server[0] = agentReply(t);
  await render(stateWith({ canvas: [event(3, "canvas_comment", server[0])] }));
  expect(text(root)).toContain("Which one?");
  // It stays in the group it was opened in.
  expect(text(root)).toContain("With the agent 2");
  expect(field(root, "Reply")).toBe(box);
  expect(box.value).toBe("Typing");
  expect(dom!.doc.activeElement as unknown).toBe(box);
});

test("an agent's reply and what becomes of sent comments are announced; what the person does is not repeated", async () => {
  const a = thread("cth_a", "One", { delivery: "queued" }), b = thread("cth_b", "Two", { delivery: "draft" });
  const { root, render, server } = await open({ threads: [a, b] });
  const said = () => all(root).filter(n => attr(n, "role") === "status").map(text).join("|");
  expect(said()).not.toContain("Comment 1");
  let seq = 3;
  const becomes = async (...next: Thread[]) => { for (const t of next) server[server.findIndex(x => x.id === t.id)] = t; await render(stateWith({ canvas: next.map(t => event(seq++, "canvas_comment", t)) })); };
  await becomes({ ...a, rev: 2, delivery: "delivered" });
  expect(said()).toContain("Comment 1 delivered");
  await becomes({ ...agentReply({ ...a, delivery: "read" }, 3) });
  expect(said()).toContain("Codex replied to comment 1");
  await becomes({ ...agentReply(a, 4), delivery: "addressed", state: "addressed" }, { ...b, rev: 1, delivery: "queued" });
  expect(said()).toContain("Comment 1 addressed");
  expect(said()).not.toContain("omment 2");
});

test("text being written asks before the page is left, and only then", async () => {
  const t = thread("cth_a", "One", { delivery: "read" }), leaving = new Set<(e: unknown) => void>();
  const o = await open({ threads: [t] }), w = g.window as Ev;
  w.addEventListener = (type: string, f: (e: unknown) => void) => { if (type === "beforeunload") leaving.add(f); };
  w.removeEventListener = (type: string, f: (e: unknown) => void) => { if (type === "beforeunload") leaving.delete(f); };
  const asks = () => { let stopped = false; for (const f of leaving) f({ preventDefault() { stopped = true; } }); return stopped; };
  await openRow(o.root, 1);
  expect(asks()).toBe(false);
  await write(field(o.root, "Reply")!, "Half a thought");
  expect(asks()).toBe(true);
  await write(field(o.root, "Reply")!, "");
  expect(asks()).toBe(false);
});

test("the words beside the Send as I write switch turn it", async () => {
  const { root } = await open();
  await comments(root);
  const label = must(all(root).find(n => n.tagName === "label" && text(n) === "Send as I write"), "label"), box = must(all(root).find(n => attr(n, "role") === "switch"), "switch");
  const id = attr(box, "id") ?? (box as unknown as { id?: string }).id;
  expect(id).toBeTruthy();
  expect(attr(label, "for") ?? (label as unknown as { htmlFor?: string }).htmlFor ?? attr(label, "htmlFor")).toBe(id!);
});

test("U1: the send bar is below the list, never over an open thread's buttons; small screens get touch targets", async () => {
  const css = await Bun.file(new URL("../app/src/screens/canvas/canvas.css", import.meta.url)).text();
  expect(css).not.toContain("sticky; bottom");
  expect(css).toMatch(/\.cv-comments__list \{[^}]*overflow: auto/);
  expect(css).toMatch(/max-width: 767px[\s\S]*\.pc-disclosure > summary \{ min-height: var\(--control-touch\)/);
});

test("I1: a conflict caused by an agent's reply says so, and the text is kept", async () => {
  const t = thread("cth_a", "One", { delivery: "read" });
  const o = await open({ threads: [t], handlers: { "canvas.comment.reply": () => { o.server[0] = agentReply(t); throw Object.assign(new Error("stale"), { code: "conflict" }); } } });
  await openRow(o.root, 1);
  await write(field(o.root, "Reply")!, "But why?");
  await fire(button(o.root, /^Reply$/), "click");
  await settle();
  expect(alerts(o.root)).toContain("your text is kept");
  expect(field(o.root, "Reply")!.value).toBe("But why?");
});

test("I1: resolving keeps the thread open where it is, with focus, and says so", async () => {
  const t = thread("cth_a", "One", { delivery: "read" });
  const { root } = await open({ threads: [t], handlers: { "canvas.comment.setState": () => ({ thread: { ...t, rev: 1, state: "resolved" } }) } });
  await openRow(root, 1);
  await fire(button(root, /^Resolve$/), "click");
  await settle();
  expect(dom!.doc.activeElement as unknown).toBe(button(root, /^Reopen$/));
  expect(text(root)).toContain("Comment 1 resolved");
});

test("I2: a frame that went to another page shows no pins and takes no comment until it is brought back", async () => {
  const { root, calls } = await open({ threads: [thread("cth_a", "One")] });
  await load(root, "Sign in · A", [EMAIL]);
  const frame = () => all(root).find(n => n.tagName === "iframe" && attr(n, "title") === "Sign in · A")!;
  await commentMode(root);
  expect(pins(root)).toHaveLength(1);
  const before = frame(), second = await load(root, "Sign in · A", [SUBMIT]);
  expect(second.port).toBeNull();
  expect(pins(root)).toHaveLength(0);
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("Comments are paused");
  await clickBoard(root, "base/sign-in-a", 700, 420);
  await fire(button(boardEl(root, "base/sign-in-a"), /^Sign in · A/), "click", { detail: 1 });
  await fire(button(boardEl(root, "base/sign-in-a"), /^Sign in · A/), "click", { detail: 0 });
  expect(field(root)).toBeUndefined();
  expect(text(root)).toContain("another page");
  // Another board is not affected, and the way back loads this one again.
  await clickBoard(root, "base/pricing", 10, 10);
  expect(field(root)).toBeDefined();
  await fire(button(root, /^Back to Sign in · A$/), "click");
  expect(frame()).not.toBe(before);
  await load(root, "Sign in · A", [EMAIL]);
  expect(pins(root)).toHaveLength(1);
  await clickBoard(root, "base/sign-in-a", 700, 320);
  await write(field(root)!, "Here");
  await fire(button(root, /^Save draft$/), "click");
  expect(called(calls, "canvas.comment.add")[0]!.anchor).toMatchObject({ file: "sign-in-a.html", selector: EMAIL.selector });
});

test("I2: a navigation while a comment is being written keeps its text and waits for the way back", async () => {
  const { root, calls } = await open();
  await load(root, "Sign in · A", [EMAIL]);
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 700, 320);
  await write(field(root)!, "Half a thought");
  await load(root, "Sign in · A", []);
  expect(field(root)!.value).toBe("Half a thought");
  expect(isDisabled(button(root, /^Save draft$/))).toBe(true);
  await fire(composerBox(root), "keydown", { key: "Enter", ctrlKey: true });
  expect(called(calls, "canvas.comment.add")).toEqual([]);
  await fire(button(composerBox(root), /^Back to Sign in · A$/), "click");
  await load(root, "Sign in · A", [EMAIL]);
  await fire(button(root, /^Save draft$/), "click");
  expect(called(calls, "canvas.comment.add")[0]).toMatchObject({ text: "Half a thought" });
});

test("I2: a reload the page caused (a frame put back in the page gets a new window) is not a navigation", async () => {
  const { root } = await open({ threads: [thread("cth_a", "One")] });
  await load(root, "Sign in · A", [EMAIL]);
  must(all(root).find(n => n.tagName === "iframe" && attr(n, "title") === "Sign in · A"), "frame").contentWindow = undefined;
  expect((await load(root, "Sign in · A", [EMAIL])).port).not.toBeNull();
  expect(pins(root)).toHaveLength(1);
});

// The test DOM has no focus events: these stand in for the browser's.
test("I3, I6: a board that takes focus from a text box loses it again, under the pointer or after Tab", async () => {
  const listeners: Record<string, ((e: unknown) => void)[]> = {};
  const listen = (t: string, f: (e: unknown) => void) => { (listeners[t] ??= []).push(f); };
  listening = listen;
  const { root } = await open({ threads: [thread("cth_a", "One", { delivery: "read" })] });
  const emit = async (t: string, e: unknown = {}) => { await act(async () => { for (const f of listeners[t] ?? []) f(e); await tick(); }); };
  await openRow(root, 1);
  const doc = dom!.doc as unknown as { activeElement: unknown };
  const frame = () => must(all(root).find(n => n.tagName === "iframe" && attr(n, "title") === "Sign in · A"), "frame");
  (stage(root) as unknown as Ev).contains = () => true;
  const tab = () => Number((frame() as unknown as { tabIndex?: number }).tabIndex ?? attr(frame(), "tabIndex") ?? attr(frame(), "tabindex"));
  expect(tab()).toBe(0);
  const box = field(root, "Reply")!, reply = button(root, /^Reply$/);
  (box as unknown as Ev).matches = (q: string) => /textarea/.test(q);
  const focus = async (n: Node) => { doc.activeElement = n; await emit("focusin", { target: n }); };
  const steal = async (hover: boolean) => { const f = frame(); (f as unknown as Ev).tagName = "IFRAME"; (f as unknown as Ev).matches = (q: string) => q === ":hover" && hover; doc.activeElement = f; await emit("blur"); (f as unknown as Ev).tagName = "iframe"; };
  await focus(box);
  // While a text box has the focus no board takes the pointer, a tab stop or the keyboard.
  expect(tab()).toBe(-1);
  expect(String((stage(root) as unknown as Ev).className ?? attr(stage(root), "class"))).toContain("is-writing");
  await steal(true);
  expect(doc.activeElement).toBe(box);
  await emit("keydown", { key: "Tab" });
  await steal(false);
  expect(doc.activeElement).toBe(box);
  // Tab that landed on a control of the page did not go to the board.
  await emit("keydown", { key: "Tab" });
  await focus(reply);
  await steal(false);
  expect(doc.activeElement).toBe(reply);
  expect(tab()).toBe(0);
  // Tab, or the pointer, into a selected board is the person's choice.
  await emit("keydown", { key: "Tab" });
  await steal(false);
  expect(doc.activeElement).toBe(frame());
  await focus(reply);
  await steal(true);
  expect(doc.activeElement).toBe(frame());
});

test("a board that takes focus does not leave the page scrolled away where the person was", async () => {
  const listeners: Record<string, ((e: unknown) => void)[]> = {};
  listening = (t: string, f: (e: unknown) => void) => { (listeners[t] ??= []).push(f); };
  const { root } = await open({ threads: [thread("cth_a", "One", { delivery: "read" })] });
  const emit = async (t: string, e: unknown = {}) => { await act(async () => { for (const f of listeners[t] ?? []) f(e); await tick(); }); };
  await openRow(root, 1);
  const doc = dom!.doc as unknown as { activeElement: unknown };
  const frame = () => must(all(root).find(n => n.tagName === "iframe" && attr(n, "title") === "Sign in · A"), "frame");
  (stage(root) as unknown as Ev).contains = () => true;
  const box = field(root, "Reply")!, reply = button(root, /^Reply$/);
  (box as unknown as Ev).matches = (q: string) => /textarea/.test(q);
  // The page's scroller. A board that takes focus makes the browser scroll its frame into view.
  const page = { scrollTop: 0, contains: () => true };
  const focus = async (n: Node) => { doc.activeElement = n; await emit("focusin", { target: n }); };
  const steal = async () => { const f = frame(); (f as unknown as Ev).tagName = "IFRAME"; (f as unknown as Ev).matches = () => false; doc.activeElement = f; page.scrollTop = 0; await emit("scroll", { target: page }); await emit("blur"); (f as unknown as Ev).tagName = "iframe"; };
  await focus(reply);
  // The person scrolled to the end.
  page.scrollTop = 580; await emit("scroll", { target: page });
  await steal();
  expect(doc.activeElement).toBe(reply);
  expect(page.scrollTop).toBe(580);
  // Again, and with the person writing.
  await focus(box);
  await steal();
  expect(doc.activeElement).toBe(box);
  expect(page.scrollTop).toBe(580);
});

test("I5: leaving comment mode during a slow save neither saves twice nor drops what is written next", async () => {
  const gate = later<unknown>();
  const { root, calls } = await open({ handlers: { "canvas.comment.add": () => gate.promise } });
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 300, 200);
  await write(field(root)!, "First");
  await fire(button(root, /^Save draft$/), "click");
  await commentMode(root); await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 600, 500);
  await fire(composerBox(root), "keydown", { key: "Enter", ctrlKey: true });
  await fire(button(root, /^Save draft$/), "click");
  expect(called(calls, "canvas.comment.add")).toHaveLength(1);
  // A box that takes typing anyway must not lose it.
  await write(field(root)!, "Second, different");
  await act(async () => { gate.done({ thread: thread("cth_1", "First") }); await tick(); });
  expect(field(root)!.value).toBe("Second, different");
  expect(isDisabled(button(root, /^Save draft$/))).toBe(false);
});

test("I5: a save that fails after comment mode was left keeps the text and says why when writing again", async () => {
  const gate = later<void>();
  const { root } = await open({ handlers: { "canvas.comment.add": async () => { await gate.promise; throw new Error("The disk is full."); } } });
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 300, 200);
  await write(field(root)!, "First");
  await fire(button(root, /^Save draft$/), "click");
  await commentMode(root);
  await act(async () => { gate.done(); await tick(); });
  expect(text(root)).toContain("The disk is full.");
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 300, 200);
  expect(field(root)!.value).toBe("First");
});

test("I6: Enter alone is a new line, in the composer and in a reply", async () => {
  const { root, calls } = await open({ threads: [thread("cth_a", "One", { delivery: "read" })] });
  await openRow(root, 1);
  await write(field(root, "Reply")!, "A reply");
  await fire(field(root, "Reply")!, "keydown", { key: "Enter" });
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 300, 200);
  await write(field(root)!, "A comment");
  await fire(composerBox(root), "keydown", { key: "Enter" });
  await fire(composerBox(root), "keydown", { key: "Enter", ctrlKey: true, isComposing: true });
  expect(calls.filter(c => /comment\.(add|reply)/.test(c.op))).toEqual([]);
});

test("I6: a second click while a comment is saved or sent does nothing", async () => {
  const add = later<unknown>(), send = later<unknown>(), t = thread("cth_a", "One");
  const { root, calls } = await open({ project: { ...projectState(), attachments: [attachment()] }, threads: [t], handlers: { "canvas.comment.add": () => add.promise, "canvas.comment.send": () => send.promise } });
  await comments(root);
  const sender = button(root, /^Send 1 comment$/);
  // Two clicks before the page is drawn again.
  await act(async () => { const key = Object.keys(sender.l!).find(k => k.toLowerCase().startsWith("click"))!; const ev = { target: sender, currentTarget: sender, preventDefault() {}, stopPropagation() {} }; sender.l![key]!.call(sender, ev); sender.l![key]!.call(sender, { ...ev }); await tick(); });
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 300, 200);
  await write(field(root)!, "New");
  const box = composerBox(root);
  await act(async () => { const key = Object.keys(box.l!).find(k => k.toLowerCase().startsWith("keydown"))!; for (let i = 0; i < 2; i++) box.l![key]!.call(box, { key: "Enter", ctrlKey: true, target: box, currentTarget: box, preventDefault() {}, stopPropagation() {} }); await tick(); });
  expect(called(calls, "canvas.comment.send")).toHaveLength(1);
  expect(called(calls, "canvas.comment.add")).toHaveLength(1);
});

test("I6: closing the composer gives focus back to where it came from", async () => {
  const { root } = await open();
  await fire(stage(root), "keydown", { key: "c" });
  const title = button(boardEl(root, "base/sign-in-a"), /^Sign in · A/);
  (dom!.doc as unknown as { activeElement: unknown }).activeElement = title;
  await fire(title, "click", { detail: 0 });
  await fire(title, "click", { detail: 0 });
  expect(dom!.doc.activeElement as unknown).toBe(field(root));
  await fire(composerBox(root), "keydown", { key: "Escape" });
  expect(dom!.doc.activeElement as unknown).toBe(title);
});

test("I6: the last of two clicks wins, whichever board answers first", async () => {
  const { root } = await open();
  const board = await load(root, "Sign in · A", []);
  const asked: Ev[] = [];
  board.port.onmessage = e => { if ((e.data as Ev).t === "probe") asked.push(e.data as Ev); };
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 700, 320);
  await clickBoard(root, "base/sign-in-a", 700, 420);
  await board.say({ t: "element", id: asked[1]!.id, hit: SUBMIT });
  await board.say({ t: "element", id: asked[0]!.id, hit: EMAIL });
  expect(text(composerBox(root))).toContain("Sign in");
  expect(text(composerBox(root))).not.toContain("Your work email");
});

test("I6: a comment on a scrolled board is anchored in its page, not its window", async () => {
  const { root, calls } = await open();
  const board = await load(root, "Sign in · A", []);
  await board.say({ t: "scrolled", x: 0, y: 500 });
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 300, 200);
  await write(field(root)!, "Below");
  await fire(button(root, /^Save draft$/), "click");
  expect(called(calls, "canvas.comment.add")[0]!.anchor).toMatchObject({ boardX: 300, boardY: 700 });
});

test("I6: when a board is ready it is asked where its comments are", async () => {
  const { root } = await open({ threads: [thread("cth_a", "One", { anchor: { selector: SUBMIT.selector, text: SUBMIT.text } })] });
  await settle(20);
  const board = await load(root, "Sign in · A", [SUBMIT]);
  await settle(300);
  board.heard.length = 0;
  await board.say({ t: "ready", v: 1, size: { w: 1200, h: 800 } });
  await settle(300);
  expect(board.heard.filter(m => m.t === "locate")).toHaveLength(1);
});

test("I6: in comment mode a selected board has no tab stop", async () => {
  const { root } = await open();
  const tab = () => all(root).filter(n => n.tagName === "iframe").map(n => Number((n as unknown as { tabIndex?: number }).tabIndex ?? attr(n, "tabIndex") ?? attr(n, "tabindex")));
  await clickBoard(root, "base/sign-in-a", 10, 10);
  expect(tab()).toEqual([0, -1]);
  await commentMode(root);
  expect(tab()).toEqual([-1, -1]);
});

test("I6: an outline is cut to its board, whatever the board says", () => {
  for (const rect of [{ x: -500, y: -500, w: 9e9, h: 9e9 }, { x: 5000, y: 5000, w: 10, h: 10 }, { x: 100, y: 100, w: -50, h: Number.NaN }]) {
    const r = outlineRect(rect, { w: 1200, h: 800 }, 0.5, { x: 0, y: 0 });
    expect(r.x).toBeGreaterThanOrEqual(0); expect(r.y).toBeGreaterThanOrEqual(0); expect(r.w).toBeGreaterThanOrEqual(0); expect(r.h).toBeGreaterThanOrEqual(0);
    expect(r.x + r.w).toBeLessThanOrEqual(600); expect(r.y + r.h).toBeLessThanOrEqual(400);
  }
});

test("I6: with Send as I write on, the composer says that saving sends", async () => {
  const project = projectState();
  (project.project as { sendMode: string }).sendMode = "immediate";
  const { root } = await open({ project });
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 300, 200);
  expect(text(root)).toContain("It is sent when you save it.");
});

test("I6: another project opens with nothing of the last one: no composer, no open thread", async () => {
  const { root } = await open({ threads: [thread("cth_a", "One")], handlers: { "canvas.project.get": p => projectState({ id: String(p.id) }) } });
  await openRow(root, 1);
  await commentMode(root);
  await clickBoard(root, "base/sign-in-a", 300, 200);
  await show(OTHER_ID);
  expect(field(root)).toBeUndefined();
  expect(all(root).some(n => attr(n, "aria-expanded") === "true" && /^Comment/.test(attr(n, "aria-label") ?? ""))).toBe(false);
});

test("M1: switching project while comments are sent view by view sends only the first project's", async () => {
  const gate = later<unknown>();
  const { root, calls } = await open({ threads: [thread("cth_a", "One"), thread("cth_b", "Two", { anchor: { view: "checkout:x" } })], handlers: {
    "canvas.project.get": p => projectState({ id: String(p.id) }), "canvas.comment.list": p => ({ threads: p.id === PROJECT_ID ? [thread("cth_a", "One"), thread("cth_b", "Two", { anchor: { view: "checkout:x" } })] : [], more: false }),
    "canvas.comment.send": async () => { await gate.promise; return { batches: [{ id: "cb", projectId: PROJECT_ID, view: "base", threadIds: ["cth_a"], at: 1, error: "Old project." }], threads: [thread("cth_a", "One", { rev: 1, delivery: "queued" })] }; } } });
  await comments(root);
  await fire(button(root, /^Send to an agent$/), "click");
  await show(OTHER_ID);
  await act(async () => { gate.done({}); await tick(); });
  await settle();
  expect(called(calls, "canvas.comment.send").map(p => [p.id, p.view])).toEqual([[PROJECT_ID, "base"], [PROJECT_ID, "checkout:x"]]);
  // What came back belongs to the other project, so it is not shown here.
  expect(text(root)).not.toContain("Old project.");
  expect(pins(root)).toHaveLength(0);
});

test("G1: a pin looks the same in either theme: it sits on a board, which has its own colours", async () => {
  const { root } = await open({ threads: [thread("cth_a", "One")] });
  expect(attr(pins(root)[0]!, "data-theme")).toBe("light");
});

test("M2: Send sends exactly the drafts its label counts, not ones that appeared meanwhile", async () => {
  const sent = [thread("cth_a", "One"), thread("cth_b", "Two")];
  const { root, calls, server } = await open({ project: { ...projectState(), attachments: [attachment()] }, threads: sent, handlers: { "canvas.comment.send": () => ({ batches: [], threads: [] }) } });
  await comments(root);
  expect(text(root)).toContain("2 drafts");
  // A draft made in another tab arrives after the label was drawn.
  server.push(thread("cth_other_tab", "Elsewhere"));
  await fire(button(root, /^Send 2 comments$/), "click");
  expect(called(calls, "canvas.comment.send")).toEqual([{ id: PROJECT_ID, threads: ["cth_a", "cth_b"] }]);
});

test("M5: a comment whose saved place is off the board does not claim that its element is gone", async () => {
  const { root } = await open({ threads: [thread("cth_a", "Footer overlaps", { anchor: { boardX: 5000, boardY: 100 } })] });
  const unplaced = button(root, /1 not placed/);
  expect(unplaced.getAttribute("title")).not.toContain("gone");
  expect(unplaced.getAttribute("title")).toContain("saved place");
});

test("M7: a board that answers late does not open the composer after the person moved to another field", async () => {
  const { root } = await open({ threads: [thread("cth_a", "One", { delivery: "read" })] });
  const board = await load(root, "Sign in · A", []);
  const asked: Ev[] = [];
  board.port.onmessage = e => { if ((e.data as Ev).t === "probe") asked.push(e.data as Ev); };
  await commentMode(root);
  await openRow(root, 1);
  const doc = dom!.doc as unknown as { activeElement: unknown };
  const box = field(root, "Reply")!;
  (box as unknown as Ev).matches = (q: string) => /textarea/.test(q);
  await clickBoard(root, "base/sign-in-a", 700, 320);
  expect(asked).toHaveLength(1);
  // The person goes on to the reply box before the board has answered.
  doc.activeElement = box;
  await board.say({ t: "element", id: asked[0]!.id, hit: EMAIL });
  expect(all(root).some(n => attr(n, "data-composer") !== null)).toBe(false);
  expect(doc.activeElement).toBe(box);
});

test("a draft thread kept open is listed under Drafts, not under the group it was opened in", () => {
  const reply = thread("a", "One", { delivery: "draft" });
  const [n] = numberThreads([reply]);
  expect(groupThreads([n!], { id: "a", group: "agent" }).map(g => g.id)).toEqual(["drafts"]);
  // Anything else stays where it was opened.
  const read = numberThreads([thread("b", "Two", { delivery: "read" })]);
  expect(groupThreads(read, { id: "b", group: "you" }).map(g => g.id)).toEqual(["you"]);
});

test("P2-2: after a requested text change the pin stays on the element and the thread says it changed as requested, not that it is gone", async () => {
  // The comment was on "Sign up"; the agent renamed the button and addressed the thread. The board's button now says "Sign in".
  const { root } = await open({ threads: [
    thread("cth_a", "Say Sign in", { delivery: "addressed", state: "addressed", addressedRevision: "f".repeat(64), anchor: { selector: SUBMIT.selector, text: "Sign up", relX: 0.5, relY: 0.5, boardX: 700, boardY: 420 } }),
    thread("cth_b", "Make it bigger", { delivery: "read", anchor: { selector: SUBMIT.selector, text: "Sign up", relX: 0.5, relY: 0.5, boardX: 700, boardY: 420 } }),
  ] });
  await load(root, "Sign in · A", [SUBMIT]);
  await act(async () => { await new Promise(r => setTimeout(r, 350)); });
  for (const p of pins(root)) expect(attr(p, "aria-label")).not.toContain("element changed");
  await openRow(root, 1);
  expect(text(root)).not.toContain("The element is gone");
  expect(text(root)).toContain("Changed as requested");
  await openRow(root, 2);
  expect(text(root)).not.toContain("The element is gone");
  expect(text(root)).toContain("Its text changed");
});
