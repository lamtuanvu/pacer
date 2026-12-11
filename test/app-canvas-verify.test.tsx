/** DOM tests for the Build tab and the built-versus-board compare (board CanvasVerify): Build this, the handoff states, differences, pictures. */
import { afterEach, beforeEach, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { act } from "preact/test-utils";
import { initialState, type StoreState } from "../app/src/data/store";
import { TaskContext } from "../app/src/screens/task-shared";
import { CanvasPage } from "../app/src/screens/canvas/CanvasPage";
import { sliderKey, sliderValueText, sliderWords } from "../app/src/screens/canvas/BuiltCompare";
import { attemptWords, sentences, buildHeader, buildView, clock, diffRows } from "../app/src/screens/canvas/verify-model";
import type { Attempt, Compared } from "../app/src/data/canvas";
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


const HASH = "a".repeat(64);
const OPS = ["canvas.project.list", "canvas.project.get", "canvas.board.get", "canvas.board.set", "canvas.board.revisions", "canvas.finding.list", "canvas.kind.list", "canvas.kind.build", "plugin.tool.call"];
const stateWith = (ops = OPS): StoreState => { const base = initialState(); return { ...base, connected: true, snapshot: { seq: 1, at: 1000, tasks: [] } as never, features: { ...base.features, ops: new Set(ops) } }; };
const KIND = { kind: "design", title: "Design", plugin: "pacer-design", state: "ready", enabled: true, tools: [], commands: [], skills: [], handoffTool: "handoff" };
const HANDOFF = { at: Date.UTC(2026, 11, 8, 3, 24), points: 8, viewport: { w: 1440, h: 900 }, theme: "light" as const, stale: false };
const COMPARED = (over: Partial<Compared> = {}): Compared => ({
  result: { board: "sign-in-a", hash: HASH, url: "http://127.0.0.1:5173/", matched: 5, extraElements: 14, at: Date.UTC(2026, 11, 8, 3, 41), mismatches: [
    { key: "k1", selector: "button.btn-primary", kind: "style", property: "background", expected: "#1d4ed8", actual: "#18181b", rects: { board: { x: 100, y: 200, w: 300, h: 40 }, built: { x: 120, y: 210, w: 300, h: 40 } } },
    { key: "k2", selector: "h1.title", kind: "text", expected: "Welcome back", actual: "Welcome Back" },
    { key: "k3", selector: "input.field-email", kind: "missing" }], labels: { k1: 'button "Sign in"', k3: 'textbox in label "Email"' } },
  stale: false, shots: { built: "shot_aaaaaaaaaaaa", board: "shot_bbbbbbbbbbbb", viewport: { w: 1200, h: 800 }, theme: "light", at: 1 }, ...over });
const approved = (over: Record<string, unknown> = {}) => boardState("sign-in-a", { title: "Sign in · A", status: "approved", ...over } as never);
const project = (a = approved()) => ({ ...projectState({ boards: [a, boardState("sign-in-b", { title: "Sign in · B", x: 1280 })] }), check_kinds: ["design"] });

let dom: TestDom | null = null;
const g = globalThis as Record<string, unknown>;
const previous = { ResizeObserver: g.ResizeObserver, cancelAnimationFrame: g.cancelAnimationFrame };
beforeEach(() => { g.ResizeObserver = class { observe() {} unobserve() {} disconnect() {} }; g.cancelAnimationFrame = (id: number) => clearTimeout(id); });
afterEach(async () => {
  if (dom) { await unmount(dom); dom.restore(); dom = null; }
  for (const [key, value] of Object.entries(previous)) { if (value === undefined) delete g[key]; else g[key] = value; }
});

// A PNG's first bytes, as the service sends a picture (base64) through the API client.
const PNG64 = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]).toString("base64");
const made: string[] = [], revoked: string[] = [];
const realCreate = URL.createObjectURL, realRevoke = URL.revokeObjectURL;
beforeEach(() => { made.length = 0; revoked.length = 0; URL.createObjectURL = (b: Blob | MediaSource) => { const u = `blob:test/${made.length}-${(b as Blob).size}`; made.push(u); return u; }; URL.revokeObjectURL = (u: string) => { revoked.push(u); }; });
afterEach(() => { URL.createObjectURL = realCreate; URL.revokeObjectURL = realRevoke; });

async function open(p: ReturnType<typeof project>, o: { narrow?: boolean; compared?: Compared | null; handlers?: Record<string, Handler>; ops?: string[]; kind?: Record<string, unknown>; attempt?: Attempt } = {}) {
  dom = installDom();
  if (o.narrow) (g.window as Ev).matchMedia = (q: string) => ({ matches: /<=|max-width/.test(q), addEventListener() {}, removeEventListener() {} });
  const fake = fakeClient({
    "canvas.project.list": () => ({ projects: [] }), "canvas.board.revisions": () => ({ revisions: [] }), "canvas.project.get": () => p,
    "canvas.finding.list": () => ({ findings: [] }), "canvas.kind.list": () => ({ kinds: [{ ...KIND, ...o.kind }] }),
    "canvas.board.get": params => params.board !== "sign-in-a" ? p.boards.find(b => b.id === params.board)
      : ({ ...p.boards[0], ...(o.compared ? { compared: { ...o.compared, ...(params.pictures ? { pictures: { built: PNG64, board: PNG64 } } : {}) } } : {}), ...(o.attempt ? { attempt: o.attempt } : {}) }),
    "canvas.kind.build": () => ({ run: { id: "run_abcdefghij" }, workflow: "pacer-dev/feature", boards: ["sign-in-a"], handoff: [] }), ...o.handlers,
  });
  const ui = (s: StoreState) => <TaskContext.Provider value={{ state: s, api: fake.client as never }}><CanvasPage projectId={PROJECT_ID} board="sign-in-a" query={{ repo: null, scope: null }} /></TaskContext.Provider>;
  await mount(dom, ui(stateWith(o.ops)));
  const root = dom.container as unknown;
  await until(() => all(root).some(n => attr(n, "data-stage") !== null), 3000);
  await act(async () => { await tick(); });
  return { ...fake, root };
}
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
const build = (root: unknown) => fire(tab(root, /^Build/), "click");

// --- The pure parts -------------------------------------------------------------

test("a board's build state reads as text: handed off, N differences, matches, out of date", () => {
  expect(buildHeader({ handoff: undefined, verify: undefined })).toBeNull();
  expect(buildHeader({ handoff: HANDOFF, verify: undefined })!.text).toBe("Handed off");
  expect(buildHeader({ handoff: HANDOFF, verify: { matched: 5, mismatches: 3, at: 1, stale: false } })!.text).toBe("3 differences");
  expect(buildHeader({ handoff: HANDOFF, verify: { matched: 5, mismatches: 1, at: 1, stale: false } })!.text).toBe("1 difference");
  expect(buildHeader({ handoff: HANDOFF, verify: { matched: 5, mismatches: 0, at: 1, stale: false } })!.text).toBe("Matches the board");
  expect(buildHeader({ handoff: { ...HANDOFF, stale: true }, verify: { matched: 5, mismatches: 3, at: 1, stale: true } })!.text).toBe("Handoff out of date");
  expect(buildView({ status: "approved", incoming: false, handoff: { ...HANDOFF, stale: true } })).toEqual({ kind: "stale" });
});

test("each difference lists its element by name (the selector when the handoff has no label), property, expected and actual; a missing element says so", () => {
  expect(diffRows(COMPARED().result)).toEqual([
    { key: "k1", selector: "button.btn-primary", name: 'button "Sign in"', kind: "style", property: "background", expected: "#1d4ed8", actual: "#18181b", rects: { board: { x: 100, y: 200, w: 300, h: 40 }, built: { x: 120, y: 210, w: 300, h: 40 } } },
    { key: "k2", selector: "h1.title", name: "h1.title", kind: "text", property: "text", expected: "Welcome back", actual: "Welcome Back" },
    { key: "k3", selector: "input.field-email", name: 'textbox in label "Email"', kind: "missing", property: "element", expected: "present", actual: "not found on the built screen" }]);
});

test("the slider's words and keys: arrows move 5%, Home shows only the board, End only the built screen", () => {
  expect(sliderKey("ArrowRight", 50)).toBe(55); expect(sliderKey("ArrowLeft", 50)).toBe(45);
  expect(sliderKey("ArrowLeft", 2)).toBe(0); expect(sliderKey("Home", 50)).toBe(100); expect(sliderKey("End", 50)).toBe(0); expect(sliderKey("a", 50)).toBeNull();
  expect(sliderWords(50)).toBe("Board 50%, built screen 50%"); expect(sliderWords(100)).toBe("Only the board shows"); expect(sliderWords(0)).toBe("Only the built screen shows");
});

// --- Build this -----------------------------------------------------------------

test("an approved board offers Build this to a person, and it calls canvas.kind.build for that board", async () => {
  const { root, calls } = await open(project());
  await build(root);
  expect(text(root)).toContain("Not built yet");
  expect(text(root)).toContain("This board is approved. A person can build it.");
  expect(text(root)).toContain("Hands the board off");
  await fire(button(root, /^Build this$/), "click");
  expect(calls.filter(c => c.op === "canvas.kind.build").map(c => c.params)).toEqual([{ id: PROJECT_ID, boards: ["sign-in-a"] }]);
  expect(text(root)).toContain("Started");
  expect(attr(must(all(root).find(n => n.tagName === "a" && text(n) === "Open run"), "run link"), "href")).toContain("run_abcdefghij");
});

test("a design run's approved board, on the run's copy after the run, offers Build this; any other incoming board does not", async () => {
  const runBoard = approved({ view: "checkout:run-run_abcdefghij", incoming: true, author: "claude-code" });
  const { root, calls } = await open({ ...projectState({ boards: [runBoard] }), check_kinds: ["design"] });
  // The run's copy is the chosen design, not a change coming in: no Incoming pill on its board (frame 05).
  expect(all(boardEl(root, "checkout:run-run_abcdefghij/sign-in-a")).some(n => /cv-incoming/.test(attr(n, "class") ?? ""))).toBe(false);
  await build(root);
  expect(text(root)).toContain("This board is approved. A person can build it.");
  await fire(button(root, /^Build this$/), "click");
  expect(calls.filter(c => c.op === "canvas.kind.build").map(c => c.params)).toEqual([{ id: PROJECT_ID, boards: ["sign-in-a"] }]);
  await unmount(dom!); dom!.restore(); dom = null;
  const task = await open({ ...projectState({ boards: [approved({ view: "task:tsk_1", incoming: true })] }), check_kinds: ["design"] });
  await build(task.root);
  expect(hasButton(task.root, /Build this/)).toBe(false);
  expect(text(task.root)).toContain("An incoming board is built once it reaches the base view.");
});

test("F5: a design run's approved board reads 'from the run's copy' with its agent under the frame and in the Boards row: no run id, no Incoming", async () => {
  const runBoard = approved({ view: "checkout:run-run_abcdefghij", incoming: true, author: "claude-code" });
  const { root } = await open({ ...projectState({ boards: [runBoard] }), check_kinds: ["design"] });
  const frame = boardEl(root, "checkout:run-run_abcdefghij/sign-in-a");
  expect(text(must(all(frame).find(n => /cv-board__origin/.test(attr(n, "class") ?? "")), "caption"))).toBe("Claude Code · from the run's copy");
  // The frame is not drawn as an incoming change (no dashed box), and its name says where it is from.
  expect(attr(frame, "class")).not.toContain("is-incoming");
  expect(label(must(all(frame).find(n => n.tagName === "button" && attr(n, "aria-pressed") !== null), "board button"))).toContain("from the run's copy");
  expect(text(root)).not.toContain("run_abcdefghij");
  expect(text(root)).not.toMatch(/Incoming|incoming/);
});

test("a draft board, or a service that cannot build, offers no Build this", async () => {
  const draft = await open(project(approved({ status: "draft" })));
  await build(draft.root);
  expect(hasButton(draft.root, /Build this/)).toBe(false);
  expect(text(draft.root)).toContain("This board is draft. A person builds from it once they approve it.");
  await unmount(dom!); dom!.restore(); dom = null;
  const old = await open(project(), { ops: OPS.filter(o => o !== "canvas.kind.build") });
  await build(old.root);
  expect(hasButton(old.root, /Build this/)).toBe(false);
  await unmount(dom!); dom!.restore(); dom = null;
  const noTool = await open(project(), { kind: { handoffTool: undefined } });
  await build(noTool.root);
  expect(hasButton(noTool.root, /Build this/)).toBe(false);
});

test("a build that is refused says why, right under the button, and offers it again", async () => {
  const { root } = await open(project(), { handlers: { "canvas.kind.build": () => { throw Object.assign(new Error("Handoff needs an approved board"), { code: "conflict" }); } } });
  await build(root);
  await fire(button(root, /^Build this$/), "click");
  expect(text(root)).toContain("The build did not start");
  expect(text(root)).toContain("Handoff needs an approved board");
  expect(hasButton(root, /^Build this$/)).toBe(true);
});

test("F6: after Build this, focus moves to the Handed off line that took its place, not to the page", async () => {
  const { root } = await open(project());
  await build(root);
  await fire(button(root, /^Build this$/), "click");
  const active = (globalThis as { document: { activeElement: Node | null } }).document.activeElement;
  expect(attr(active!, "class")).toBe("cv-fsum");
  expect(text(active)).toContain("Handed off");
});

test("once a build has started, Build this is gone and the tab shows the running build", async () => {
  const { root } = await open(project());
  await build(root);
  await fire(button(root, /^Build this$/), "click");
  expect(hasButton(root, /^Build this/)).toBe(false);
  expect(text(root)).toContain("Build run");
});

test("a build run the service lists for the board shows as running after a reload, with no Build this", async () => {
  const p = { ...project(), builds: [{ board: "sign-in-a", runId: "run_abcdefghij", hash: HASH, at: 1, workflow: "pacer-dev/feature", status: "waiting" }] };
  const { root } = await open(p);
  await build(root);
  expect(hasButton(root, /^Build this/)).toBe(false);
  expect(text(root)).toContain("Running");
  expect(attr(must(all(root).find(n => n.tagName === "a" && text(n) === "Open run"), "run link"), "href")).toContain("run_abcdefghij");
});

test("while the board's build run is running the header reads Handed off beside the Build run line, with no Not built yet and no future-tense steps", async () => {
  const p = { ...project(), builds: [{ board: "sign-in-a", runId: "run_abcdefghij", hash: HASH, at: 1, workflow: "pacer-dev/feature", status: "running" }] };
  const { root } = await open(p);
  await build(root);
  expect(text(root)).toContain("Handed off");
  expect(text(root)).toContain("Build run");
  expect(text(root)).toContain("Running");
  expect(text(root)).not.toContain("Not built yet");
  expect(text(root)).not.toContain("A person can build it");
  expect(text(root)).not.toContain("Hands the board off");
  expect(hasButton(root, /^Build this/)).toBe(false);
});

test("a reloaded base board links to the build of its own revision when a different revision also has a build", async () => {
  const current = { board: "sign-in-a", runId: "run_abcdefghij", hash: HASH, at: 1, workflow: "pacer-dev/feature", status: "running" };
  const other = { ...current, runId: "run_bcdefghijk", hash: "b".repeat(64), at: 2 };
  const { root } = await open({ ...project(), builds: [other, current] });
  await build(root);
  const link = must(all(root).find(n => n.tagName === "a" && text(n) === "Open run"), "run link");
  expect(attr(link, "href")).toContain(current.runId);
});

test("F1: a build run the service lists for a board on a design run's copy shows after a reload, with no Build this; another content's build does not", async () => {
  const runBoard = approved({ view: "checkout:run-run_abcdefghij", incoming: true, author: "claude-code" });
  const listed = (hash: string) => ({ ...projectState({ boards: [runBoard] }), check_kinds: ["design"], builds: [{ board: "sign-in-a", runId: "run_bcdefghijk", hash, at: 1, workflow: "pacer-dev/feature", status: "running" }] });
  const { root } = await open(listed(HASH));
  await build(root);
  expect(text(root)).toContain("Handed off");
  expect(text(root)).toContain("Running");
  expect(text(root)).not.toContain("Not built yet");
  expect(hasButton(root, /^Build this/)).toBe(false);
  expect(attr(must(all(root).find(n => n.tagName === "a" && text(n) === "Open run"), "run link"), "href")).toContain("run_bcdefghijk");
  await unmount(dom!); dom!.restore(); dom = null;
  // A build of other content (the same id in the person's checkout, say) is not this copy's build.
  const other = await open(listed("b".repeat(64)));
  await build(other.root);
  expect(hasButton(other.root, /^Build this$/)).toBe(true);
});

test("a build run that ended without building shows how it ended and offers Build this again", async () => {
  const p = { ...project(), builds: [{ board: "sign-in-a", runId: "run_abcdefghij", hash: HASH, at: 1, workflow: "pacer-dev/feature", status: "failed" }] };
  const { root } = await open(p);
  await build(root);
  expect(text(root)).toContain("Failed");
  expect(hasButton(root, /^Build this$/)).toBe(true);
});

// --- Handoff states -------------------------------------------------------------

test("after a handoff the board says 'Handed off' in its header and the tab says what is missing", async () => {
  const { root } = await open(project(approved({ handoff: HANDOFF })));
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("Handed off");
  await build(root);
  expect(text(root)).toContain("8 acceptance points · 1440 × 900, light");
  expect(text(root)).toContain("Not verified yet");
  expect(text(root)).toContain("pacer x pacer-design verify --project cnv_abcdefghij --board sign-in-a --url http://127.0.0.1:<port>/");
  expect(text(root)).toContain("Only addresses on this machine are loaded.");
  expect(hasButton(root, /^Build this/)).toBe(false);
});

test("a board that changed after its handoff says 'Handoff out of date', keeps the old result as a record and offers Build this again", async () => {
  const { root, calls } = await open(project(approved({ handoff: { ...HANDOFF, stale: true }, verify: { matched: 5, mismatches: 3, at: 1, stale: true } })), { compared: COMPARED({ stale: true }) });
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("Handoff out of date");
  await build(root);
  expect(text(root)).toContain("Verify is refused until the board is handed off again.");
  expect(text(root)).toContain("conflict: Handoff is out of date; run handoff again");
  expect(text(root)).toContain("3 differences at");
  expect(text(root)).toContain("It is kept as a record and is not shown against the changed board.");
  expect(text(root)).not.toContain("Highlighted on the board");
  await fire(button(root, /^Build this again$/), "click");
  expect(calls.filter(c => c.op === "canvas.kind.build")).toHaveLength(1);
});

// --- Differences ----------------------------------------------------------------

const WITH = () => approved({ handoff: HANDOFF, verify: { matched: 5, mismatches: 3, at: Date.UTC(2026, 11, 8, 3, 41), stale: false } });

test("3 mismatches read '3 differences' in text, each with property, expected and actual", async () => {
  const { root } = await open(project(WITH()), { compared: COMPARED() });
  expect(text(boardEl(root, "base/sign-in-a"))).toContain("3 differences");
  await build(root);
  expect(text(root)).toContain("3 differences on Sign in · A");
  expect(text(root)).toContain("8 acceptance points were compared. 14 other elements on the built screen were not compared. Lengths match within 1 px.");
  expect(text(root)).toContain("http://127.0.0.1:5173/");
  for (const row of ["background", "#1d4ed8", "#18181b", 'button "Sign in"', "button.btn-primary", "Welcome back", "Welcome Back", "h1.title", "not found on the built screen", 'textbox in label "Email"', "input.field-email"]) expect(text(root)).toContain(row);
  expect(text(root)).toContain("Differs"); expect(text(root)).toContain("Missing");
});

test("a build run's handoff and its task's result read as the task's, on the base board", async () => {
  const from = "task:t_abcdefgh";
  const { root } = await open(project(approved({ handoff: { ...HANDOFF, from }, verify: { matched: 5, mismatches: 3, at: 1, stale: false } })), { compared: COMPARED({ result: { ...COMPARED().result, from } }) });
  await build(root);
  expect(text(root)).toContain("3 differences on Sign in · A");
  // An agent's check is labelled as the task's, never as the person's (P3-R39).
  expect(text(root)).toContain("Checked byThe agent of task t_abcdefgh, not you");
  expect(text(root)).toContain("HandoffIn task t_abcdefgh's build run");
});

test("a task's failed attempt on the base board says it was the task's", async () => {
  const { root } = await open(project(approved({ handoff: { ...HANDOFF, from: "task:t_abcdefgh" }, attempt: { at: 1 } })), { compared: null, attempt: ATTEMPT({ from: "task:t_abcdefgh" }) });
  await build(root);
  expect(text(root)).toContain("Tried byThe agent of task t_abcdefgh, not you");
});

test("a cut list says how many differences there are and that only the first are listed", async () => {
  const { root } = await open(project(approved({ handoff: HANDOFF, verify: { matched: 5, mismatches: 303, at: 1, stale: false } })), { compared: COMPARED({ result: { ...COMPARED().result, omitted: 300 } }) });
  await build(root);
  expect(text(root)).toContain("303 differences on Sign in · A");
  expect(text(root)).toContain("3 are listed; 300 more were found and are not listed.");
});

test("selecting a difference highlights its element on the board through the bridge; again clears it", async () => {
  const { root } = await open(project(WITH()), { compared: COMPARED() });
  const board = await load(root, "Sign in · A");
  await build(root);
  const row = button(root, /Differs: background of button "Sign in"/);
  expect(attr(row, "aria-pressed")).toBe("false");
  await fire(row, "click");
  expect(board.heard.filter(m => m.t === "highlight")).toEqual([{ t: "highlight", selector: "button.btn-primary" }]);
  expect(text(root)).toContain("Highlighted on the board");
  await fire(button(root, /Differs: background of button "Sign in"/), "click");
  expect(board.heard.filter(m => m.t === "highlight").at(-1)).toEqual({ t: "highlight", selector: null });
});

// --- Compare --------------------------------------------------------------------

test("Compare shows the board's picture and the built screen's, each with an accessible name, side by side, from blobs read through the API client (I-1)", async () => {
  const { root, calls } = await open(project(WITH()), { compared: COMPARED() });
  await fire(button(root, /^Compare$/), "click");
  const imgs = all(root).filter(n => n.tagName === "img");
  expect(imgs.map(i => attr(i, "alt"))).toEqual(["Sign in · A as designed, 1200 × 800", "Built screen at http://127.0.0.1:5173/, 1200 × 800"]);
  // No picture loads from a URL of the page's or the service's: only from memory (the desktop policy allows `blob:`).
  expect(imgs.map(i => attr(i, "src")?.slice(0, 5))).toEqual(["blob:", "blob:"]);
  // One picture per call (M3): each answer stays within the service's budget for one response.
  expect(calls.filter(c => c.op === "canvas.board.get" && c.params.pictures).map(c => c.params.pictures).sort()).toEqual(["board", "built"]);
  expect(text(root)).not.toContain("Out of date");
});

test("the pictures' object URLs are revoked when Compare is left, and made again when it is reopened", async () => {
  const { root } = await open(project(WITH()), { compared: COMPARED() });
  await fire(button(root, /^Compare$/), "click");
  expect(made).toHaveLength(2);
  expect(revoked).toEqual([]);
  await fire(button(root, /^Boards$/), "click");
  expect(revoked.sort()).toEqual([...made].sort());
  await fire(button(root, /^Compare$/), "click");
  expect(made).toHaveLength(4);
});

test("the slider is a 44 px handle with role slider, its position in words, and keys move it", async () => {
  const { root } = await open(project(WITH()), { compared: COMPARED() });
  await fire(button(root, /^Compare$/), "click");
  await fire(button(root, /^Slider$/), "click");
  const handle = () => must(all(root).find(n => attr(n, "role") === "slider"), "slider");
  expect(attr(handle(), "aria-valuetext")).toBe(sliderValueText(50));
  expect(attr(handle(), "aria-valuetext")).toBe("Board on the left, built screen on the right, divided at 50%");
  expect(attr(handle(), "aria-label")).toBe("Comparison position");
  await fire(handle(), "keydown", { key: "ArrowRight" });
  expect(attr(handle(), "aria-valuenow")).toBe("55");
  await fire(handle(), "keydown", { key: "End" });
  expect(attr(handle(), "aria-valuetext")).toBe("Board on the left, built screen on the right, divided at 0%");
  expect(text(root)).toContain("Only the built screen shows");
  expect(all(root).filter(n => n.tagName === "img").map(i => attr(i, "alt")).sort()).toEqual(["Built screen at http://127.0.0.1:5173/, 1200 × 800", "Sign in · A as designed, 1200 × 800"]);
});

test("the slider's pictures cannot be dragged natively, which would cancel the pointer (live P5)", async () => {
  const { root } = await open(project(WITH()), { compared: COMPARED() });
  await fire(button(root, /^Compare$/), "click");
  await fire(button(root, /^Slider$/), "click");
  const imgs = all(root).filter(n => n.tagName === "img");
  expect(imgs).toHaveLength(2);
  for (const i of imgs) expect(attr(i, "draggable")).toBe("false");
  const css = await Bun.file(new URL("../app/src/screens/canvas/canvas.css", import.meta.url)).text();
  expect(css).toMatch(/\.cv-slider\s*\{[^}]*user-select:\s*none/);
  expect(css).toMatch(/\.cv-slider__img\s*\{[^}]*(-webkit-user-drag:\s*none|pointer-events:\s*none)/);
});

test("the selected difference is outlined in both pictures, from the report's rectangles, and named (I-2)", async () => {
  const { root } = await open(project(WITH()), { compared: COMPARED() });
  await build(root);
  await fire(button(root, /Differs: background of button "Sign in"/), "click");
  await fire(button(root, /^Compare$/), "click");
  const boxes = all(root).filter(n => attr(n, "data-outline") !== null);
  expect(boxes).toHaveLength(2);
  // Named for a person, not by a raw selector (e2e P2-3).
  expect(boxes.map(b => text(b))).toEqual(['button "Sign in"', 'button "Sign in"']);
  // Placed as a share of the picture: 100 / 1200 across, 200 / 800 down on the board; 120 and 210 on the built screen.
  const anchors = boxes.map(b => must(all(b).find(n => String(n.style.transform ?? "").startsWith("translate(")), "label anchor"));
  expect(anchors.map(a => a.style.transform)).toEqual(["translate(8.33%, 25%)", "translate(10%, 26.25%)"]);
  expect(text(root)).toContain("The outline and its label name");
  // In the slider both outlines are there too, each under its side's clip.
  await fire(button(root, /^Slider$/), "click");
  expect(all(root).filter(n => attr(n, "data-outline") !== null)).toHaveLength(2);
  // A difference with no rectangle says so instead of drawing nothing silently.
  await fire(button(root, /^Boards$/), "click");
  await fire(button(root, /Differs: text of h1\.title/), "click");
  await fire(button(root, /^Compare$/), "click");
  expect(all(root).filter(n => attr(n, "data-outline") !== null)).toHaveLength(0);
  expect(text(root)).toContain("Its position was not recorded.");
});

test("pictures of an old handoff say 'Out of date' in the compare view", async () => {
  const { root } = await open(project(approved({ handoff: { ...HANDOFF, stale: true }, verify: { matched: 5, mismatches: 3, at: 1, stale: true } })), { compared: COMPARED({ stale: true }) });
  await fire(button(root, /^Compare$/), "click");
  expect(text(root)).toContain("Out of date");
  expect(text(root)).toContain("They show the old handoff.");
});

test("no Compare when no picture was kept", async () => {
  const { root } = await open(project(WITH()), { compared: COMPARED({ shots: null }) });
  expect(hasButton(root, /^Compare$/)).toBe(false);
});

// --- Tabs -----------------------------------------------------------------------

test("the strip reads Boards, Findings, System, Build, Revisions, as the board does (P3-R35)", async () => {
  const { root } = await open(project());
  const labels = all(root).filter(n => attr(n, "role") === "tab").map(n => text(n).replace(/\d+$/, "").trim());
  expect(labels.slice(0, 5)).toEqual(["Boards", "Findings", "System", "Build", "Revisions"].slice(0, labels.length));
  expect(labels.indexOf("Build")).toBeLessThan(labels.indexOf("Revisions"));
});

// --- Failed attempts, lapsed approval, switching boards, times ------------------------

const ATTEMPT = (over: Partial<Attempt> = {}): Attempt => ({ url: "http://192.168.1.20:5173/", code: "invalid_input", message: "Only this machine's loopback addresses are verified.", hint: "Use http://127.0.0.1:<port>/.", at: Date.UTC(2026, 11, 8, 4, 0), ...over });

test("a refused verify says it was refused, why, for which address, with its reason code (I-3)", async () => {
  const { root } = await open(project(approved({ handoff: HANDOFF, attempt: { at: 1 } })), { compared: null, attempt: ATTEMPT() });
  await build(root);
  for (const part of ["Not verified yet", "The last attempt was refused. Nothing was loaded.", "Verify refused", "Only this machine's loopback addresses are verified.", "http://192.168.1.20:5173/", "invalid_input", "Copy verify command"]) expect(text(root)).toContain(part);
});

test("a refusal reads as sentences, labels the address as given, and matches the board's panel (live P5)", async () => {
  const live = ATTEMPT({ url: "http://example.com:3000/", message: "only this machine's own loopback addresses are verified", hint: "Use http://127.0.0.1:<port>/, http://[::1]:<port>/ or http://localhost:<port>/; a LAN address or a name is never loaded." });
  expect(sentences(live.message, live.hint)).toBe("Only this machine's own loopback addresses are verified. Use http://127.0.0.1:<port>/, http://[::1]:<port>/ or http://localhost:<port>/. A LAN address or a name is never loaded.");
  const { root } = await open(project(approved({ handoff: HANDOFF, attempt: { at: 1 } })), { compared: null, attempt: live });
  await build(root);
  expect(text(root)).toContain("Address given");
  expect(text(root)).not.toContain("Attempted");
  // The cross-in-circle icon, and Copy as its own button under the notice, with its icon.
  expect(all(root).some(n => n.tagName === "path" && attr(n, "d")?.startsWith("M12 3a9 9 0 1 0"))).toBe(true);
  const copy = button(root, /^Copy verify command$/);
  expect(all(copy).some(n => n.tagName === "svg")).toBe(true);
  // Each address is one unbreakable code span, so a line breaks only between addresses (L-9, UI-11).
  const spans = all(root).filter(n => n.tagName === "code" && String(attr(n, "class")).includes("cv-nowrap")).map(n => text(n));
  expect(spans).toEqual(expect.arrayContaining(["http://127.0.0.1:<port>/", "http://[::1]:<port>/", "http://localhost:<port>/"]));
});

test("the selected segment of Show, Compare as and Status carries a check mark", async () => {
  const { root } = await open(project(WITH()), { compared: COMPARED() });
  const checks = (name: RegExp) => all(button(root, name)).filter(n => n.tagName === "svg" && String(attr(n, "class")).includes("pc-segment-check")).length;
  expect(checks(/^Boards$/)).toBe(1);
  expect(checks(/^Compare$/)).toBe(0);
  await fire(button(root, /^Compare$/), "click");
  expect(checks(/^Compare$/)).toBe(1);
  expect(checks(/^Side by side$/)).toBe(1);
  expect(checks(/^Slider$/)).toBe(0);
  await build(root);
  expect(checks(/^Approved$/)).toBe(1);
  expect(checks(/^Draft$/)).toBe(0);
});

test("a timed-out verify names the limit that was hit, not a generic failure (I-3)", async () => {
  const { root } = await open(project(approved({ handoff: HANDOFF, attempt: { at: 1 } })), { compared: null, attempt: ATTEMPT({ code: "timeout", url: "http://127.0.0.1:5173/", message: "timeout", limitMs: 30_000, limit: "the page report" }) });
  await build(root);
  for (const part of ["The last attempt ran out of time. No result was recorded.", "Verify timed out", "within 30 s (the limit of the page report)", "Reason", "timeout", "Check that the dev server answers, then run verify again."]) expect(text(root)).toContain(part);
  expect(attemptWords(ATTEMPT({ code: "no_renderer", message: "no_renderer" })).title).toBe("Verify failed");
});

test("a board whose approval lapsed after a change says to approve it again, offers no Build this, and offers Build this again once it is approved (M-2)", async () => {
  const stale = { ...HANDOFF, stale: true };
  const lapsed = await open(project(approved({ status: "ready", status_note: "Approval lapsed", handoff: stale })));
  await build(lapsed.root);
  expect(text(lapsed.root)).toContain("Approve the changed board to hand it off again.");
  expect(hasButton(lapsed.root, /Build this/)).toBe(false);
  await unmount(dom!); dom!.restore(); dom = null;
  const again = await open(project(approved({ handoff: stale })));
  await build(again.root);
  expect(text(again.root)).not.toContain("Approve the changed board");
  expect(hasButton(again.root, /^Build this again$/)).toBe(true);
});

test("another board shows loading, never the last board's differences (M-4)", async () => {
  const a = approved({ handoff: HANDOFF, verify: { matched: 5, mismatches: 3, at: 1, stale: false } });
  const b = boardState("sign-in-b", { title: "Sign in · B", x: 1280, status: "approved", handoff: HANDOFF, verify: { matched: 1, mismatches: 0, at: 1, stale: false } } as never);
  const { root } = await open({ ...projectState({ boards: [a, b] }), check_kinds: ["design"] }, { compared: COMPARED(), handlers: { "canvas.board.get": params => params.board === "sign-in-b" ? new Promise(() => {}) : { ...a, compared: COMPARED() } } });
  await build(root);
  expect(text(root)).toContain("button.btn-primary");
  await fire(button(root, /^Sign in · B/), "click");
  expect(text(root)).not.toContain("button.btn-primary");
  expect(text(root)).toContain("Loading the result");
});

test("times carry the date when they are not today (UI-17)", () => {
  const now = Date.UTC(2026, 11, 8, 12, 0);
  expect(clock(Date.UTC(2026, 11, 8, 3, 24), now)).toMatch(/^\d\d:\d\d$/);
  expect(clock(Date.UTC(2026, 11, 7, 3, 24), now)).toMatch(/^Yesterday \d\d:\d\d$/);
  expect(clock(Date.UTC(2026, 11, 3, 3, 24), now)).toMatch(/^[A-Z][a-z]{2} \d\d:\d\d$/);
  expect(clock(Date.UTC(2026, 10, 1, 3, 24), now)).toMatch(/\d\d:\d\d$/);
  expect(clock(Date.UTC(2026, 10, 1, 3, 24), now)).not.toMatch(/^\d\d:\d\d$/);
});

// --- On a phone (board CanvasPhone) ---------------------------------------------------

const sheet = (root: unknown) => all(root).find(n => n.tagName === "section" && /^Build · /.test(attr(n, "aria-label") ?? ""));
const compared = () => project(approved({ handoff: HANDOFF, verify: { matched: 5, mismatches: 3, at: 1, stale: false } }));

test("phone: the Build tab is a full-height sheet with the result first and the actions in a footer", async () => {
  const attempt = { at: Date.UTC(2026, 11, 8, 3, 50), url: "http://127.0.0.1:5173/", code: "no_page" } as Attempt;
  const { root } = await open(compared(), { narrow: true, compared: COMPARED(), attempt });
  expect(sheet(root)).toBeUndefined();
  await build(root);
  const s = must(sheet(root), "Build sheet");
  expect(text(s)).toContain("Build · Sign in · A");
  // The stage and the panel tabs are gone: the sheet is the whole body.
  expect(all(root).some(n => attr(n, "data-stage") !== null)).toBe(false);
  // The failed notice comes before the summary (CSS order), and the footer holds the two actions, outside the scrolling part.
  const foot = must(all(s).find(n => (attr(n, "class") ?? "").includes("cv-verify__foot--sheet")), "footer");
  const scroll = must(all(s).find(n => (attr(n, "class") ?? "").includes("cv-verify__scroll")), "scroll part");
  expect(all(scroll).includes(foot)).toBe(false);
  expect(text(foot)).toContain("Copy verify command");
  expect(text(foot)).toContain("Verify again after starting the dev server.");
  // Closing returns to the Boards tab.
  await fire(button(root, /^Close Build$/), "click");
  expect(sheet(root)).toBeUndefined();
  expect(all(root).some(n => attr(n, "data-stage") !== null)).toBe(true);
});

test("phone: Escape closes the Build sheet and returns to the Boards tab", async () => {
  const { root } = await open(compared(), { narrow: true, compared: COMPARED() });
  await build(root);
  await fire(must(sheet(root), "Build sheet"), "keydown", { key: "Escape" });
  expect(sheet(root)).toBeUndefined();
  expect(all(root).some(n => attr(n, "data-stage") !== null)).toBe(true);
  // The Build tab is back in the strip, selected no more, where focus returns.
  expect(attr(tab(root, /^Build/), "aria-selected")).toBe("false");
});

test("phone: Escape on a picked difference unpicks it and does not close the Build sheet", async () => {
  const { root } = await open(compared(), { narrow: true, compared: COMPARED() });
  await build(root);
  const row = () => must(all(root).find(n => n.tagName === "button" && /button "Sign in"/.test(attr(n, "aria-label") ?? "") ), "difference row");
  await fire(row(), "click");
  expect(attr(row(), "aria-pressed")).toBe("true");
  // Escape on the row: it handles the key (preventDefault), so the sheet's own Escape handler, which skips a handled key, stays out.
  const ev = await fire(row(), "keydown", { key: "Escape" });
  expect(ev.defaultPrevented).toBe(true);
  expect(attr(row(), "aria-pressed")).toBe("false");
  expect(sheet(root)).toBeDefined();
  // A key the row did not handle closes the sheet; one it handled does not.
  await fire(must(sheet(root), "sheet"), "keydown", { key: "Escape", defaultPrevented: true });
  expect(sheet(root)).toBeDefined();
  await fire(must(sheet(root), "sheet"), "keydown", { key: "Escape" });
  expect(sheet(root)).toBeUndefined();
});

test("phone: tab order through the Build sheet is the close button, the result, then the footer (Copy verify command)", async () => {
  const { root } = await open(compared(), { narrow: true, compared: COMPARED() });
  await build(root);
  const stops = all(must(sheet(root), "sheet")).filter(n => n.tagName === "button" && attr(n, "tabindex") !== "-1").map(n => (attr(n, "aria-label") ?? text(n)).trim());
  expect(stops[0]).toBe("Close Build");
  expect(stops.at(-1)).toBe("Copy verify command");
  // The differences (the result) come between the close button and the footer.
  const diff = stops.findIndex(x => /button "Sign in"/.test(x));
  expect(diff).toBeGreaterThan(0);
  expect(diff).toBeLessThan(stops.length - 1);
});

test("phone: Build this again sits in the sheet footer for an approved board with an outdated handoff", async () => {
  const { root } = await open(project(approved({ handoff: { ...HANDOFF, stale: true } })), { narrow: true });
  await build(root);
  const foot = must(all(must(sheet(root), "sheet")).find(n => (attr(n, "class") ?? "").includes("cv-verify__foot--sheet")), "footer");
  expect(text(foot)).toContain("Build this again");
});

test("desktop: Build stays a panel tab, no sheet", async () => {
  const { root } = await open(compared(), { compared: COMPARED() });
  await build(root);
  expect(sheet(root)).toBeUndefined();
});

test("when only four tabs fit, Build stays beside Boards, Findings and Comments; System and Revisions wait in +N (board CanvasNewDesign frame 05)", async () => {
  const { renderToString } = await import("preact-render-to-string");
  const { PanelTabs } = await import("../app/src/ds/PanelTabs");
  const { canvasPanelTabs } = await import("../app/src/screens/canvas/SidePanel");
  const tabs = canvasPanelTabs({ boards: 1, design: true, build: true, comments: 0, findings: 0 });
  // The strip's order is unchanged.
  expect(tabs.map(t => t.id)).toEqual(["boards", "findings", "system", "build", "revisions", "comments"]);
  const html = renderToString(<PanelTabs id="cv-panel" label="Canvas panel" compact value="boards" onChange={() => {}} tabs={tabs} maxVisible={4} />);
  const strip = html.slice(0, html.indexOf("more tabs"));
  for (const label of ["Boards", "Findings", "Build", "Comments"]) expect(strip).toContain(`>${label}<`);
  for (const label of ["System", "Revisions"]) expect(strip).not.toContain(`>${label}<`);
  expect(html).toContain("+2 more tabs");
});
