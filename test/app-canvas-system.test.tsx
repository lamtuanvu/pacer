/** DOM tests for the design system panel and the enable screen (boards CanvasSystem and CanvasEnable). */
import { afterEach, beforeEach, expect, test } from "bun:test";
import { act } from "preact/test-utils";
import { initialState, type StoreState } from "../app/src/data/store";
import { TaskContext } from "../app/src/screens/task-shared";
import { CanvasPage } from "../app/src/screens/canvas/CanvasPage";
import { domText, installDom, mount, tick, until, unmount, type TestDom } from "./app-setup-health-dom";
import { boardState, fakeClient, PROJECT_ID, projectState, type Handler } from "./app-canvas-fixtures";

type Ev = Record<string, unknown>;
type Node = { childNodes: Node[]; nodeType: number; tagName: string; data?: string; style: Record<string, unknown>; l?: Record<string, (e: unknown) => void>; _listeners: Record<string, (e: unknown) => void>; getAttribute(n: string): string | null };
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
const tab = (root: unknown, name: RegExp) => must(all(root).find(n => attr(n, "role") === "tab" && name.test(text(n))), `tab ${name}`);
const iframes = (root: unknown) => all(root).filter(n => n.tagName === "iframe");

const OPS = ["canvas.project.list", "canvas.project.get", "canvas.board.set", "canvas.board.revisions", "canvas.finding.list", "canvas.kind.list", "plugin.tool.call"];
const stateWith = (): StoreState => { const base = initialState(); return { ...base, connected: true, snapshot: { seq: 1, at: 1000, tasks: [] } as never, features: { ...base.features, ops: new Set(OPS) } }; };

const kind = (enabled: boolean) => ({ kind: "design", title: "Design", plugin: "pacer-design", state: enabled ? "ready" : "disabled", enabled, tools: [], commands: [], skills: [] });
const SYSTEM = {
  tokens: {
    color: { ink: { light: "#18181b" }, "surface-page": { light: "#ffffff", dark: "#09090b" }, link: { light: "#1d4ed8" } },
    fontFamily: { sans: "Inter, sans-serif" }, fontSize: [12, 16, 28], fontWeight: [400, 650], lineHeight: [16, 24], space: [4, 8, 32], radius: [4, 8], shadow: {}, motion: {},
  },
  files: { tokens: "system/tokens.json", css: "system/tokens.css", rules: "system/RULES.md" },
  components: [{ name: "button", example: "system/components/button.html" }, { name: "field", example: "system/components/field.html" }],
  styles: [], rules: "Use tokens.", source: "design/web-ui", sourceHash: "9f2c41e07ab3deadbeef",
};
const reply = (value: unknown) => ({ plugin: "pacer-design", isError: false, content: [{ type: "text", text: JSON.stringify(value) }] });

let dom: TestDom | null = null;
const g = globalThis as Record<string, unknown>;
const previous = { ResizeObserver: g.ResizeObserver, cancelAnimationFrame: g.cancelAnimationFrame };
beforeEach(() => { g.ResizeObserver = class { observe() {} unobserve() {} disconnect() {} }; g.cancelAnimationFrame = (id: number) => clearTimeout(id); });
afterEach(async () => {
  if (dom) { await unmount(dom); dom.restore(); dom = null; }
  for (const [key, value] of Object.entries(previous)) { if (value === undefined) delete g[key]; else g[key] = value; }
});

async function open(handlers: Record<string, Handler> = {}) {
  dom = installDom();
  const project = { ...projectState({ boards: [boardState("sign-in-a", { title: "Sign in · A" })] }), check_kinds: ["design"] };
  const fake = fakeClient({
    "canvas.project.list": () => ({ projects: [] }), "canvas.board.revisions": () => ({ revisions: [] }), "canvas.project.get": () => project,
    "canvas.finding.list": () => ({ findings: [] }), "canvas.kind.list": () => ({ kinds: [kind(true)] }), ...handlers,
  });
  const ui = (s: StoreState) => <TaskContext.Provider value={{ state: s, api: fake.client as never }}><CanvasPage projectId={PROJECT_ID} board="sign-in-a" query={{ repo: null, scope: null }} /></TaskContext.Provider>;
  await mount(dom, ui(stateWith()));
  const root = dom.container as unknown;
  await until(() => all(root).some(n => attr(n, "data-stage") !== null), 3000);
  await act(async () => { await tick(); });
  return { ...fake, root };
}
const tool = (handler: (tool: string, input: Ev) => unknown): Handler => p => handler(String(p.tool), p.input as Ev);

// --- The system panel ---------------------------------------------------------------

test("the System tab lists colour, type and spacing tokens with their names and values as text", async () => {
  const { root, calls } = await open({ "plugin.tool.call": tool(() => reply({ system: SYSTEM })) });
  await fire(tab(root, /System/), "click");
  expect(calls.find(c => c.op === "plugin.tool.call")?.params).toEqual({ plugin: "pacer-design", tool: "system-read", input: { project: PROJECT_ID } });
  const body = text(root);
  expect(body).toContain("Design system");
  expect(body).toContain("system/tokens.json");
  expect(body).toContain("design/web-ui");
  expect(body).toContain("9f2c41e07ab3");
  expect(body).toContain("Colour · 3");
  expect(body).toMatch(/--ink\s*#18181b/);
  expect(body).toMatch(/--surface-page\s*#ffffff/);
  expect(body).toContain("dark #09090b");
  expect(body).toContain("Type · ");
  expect(body).toMatch(/--font-size-28\s*28px/);
  expect(body).toContain("Spacing · 3");
  expect(body).toMatch(/--space-8\s*8px/);
});

test("Tokens and Components are a segmented control; each component shows its example in a sandbox with no scripts and no network", async () => {
  const { root } = await open({ "plugin.tool.call": tool(() => reply({ system: SYSTEM })) });
  await fire(tab(root, /System/), "click");
  expect(iframes(root).some(f => /components\//.test(attr(f, "src") ?? ""))).toBe(false);
  await fire(button(root, /^Components$/), "click");
  const examples = iframes(root).filter(f => /system\/components\//.test(attr(f, "src") ?? ""));
  expect(examples.map(f => attr(f, "src"))).toEqual(["/canvas-preview/tok/base/system/components/button.html", "/canvas-preview/tok/base/system/components/field.html"]);
  for (const f of examples) {
    expect(attr(f, "sandbox")).toBe("");
    expect(attr(f, "referrerpolicy")).toBe("no-referrer");
    expect(attr(f, "title")).toMatch(/example in a sandboxed preview/);
  }
  const body = text(root);
  expect(body).toContain("Button");
  expect(body).toContain("components/button.html");
  expect(body).toContain("Sandboxed preview: no scripts, no network, no access to pacer.");
  await fire(button(root, /^Tokens$/), "click");
  expect(text(root)).toContain("Colour · 3");
});

test("with no design system the tab says what one is and offers Create design system once", async () => {
  const { root, calls } = await open({ "plugin.tool.call": tool(t => t === "system-read" ? reply({ system: null }) : reply({ mode: "create", written: [], notes: [] })) });
  await fire(tab(root, /System/), "click");
  expect(text(root)).toContain("No design system yet");
  expect(text(root)).toContain("A design system lists the colours, type, spacing and components this project's boards should use. Checks compare boards with it.");
  await fire(button(root, /Create design system/), "click");
  const inits = calls.filter(c => c.op === "plugin.tool.call" && (c.params.input as Ev).mode);
  expect(inits.map(c => c.params)).toEqual([{ plugin: "pacer-design", tool: "system-init", input: { project: PROJECT_ID, mode: "create" } }]);
  // It reads the system again afterwards.
  expect(calls.filter(c => c.op === "plugin.tool.call" && c.params.tool === "system-read")).toHaveLength(2);
});

test("a system that cannot be read says so and offers to try again", async () => {
  const { root } = await open({ "plugin.tool.call": () => ({ plugin: "pacer-design", isError: true, content: [{ type: "text", text: "system/tokens.json is not valid: bad alias" }] }) });
  await fire(tab(root, /System/), "click");
  expect(text(root)).toContain("The design system could not be read");
  expect(text(root)).toContain("system/tokens.json is not valid: bad alias");
  expect(hasButton(root, /Try again/)).toBe(true);
});

test("the System and Findings tabs appear only when a kind is on", async () => {
  const { root } = await open({ "canvas.kind.list": () => ({ kinds: [kind(false)] }) });
  expect(all(root).some(n => attr(n, "role") === "tab" && /System/.test(text(n)))).toBe(false);
  expect(all(root).some(n => attr(n, "role") === "tab" && /Findings/.test(text(n)))).toBe(false);
});

// --- The enable screen --------------------------------------------------------------

const PREVIEW = {
  ...kind(false), applied: false,
  will: {
    capabilities: ["canvas.projects", "fs.tree"],
    tools: ["plugin__pacer-design__system-read", "plugin__pacer-design__system-init", "plugin__pacer-design__check"],
    commands: ["system-read", "system-init", "check"],
    folders: { projects: ["/code/acme-web/design/signup-flow"], linkedSources: ["/code/acme-web/styles"], note: "Its tools read and write only inside registered canvas project folders." },
    harnessFiles: [{ harness: "claude-code", file: "~/.claude/skills/pacer-design/SKILL.md" }, { harness: "codex", file: "~/.codex/skills/pacer-design/SKILL.md" }],
  },
};
/** A service where Design is off until enable is applied. */
function offKindService() {
  let on = false;
  return { "canvas.kind.list": () => ({ kinds: [kind(on)] }), "canvas.kind.enable": (p: Ev) => { if (p.preview) return PREVIEW; on = true; return { applied: true, kind: kind(true), skillNotes: [] }; } };
}
const offKind = offKindService();
const enableCalls = (calls: { op: string; params: Ev }[]) => calls.filter(c => c.op === "canvas.kind.enable").map(c => c.params);

test("Turn on Design previews first, says the three effects in plain words with the ids under Details, and changes nothing until confirmed", async () => {
  const { root, calls } = await open(offKind);
  await fire(button(root, /^Turn on Design$/), "click");
  expect(enableCalls(calls)).toEqual([{ kind: "design", preview: true }]);
  const body = text(root);
  expect(body).toContain("Turn on Design");
  expect(body).toContain("One step. Nothing changes until you confirm. This is what will happen:");
  expect(body).toContain("Agents can draw boards and check them");
  expect(body).toContain("Your planner gets design tools");
  expect(body).toMatch(/The design guide is added to \w+/);
  // The exact ids, files and folders are under Details, not in the plain words.
  const details = must(all(root).find(n => n.tagName === "details"), "the Details disclosure");
  for (const id of ["canvas.projects", "plugin__pacer-design__system-read", "~/.claude/skills/pacer-design/SKILL.md", "/code/acme-web/styles"]) expect(text(details)).toContain(id);
  expect(body).toContain("Turn it off any time with Turn off Design in the canvas toolbar. That undoes all three.");
  expect(body).not.toMatch(/pacer canvas (disable|kinds)/);
  expect(enableCalls(calls)).toHaveLength(1);
});

test("with no harness connected, effect 3 says so and lists no files", async () => {
  const { root } = await open({ ...offKind, "canvas.kind.enable": (p: Ev) => p.preview ? { ...PREVIEW, will: { ...PREVIEW.will, harnessFiles: [] } } : PREVIEW });
  await fire(button(root, /^Turn on Design$/), "click");
  expect(text(root)).toContain("No agent is connected yet; the guide is added when you connect one.");
});

test("Confirm enables once and the panel tabs appear; focus starts on Cancel", async () => {
  const { root, calls } = await open(offKindService());
  await fire(button(root, /^Turn on Design$/), "click");
  const cancel = must(all(root).find(n => n.tagName === "button" && /^Cancel$/.test(text(n))), "cancel");
  expect(attr(cancel, "data-autofocus") ?? attr(cancel, "autofocus")).not.toBeNull();
  const confirm = all(root).filter(n => n.tagName === "button" && /^Turn on Design$/.test(text(n))).at(-1)!;
  await fire(confirm, "click");
  expect(enableCalls(calls)).toEqual([{ kind: "design", preview: true }, { kind: "design" }]);
  await until(() => all(root).some(n => attr(n, "role") === "tab" && /System/.test(text(n))), 2000);
});

test("in one session: Turn off Design says Not checked in the headers, and Turn on brings the counts back", async () => {
  let on = true;
  const held = { id: "f_a", projectId: PROJECT_ID, board: "sign-in-a", view: "base", hash: "a".repeat(64), plugin: "pacer-design", rule: "a11y.contrast", severity: "block", message: "contrast 2.56:1 is below 4.5:1" };
  const { root } = await open({
    "canvas.kind.list": () => ({ kinds: [kind(on)] }),
    // The service keeps answering with the findings it stored, as the live one did after Turn off.
    "canvas.finding.list": () => ({ findings: [held] }),
    "canvas.kind.disable": () => { on = false; return { applied: true }; },
    "canvas.kind.enable": (p: Ev) => { if (p.preview) return PREVIEW; on = true; return { applied: true, kind: kind(true), skillNotes: [] }; },
  });
  const header = () => text(all(root).find(n => attr(n, "data-board") === "base/sign-in-a")!);
  await until(() => /1 blocking/.test(header()), 3000);
  await fire(button(root, /^Turn off Design$/), "click");
  await fire(all(root).filter(n => n.tagName === "button" && /^Turn off Design$/.test(text(n))).at(-1)!, "click");
  await until(() => /Not checked/.test(header()), 3000);
  expect(header()).not.toContain("blocking");
  await fire(button(root, /^Turn on Design$/), "click");
  await fire(all(root).filter(n => n.tagName === "button" && /^Turn on Design$/.test(text(n))).at(-1)!, "click");
  await until(() => /1 blocking/.test(header()), 3000);
  expect(header()).not.toContain("Not checked");
});

test("Cancel changes nothing and the page says so", async () => {
  const { root, calls } = await open(offKind);
  await fire(button(root, /^Turn on Design$/), "click");
  await fire(button(root, /^Cancel$/), "click");
  expect(enableCalls(calls)).toEqual([{ kind: "design", preview: true }]);
  expect(text(root)).toContain("Design stays off");
  expect(text(root)).toContain("Nothing was changed: the plugin is not enabled, planner sessions have no new tools, and no skill was installed.");
});

test("while applying, both buttons are disabled and the reason is in words", async () => {
  let release: () => void = () => {};
  const { root } = await open({ ...offKind, "canvas.kind.enable": (p: Ev) => p.preview ? PREVIEW : new Promise(done => { release = () => done({ applied: true, kind: kind(true), skillNotes: [] }); }) });
  await fire(button(root, /^Turn on Design$/), "click");
  const confirm = all(root).filter(n => n.tagName === "button" && /^Turn on Design$/.test(text(n))).at(-1)!;
  await fire(confirm, "click");
  expect(text(root)).toContain("Turning on: enabling the plugin, opting in tools, installing the skill");
  expect(all(root).filter(n => n.tagName === "button" && /^(Cancel|Turning on…)$/.test(text(n))).every(n => (n as unknown as { disabled?: boolean }).disabled === true || attr(n, "disabled") !== null)).toBe(true);
  await act(async () => { release(); await tick(); });
});

test("a failed enable says what failed and where to check, and offers Try again", async () => {
  let n = 0;
  const { root } = await open({ ...offKind, "canvas.kind.enable": (p: Ev) => { if (p.preview) return PREVIEW; if (++n === 1) throw new Error("its manifest is not valid for this version of pacer"); return { applied: true, kind: kind(true), skillNotes: [] }; } });
  await fire(button(root, /^Turn on Design$/), "click");
  await fire(all(root).filter(x => x.tagName === "button" && /^Turn on Design$/.test(text(x))).at(-1)!, "click");
  expect(text(root)).toContain("Not turned on");
  expect(text(root)).toContain("its manifest is not valid for this version of pacer");
  expect(text(root)).toContain("Anything already applied stays in place; Try again finishes the rest.");
  expect(hasButton(root, /^Try again$/)).toBe(true);
});

test("while Design is off the board header says 'Not checked' in words", async () => {
  const { root } = await open(offKindService());
  const board = must(all(root).find(n => attr(n, "data-board") === "base/sign-in-a"), "board");
  expect(text(board)).toContain("Not checked");
});

test("a ready board that waits for its check says 'Checking', not 'No findings'", async () => {
  dom = installDom();
  const project = projectState({ boards: [boardState("sign-in-a", { title: "Sign in · A", status: "draft", status_note: "checking: ready waits until the check plugins have looked at this content" })] });
  const fake = fakeClient({ "canvas.project.list": () => ({ projects: [] }), "canvas.board.revisions": () => ({ revisions: [] }), "canvas.project.get": () => project, "canvas.finding.list": () => ({ findings: [] }), "canvas.kind.list": () => ({ kinds: [kind(true)] }) });
  await mount(dom, <TaskContext.Provider value={{ state: stateWith(), api: fake.client as never }}><CanvasPage projectId={PROJECT_ID} board="sign-in-a" query={{ repo: null, scope: null }} /></TaskContext.Provider>);
  const root = dom.container as unknown;
  await until(() => all(root).some(n => attr(n, "data-stage") !== null), 3000);
  await act(async () => { await tick(); await tick(); await tick(); });
  const board = must(all(root).find(n => attr(n, "data-board") === "base/sign-in-a"), "board");
  expect(text(board)).toContain("Checking");
  expect(text(board)).not.toContain("No findings");
});

// --- Fix round 1 ---------------------------------------------------------------------

const focused = () => (dom!.doc as unknown as { activeElement: Node | null }).activeElement;

test("Turn off Design asks first, then calls canvas.kind.disable once, and the Turn on control comes back", async () => {
  let on = true;
  const { root, calls } = await open({ "canvas.kind.list": () => ({ kinds: [kind(on)] }), "canvas.kind.disable": () => { on = false; return { applied: true, kind: kind(false), skillNotes: [] }; } });
  await fire(button(root, /^Turn off Design$/), "click");
  expect(calls.filter(c => c.op === "canvas.kind.disable")).toHaveLength(0);
  expect(text(root)).toContain("Planner sessions stop listing its tools");
  expect(text(root)).toContain("A skill file you edited is left in place.");
  await fire(all(root).filter(n => n.tagName === "button" && /^Turn off Design$/.test(text(n))).at(-1)!, "click");
  expect(calls.filter(c => c.op === "canvas.kind.disable").map(c => c.params)).toEqual([{ kind: "design" }]);
  await until(() => hasButton(root, /^Turn on Design$/), 2000);
  expect(all(root).some(n => attr(n, "role") === "tab" && /System/.test(text(n)))).toBe(false);
});

test("Cancel on Turn off changes nothing and returns focus to the control that opened it", async () => {
  const { root, calls } = await open();
  const trigger = button(root, /^Turn off Design$/);
  await fire(trigger, "click");
  await fire(button(root, /^Cancel$/), "click");
  expect(calls.filter(c => c.op === "canvas.kind.disable")).toHaveLength(0);
  expect(focused()).toBe(trigger);
});

test("a failed Turn off says what failed and offers Try again", async () => {
  const { root } = await open({ "canvas.kind.disable": () => { throw new Error("plugin is busy"); } });
  await fire(button(root, /^Turn off Design$/), "click");
  await fire(all(root).filter(n => n.tagName === "button" && /^Turn off Design$/.test(text(n))).at(-1)!, "click");
  expect(text(root)).toContain("Not turned off");
  expect(text(root)).toContain("plugin is busy");
  expect(hasButton(root, /^Try again$/)).toBe(true);
});

test("Cancel on Turn on puts focus on the Turn on button the page then shows", async () => {
  const { root } = await open(offKindService());
  await fire(button(root, /^Turn on Design$/), "click");
  await fire(button(root, /^Cancel$/), "click");
  const banner = all(root).find(n => n.tagName === "button" && /^Turn on Design$/.test(text(n)));
  expect(focused()).toBe(banner ?? null);
});

test("after Turn on the focus moves to the Turn off control that took its place", async () => {
  const { root } = await open(offKindService());
  await fire(button(root, /^Turn on Design$/), "click");
  await fire(all(root).filter(n => n.tagName === "button" && /^Turn on Design$/.test(text(n))).at(-1)!, "click");
  await until(() => hasButton(root, /^Turn off Design$/), 2000);
  await act(async () => { await tick(); await tick(); });
  expect(focused()).toBe(button(root, /^Turn off Design$/));
});

test("a failed read of the kinds after a successful Turn on does not undo it", async () => {
  let applied = false;
  const { root } = await open({
    "canvas.kind.list": () => { if (applied) throw new Error("service busy"); return { kinds: [kind(false)] }; },
    "canvas.kind.enable": (p: Ev) => { if (p.preview) return PREVIEW; applied = true; return { applied: true, kind: kind(true), skillNotes: [] }; },
  });
  await fire(button(root, /^Turn on Design$/), "click");
  await fire(all(root).filter(n => n.tagName === "button" && /^Turn on Design$/.test(text(n))).at(-1)!, "click");
  await until(() => all(root).some(n => attr(n, "role") === "tab" && /System/.test(text(n))), 2000);
  expect(hasButton(root, /^Turn on Design$/)).toBe(false);
});
