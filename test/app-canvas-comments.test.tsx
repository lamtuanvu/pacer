/** DOM tests for comments on the canvas: picking by mouse and keyboard, pins, the composer, threads and the send bar. */
import { afterEach, beforeEach, expect, test } from "bun:test";
import { act } from "preact/test-utils";
import { initialState, type StoreState } from "../app/src/data/store";
import { TaskContext } from "../app/src/screens/task-shared";
import { CanvasPage } from "../app/src/screens/canvas/CanvasPage";
import { agentStatus, composerPosition, groupThreads, numberThreads, numberWords, placePins, sendPlan } from "../app/src/screens/canvas/comment-model";
import { forgetText } from "../app/src/screens/canvas/use-comments";
import type { ElementHit } from "../src/canvas/anchor";
import type { Thread } from "../src/canvas/comments";
import type { ApiEvent } from "../src/api/protocol";
import { domText, installDom, mount, tick, until, unmount, type TestDom } from "./app-setup-health-dom";
import { attachment, boardState, fakeClient, PROJECT_ID, projectState, thread, type Handler } from "./app-canvas-fixtures";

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
  frame.contentWindow = { postMessage: (_m: unknown, _o: string, ports: MessagePort[]) => { port = ports[0]!; } };
  frame._listeners.load!({});
  const heard: Ev[] = [], p = port as unknown as MessagePort;
  const find = (s: unknown) => elements.find(e => e.selector === s) ?? null;
  p.onmessage = e => {
    const m = e.data as Ev;
    heard.push(m);
    if (m.t === "probe") p.postMessage({ t: "element", id: m.id, hit: elements.find(h => Number(m.x) >= h.rect.x && Number(m.x) <= h.rect.x + h.rect.w && Number(m.y) >= h.rect.y && Number(m.y) <= h.rect.y + h.rect.h) ?? null });
    if (m.t === "step") p.postMessage({ t: "element", id: m.id, hit: elements[elements.findIndex(x => x.selector === m.from) + Number(m.by)] ?? null });
    if (m.t === "locate") p.postMessage({ t: "located", id: m.id, items: (m.anchors as Ev[]).map(a => ({ key: a.key, bySelector: find(a.selector), byText: elements.find(x => x.text === a.text) ?? null })) });
  };
  const say = async (m: unknown) => { await act(async () => { p.postMessage(m); await new Promise(r => setTimeout(r, 60)); }); };
  await say({ t: "ready", size: { w: 1200, h: 800 } });
  return { port: p, heard, say };
}
const EMAIL: ElementHit = { selector: "form > input:nth-of-type(1)", text: "Your work email", rect: { x: 600, y: 300, w: 400, h: 40 } };
const SUBMIT: ElementHit = { selector: "form > button:nth-of-type(1)", text: "Sign in", rect: { x: 600, y: 400, w: 200, h: 40 } };

let dom: TestDom | null = null;
const g = globalThis as Record<string, unknown>;
const previous = { ResizeObserver: g.ResizeObserver, cancelAnimationFrame: g.cancelAnimationFrame };
beforeEach(() => {
  g.ResizeObserver = class { observe() {} unobserve() {} disconnect() {} };
  g.cancelAnimationFrame = (id: number) => clearTimeout(id);
});
afterEach(async () => {
  if (dom) { await unmount(dom); dom.restore(); dom = null; }
  forgetText();
  for (const [key, value] of Object.entries(previous)) { if (value === undefined) delete g[key]; else g[key] = value; }
});

async function open({ threads = [], handlers = {}, project = projectState(), narrow = false, state = stateWith() }: { threads?: Thread[]; handlers?: Record<string, Handler>; project?: ReturnType<typeof projectState>; narrow?: boolean; state?: StoreState } = {}) {
  dom = installDom();
  if (narrow) (g.window as Ev).matchMedia = (q: string) => ({ matches: /<=|max-width/.test(q), addEventListener() {}, removeEventListener() {} });
  // A little service: the thread list is whatever the writes left.
  const server = [...threads];
  const fake = fakeClient({
    "canvas.project.list": () => ({ projects: [] }), "canvas.board.revisions": () => ({ revisions: [] }), "canvas.project.get": () => project,
    "canvas.comment.list": () => ({ threads: [...server], more: false }),
    "canvas.comment.add": p => { const t = thread(`cth_${server.length + 1}`, String(p.text), { anchor: p.anchor as never }); server.push(t); return { thread: t }; },
    ...handlers,
  });
  const ui = (s: StoreState) => <TaskContext.Provider value={{ state: s, api: fake.client as never }}><CanvasPage projectId={PROJECT_ID} query={{ repo: null, scope: null }} /></TaskContext.Provider>;
  await mount(dom, ui(state));
  const root = dom.container as unknown;
  await until(() => all(root).some(n => attr(n, "data-stage") !== null), 3000);
  await act(async () => { await tick(); });
  return { ...fake, root, server, render: async (s: StoreState) => { await mount(dom!, ui(s)); await act(async () => { await tick(); }); } };
}
const comments = async (root: unknown) => fire(must(all(root).find(n => attr(n, "role") === "tab" && /Comments/.test(text(n))), "Comments tab"), "click");
const commentMode = (root: unknown) => fire(button(root, /^Comment mode$/), "click");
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
  expect(called(calls, "canvas.comment.add")).toEqual([{ id: PROJECT_ID, text: "Add a visible label.", anchor: { board: "sign-in-a", view: "base", file: "sign-in-a.html", selector: EMAIL.selector, text: EMAIL.text, relX: 0.25, relY: 0.5, boardX: 700, boardY: 320 } }]);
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
  for (const m of [{ t: "hit", hit: evil, at: { x: 5, y: 5 } }, { t: "element", id: 1, hit: evil }, { t: "element", id: 999, hit: evil }, { t: "located", id: 7, items: [{ key: "x", bySelector: evil, byText: null }] }, { t: "send" }, "x", null]) await board.say(m);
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
  expect(agentStatus([seen], "base", 90_000, () => undefined)).toMatchObject({ tone: "idle", title: "Codex is attached, not waiting", detail: "It reads comments at its next turn." });
});

test("the send bar sends the drafts, and has nothing to send without one", async () => {
  const project = { ...projectState(), attachments: [attachment()] };
  const threads = [thread("cth_a", "One"), thread("cth_b", "Two")];
  const { root, calls } = await open({ project, threads, handlers: { "canvas.comment.send": () => ({ batches: [], threads: threads.map(t => ({ ...t, rev: 1, delivery: "delivered" })) }) } });
  await comments(root);
  expect(text(root)).toContain("2 drafts, not sent yet");
  await fire(button(root, /^Send 2 comments$/), "click");
  expect(called(calls, "canvas.comment.send")).toEqual([{ id: PROJECT_ID }]);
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

test("with no agent attached the send bar offers to start one, once per view", async () => {
  const { root, calls } = await open({ threads: [thread("cth_a", "One"), thread("cth_b", "Two", { anchor: { view: "checkout:x" } })], handlers: { "canvas.comment.send": () => ({ batches: [], threads: [] }) } });
  await comments(root);
  await fire(button(root, /^Send to an agent$/), "click");
  expect(called(calls, "canvas.comment.send")).toEqual([{ id: PROJECT_ID, view: "base", new_agent: true }, { id: PROJECT_ID, view: "checkout:x", new_agent: true }]);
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

test("times: the service gives a comment's in seconds", async () => {
  const at = Date.now() / 1000 - 360, t = thread("cth_a", "One", { delivery: "queued", updatedAt: at });
  t.comments[0]!.at = at;
  const { root } = await open({ threads: [t] });
  await comments(root);
  expect(text(root)).toContain("1 comment sent 6m ago");
  await fire(button(root, /^Comment 1,/), "click");
  expect(text(root)).not.toContain("1970");
});

test("queued comments after a reload take their reason from Needs you", async () => {
  const state = stateWith({ snapshot: { seq: 1, at: 1, tasks: [], attention: [{ id: `canvas_delivery:${PROJECT_ID}/base`, kind: "canvas_delivery", detail: "Its task ended." }] } as never });
  const { root } = await open({ state, threads: [thread("cth_a", "One", { delivery: "queued" })] });
  await comments(root);
  expect(text(root)).toContain("Its task ended.");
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
