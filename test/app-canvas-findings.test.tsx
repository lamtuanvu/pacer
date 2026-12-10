/** DOM tests for the canvas findings panel (board CanvasFindings): counts in words, override, highlight, held states, Regenerate. */
import { afterEach, beforeEach, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { act } from "preact/test-utils";
import { initialState, type StoreState } from "../app/src/data/store";
import { TaskContext } from "../app/src/screens/task-shared";
import { CanvasPage } from "../app/src/screens/canvas/CanvasPage";
import { BoardStatusBlock } from "../app/src/screens/canvas/FindingsPanel";
import { BoardFrame, PreviewFrame } from "../app/src/screens/canvas/BoardFrame";
import type { Finding } from "../src/canvas/findings";
import type { ApiEvent } from "../src/api/protocol";
import { domText, installDom, mount, tick, until, unmount, type TestDom } from "./app-setup-health-dom";
import { boardState, fakeClient, PROJECT_ID, projectState, type Handler } from "./app-canvas-fixtures";

type Ev = Record<string, unknown>;
type Node = { childNodes: Node[]; nodeType: number; tagName: string; data?: string; style: Record<string, unknown>; l?: Record<string, (e: unknown) => void>; _listeners: Record<string, (e: unknown) => void>; getAttribute(n: string): string | null; contentWindow?: unknown; parentNode: Node | null };
const all = (root: unknown): Node[] => { const out: Node[] = []; const walk = (n: Node) => { if (n.nodeType === 1) out.push(n); n.childNodes.forEach(walk); }; walk(root as Node); return out; };
const text = (n: unknown): string => domText(n as never);
const attr = (n: Node, name: string) => n.getAttribute(name);
const must = <T,>(n: T | undefined, what: string): T => { if (!n) throw new Error(`missing ${what}`); return n; };
async function fire(node: Node, type: string, props: Ev = {}) {
  const ev: Ev = { type, target: node, currentTarget: node, defaultPrevented: false, preventDefault() { ev.defaultPrevented = true; }, stopPropagation() {}, ...props };
  const slot = Object.keys(node.l ?? {}).find(k => [`${type}false`, `${type}true`].includes(k.toLowerCase()));
  if (!slot) throw new Error(`no ${type} handler on <${node.tagName}>`);
  await act(async () => { node.l![slot]!.call(node, ev); await tick(); });
  // Effects that start work run when the act ends; their answers show in the next one.
  for (let i = 0; i < 3; i++) await act(async () => { await tick(); });
  return ev;
}
const label = (n: Node) => attr(n, "aria-label") ?? text(n);
const button = (root: unknown, name: RegExp) => must(all(root).find(n => n.tagName === "button" && name.test(label(n))), `button ${name}`);
const hasButton = (root: unknown, name: RegExp) => all(root).some(n => n.tagName === "button" && name.test(label(n)));
const boardEl = (root: unknown, key: string) => must(all(root).find(n => attr(n, "data-board") === key), `board ${key}`);
const tab = (root: unknown, name: RegExp) => must(all(root).find(n => attr(n, "role") === "tab" && name.test(text(n))), `tab ${name}`);

const finding = (rule: string, severity: Finding["severity"], message: string, over: Partial<Finding> = {}): Finding =>
  ({ id: `f_${rule}`, projectId: PROJECT_ID, board: "sign-in-a", view: "base", hash: "a".repeat(64), plugin: "pacer-design", rule, severity, message, ...over });
const CONTRAST = finding("a11y.contrast", "block", "contrast 2.56:1 is below 4.5:1 for text (#a1a1aa on #ffffff)", { selector: "input.field-email" });
const NAME = finding("a11y.name", "block", "input control has no accessible name (label, aria-label or text)", { selector: "#password" });
const OVERFLOW = finding("layout.overflow", "warn", "text is wider than its box", { selector: "main > .card" });
const LIMITS = finding("check.limits", "info", "Not fully checked: 2 elements were skipped because the report reached its size limit");
const STALE = finding("system.stale", "warn", "the design system source has changed since system/ was extracted; run system-init extract with force to regenerate it");
const UNVERIFIED = finding("render.unverified", "block", "Not verified: no renderer", { plugin: "pacer" });

const OPS = ["canvas.project.list", "canvas.project.get", "canvas.board.set", "canvas.board.revisions", "canvas.finding.list", "canvas.kind.list", "plugin.tool.call"];
function stateWith(): StoreState {
  const base = initialState();
  return { ...base, connected: true, snapshot: { seq: 1, at: 1000, tasks: [] } as never, features: { ...base.features, ops: new Set(OPS) } };
}
const KIND = { kind: "design", title: "Design", plugin: "pacer-design", state: "ready", enabled: true, tools: [], commands: [], skills: [] };

let dom: TestDom | null = null;
const g = globalThis as Record<string, unknown>;
const previous = { ResizeObserver: g.ResizeObserver, cancelAnimationFrame: g.cancelAnimationFrame };
beforeEach(() => { g.ResizeObserver = class { observe() {} unobserve() {} disconnect() {} }; g.cancelAnimationFrame = (id: number) => clearTimeout(id); });
afterEach(async () => {
  if (dom) { await unmount(dom); dom.restore(); dom = null; }
  for (const [key, value] of Object.entries(previous)) { if (value === undefined) delete g[key]; else g[key] = value; }
});

const twoBoards = (kinds: string[] = ["design"]) => ({ ...projectState({ boards: [boardState("sign-in-a", { title: "Sign in · A" }), boardState("sign-in-b", { title: "Sign in · B", x: 1280, status: "ready" })] }), check_kinds: kinds });
async function open(findings: Finding[], handlers: Record<string, Handler> = {}, project = twoBoards()) {
  dom = installDom();
  const fake = fakeClient({
    "canvas.project.list": () => ({ projects: [] }), "canvas.board.revisions": () => ({ revisions: [] }), "canvas.project.get": () => project,
    "canvas.finding.list": () => ({ findings }), "canvas.kind.list": () => ({ kinds: [KIND] }),
    "canvas.board.set": () => project, ...handlers,
  });
  const ui = (s: StoreState) => <TaskContext.Provider value={{ state: s, api: fake.client as never }}><CanvasPage projectId={PROJECT_ID} board="sign-in-a" query={{ repo: null, scope: null }} /></TaskContext.Provider>;
  await mount(dom, ui(stateWith()));
  const root = dom.container as unknown;
  await until(() => all(root).some(n => attr(n, "data-stage") !== null), 3000);
  await act(async () => { await tick(); });
  return { ...fake, root, render: async (s: StoreState) => { await mount(dom!, ui(s)); await act(async () => { await tick(); }); } };
}

/** A board's document: it records what the page tells it, as the bridge script would receive it. */
async function load(root: unknown, title: string) {
  const frame = must(all(root).find(n => n.tagName === "iframe" && attr(n, "title") === title), `frame ${title}`);
  let port: MessagePort | null = null;
  const inbox = (frame.contentWindow ??= { take: (_: MessagePort) => {}, postMessage(_m: unknown, _o: string, ports: MessagePort[]) { (this as any).take(ports[0]!); } } as never) as unknown as { take: (p: MessagePort) => void };
  inbox.take = p => { port = p; };
  await act(async () => { frame._listeners.load!({}); });
  const heard: Ev[] = [], p = port as unknown as MessagePort;
  p.onmessage = e => { heard.push(e.data as Ev); };
  await act(async () => { p.postMessage({ t: "ready", v: 1, size: { w: 1200, h: 800 } }); await new Promise(r => setTimeout(r, 60)); });
  return { heard };
}

// --- Counts in words, and the Ready action -----------------------------------

test("a board with two block findings says '2 blocking' in its header and in the Findings tab", async () => {
  const { root } = await open([CONTRAST, NAME]);
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("2 blocking");
  expect(text(tab(root, /Findings/))).toContain("2");
  await fire(tab(root, /Findings/), "click");
  expect(text(root)).toContain("2 findings on Sign in · A");
  expect(text(root)).toContain("a11y.contrast");
  expect(text(root)).toContain("contrast 2.56:1 is below 4.5:1");
});

test("the header says '1 warning' for warnings only, and 'No findings' for a checked board", async () => {
  const { root } = await open([{ ...OVERFLOW, board: "sign-in-b" }]);
  expect(text(boardEl(root, "base/sign-in-b"))).toContain("1 warning");
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("No findings");
});

test("a board nobody could render says 'Not verified' in its header and in the panel", async () => {
  const { root } = await open([UNVERIFIED]);
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("Not verified");
  await fire(tab(root, /Findings/), "click");
  expect(text(root)).toContain("Not verified: no renderer");
  expect(text(root)).toContain("Open the canvas in the app or a browser tab so a page can render the board, then check again.");
});

test("a person's Ready action becomes 'Override and mark ready', and it passes override_findings", async () => {
  const { root, calls } = await open([CONTRAST, NAME]);
  await fire(tab(root, /Findings/), "click");
  expect(hasButton(root, /^Ready$/)).toBe(false);
  expect(text(root)).toContain("2 blocking findings are open. Your override is recorded for this content only. Agents cannot override; they fix the findings.");
  await fire(button(root, /Override and mark ready/), "click");
  expect(calls.filter(c => c.op === "canvas.board.set").map(c => c.params)).toEqual([{ id: PROJECT_ID, board: "sign-in-a", expect_rev: 3, status: "ready", override_findings: true }]);
});

test("Ready and Approved are held in words while a block finding is open", async () => {
  const { root } = await open([CONTRAST]);
  await fire(tab(root, /Findings/), "click");
  expect(hasButton(root, /Ready held/)).toBe(true);
  expect(hasButton(root, /Approved held/)).toBe(true);
});

test("without a blocking finding the status control is the normal one and no override is offered", async () => {
  const { root } = await open([OVERFLOW]);
  await fire(tab(root, /Findings/), "click");
  expect(hasButton(root, /Override and mark ready/)).toBe(false);
  expect(hasButton(root, /^Ready$/)).toBe(true);
  expect(hasButton(root, /^Approved$/)).toBe(true);
});

test("an agent never gets the override, and is told why Ready is held", async () => {
  dom = installDom();
  const board = boardState("sign-in-a", { title: "Sign in · A" });
  await mount(dom, <BoardStatusBlock board={board} blocking={4} unverified={false} human={false} busy={false} message={null} onStatus={() => {}} onOverride={() => {}} />);
  const root = dom.container as unknown;
  expect(hasButton(root, /Override/)).toBe(false);
  expect(text(root)).toContain("Ready is held: 4 blocking findings are open. Fix them and set Ready again. Only the person can override.");
  expect(text(root)).not.toMatch(/override is recorded/);
});

// --- Highlight through the bridge ---------------------------------------------

test("selecting a finding highlights its element through the bridge; again, or Escape, clears it", async () => {
  const { root } = await open([CONTRAST, NAME]);
  const board = await load(root, "Sign in · A");
  await fire(tab(root, /Findings/), "click");
  const row = button(root, /Block finding, a11y\.contrast/);
  expect(attr(row, "aria-pressed")).toBe("false");
  await fire(row, "click");
  expect(board.heard.filter(m => m.t === "highlight")).toEqual([{ t: "highlight", selector: "input.field-email" }]);
  expect(attr(button(root, /Block finding, a11y\.contrast/), "aria-pressed")).toBe("true");
  expect(text(root)).toContain("Highlighted on the board");
  await fire(button(root, /Block finding, a11y\.contrast/), "click");
  expect(board.heard.filter(m => m.t === "highlight").at(-1)).toEqual({ t: "highlight", selector: null });
  expect(text(root)).not.toContain("Highlighted on the board");
  await fire(button(root, /Block finding, a11y\.name/), "click");
  expect(board.heard.filter(m => m.t === "highlight").at(-1)).toEqual({ t: "highlight", selector: "#password" });
  await fire(button(root, /Block finding, a11y\.name/), "keydown", { key: "Escape" });
  expect(board.heard.filter(m => m.t === "highlight").at(-1)).toEqual({ t: "highlight", selector: null });
});

test("a finding with no element is a plain row, not a button that highlights nothing", async () => {
  const { root } = await open([LIMITS]);
  await fire(tab(root, /Findings/), "click");
  expect(hasButton(root, /Info finding, check\.limits/)).toBe(false);
  expect(text(root)).toContain("check.limits");
});

// --- Regenerate ----------------------------------------------------------------

test("a system.stale finding shows Regenerate, which calls system-init with force", async () => {
  const { root, calls } = await open([STALE], { "plugin.tool.call": () => ({ plugin: "pacer-design", isError: false, content: [{ type: "text", text: "{}" }] }) });
  await fire(tab(root, /Findings/), "click");
  expect(text(root)).toContain("This finding is about the design system, not the board.");
  expect(text(root)).toContain("Runs system-init with force and extracts the system again from its source. The current system is replaced.");
  await fire(button(root, /^Regenerate$/), "click");
  expect(calls.filter(c => c.op === "plugin.tool.call").map(c => c.params)).toEqual([{ plugin: "pacer-design", tool: "system-init", input: { project: PROJECT_ID, mode: "extract", force: true } }]);
  expect(text(root)).toContain("Design system regenerated");
});

test("a failed Regenerate says so in words and keeps the button", async () => {
  const { root } = await open([STALE], { "plugin.tool.call": () => ({ plugin: "pacer-design", isError: true, content: [{ type: "text", text: "extract needs a source: pass from" }] }) });
  await fire(tab(root, /Findings/), "click");
  await fire(button(root, /^Regenerate$/), "click");
  expect(text(root)).toContain("Not regenerated");
  expect(text(root)).toContain("extract needs a source: pass from");
  expect(hasButton(root, /^Regenerate$/)).toBe(true);
});

// --- Not saved, live region, focus ------------------------------------------------

test("the 'Not saved' reason is inside the status block, next to the status control, and announced as an alert", async () => {
  const { root } = await open([CONTRAST], { "canvas.board.set": () => { throw Object.assign(new Error("The board changed after you opened it. Reload, then set its status again."), { code: "invalid_input" }); } });
  await fire(tab(root, /Findings/), "click");
  await fire(button(root, /Override and mark ready/), "click");
  const block = must(all(root).find(n => attr(n, "data-status-block") !== null), "status block");
  const alert = must(all(block).find(n => attr(n, "role") === "alert"), "alert in the status block");
  expect(text(alert)).toContain("Not saved");
  expect(text(alert)).toContain("The board changed after you opened it.");
  // The control it is about is in the same block, and the page does not repeat it elsewhere.
  expect(all(block).some(n => n.tagName === "button" && /Draft/.test(label(n)))).toBe(true);
  expect(all(root).filter(n => attr(n, "role") === "alert" && /Not saved/.test(text(n)))).toHaveLength(1);
});

test("a successful override is announced in a polite live region", async () => {
  const { root } = await open([CONTRAST, NAME]);
  await fire(tab(root, /Findings/), "click");
  await fire(button(root, /Override and mark ready/), "click");
  const live = all(root).filter(n => attr(n, "aria-live") === "polite" || attr(n, "role") === "status").map(text).join(" | ");
  expect(live).toContain("Marked ready. 2 blocking findings overridden for this content.");
});

test("a finding event updates the counts without a reload", async () => {
  const { root, render } = await open([]);
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("No findings");
  const event: ApiEvent = { seq: 5, at: 1, type: "canvas_finding", data: { kind: "canvas_finding", id: `${PROJECT_ID}/base/sign-in-a`, value: { projectId: PROJECT_ID, view: "base", board: "sign-in-a", hash: "a".repeat(64), findings: [CONTRAST, NAME] } } } as never;
  await render({ ...stateWith(), canvas: [event] });
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("2 blocking");
});

test("the findings panel controls are 44 px in the stylesheet", () => {
  const css = readFileSync(new URL("../app/src/screens/canvas/canvas.css", import.meta.url), "utf8");
  for (const rule of [".cv-finding", ".cv-status .pc-btn", ".cv-regen"]) {
    const block = css.split("\n").find(line => line.startsWith(`${rule} `) || line.startsWith(`${rule},`) || line.includes(`${rule} {`));
    expect(block, rule).toBeDefined();
    expect(block).toMatch(/min-height: var\(--(size-44|control-touch)\)/);
  }
});

test("the panel lists severity groups in order block, warn, info, each with its count in text", async () => {
  const { root } = await open([OVERFLOW, LIMITS, CONTRAST]);
  await fire(tab(root, /Findings/), "click");
  const order = all(root).filter(n => n.tagName === "section" && /^(Block|Warn|Info)$/.test(attr(n, "aria-label") ?? "")).map(n => attr(n, "aria-label"));
  expect(order).toEqual(["Block", "Warn", "Info"]);
  expect(text(root)).toContain("1 block, 1 warn, 1 info.");
});

// --- Fix round 1 ---------------------------------------------------------------------

test("an overridden block finding is called overridden in words, and the status control is the normal one again", async () => {
  const { root } = await open([{ ...CONTRAST, overridden: true }, { ...NAME, overridden: true }]);
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("2 overridden");
  expect(text(boardEl(root, "base/sign-in-a"))).not.toContain("blocking");
  await fire(tab(root, /Findings/), "click");
  expect(text(root)).toContain("Overridden");
  expect(hasButton(root, /Override and mark ready/)).toBe(false);
  expect(hasButton(root, /Ready held/)).toBe(false);
  expect(hasButton(root, /^Ready$/)).toBe(true);
});

test("a project no check plugin applies to shows no findings UI and never says 'No findings'", async () => {
  const { root } = await open([], {}, twoBoards([]));
  expect(all(root).some(n => attr(n, "role") === "tab" && /Findings|System/.test(text(n)))).toBe(false);
  expect(text(boardEl(root, "base/sign-in-a"))).not.toContain("No findings");
  expect(text(root)).toContain("Checks don't apply to this project");
});

test("with Design off a board's header says Not checked even while the screen still holds findings read before it was turned off", async () => {
  const { root } = await open([CONTRAST], { "canvas.kind.list": () => ({ kinds: [{ ...KIND, enabled: false }] }) }, twoBoards([]));
  const header = text(boardEl(root, "base/sign-in-a"));
  expect(header).toContain("Not checked");
  expect(header).not.toContain("blocking");
});

test("a board with no file or too large to preview is never checked: its header says neither 'No findings' nor a count", async () => {
  const project = { ...projectState({ boards: [boardState("gone", { title: "Gone", problem: "missing_file" }), boardState("huge", { title: "Huge", x: 1280, problem: "too_large" }), boardState("ok", { title: "Fine", x: 2560 })] }), check_kinds: ["design"] };
  const { root } = await open([], {}, project);
  expect(text(boardEl(root, "base/gone"))).not.toContain("No findings");
  expect(text(boardEl(root, "base/huge"))).not.toContain("No findings");
  expect(text(boardEl(root, "base/ok"))).toContain("No findings");
});

test("an unreadable canvas.json says checks can't run, not that they don't apply, and claims no last good version when there is none", async () => {
  const { root } = await open([], {}, { ...twoBoards([]), project: { ...twoBoards([]).project, indexError: "unsupported canvas index version 3; expected 1" } });
  expect(text(root)).toContain("Checks can't run");
  expect(text(root)).not.toContain("Checks don't apply");
  expect(text(root)).toContain("Showing the last good version");
});

test("a failed canvas.kind.list says so and offers Retry instead of hiding Design", async () => {
  let n = 0;
  const { root } = await open([CONTRAST], { "canvas.kind.list": () => { if (++n === 1) throw new Error("service busy"); return { kinds: [KIND] }; } });
  expect(text(root)).toContain("The check kind could not be read");
  expect(text(root)).toContain("service busy");
  await fire(button(root, /^Retry$/), "click");
  expect(text(root)).not.toContain("The check kind could not be read");
  expect(all(root).some(x => attr(x, "role") === "tab" && /Findings/.test(text(x)))).toBe(true);
});

test("the header keeps the title: a finding pill is dropped to a short form when the frame is narrow", async () => {
  const { headerRoom } = await import("../app/src/screens/canvas/canvas-layout");
  expect(headerRoom(600, { mark: false, incomingPill: false, status: true })).toBe("full");
  expect(headerRoom(180, { mark: false, incomingPill: false, status: true })).toBe("short");
  expect(headerRoom(70, { mark: false, incomingPill: false, status: false })).toBe("none");
  // Two pills (findings and build) share the room: 337 px fits one full pill beside the status, but not two.
  const parts = { mark: false, incomingPill: false, status: true };
  expect(headerRoom(337, parts)).toBe("full");
  expect(headerRoom(337, parts, 2)).toBe("short");
});

async function header(width: number) {
  const pill = (text: string, short: string) => ({ text, short, tone: "bad" as const, glyph: "M0 0" });
  dom = installDom();
  await mount(dom, <BoardFrame board={{ ...boardState("a", { status: "draft" }), key: "base/a", frameWidth: width }} previewBase="/p" zoom={1} frameWidth={width} live={false} selected={false} onSelect={() => {}} position={{ x: 0, y: 0 }}
    finding={pill("4 blocking", "4")} build={pill("Handoff out of date", "!")} />);
  const root = dom.container as unknown;
  const find = (name: string) => all(root).find(n => attr(n, name) !== null);
  return { finding: find("data-finding"), build: find("data-build") };
}

test("a board header with both pills: at 200 px the build count stays, at 300 px the build words stay, wide shows both in words", async () => {
  const narrow = await header(200);
  expect(narrow.finding).toBeUndefined();
  expect(text(narrow.build)).toContain("!");
  await unmount(dom!);
  const mid = await header(300);
  expect(mid.finding).toBeUndefined();
  expect(text(mid.build)).toContain("Handoff out of date");
  await unmount(dom!);
  const wide = await header(600);
  expect(text(wide.finding)).toContain("4 blocking");
  expect(text(wide.build)).toContain("Handoff out of date");
});

test("the preview focus ring follows focus from one frame to the next (compare view), and leaves with it", async () => {
  dom = installDom();
  const heard: Record<string, ((e: unknown) => void)[]> = {};
  const listen = (type: string, fn: (e: unknown) => void) => { (heard[type] ??= []).push(fn); };
  (g.window as Ev).addEventListener = listen;
  (dom.doc as unknown as Ev).addEventListener = listen;
  await mount(dom, <><PreviewFrame src="/a" title="A" width={100} height={100} scale={1} /><PreviewFrame src="/b" title="B" width={100} height={100} scale={1} /></>);
  const root = dom.container as unknown;
  const frame = (t: string) => must(all(root).find(n => n.tagName === "iframe" && attr(n, "title") === t), `frame ${t}`);
  const held = (t: string) => (attr(frame(t), "class") ?? "").includes("is-held");
  const send = async (type: string) => { await act(async () => { for (const fn of heard[type] ?? []) fn({ type }); await new Promise(r => setTimeout(r, 20)); }); };
  const focus = (t: string) => { (dom!.doc as unknown as { activeElement: unknown }).activeElement = frame(t); };
  focus("A"); await send("blur");
  expect([held("A"), held("B")]).toEqual([true, false]);
  // Focus moves straight into B: the window gets no new blur, only a focusin.
  focus("B"); await send("focusin");
  expect([held("A"), held("B")]).toEqual([false, true]);
  // Focus moves into A again and then straight into B with no event at all (frame to frame in a browser): the frame holding
  // the ring notices on its own and tells the others.
  focus("A"); await send("blur");
  expect(held("A")).toBe(true);
  focus("B");
  await act(async () => { await new Promise(r => setTimeout(r, 400)); });
  expect([held("A"), held("B")]).toEqual([false, true]);
  // Back in the page itself: the window regains focus.
  await send("focus");
  expect([held("A"), held("B")]).toEqual([false, false]);
});

test("controls in the findings panel are reachable in reading order: rows, then the status control, then Override", async () => {
  const { root } = await open([CONTRAST, NAME]);
  await fire(tab(root, /Findings/), "click");
  const order = all(root).filter(n => n.tagName === "button" && attr(n, "aria-label") !== null || n.tagName === "button").map(label);
  const at = (re: RegExp) => order.findIndex(l => re.test(l));
  expect(at(/Block finding, a11y\.contrast/)).toBeLessThan(at(/Block finding, a11y\.name/));
  expect(at(/Block finding, a11y\.name/)).toBeLessThan(at(/^Draft$/));
  expect(at(/^Draft$/)).toBeLessThan(at(/Override and mark ready/));
});

test("the app recognises the scan's checking note", async () => {
  const { CHECKING_NOTE } = await import("../src/canvas/scan");
  const { isCheckingNote } = await import("../app/src/screens/canvas/findings-model");
  expect(isCheckingNote(CHECKING_NOTE)).toBe(true);
  expect(isCheckingNote("approved in file, not by a person")).toBe(false);
});

// --- Fix round 2 ---------------------------------------------------------------------

test("after the person overrides, the findings are read again: overridden, Ready, no hold and no Override button", async () => {
  let overridden = false;
  const { root, calls } = await open([], {
    "canvas.finding.list": () => ({ findings: [CONTRAST, NAME].map(f => overridden ? { ...f, overridden: true as const } : f) }),
    "canvas.board.set": () => { overridden = true; return twoBoards(); },
  });
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("2 blocking");
  await fire(tab(root, /Findings/), "click");
  await fire(button(root, /Override and mark ready/), "click");
  expect(calls.filter(c => c.op === "canvas.finding.list").length).toBeGreaterThanOrEqual(2);
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("2 overridden");
  expect(text(boardEl(root, "base/sign-in-a"))).not.toContain("blocking");
  expect(text(root)).not.toContain("Ready held");
  expect(hasButton(root, /Override and mark ready/)).toBe(false);
  expect(hasButton(root, /^Ready$/)).toBe(true);
  expect(all(root).filter(n => /Overridden/.test(text(n)) && n.tagName === "button")).toHaveLength(2);
});

test("a finding event with overridden updates the rows live", async () => {
  const { root, render } = await open([CONTRAST]);
  const event: ApiEvent = { seq: 9, at: 1, type: "canvas_finding", data: { projectId: PROJECT_ID, view: "base", board: "sign-in-a", hash: "a".repeat(64), findings: [{ ...CONTRAST, overridden: true }] } } as never;
  await render({ ...stateWith(), canvas: [event] });
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("1 overridden");
});

test("rows that differ only by viewport or theme say so", async () => {
  const { root } = await open([{ ...NAME, id: "f1", viewport: "phone", theme: "dark" }, { ...NAME, id: "f2", viewport: "desktop" }, { ...NAME, id: "f3" }]);
  await fire(tab(root, /Findings/), "click");
  const rows = all(root).filter(n => n.tagName === "button" && /Block finding, a11y\.name/.test(label(n)));
  expect(rows.map(r => ["phone · dark", "desktop"].find(w => text(r).includes(w)) ?? "")).toEqual(["phone · dark", "desktop", ""]);
  expect(label(rows[0]!)).toContain("phone, dark theme");
});

test("acceptance2 bug 3: a rule and element that fires in both themes is one row listing both, and the counts count rows", async () => {
  const dark = { ...NAME, id: "f_dark", theme: "dark" as const }, light = { ...NAME, id: "f_light", theme: "light" as const };
  const { root } = await open([light, dark, CONTRAST]);
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("2 blocking");
  // The tab's badge counts rows too: three findings, two rows.
  expect(text(tab(root, /Findings/))).toBe("Findings2");
  await fire(tab(root, /Findings/), "click");
  const rows = all(root).filter(n => n.tagName === "button" && /Block finding/.test(label(n)));
  expect(rows).toHaveLength(2);
  const named = rows.find(r => /a11y\.name/.test(label(r)))!;
  expect(text(named)).toContain("light, dark");
  expect(label(named)).toContain("light, dark themes");
  expect(text(root)).toContain("2 findings on");
});
