/** The canvas for a first-time person (board CanvasStart): the empty canvas, a run that opens its project at once with placeholders and a status line, and Claude Design exports. */
import { afterEach, beforeEach, expect, test } from "bun:test";
import { act } from "preact/test-utils";
import { initialState, type StoreState } from "../app/src/data/store";
import { TaskContext } from "../app/src/screens/task-shared";
import { CanvasPage } from "../app/src/screens/canvas/CanvasPage";
import { elapsed, startStatus, type StartStatusInput } from "../app/src/screens/canvas/start-status-model";
import { exportChoiceOf } from "../app/src/screens/canvas/ExportChoice";
import { stripModel } from "../app/src/screens/canvas/run-strip-model";
import { readinessOf } from "../app/src/data/control-check";
import { controlWaitWords } from "../src/view-model/control-words";
import { runStepCounts, workCounts } from "../src/view-model/selectors";
import { domText, installDom, mount, tick, until, unmount, type TestDom } from "./app-setup-health-dom";
import { boardState, fakeClient, PROJECT_ID, projectState, type Handler } from "./app-canvas-fixtures";

type Ev = Record<string, unknown>;
type Node = { childNodes: Node[]; nodeType: number; tagName: string; value?: string; l?: Record<string, (e: unknown) => void>; getAttribute(n: string): string | null };
const all = (root: unknown): Node[] => { const out: Node[] = []; const walk = (n: Node) => { if (n.nodeType === 1) out.push(n); n.childNodes.forEach(walk); }; walk(root as Node); return out; };
const text = (n: unknown): string => domText(n as never);
const attr = (n: Node, name: string) => n.getAttribute(name);
const must = <T,>(n: T | undefined, what: string): T => { if (!n) throw new Error(`missing ${what}`); return n; };
async function fire(node: Node, type: string, props: Ev = {}) {
  const ev: Ev = { type, target: node, currentTarget: node, defaultPrevented: false, preventDefault() { ev.defaultPrevented = true; }, stopPropagation() {}, ...props };
  const slot = Object.keys(node.l ?? {}).find(k => [`${type}false`, `${type}true`].includes(k.toLowerCase()));
  if (!slot) throw new Error(`no ${type} handler on <${node.tagName}>`);
  await act(async () => { node.l![slot]!.call(node, ev); await tick(); });
  for (let i = 0; i < 3; i++) await act(async () => { await tick(); });
  return ev;
}
const label = (n: Node) => attr(n, "aria-label") ?? text(n);
const button = (root: unknown, name: RegExp) => must(all(root).find(n => n.tagName === "button" && name.test(label(n))), `button ${name}`);
const hasButton = (root: unknown, name: RegExp) => all(root).some(n => n.tagName === "button" && name.test(label(n)));
const typeInto = async (node: Node, value: string) => { node.value = value; await fire(node, "input"); };
const hash = () => (globalThis as unknown as { location: { hash: string } }).location.hash;

const OPS = ["canvas.project.list", "canvas.project.open", "canvas.project.get", "canvas.board.set", "canvas.board.revisions", "canvas.finding.list", "canvas.kind.list", "canvas.kind.start", "canvas.kind.enable", "run.get", "run.list", "run.stop", "question.list"];
const stateWith = (tasks: unknown[] = []): StoreState => { const base = initialState(); return { ...base, connected: true, snapshot: { seq: 1, at: 1000, tasks, repos: [{ key: "r1", label: "acme/web", path: "/tmp/acme" }] } as never, features: { ...base.features, ops: new Set(OPS) } }; };
const kind = (enabled: boolean) => ({ kind: "design", title: "Design", plugin: "pacer-design", state: enabled ? "ready" : "disabled", enabled, tools: [], commands: [], skills: [], startWorkflow: "pacer-design/design", startVariants: { "1": "pacer-design/design-single", "2": "pacer-design/design", "3": "pacer-design/design-three" } });
const def = {
  entry: "system", edges: [["system", "variants"], ["variants", "critique"], ["critique", "review"], ["review", "done"]].map(([from, to]) => ({ from: from!, to: to! })),
  steps: { system: { type: "agent" }, variants: { type: "fanout", branches: ["a", "b"] }, critique: { type: "agent" }, review: { type: "human" }, done: { type: "end" } },
};
let at = 0;
const row = (stepId: string, status: string, over: Record<string, unknown> = {}) => ({ stepId, attempt: 1, status, startedAt: ++at, runId: "run_1", ...over });

let dom: TestDom | null = null;
const g = globalThis as Record<string, unknown>;
const previous = { ResizeObserver: g.ResizeObserver, cancelAnimationFrame: g.cancelAnimationFrame };
beforeEach(() => { at = 0; g.ResizeObserver = class { observe() {} unobserve() {} disconnect() {} }; g.cancelAnimationFrame = (id: number) => clearTimeout(id); });
afterEach(async () => {
  if (dom) { await unmount(dom); dom.restore(); dom = null; }
  for (const [key, value] of Object.entries(previous)) { if (value === undefined) delete g[key]; else g[key] = value; }
});

async function page(handlers: Record<string, Handler>, projectId?: string, state = stateWith(), board?: string) {
  dom = dom ?? installDom();
  const fake = fakeClient({ "canvas.project.list": () => ({ projects: [] }), "canvas.board.revisions": () => ({ revisions: [] }), "canvas.finding.list": () => ({ findings: [] }), "canvas.kind.list": () => ({ kinds: [kind(true)] }), "run.list": () => [], ...handlers });
  const render = (id: string | undefined, s: StoreState) => <TaskContext.Provider value={{ state: s, api: fake.client as never }}><CanvasPage projectId={id} board={board} query={{ repo: null, scope: null }} /></TaskContext.Provider>;
  await mount(dom, render(projectId, state));
  const root = dom.container as unknown;
  await act(async () => { await tick(); });
  return { ...fake, root, rerender: (id: string | undefined, s: StoreState = state) => mount(dom!, render(id, s)) };
}

// --- Frame 1: the empty canvas -----------------------------------------------------------

test("the empty canvas says what it is in one sentence, offers New design and Open a design folder…, and shows no terminal command", async () => {
  const { root } = await page({});
  await until(() => text(root).includes("Agents draw screen designs here"), 3000);
  expect(text(root)).toContain("Agents draw screen designs here; you comment, pick one and approve it; then an agent builds it.");
  await until(() => hasButton(root, /^New design$/), 3000);
  expect(hasButton(root, /^Open a design folder…$/)).toBe(true);
  expect(text(root)).toContain("Projects you start will be listed here.");
  expect(text(root)).not.toMatch(/pacer canvas|canvas\.json/);
  // One primary action in the card.
  const card = must(all(root).find(n => (attr(n, "class") ?? "").includes("cv-welcome")), "the card");
  expect(all(card).filter(n => (attr(n, "class") ?? "").includes("pc-btn--primary")).length).toBe(1);
});

test("the projects list names each project with its boards and what waits for the person", async () => {
  const projects = [
    { id: "cnv_pricingpage", name: "Pricing page", root: "/r/design/pricing", rev: 1, boards: 3, index_error: null, ready: 1, approved: 0 },
    { id: "cnv_onboardflow", name: "Onboarding flow", root: "/r/design/onboarding", rev: 1, boards: 5, index_error: null, ready: 0, approved: 5 },
    { id: "cnv_exportedone", name: "Pacer App Redesign", root: "/r/docs/design/project", rev: 1, boards: 64, index_error: null, read_only: true },
  ];
  const { root } = await page({ "canvas.project.list": () => ({ projects }) });
  await until(() => text(root).includes("Your projects"), 3000);
  const rows = all(root).filter(n => n.tagName === "button" && /boards/.test(attr(n, "aria-label") ?? ""));
  expect(rows.map(r => attr(r, "aria-label"))).toEqual(["Pricing page, 3 boards, 1 to review", "Onboarding flow, 5 boards, Approved", "Pacer App Redesign, 64 boards, Read-only"]);
  await fire(rows[0]!, "click");
  expect(hash()).toContain("#/canvas/cnv_pricingpage");
});

// --- Frame 3: the run opens its project at once ------------------------------------------

test("Start opens the run's project at once: a placeholder per variant, and a status line from the run's own state with executors, elapsed time, what's next and Stop", async () => {
  const project = { ...projectState({ boards: [] }), check_kinds: ["design"], run: { runId: "run_1", step: "variants", status: "running", openQuestion: null, revisionPending: false, failedBranches: [], boardsByBranch: {} } };
  const tasks = [{ id: "tsk_a", executor: "claude-code" }, { id: "tsk_b", executor: "codex" }];
  let steps = [row("system", "done"), row("variants", "running", { branch: "a", taskId: "tsk_a" }), row("variants", "running", { branch: "b", taskId: "tsk_b" })];
  const run = { id: "run_1", title: "Pricing", status: "running", workflow: "pacer-design/design", brief: "x", createdAt: Math.floor(Date.now() / 1000) - 42, rev: 7 };
  const stopped: Record<string, unknown>[] = [];
  const handlers: Record<string, Handler> = {
    "canvas.kind.start": () => ({ run_id: "run_1", kind: "design", workflow: "pacer-design/design", variants: 2, project_path: "design/pricing/", project_id: PROJECT_ID }),
    "canvas.project.get": () => project, "run.get": () => ({ run, steps, definition: def, questions: [] }), "run.stop": p => { stopped.push(p); return { ok: true }; },
  };
  const { root, rerender } = await page(handlers, undefined, stateWith(tasks));
  await until(() => hasButton(root, /^New design$/), 3000);
  await fire(button(root, /^New design$/), "click");
  await typeInto(must(all(root).find(n => n.tagName === "textarea"), "brief"), "A pricing page");
  await fire(must(all(root).find(n => n.tagName === "form"), "form"), "submit");
  // The page goes to the run's project at once (not after the first step made it).
  await until(() => hash().includes(`#/canvas/${PROJECT_ID}`), 2000);
  await rerender(PROJECT_ID, stateWith(tasks));
  await until(() => all(root).some(n => attr(n, "data-start-status") === "run_1"), 3000);
  const line = must(all(root).find(n => attr(n, "data-start-status") === "run_1"), "status line");
  expect(text(line)).toContain("2 agents drawing");
  expect(text(line)).toContain("Claude Code");
  expect(text(line)).toContain("Codex");
  expect(text(line)).toMatch(/0:4\d elapsed/);
  expect(text(line)).toContain("Next: each variant appears here when it is ready. Then you can comment, pick one and approve it.");
  expect(text(line)).not.toContain("usually");
  await until(() => all(root).some(n => attr(n, "data-drawing-branch") !== null), 2000);
  const slots = all(root).filter(n => attr(n, "data-drawing-branch") !== null);
  expect(slots.map(n => attr(n, "data-drawing-branch"))).toEqual(["a", "b"]);
  expect(text(slots[0]!)).toContain("Variant A");
  expect(text(slots[0]!)).toContain("Agent drawing variant A…");
  expect(text(slots[0]!)).toContain("Drawing");
  // Stop asks first, then stops the run at its revision.
  await fire(button(line, /^Stop$/), "click");
  expect(text(root)).toContain("Stop every agent of this run?");
  await fire(button(root, /^Stop the run$/), "click");
  expect(stopped).toEqual([{ id: "run_1", expect_rev: 7 }]);
  // Variant A's board arrives from its task: its placeholder gives way to the real board.
  project.boards = [boardState("pricing-a", { title: "Pricing · A", incoming: true, view: "task:tsk_a" } as never)] as never;
  steps = [row("system", "done"), row("variants", "done", { branch: "a", taskId: "tsk_a" }), row("variants", "running", { branch: "b", taskId: "tsk_b" })];
  await rerender(PROJECT_ID, { ...stateWith(tasks), invalidations: { runs: 1, canvas: 1 } } as StoreState);
  await until(() => all(root).filter(n => attr(n, "data-drawing-branch") !== null).length === 1, 3000);
  expect(attr(must(all(root).find(n => attr(n, "data-drawing-branch") !== null), "slot"), "data-drawing-branch")).toBe("b");
  await until(() => text(must(all(root).find(n => attr(n, "data-start-status") === "run_1"), "line")).includes("1 agent drawing"), 3000);
});

test("a variant that finished with no board says so plainly, never that its board is on its way", () => {
  const input = (steps: StartStatusInput["steps"]): StartStatusInput => ({ runStatus: "waiting", createdAt: 100, steps, definition: def, executorOf: () => "Claude Code", hasBoard: id => id === "ta" });
  // Variant A's board is in; variant B's agent reported `boards: []` and waits for the person's verdict.
  const m = startStatus(input([row("system", "done"), row("variants", "waiting", { branch: "a", taskId: "ta", result: { boards: ["x-a"] } }), row("variants", "waiting", { branch: "b", taskId: "tb", result: { boards: [] } })]))!;
  expect(m.placeholders.map(p => [p.branch, p.state, p.caption])).toEqual([["b", "waiting", "Variant B finished without a board. Open the run to send it back or reject it."]]);
  expect(m.next).toBe("Variant B finished without a board. Open the run to send it back or reject it.");
  expect(m.placeholders.some(p => /on its way/.test(p.caption))).toBe(false);
  // A variant that reported boards still arrives.
  const coming = startStatus(input([row("system", "done"), row("variants", "done", { branch: "b", taskId: "tb", result: { boards: ["x-b"] } })]))!;
  expect(coming.placeholders.find(p => p.branch === "b")?.state).toBe("arriving");
});

test("Q6: while the design system's work waits for review, the status line says so: no agent is setting it up any more", () => {
  const input = (steps: StartStatusInput["steps"]): StartStatusInput => ({ runStatus: "waiting", createdAt: 100, steps, definition: def, executorOf: id => ({ t1: "Codex" })[id], hasBoard: () => false });
  const waiting = startStatus(input([row("system", "waiting", { taskId: "t1", result: { project: "design/x" } })]))!;
  expect(waiting.headline).toBe("The design system waits for review");
  expect(waiting.executors).toEqual([]);
  expect(waiting.next).toBe("Next: once its changes are accepted (by you or the planner), 2 agents draw a variant each.");
  expect(waiting.headline).not.toContain("setting up");
});

test("the status line's reading: setting up, drawing, arriving, and gone once every board is in or the run moved on", () => {
  const input = (steps: StartStatusInput["steps"], over: Partial<StartStatusInput> = {}): StartStatusInput => ({ runStatus: "running", createdAt: 100, steps, definition: def, executorOf: id => ({ t1: "Codex", ta: "Claude Code", tb: "Codex" })[id], hasBoard: () => false, ...over });
  const setup = startStatus(input([row("system", "running", { taskId: "t1" })]))!;
  expect(setup.headline).toBe("1 agent setting up the design system");
  expect(setup.executors).toEqual(["Codex"]);
  expect(setup.placeholders.map(p => [p.title, p.state])).toEqual([["Variant A", "waiting"], ["Variant B", "waiting"]]);
  expect(setup.next).toBe("Next: 2 agents draw a variant each; each appears here when it is ready.");
  const drawing = startStatus(input([row("system", "done"), row("variants", "running", { branch: "a", taskId: "ta" }), row("variants", "running", { branch: "b", taskId: "tb" })]))!;
  expect(drawing.headline).toBe("2 agents drawing");
  expect(drawing.executors).toEqual(["Claude Code", "Codex"]);
  const one = startStatus(input([row("system", "done"), row("variants", "done", { branch: "a", taskId: "ta" }), row("variants", "running", { branch: "b", taskId: "tb" })]))!;
  expect(one.headline).toBe("1 agent drawing");
  expect(one.placeholders.map(p => p.state)).toEqual(["arriving", "drawing"]);
  // Every board is in: nothing left to wait for.
  expect(startStatus(input([row("system", "done"), row("variants", "done", { branch: "a", taskId: "ta" }), row("variants", "done", { branch: "b", taskId: "tb" })], { hasBoard: () => true }))).toBeNull();
  // A failed branch has its own slot, not a placeholder.
  expect(startStatus(input([row("system", "done"), row("variants", "failed", { branch: "a", taskId: "ta" }), row("variants", "running", { branch: "b", taskId: "tb" })]))!.placeholders.map(p => p.branch)).toEqual(["b"]);
  // The run moved on, or ended.
  expect(startStatus(input([row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "done", { branch: "b" }), row("critique", "running")]))).toBeNull();
  expect(startStatus(input([row("system", "running")], { runStatus: "stopped" }))).toBeNull();
  // A step whose task is still in the queue (no executor yet) is waiting, not at work.
  const unplaced = (over: Partial<StartStatusInput> = {}) => input([row("system", "done"), row("variants", "running", { branch: "a", taskId: "ta" }), row("variants", "running", { branch: "b", taskId: "tq" })], over);
  const half = startStatus(unplaced())!;
  expect(half.headline).toBe("1 agent drawing, 1 waiting for an agent");
  expect(half.placeholders.map(p => [p.branch, p.state, p.caption])).toEqual([["a", "drawing", "Agent drawing variant A…"], ["b", "waiting", "Variant B starts when an agent is free."]]);
  expect(startStatus(unplaced({ executorOf: () => undefined }))!.headline).toBe("Waiting for agents to draw 2 variants");
  expect(startStatus(input([row("system", "running", { taskId: "tq" })]))!.headline).toBe("Waiting for an agent to set up the design system");
  expect(elapsed(42)).toBe("0:42");
  expect(elapsed(185)).toBe("3:05");
  expect(elapsed(3729)).toBe("1:02:09");
});

// --- Frame 4: Claude Design exports --------------------------------------------------------

const EXPORT_REFUSAL = () => { throw Object.assign(new Error("This folder was exported from Claude Design."), { code: "conflict", data: { choice: "claude_design_export", title: "Pacer App Redesign", boards: 64, version: 3, edits_version: 1, import_path: "/r/docs/design/project-pacer" } }); };

test("opening a Claude Design export asks first: Open read-only or Import a copy, with the versions under Details", async () => {
  const opened: Record<string, unknown>[] = [];
  const { root } = await page({ "canvas.project.open": p => { opened.push(p); if (!p.mode) return EXPORT_REFUSAL(); return { ...projectState({ id: p.mode === "import" ? "cnv_importedcp" : "cnv_readonlyvw" }) }; } });
  await until(() => hasButton(root, /^Open a design folder…$/), 3000);
  await fire(button(root, /^Open a design folder…$/), "click");
  const field = must(all(root).find(n => n.tagName === "input" && attr(n, "placeholder") === "/path/to/design/project"), "the folder field");
  await typeInto(field, "/r/docs/design/project");
  await fire(must(all(root).find(n => n.tagName === "form" && (attr(n, "class") ?? "").includes("cv-open-folder")), "the form"), "submit");
  await until(() => text(root).includes("This folder was exported from Claude Design"), 2000);
  expect(text(root)).toContain("It uses a newer file format than pacer edits. You can still use it:");
  expect(text(root)).toContain("Look at all the boards and leave comments. pacer never writes to it, and agents' design tools can only read it.");
  expect(text(root)).toContain("Your original folder is not changed.");
  expect(text(root)).toContain("project-pacer");
  expect(text(root)).toContain("Its canvas.json is version 3; pacer edits version 1.");
  expect(text(root)).not.toMatch(/--read-only|--import|pacer canvas/);
  await fire(button(root, /^Open read-only$/), "click");
  expect(opened.at(-1)).toEqual({ path: "/r/docs/design/project", mode: "read_only" });
  await until(() => hash().includes("cnv_readonlyvw"), 2000);
});

test("F6: after Open read-only the dialog is gone and focus moves to the read-only notice; after Import a copy, to the project picker", async () => {
  for (const mode of ["read_only", "import"] as const) {
    const id = mode === "import" ? "cnv_importedcp" : "cnv_readonlyvw";
    const opened = { ...projectState({ id, boards: [boardState("top-bar", { title: "Top bar" })] }), ...(mode === "read_only" ? { read_only: true, export: { format: "claude-design", version: 3, title: "Pacer App Redesign" } } : {}) };
    const { root, rerender } = await page({ "canvas.project.open": p => { if (!p.mode) return EXPORT_REFUSAL(); return opened; }, "canvas.project.get": () => opened });
    await until(() => hasButton(root, /^Open a design folder…$/), 3000);
    await fire(button(root, /^Open a design folder…$/), "click");
    await typeInto(must(all(root).find(n => n.tagName === "input" && attr(n, "placeholder") === "/path/to/design/project"), "field"), "/r/docs/design/project");
    await fire(must(all(root).find(n => n.tagName === "form" && (attr(n, "class") ?? "").includes("cv-open-folder")), "the form"), "submit");
    await until(() => hasButton(root, mode === "import" ? /^Import a copy$/ : /^Open read-only$/), 2000);
    await fire(button(root, mode === "import" ? /^Import a copy$/ : /^Open read-only$/), "click");
    // The route moved to the opened project.
    await rerender(id);
    const doc = (globalThis as { document: { activeElement: Node | null } }).document;
    await until(() => !!doc.activeElement && (mode === "import" ? (attr(doc.activeElement, "aria-label") ?? "").startsWith("Project: ") : attr(doc.activeElement, "data-read-only-project") !== null), 3000);
    await unmount(dom!); dom!.restore(); dom = null;
  }
});

test("Import a copy opens the new editable project; a failed import says so and changes nothing", async () => {
  let fail = true;
  const { root } = await page({ "canvas.project.open": p => { if (!p.mode) return EXPORT_REFUSAL(); if (fail) { fail = false; throw Object.assign(new Error("the copy could not be written"), { code: "invalid_input" }); } return projectState({ id: "cnv_importedcp" }); } });
  await until(() => hasButton(root, /^Open a design folder…$/), 3000);
  await fire(button(root, /^Open a design folder…$/), "click");
  await typeInto(must(all(root).find(n => n.tagName === "input" && attr(n, "placeholder") === "/path/to/design/project"), "field"), "/r/docs/design/project");
  await fire(must(all(root).find(n => n.tagName === "form" && (attr(n, "class") ?? "").includes("cv-open-folder")), "the form"), "submit");
  await until(() => hasButton(root, /^Import a copy$/), 2000);
  await fire(button(root, /^Import a copy$/), "click");
  expect(text(root)).toContain("the copy could not be written The folder was not changed.");
  await fire(button(root, /^Import a copy$/), "click");
  await until(() => hash().includes("cnv_importedcp"), 2000);
});

test("a read-only export says so, offers Import a copy…, and offers no status change that would be refused", async () => {
  const project = { ...projectState({ boards: [boardState("top-bar", { title: "Top bar" })] }), read_only: true, export: { format: "claude-design", version: 3, title: "Pacer App Redesign" } };
  const { root } = await page({ "canvas.project.get": () => project }, PROJECT_ID, stateWith(), "top-bar");
  await until(() => all(root).some(n => attr(n, "data-read-only-project") !== null), 3000);
  expect(text(root)).toContain("Read-only · exported from Claude Design");
  expect(hasButton(root, /^Import a copy…$/)).toBe(true);
  // The selected board's panel says why its status cannot change instead of offering Draft, Ready and Approved.
  await until(() => all(root).some(n => attr(n, "data-read-only") !== null), 3000);
  expect(text(root)).toContain("Read-only: import a copy to change its status.");
  expect(hasButton(root, /^Approved$/)).toBe(false);
});

test("only a refusal naming a Claude Design export opens the choice", () => {
  expect(exportChoiceOf(Object.assign(new Error("x"), { code: "conflict", data: { choice: "claude_design_export", boards: 2 } }), "/p")).toMatchObject({ path: "/p", boards: 2 });
  expect(exportChoiceOf(Object.assign(new Error("x"), { code: "conflict" }), "/p")).toBeNull();
  expect(exportChoiceOf(Object.assign(new Error("x"), { code: "not_found", data: { choice: "claude_design_export" } }), "/p")).toBeNull();
});

test("after Stop the run strip says the run stopped, never Running", () => {
  const m = stripModel({ steps: [row("system", "stopped")], definition: def, questions: [], runStatus: "stopped" });
  expect(m.status).toEqual({ label: "Stopped", tone: "neutral" });
  expect(m.sentence).toBe("The run was stopped. Work its agents finished stays in Runs; start a new design to try again.");
});

// --- Before Start: can an agent run the steps here? (P0-1) ---------------------------------

const certified = (state: string, probeSupported = true) => ({ runners: [{ runner: "claude-code", state, probeSupported }] });

test("New design checks the agent first: a needed one-time check is said inline with Verify now, Start waits, and a passed check lets it start", async () => {
  let state = "uncertified";
  const probes: Record<string, unknown>[] = [];
  const { root } = await page({
    "dispatch.enforcement": () => certified(state),
    "dispatch.enforcement.probe": p => { probes.push(p); return { job: { id: "job_1" } }; },
    "job.get": () => { state = "certified"; return { state: "passed" }; },
  }, undefined, { ...stateWith(), features: { ...stateWith().features, ops: new Set([...OPS, "dispatch.enforcement", "dispatch.enforcement.probe", "job.get"]) } });
  await until(() => hasButton(root, /^New design$/), 3000);
  await fire(button(root, /^New design$/), "click");
  await typeInto(must(all(root).find(n => n.tagName === "textarea"), "brief"), "A pricing page");
  await until(() => all(root).some(n => attr(n, "data-control-check") === "needs-check"), 3000);
  expect(text(root)).toContain("Claude Code needs a one-time check before agents can draw here.");
  expect(attr(button(root, /^Start$/), "disabled")).not.toBeNull();
  expect(text(root)).toContain("Verify an agent above to start.");
  await fire(button(root, /^Verify now$/), "click");
  await until(() => !all(root).some(n => attr(n, "data-control-check") !== null), 3000);
  expect(probes).toEqual([{ repo: "/tmp/acme", runner: "claude-code" }]);
  expect(attr(button(root, /^Start$/), "disabled")).toBeNull();
});

test("a failed check says the job's own reason and offers Connect, never 'could not complete'", async () => {
  const { root } = await page({
    "dispatch.enforcement": () => certified("uncertified"),
    "dispatch.enforcement.probe": () => ({ job: { id: "job_1" } }),
    "job.get": () => ({ state: "failed", error: { message: "The Agent guard did not run; connect the selected account and approve its hooks" } }),
  }, undefined, { ...stateWith(), features: { ...stateWith().features, ops: new Set([...OPS, "dispatch.enforcement", "dispatch.enforcement.probe", "job.get"]) } });
  await until(() => hasButton(root, /^New design$/), 3000);
  await fire(button(root, /^New design$/), "click");
  await until(() => hasButton(root, /^Verify now$/), 3000);
  await fire(button(root, /^Verify now$/), "click");
  await until(() => all(root).some(n => attr(n, "data-control-check") === "failed"), 3000);
  expect(text(root)).toContain("Claude Code could not be checked: its account isn't connected to pacer yet.");
  expect(text(root)).not.toContain("could not complete");
  const connect = must(all(root).find(n => n.tagName === "a" && /^Connect$/.test(text(n))), "Connect");
  expect(attr(connect, "href")).toBe("#/settings/planner");
});

test("readiness of the rows: one verified agent is enough, else the first that can be checked, else why none can", () => {
  expect(readinessOf([{ runner: "codex", state: "uncertified", probeSupported: false }])).toMatchObject({ state: "unavailable" });
  expect(readinessOf([{ runner: "codex", state: "certified" }, { runner: "claude-code", state: "uncertified", probeSupported: true }])).toEqual({ state: "ready", runner: "codex" });
  expect(readinessOf([{ runner: "claude-code", state: "stale", probeSupported: true }])).toMatchObject({ state: "needs-check", text: "Claude Code needs a one-time check again (the last one expired) before agents can draw here." });
  expect(readinessOf([])).toEqual({ state: "unknown" });
});

// --- Why a step waits (P0-1) ----------------------------------------------------------------

test("a queued step's reason is said in words on the status line and the strip: 'Claude Code needs a one-time check'", () => {
  const detail = "claude-code: Native subagent control has not been verified";
  expect(controlWaitWords(detail)).toEqual({ text: "Claude Code needs a one-time check before it can run this step", runner: "claude-code", action: "verify" });
  expect(controlWaitWords("codex: Native subagent control: Codex tool-result observation is not implemented for this CLI version")?.text).toBe("Codex can't run this step: it can't be checked yet. Verify another agent in Settings › Dispatcher");
  expect(controlWaitWords("waiting for a slot")).toBeNull();
  expect(controlWaitWords("claude-code: Sign-in is required")).toEqual({ text: "Claude Code isn't signed in, so it can't start this step", runner: "claude-code", action: "connect" });
  const status = startStatus({ runStatus: "running", createdAt: 1, steps: [row("system", "running", { taskId: "t1" })], definition: def, executorOf: () => undefined, hasBoard: () => false, waitOf: () => detail })!;
  expect(status.next).toBe("Claude Code needs a one-time check before it can run this step.");
  expect(status.wait?.action).toBe("verify");
  const strip = stripModel({ steps: [row("system", "running", { taskId: "t1" })], definition: def, questions: [], runStatus: "running", waitOf: () => detail });
  expect(strip.now).toMatchObject({ word: "Waiting", detail: "for an agent's check" });
  expect(strip.sentence).toBe("Step 1 of 4, Design system: waiting. Claude Code needs a one-time check before it can run this step.");
});

test("the strip's running step counts up from when it started, instead of a still 'now'", () => {
  const strip = stripModel({ steps: [row("system", "running", { startedAt: 1000 })], definition: def, questions: [], runStatus: "running" });
  expect(strip.now?.since).toBe(1000);
});

// --- Footer and Dispatch count run steps (P1-4) ---------------------------------------------

test("running and queued numbers count a run's steps as work", () => {
  const snap = { counts: { running: 1, queued: 0 }, tasks: [{ id: "a", state: "running" }, { id: "s1", state: "queued", runStep: true }, { id: "s2", state: "running", runStep: true }] } as never;
  expect(workCounts(snap)).toEqual({ running: 2, queued: 1 });
  expect(runStepCounts(snap)).toEqual({ running: 1, queued: 1 });
});

// --- Cancel keeps the brief (P2-5) ----------------------------------------------------------

test("Cancel keeps the brief: New design opens again with it, as the dialog promises", async () => {
  try { globalThis.localStorage?.removeItem("pacer.canvas.newDesign"); } catch { /* no storage in this DOM */ }
  const { root } = await page({});
  await until(() => hasButton(root, /^New design$/), 3000);
  await fire(button(root, /^New design$/), "click");
  await typeInto(must(all(root).find(n => n.tagName === "textarea"), "brief"), "Keep me");
  await fire(button(root, /^Cancel$/), "click");
  expect(all(root).some(n => n.tagName === "textarea")).toBe(false);
  await fire(button(root, /^New design$/), "click");
  expect(must(all(root).find(n => n.tagName === "textarea"), "brief").value).toBe("Keep me");
});

// --- Escape leaves comment mode (P3) --------------------------------------------------------

test("Escape anywhere on the page leaves comment mode, not only on the stage", async () => {
  dom = installDom();
  // The test document keeps no listeners of its own: record the page's.
  const heard: ((e: unknown) => void)[] = [];
  const docRef = (globalThis as unknown as { document: Record<string, unknown> }).document;
  docRef.addEventListener = (type: string, fn: (e: unknown) => void) => { if (type === "keydown") heard.push(fn); };
  docRef.removeEventListener = (type: string, fn: (e: unknown) => void) => { const i = heard.indexOf(fn); if (type === "keydown" && i >= 0) heard.splice(i, 1); };
  const project = { ...projectState({ boards: [boardState("a", { title: "A" })] }), check_kinds: [] };
  const { root } = await page({ "canvas.project.get": () => project, "canvas.comment.list": () => ({ threads: [] }) }, PROJECT_ID,
    { ...stateWith(), features: { ...stateWith().features, ops: new Set([...OPS, "canvas.comment.list"]) } });
  await until(() => hasButton(root, /^Comment mode$/), 3000);
  await fire(button(root, /^Comment mode$/), "click");
  await until(() => text(root).includes("Comment mode"), 2000);
  expect(attr(button(root, /^Comment mode$/), "aria-pressed")).toBe("true");
  expect(heard.length).toBeGreaterThan(0);
  await act(async () => { for (const fn of [...heard]) fn({ type: "keydown", key: "Escape", defaultPrevented: false, target: docRef.documentElement }); await tick(); });
  await until(() => attr(button(root, /^Comment mode$/), "aria-pressed") === "false", 2000);
});

test("the desktop viewport control says Viewport and names each size in words", async () => {
  const project = { ...projectState({ boards: [boardState("a", { title: "A" })] }), check_kinds: [] };
  const { root } = await page({ "canvas.project.get": () => project }, PROJECT_ID, stateWith(), "a");
  await until(() => all(root).some(n => /cv-viewport__word/.test(attr(n, "class") ?? "")), 3000);
  const words = all(root).filter(n => /cv-viewport__word/.test(attr(n, "class") ?? "")).map(n => text(n));
  expect(words).toEqual(["Desktop", "Tablet", "Phone"]);
  expect(text(root)).toContain("Viewport");
});

const withControl = () => ({ ...stateWith(), features: { ...stateWith().features, ops: new Set([...OPS, "dispatch.enforcement", "dispatch.enforcement.probe", "job.get"]) } });

test("no agent here can be checked: the dialog says why, points to Dispatcher settings, and Start waits with a true reason", async () => {
  const { root } = await page({ "dispatch.enforcement": () => certified("uncertified", false) }, undefined, withControl());
  await until(() => hasButton(root, /^New design$/), 3000);
  await fire(button(root, /^New design$/), "click");
  await typeInto(must(all(root).find(n => n.tagName === "textarea"), "brief"), "A brief");
  await until(() => all(root).some(n => attr(n, "data-control-check") === "unavailable"), 3000);
  expect(text(root)).toContain("No agent here can run design steps yet");
  expect(all(root).some(n => n.tagName === "a" && attr(n, "href") === "#/settings/dispatcher")).toBe(true);
  expect(attr(button(root, /^Start$/), "disabled")).not.toBeNull();
  expect(text(root)).toContain("No agent can run this here yet; see Dispatcher settings above.");
  expect(text(root)).not.toContain("Verify an agent above");
});

test("Start waits while the check is read, and a needed check always offers another agent too", async () => {
  let answer: (v: unknown) => void = () => {};
  const { root } = await page({ "dispatch.enforcement": () => new Promise(r => { answer = r; }) }, undefined, withControl());
  await until(() => hasButton(root, /^New design$/), 3000);
  await fire(button(root, /^New design$/), "click");
  await typeInto(must(all(root).find(n => n.tagName === "textarea"), "brief"), "A brief");
  expect(attr(button(root, /^Start$/), "disabled")).not.toBeNull();
  expect(text(root)).toContain("Checking that an agent can run this here…");
  await act(async () => { answer(certified("uncertified")); await tick(); });
  await until(() => hasButton(root, /^Verify now$/), 3000);
  expect(all(root).some(n => n.tagName === "a" && /^Choose another agent$/.test(text(n)))).toBe(true);
});

test("a failed check keeps the service's own words behind Details", async () => {
  const { root } = await page({
    "dispatch.enforcement": () => certified("uncertified"),
    "dispatch.enforcement.probe": () => ({ job: { id: "j" } }),
    "job.get": () => ({ state: "failed", error: { message: "Native child blocking was not observed" } }),
  }, undefined, withControl());
  await until(() => hasButton(root, /^New design$/), 3000);
  await fire(button(root, /^New design$/), "click");
  await until(() => hasButton(root, /^Verify now$/), 3000);
  await fire(button(root, /^Verify now$/), "click");
  await until(() => all(root).some(n => attr(n, "data-control-check") === "failed"), 3000);
  const notice = must(all(root).find(n => attr(n, "data-control-check") === "failed"), "notice");
  expect(text(notice)).toContain("Claude Code could not be checked. Try again, or choose another agent in Settings › Dispatcher.");
  const details = must(all(notice).find(n => n.tagName === "details"), "Details");
  expect(text(details)).toContain("Native child blocking was not observed");
});

test("a run step counted on a scoped Dispatch belongs to that repository", () => {
  const snap = { tasks: [{ id: "s1", state: "queued", runStep: true, repo: { key: "a" } }, { id: "s2", state: "queued", runStep: true, repo: { key: "b" } }] } as never;
  expect(runStepCounts(snap, "a")).toEqual({ running: 0, queued: 1 });
  expect(runStepCounts(snap, null)).toEqual({ running: 0, queued: 2 });
});

test("the status line offers Verify now for a step waiting on an agent's check, and once it passes stops asking", async () => {
  const project = { ...projectState({ boards: [] }), check_kinds: ["design"], run: { runId: "run_1", step: "system", status: "running", openQuestion: null, revisionPending: false, failedBranches: [], boardsByBranch: {} } };
  const run = { id: "run_1", title: "Pricing", status: "running", workflow: "pacer-design/design", brief: "x", createdAt: Math.floor(Date.now() / 1000), rev: 2 };
  const tasks = [{ id: "t1", state: "queued", runStep: true, executor: null, queue: { reason: "waiting_retry", detail: "claude-code: Native subagent control has not been verified" } }];
  const { root } = await page({
    "canvas.project.get": () => project, "run.get": () => ({ run, steps: [row("system", "running", { taskId: "t1" })], definition: def, questions: [] }),
    "dispatch.enforcement.probe": () => ({ job: { id: "j" } }), "job.get": () => ({ state: "passed" }),
  }, PROJECT_ID, { ...withControl(), snapshot: { ...withControl().snapshot!, tasks } as never });
  await until(() => { const n = all(root).find(x => attr(x, "data-start-status") === "run_1"); return !!n && text(n).includes("Claude Code needs a one-time check before it can run this step."); }, 3000);
  const line = () => must(all(root).find(n => attr(n, "data-start-status") === "run_1"), "line");
  await fire(button(line(), /^Verify now$/), "click");
  await until(() => !all(line()).some(n => attr(n, "data-control-check") !== null), 3000);
  expect(text(line())).not.toContain("needs a one-time check");
});
