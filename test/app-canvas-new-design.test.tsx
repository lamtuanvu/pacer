/** Start a design run from the canvas (board CanvasNewDesign): the entry, the dialog and its errors, the run strip, a failed branch's slot, and the run view's link back. */
import { afterEach, beforeEach, expect, test } from "bun:test";
import { act } from "preact/test-utils";
import { initialState, type StoreState } from "../app/src/data/store";
import { TaskContext } from "../app/src/screens/task-shared";
import { CanvasPage } from "../app/src/screens/canvas/CanvasPage";
import { RunStrip } from "../app/src/screens/canvas/RunStrip";
import { CanvasLink, folderOfBrief, projectOfSteps } from "../app/src/screens/canvas/CanvasLink";
import { failureOf, slugPreview, variantCounts } from "../app/src/screens/canvas/NewDesign";
import { recentFolders } from "../app/src/screens/canvas/FolderPicker";
import { elapsed, startStatus } from "../app/src/screens/canvas/start-status-model";
import { stripModel, type StripInput } from "../app/src/screens/canvas/run-strip-model";
import { domText, installDom, mount, tick, until, unmount, type TestDom } from "./app-setup-health-dom";
import { boardState, fakeClient, PROJECT_ID, projectState, type Handler } from "./app-canvas-fixtures";

type Ev = Record<string, unknown>;
type Node = { childNodes: Node[]; nodeType: number; tagName: string; data?: string; value?: string; disabled?: boolean; l?: Record<string, (e: unknown) => void>; getAttribute(n: string): string | null };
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
const isOff = (n: Node) => attr(n, "disabled") !== null;
const submit = (root: unknown) => fire(must(all(root).find(n => n.tagName === "form"), "the form"), "submit");
const textarea = (root: unknown) => must(all(root).find(n => n.tagName === "textarea"), "the brief field");
const typeInto = async (node: Node, value: string) => { node.value = value; await fire(node, "input"); };

// --- The strip's reading of a run ----------------------------------------------------

const def = {
  entry: "system", edges: [["system", "variants"], ["variants", "critique"], ["critique", "review"], ["review", "approve_publish"], ["review", "revise"], ["revise", "review"], ["approve_publish", "open_pr"], ["open_pr", "done"]].map(([from, to]) => ({ from: from!, to: to! })),
  steps: { system: { type: "agent" }, variants: { type: "fanout", branches: ["a", "b"] }, critique: { type: "agent" }, review: { type: "human" }, revise: { type: "agent" }, approve_publish: { type: "human" }, open_pr: { type: "agent" }, done: { type: "end" } },
};
let at = 0;
const row = (stepId: string, status: string, over: Record<string, unknown> = {}) => ({ stepId, attempt: 1, status, startedAt: ++at, ...over });
const read = (steps: ReturnType<typeof row>[], over: Partial<StripInput> = {}) => stripModel({ steps, definition: def, questions: [], runStatus: "running", ...over });
const chip = (m: ReturnType<typeof stripModel>, id: string) => must(m.chips.find(c => c.id === id), id);
const words = (m: ReturnType<typeof stripModel>, id: string) => `${chip(m, id).word}${chip(m, id).detail ? ` ${chip(m, id).detail}` : ""}`;

test("the strip names seven steps in order and says each step's state in words", () => {
  const m = read([row("system", "running")]);
  expect(m.chips.map(c => c.label)).toEqual(["Design system", "Variants", "Critique", "Your review", "Revision", "Approve publishing", "Pull request"]);
  expect(words(m, "system")).toBe("Running");
  expect(chip(m, "system").now).toBe(true);
  expect(chip(m, "variants").word).toBe("Not started");
  expect(m.sentence).toBe("Step 1 of 7, Design system: opening the project and linking the design system. No boards yet.");
  expect(m.status).toEqual({ label: "Running", tone: "info" });
});

test("variants in progress count the branches done and name the one still drawing", () => {
  const m = read([row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "running", { branch: "b" })]);
  expect(words(m, "variants")).toBe("Running 1 of 2 done");
  expect(m.sentence).toBe("Step 2 of 7, Variants: 1 of 2 branches done. Branch b is still drawing.");
});

test("a settled fan-out with a failed branch says Settled and names the branch; the run goes on", () => {
  const m = read([row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "failed", { branch: "b", taskId: "tsk_b" }), row("variants", "done"), row("critique", "running")]);
  // The chip names the failed branch, as the board's slot does.
  expect(words(m, "variants")).toBe("Settled branch b failed");
  expect(chip(m, "variants").glyph).toBe("cross");
  expect(chip(m, "critique").now).toBe(true);
  expect(m.failedBranches).toEqual([{ branch: "b", taskId: "tsk_b" }]);
  expect(m.sentence).toBe("Branch b failed. The variants step settled with branch a, so the run went on to Critique. Open the run to see why b failed.");
});

test("every branch failed: the step Failed, the rest Skipped, the run needs the person", () => {
  const m = read([row("system", "done"), row("variants", "failed", { branch: "a" }), row("variants", "failed", { branch: "b" })], { runStatus: "failed" });
  expect(words(m, "variants")).toBe("Failed 2 of 2 failed");
  expect(chip(m, "variants").now).toBe(true);
  expect(["critique", "review", "revise", "approve_publish", "open_pr"].map(id => chip(m, id).word)).toEqual(Array(5).fill("Skipped"));
  expect(m.sentence).toBe("Every branch failed, so there is nothing to critique. Open the run to retry the step or stop the run.");
  expect(m.status).toEqual({ label: "Needs you", tone: "bad" });
});

test("your review waits on the person; a revision is in progress after revise; approve skips the revision", () => {
  const ask = { stepId: "review", status: "open", answerer: "person" };
  const base = [row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "done", { branch: "b" }), row("variants", "done"), row("critique", "done")];
  const waiting = read([...base, row("review", "waiting")], { questions: [ask] });
  expect(words(waiting, "review")).toBe("Needs you");
  expect(chip(waiting, "review").glyph).toBe("alert");
  expect(waiting.sentence).toBe("Waiting on you: approve these designs, or ask for a revise. Comment on the boards, then answer in the run.");
  expect(waiting.status).toEqual({ label: "Needs you", tone: "warn" });
  const answered = { stepId: "review", status: "answered", answer: "revise" };
  const revising = read([...base, row("review", "done"), row("revise", "running")], { questions: [answered] });
  expect(words(revising, "review")).toBe("Answered: revise");
  expect(words(revising, "revise")).toBe("Running");
  expect(revising.sentence).toStartWith("Revision in progress.");
  const approved = read([...base, row("review", "done"), row("approve_publish", "waiting")], { questions: [{ ...answered, answer: "approve" }, { stepId: "approve_publish", status: "open", answerer: "person" }] });
  // The revision may still come (approve publishing can ask for a revise): a step not reached is Not started while the run goes on.
  expect(words(approved, "revise")).toBe("Not started");
  expect(approved.sentence).toBe("Waiting on you: approve publishing this run (push and open a pull request).");
});

test("the strip's words: an answer with a note reads as plain words, never JSON; steps not reached read Not started; a failed branch is named while the others run", () => {
  const base = [row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "done", { branch: "b" }), row("variants", "done"), row("critique", "done")];
  // A revise answer carries the person's note: the service gives it as the structured answer.
  for (const answer of ['{"answer":"revise","note":"More air between the fields"}', JSON.stringify({ answer: "revise", note: "x" }), "revise"]) {
    const revising = read([...base, row("review", "done"), row("revise", "running")], { questions: [{ stepId: "review", status: "answered", answer }] });
    expect(words(revising, "review")).toBe("Answered: revise");
  }
  const several = read([...base, row("review", "done")], { questions: [{ stepId: "review", status: "answered", answer: '["a","b"]' }] });
  expect(words(several, "review")).toBe("Answered: a, b");
  // A failed step with nothing running: the run waits for a retry, and the steps after it have not been reached.
  const stuck = read([row("system", "done"), row("variants", "failed", { branch: "a" }), row("variants", "failed", { branch: "b" })]);
  expect(["critique", "review", "revise", "approve_publish", "open_pr"].map(id => chip(stuck, id).word)).toEqual(Array(5).fill("Not started"));
  // A branch failed while the other still draws: the chip names it.
  const drawing = read([row("system", "done"), row("variants", "failed", { branch: "b" }), row("variants", "running", { branch: "a" })]);
  expect(words(drawing, "variants")).toBe("Running 0 of 2 done · branch b failed");
  const two = read([row("system", "done"), row("variants", "failed", { branch: "a" }), row("variants", "failed", { branch: "b" }), row("variants", "done", { branch: "c" }), row("variants", "done")], { definition: { ...def, steps: { ...def.steps, variants: { type: "fanout", branches: ["a", "b", "c"] } } } });
  expect(words(two, "variants")).toBe("Settled branches a, b failed");
});

test("a finished run and a paused run say so", () => {
  const rows = [row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "done", { branch: "b" }), row("variants", "done"), row("critique", "done"), row("review", "done"), row("approve_publish", "done"), row("open_pr", "done", { result: { published: true } })];
  const done = read(rows, { runStatus: "done" });
  expect(done.status).toEqual({ label: "Done", tone: "good" });
  expect(chip(done, "open_pr").now).toBe(true);
  expect(done.sentence).toBe("Done. The pull request is open; the boards are in the base view after the merge.");
  const paused = read([row("system", "done"), row("variants", "running", { branch: "a" })], { paused: true });
  expect(paused.status.label).toBe("Paused");
  expect(paused.sentence).toStartWith("Paused: steps already running finish; nothing new starts until the run resumes.");
});

test("a run whose publish failed is failed: no Done on the pull request step, no open pull request, and the reason in plain words", () => {
  const reason = "cannot publish: This repository has no remote named origin, so pacer cannot push the run branch or open a pull request.";
  const rows = [row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "done", { branch: "b" }), row("variants", "done"), row("critique", "done"), row("review", "done"), row("approve_publish", "done"), row("open_pr", "done", { result: { published: false } })];
  const m = read(rows, { runStatus: "failed", runReason: reason });
  expect(chip(m, "open_pr").state).toBe("failed");
  expect(words(m, "open_pr")).toStartWith("Failed");
  expect(m.chips.filter(c => c.state === "done").map(c => c.id)).not.toContain("open_pr");
  expect(m.status.label).not.toBe("Done");
  expect(m.sentence).not.toContain("is open");
  expect(m.sentence).toContain("The run failed");
  expect(m.sentence).toContain("This repository has no remote named origin");
  expect(m.sentence).not.toContain("cannot publish:");
  // A published result still reads as done and open.
  const ok = read(rows.slice(0, -1).concat(row("open_pr", "done", { result: { published: true } })), { runStatus: "done" });
  expect(chip(ok, "open_pr").state).toBe("done");
  expect(ok.sentence).toContain("The pull request is open");
  // A failed run never claims the pull request is open even when the step row says done without a result.
  const bare = read(rows.slice(0, -1).concat(row("open_pr", "done")), { runStatus: "failed", runReason: reason });
  expect(bare.sentence).not.toContain("is open");
  expect(bare.sentence).toContain("The run failed");
});

test("the strip's wording: a settled step is history once the run is past it, a lost answer is not a refusal, and the run view has one status", () => {
  const base = [row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "failed", { branch: "b" }), row("variants", "done")];
  const going = read([...base, row("critique", "running")]);
  expect(chip(going, "variants").tone).toBe("bad");
  expect(going.status).toEqual({ label: "Running", tone: "warn" });
  const past = read([...base, row("critique", "done"), row("review", "waiting")], { questions: [{ stepId: "review", status: "open", answerer: "person" }] });
  expect(chip(past, "variants")).toMatchObject({ state: "settled", tone: "neutral", glyph: "check" });
});

test("the strip never says Done next to 'has not started a step yet': a step waiting for the person's accept, and the gap before the next step", () => {
  // The system step reported and waits for the person to accept its work (a code step of a run with a branch).
  const parked = read([row("system", "waiting", { taskId: "t-1", result: { project: "cnv_x", system: "s" } })]);
  expect(chip(parked, "system")).toMatchObject({ state: "needs-you", word: "Needs you", detail: "accept its work", now: true });
  expect(parked.sentence).toBe("Step 1 of 7, Design system: waiting on you to accept its work. Open the run to review it.");
  expect(parked.status).toEqual({ label: "Needs you", tone: "warn" });
  // Both variants reported and wait for the person's choice; the join has not run.
  const choosing = read([row("system", "done"), row("variants", "waiting", { branch: "a", taskId: "t-a", result: { boards: ["x-a"] } }), row("variants", "waiting", { branch: "b", taskId: "t-b", result: { boards: ["x-b"] } })]);
  expect(chip(choosing, "variants")).toMatchObject({ state: "needs-you", detail: "2 to review", now: true });
  expect(choosing.sentence).toBe("Step 2 of 7, Variants: waiting on you to accept the variant you choose and reject the others. Open the run to review them.");
  // The system step is done and the next one has no row yet (pacing, or a pause between steps).
  const gap = read([row("system", "done")]);
  expect(chip(gap, "system").word).toBe("Done");
  expect(gap.now?.id).toBe("system");
  expect(gap.sentence).toBe("Step 1 of 7, Design system: done. The next step has not started yet.");
  expect(gap.sentence).not.toContain("has not started a step");
  // Before any step has a row, the sentence still says so.
  expect(read([]).sentence).toBe("The run has not started a step yet.");
});

test("slugs and variant counts: the service's own rules, previewed", () => {
  expect(slugPreview("Sign-up flow for Fieldnote!")).toBe("sign-up-flow-for-fieldnote");
  expect(variantCounts({ startVariants: { "3": "x", "1": "y" } })).toEqual([1, 3]);
  expect(variantCounts({})).toEqual([1, 2, 3]);
});

test("the run view's link finds the folder and the project in the run's own data", () => {
  expect(folderOfBrief("Project folder: design/signup-flow/\n\nbrief")).toBe("design/signup-flow/");
  expect(folderOfBrief("A brief\nProject folder: design/x/")).toBeNull();
  expect(projectOfSteps([{ stepId: "system", attempt: 1, result: { project: "cnv_abc" } }])).toBe("cnv_abc");
  expect(projectOfSteps([{ stepId: "system", attempt: 1 }])).toBeNull();
});

// --- The page ------------------------------------------------------------------------

const OPS = ["canvas.project.list", "canvas.project.get", "canvas.board.set", "canvas.board.revisions", "canvas.finding.list", "canvas.kind.list", "canvas.kind.start", "canvas.kind.enable", "run.get", "run.list", "question.list"];
const REPOS = [{ key: "r1", label: "acme/web", path: "/tmp/acme" }];
const stateWith = (ops = OPS): StoreState => { const base = initialState(); return { ...base, connected: true, snapshot: { seq: 1, at: 1000, tasks: [], repos: REPOS } as never, features: { ...base.features, ops: new Set(ops) } }; };
const kind = (enabled: boolean) => ({ kind: "design", title: "Design", plugin: "pacer-design", state: enabled ? "ready" : "disabled", enabled, tools: [], commands: [], skills: [], startWorkflow: "pacer-design/design", startVariants: { "1": "pacer-design/design-single", "2": "pacer-design/design", "3": "pacer-design/design-three" } });
const STARTED = { run_id: "run_1", kind: "design", workflow: "pacer-design/design", variants: 2, project_path: "design/signup-flow/" };
const RUN = { id: "run_1", title: "Sign-up flow", status: "running", workflow: "pacer-design/design", brief: "Project folder: design/signup-flow/\n\nA flow", createdAt: 1 };

let dom: TestDom | null = null;
const g = globalThis as Record<string, unknown>;
const previous = { ResizeObserver: g.ResizeObserver, cancelAnimationFrame: g.cancelAnimationFrame };
beforeEach(() => { at = 0; g.ResizeObserver = class { observe() {} unobserve() {} disconnect() {} }; g.cancelAnimationFrame = (id: number) => clearTimeout(id); });
afterEach(async () => {
  if (dom) { await unmount(dom); dom.restore(); dom = null; }
  for (const [key, value] of Object.entries(previous)) { if (value === undefined) delete g[key]; else g[key] = value; }
});

async function open(handlers: Record<string, Handler> = {}, opts: { narrow?: boolean; enabled?: boolean; project?: ReturnType<typeof projectState> & { run?: unknown }; ops?: string[] } = {}) {
  dom = installDom();
  if (opts.narrow) (g.window as Record<string, unknown>).matchMedia = (q: string) => ({ matches: /<=|max-width/.test(q), addEventListener() {}, removeEventListener() {} });
  const project = opts.project ?? { ...projectState({ boards: [boardState("sign-in-a", { title: "Sign in · A" })] }), check_kinds: ["design"] };
  const fake = fakeClient({
    "canvas.project.list": () => ({ projects: [] }), "canvas.board.revisions": () => ({ revisions: [] }), "canvas.project.get": () => project,
    "canvas.finding.list": () => ({ findings: [] }), "canvas.kind.list": () => ({ kinds: [kind(opts.enabled !== false)] }), ...handlers,
  });
  const ui = (s: StoreState) => <TaskContext.Provider value={{ state: s, api: fake.client as never }}><CanvasPage projectId={PROJECT_ID} board="sign-in-a" query={{ repo: null, scope: null }} /></TaskContext.Provider>;
  await mount(dom, ui(stateWith(opts.ops)));
  const root = dom.container as unknown;
  await until(() => all(root).some(n => attr(n, "data-stage") !== null), 3000);
  await act(async () => { await tick(); });
  return { ...fake, root };
}

test("New design is in the toolbar only where the service offers canvas.kind.start", async () => {
  const withIt = await open();
  expect(hasButton(withIt.root, /^New design$/)).toBe(true);
  await unmount(dom!); dom!.restore(); dom = null;
  const without = await open({}, { ops: OPS.filter(o => o !== "canvas.kind.start") });
  expect(hasButton(without.root, /^New design$/)).toBe(false);
});

test("with no project open (the canvas list, a new person's only state), New design is offered and opens the dialog", async () => {
  dom = installDom();
  const fake = fakeClient({ "canvas.project.list": () => ({ projects: [] }), "canvas.kind.list": () => ({ kinds: [kind(true)] }) });
  await mount(dom, <TaskContext.Provider value={{ state: stateWith(), api: fake.client as never }}><CanvasPage query={{ repo: null, scope: null }} /></TaskContext.Provider>);
  const root = dom.container as unknown;
  await until(() => text(root).includes("Agents draw screen designs here"), 3000);
  await until(() => hasButton(root, /^New design$/), 3000);
  await fire(button(root, /^New design$/), "click");
  expect(all(root).some(n => n.tagName === "textarea")).toBe(true);
});

test("Start is off with an empty brief, the field says why after it is left, and a brief turns Start on", async () => {
  const { root, calls } = await open();
  await fire(button(root, /^New design$/), "click");
  expect(text(root)).toContain("What to design, for whom, and the screens you want.");
  expect(text(root)).toContain("Write a brief to start.");
  expect(isOff(button(root, /^Start$/))).toBe(true);
  await fire(textarea(root), "focusout");
  expect(text(root)).toContain("Write a brief to start.");
  expect(all(root).some(n => attr(n, "role") === "alert" && /Write a brief to start\./.test(text(n)))).toBe(true);
  await typeInto(textarea(root), "Sign-up flow for Fieldnote\nEmail and password.");
  expect(isOff(button(root, /^Start$/))).toBe(false);
  expect(text(root)).toContain("how many different takes to draw");
  // No terminal command anywhere in the dialog.
  expect(text(root)).not.toMatch(/pacer canvas|pacer x /);
  expect(calls.some(c => c.op === "canvas.kind.start")).toBe(false);
});

test("Start sends the brief, repository and variant count, closes the dialog and says the run started", async () => {
  const sent: Record<string, unknown>[] = [];
  const { root } = await open({ "canvas.kind.start": p => { sent.push(p); return STARTED; }, "run.get": () => ({ run: RUN, steps: [{ ...row("system", "running"), runId: "run_1" }], definition: def, questions: [] }), "run.list": () => [] });
  await fire(button(root, /^New design$/), "click");
  await typeInto(textarea(root), "Sign-up flow for Fieldnote");
  await fire(must(all(root).find(n => n.tagName === "button" && /^3$/.test(text(n))), "the 3 variants option"), "click");
  await submit(root);
  await until(() => sent.length === 1, 2000);
  expect(sent[0]).toMatchObject({ kind: "design", repo: "/tmp/acme", brief: "Sign-up flow for Fieldnote", inputs: { variants: 3 } });
  expect(sent[0]).not.toHaveProperty("title");
  // Design is on already: no consent is asked or sent.
  expect(sent[0]).not.toHaveProperty("enable");
  await until(() => !text(root).includes("What to design, for whom"), 2000);
  expect(text(root)).toContain("Design run started. Its folder is design/signup-flow/.");
  // While the variants are being drawn, the status line says who works and what comes next, from the run's own state.
  await until(() => all(root).some(n => attr(n, "data-start-status") === "run_1"), 2000);
  // The step's task is not on an executor yet (no task in the snapshot): the line says it waits, never that an agent works.
  await until(() => text(root).includes("Waiting for an agent to set up the design system"), 2000);
  expect(text(root)).toContain("then 2 agents draw a variant each");
  expect(text(root)).not.toContain("usually");
});

test("Design is off: the consent is in the dialog, ticked; Start turns Design on and starts the run in one call", async () => {
  const sent: Record<string, unknown>[] = [];
  const { root, calls } = await open({ "canvas.kind.start": p => { sent.push(p); return STARTED; }, "run.get": () => ({ run: RUN, steps: [], definition: def, questions: [] }), "run.list": () => [] }, { enabled: false });
  await fire(button(root, /^New design$/), "click");
  // No "Turn on Design first" error: the consent is a ticked checkbox with what it changes.
  expect(text(root)).not.toContain("Turn on Design first");
  must(all(root).find(n => n.tagName === "input" && attr(n, "type") === "checkbox"), "the consent");
  expect(text(root)).toContain("Turn on Design");
  expect(text(root)).toContain("Lets agents draw boards and run design checks.");
  expect(text(root)).not.toMatch(/pacer canvas enable/);
  await typeInto(textarea(root), "A brief");
  // Ticked from the start: Start is on with a brief and a folder.
  expect(isOff(button(root, /^Start$/))).toBe(false);
  await submit(root);
  await until(() => sent.length === 1, 2000);
  expect(sent[0]).toMatchObject({ kind: "design", repo: "/tmp/acme", brief: "A brief", enable: true });
  // One action: no separate enable call.
  expect(calls.some(c => c.op === "canvas.kind.enable" && !(c.params as { preview?: boolean }).preview)).toBe(false);
});

test("unticking the consent keeps Start off and says why next to it; ticking it again turns Start on", async () => {
  const { root, calls } = await open({}, { enabled: false });
  await fire(button(root, /^New design$/), "click");
  await typeInto(textarea(root), "A brief");
  const consent = must(all(root).find(n => n.tagName === "input" && attr(n, "type") === "checkbox"), "the consent");
  (consent as unknown as { checked: boolean }).checked = false;
  await fire(consent, "change");
  expect(isOff(button(root, /^Start$/))).toBe(true);
  expect(text(root)).toContain("Tick Turn on Design to start.");
  await submit(root);
  expect(calls.some(c => c.op === "canvas.kind.start")).toBe(false);
  expect(all(root).some(n => attr(n, "role") === "alert" && /Design stays off, so nothing can start/.test(text(n)))).toBe(true);
  (consent as unknown as { checked: boolean }).checked = true;
  await fire(consent, "change");
  expect(isOff(button(root, /^Start$/))).toBe(false);
});

test("the service says Design is off while the list said on: the consent appears ticked, the brief is kept, and the next Start sends it", async () => {
  const sent: Record<string, unknown>[] = [];
  const { root } = await open({
    "canvas.kind.start": p => { sent.push(p); if (!p.enable) throw Object.assign(new Error("Turn on Design first"), { code: "not_allowed" }); return STARTED; },
    "run.get": () => ({ run: RUN, steps: [], definition: def, questions: [] }), "run.list": () => [],
  }, { enabled: true });
  await fire(button(root, /^New design$/), "click");
  await typeInto(textarea(root), "A brief");
  await submit(root);
  expect(text(root)).toContain("Design is off. Start turns it on with your consent below.");
  expect(textarea(root).value).toBe("A brief");
  expect(all(root).some(n => n.tagName === "input" && attr(n, "type") === "checkbox")).toBe(true);
  await submit(root);
  await until(() => sent.length === 2, 2000);
  expect(sent[1]).toMatchObject({ enable: true, brief: "A brief" });
});

test("a folder the service refuses is said next to Repository, with what to do; the brief stays and nothing claims a dead end", async () => {
  const { root } = await open({ "canvas.kind.start": () => { throw Object.assign(new Error("That folder is not a git repository. A design run works in a git repository: choose the repository's folder, or a folder inside one."), { code: "invalid_input", data: { field: "repo" } }); } });
  await fire(button(root, /^New design$/), "click");
  await typeInto(textarea(root), "A brief");
  await submit(root);
  const error = must(all(root).find(n => attr(n, "id") === "cv-new-repo-error"), "the repository error");
  expect(text(error)).toContain("not a git repository");
  expect(text(error)).toContain("Choose another folder, or paste its path.");
  expect(attr(button(root, /acme\/web/), "aria-invalid")).toBe("true");
  expect(text(root)).not.toContain("Couldn't start the run");
  expect(textarea(root).value).toBe("A brief");
});

test("F2: Escape in the open folder menu closes the menu only: it cancels the key's default, so the New design dialog's own cancel never fires", async () => {
  dom = installDom();
  const fake = fakeClient({ "canvas.project.list": () => ({ projects: [] }), "canvas.kind.list": () => ({ kinds: [kind(true)] }), "run.list": () => [] });
  const empty = { ...stateWith(), snapshot: { seq: 1, at: 1000, tasks: [], repos: [] } as never };
  await mount(dom, <TaskContext.Provider value={{ state: empty, api: fake.client as never }}><CanvasPage query={{ repo: null, scope: null }} /></TaskContext.Provider>);
  const root = dom.container as unknown;
  await until(() => hasButton(root, /^New design$/), 3000);
  await fire(button(root, /^New design$/), "click");
  await fire(button(root, /Choose a folder/), "click");
  expect(text(root)).toContain("Paste a folder path");
  const picker = must(all(root).find(n => attr(n, "class")?.split(" ").includes("cv-folder")), "the folder picker");
  // A browser turns an Escape keydown it was not told to keep into the <dialog>'s cancel, which closes the whole dialog.
  const ev = await fire(picker, "keydown", { key: "Escape" });
  expect(ev.defaultPrevented).toBe(true);
  expect(text(root)).not.toContain("Paste a folder path");
  expect(text(root)).toContain("Choose a folder…");
});

test("Choose a folder…: recent folders and a pasted path; the pasted folder is what Start sends, even one pacer does not know", async () => {
  const sent: Record<string, unknown>[] = [];
  dom = installDom();
  const fake = fakeClient({ "canvas.project.list": () => ({ projects: [] }), "canvas.kind.list": () => ({ kinds: [kind(true)] }), "canvas.kind.start": p => { sent.push(p); return STARTED; }, "run.get": () => ({ run: RUN, steps: [], definition: def, questions: [] }), "run.list": () => [] });
  const empty = { ...stateWith(), snapshot: { seq: 1, at: 1000, tasks: [], repos: [] } as never };
  await mount(dom, <TaskContext.Provider value={{ state: empty, api: fake.client as never }}><CanvasPage query={{ repo: null, scope: null }} /></TaskContext.Provider>);
  const root = dom.container as unknown;
  await until(() => hasButton(root, /^New design$/), 3000);
  await fire(button(root, /^New design$/), "click");
  // No known repository: no "start a task first", the picker offers a path.
  expect(text(root)).not.toMatch(/Start a task in one first|start a task/i);
  expect(text(root)).toContain("Choose a folder…");
  await fire(button(root, /Choose a folder/), "click");
  expect(text(root)).toContain("Paste a folder path");
  // No Browse: the app cannot show a folder dialog.
  expect(hasButton(root, /Browse/)).toBe(false);
  const field = must(all(root).find(n => n.tagName === "input" && attr(n, "placeholder") === "/path/to/repository"), "the path field");
  await typeInto(field, "relative/path");
  await fire(button(root, /^Use folder$/), "click");
  expect(text(root)).toContain("Use the full path, starting with /.");
  await typeInto(field, "/work/new-repo/");
  await fire(button(root, /^Use folder$/), "click");
  expect(text(root)).toContain("new-repo");
  await typeInto(textarea(root), "A brief");
  await submit(root);
  await until(() => sent.length === 1, 2000);
  expect(sent[0]).toMatchObject({ repo: "/work/new-repo" });
});

test("recent folders: the ones used here first, then the repositories pacer knows, one row each", () => {
  const known = [{ path: "/a/web", label: "acme/web" }, { path: "/b/app", label: "app" }];
  expect(recentFolders(known, ["/c/notes/", "/b/app"]).map(f => [f.path, f.label])).toEqual([["/c/notes", "notes"], ["/b/app", "app"], ["/a/web", "acme/web"]]);
  expect(recentFolders([], [])).toEqual([]);
});

test("a service answer is put next to its field: repository, consent, or the whole start", () => {
  expect(failureOf(Object.assign(new Error("That folder doesn't exist: /x"), { code: "invalid_input", data: { field: "repo" } }), "Design")).toMatchObject({ field: "repo", answered: true });
  expect(failureOf(Object.assign(new Error("Turn on Design first"), { code: "not_allowed" }), "Design")).toMatchObject({ field: "consent" });
  expect(failureOf(new TypeError("Failed to fetch"), "Design")).toMatchObject({ field: null, answered: false });
});

test("after a start the page goes to the project the run's system step made, never to another repository's folder of the same name", async () => {
  const other = { id: "cnv_otherrepo1", name: "Other", root: "/tmp/other/design/signup-flow", rev: 1, boards: 1, index_error: null };
  const listed = [other];
  let steps: unknown[] = [{ ...row("system", "running"), runId: "run_1" }];
  const { root, client } = await open({
    "canvas.kind.start": () => STARTED, "canvas.project.list": () => ({ projects: listed }),
    "run.get": () => ({ run: RUN, steps, definition: def, questions: [] }), "run.list": () => [],
  });
  const hash = () => (globalThis as unknown as { location: { hash: string } }).location.hash;
  const before = hash();
  await fire(button(root, /^New design$/), "click");
  await typeInto(textarea(root), "Sign-up flow");
  await submit(root);
  await until(() => text(root).includes("Design run started."), 2000);
  // Another repository has the same folder; the run's system step has made its own project, named by folder.
  steps = [{ ...row("system", "done", { result: { project: "design/signup-flow/" } }), runId: "run_1" }];
  const newcomer = { id: "cnv_newproject", name: "Sign-up flow", root: "/tmp/acme/design/signup-flow", rev: 1, boards: 0, index_error: null };
  const rerender = async (runs: number) => mount(dom!, <TaskContext.Provider value={{ state: { ...stateWith(), invalidations: { runs } }, api: client as never }}><CanvasPage projectId={PROJECT_ID} board="sign-in-a" query={{ repo: null, scope: null }} /></TaskContext.Provider>);
  await rerender(1);
  await act(async () => { await tick(); });
  expect(hash()).toBe(before);
  expect(hash()).not.toContain("cnv_otherrepo1");
  listed.push(newcomer);
  await rerender(2);
  await until(() => hash().includes("cnv_newproject"), 2000);
  expect(hash()).toContain("#/canvas/cnv_newproject");
});

test("A start that failed keeps the brief and offers Try again; a lost answer does not claim nothing was created", async () => {
  let n = 0;
  const { root } = await open({ "canvas.kind.start": () => { n++; throw n === 1 ? Object.assign(new Error("the repository /tmp/gone does not exist"), { code: "invalid_input" }) : new TypeError("Failed to fetch"); } });
  await fire(button(root, /^New design$/), "click");
  await typeInto(textarea(root), "A brief");
  await submit(root);
  expect(text(root)).toContain("Couldn't start the run");
  expect(text(root)).toContain("Nothing was created. Your brief is kept.");
  expect(textarea(root).value).toBe("A brief");
  await submit(root);
  expect(text(root)).toContain("The run may have started: check Runs before you try again.");
  expect(text(root)).not.toContain("Nothing was created");
});

test("a pending start does not poll: over an idle second the project list and the run are read only a few times", async () => {
  // The project does not exist yet and the list answers with a new array each time, as the service does.
  const { root, calls } = await open({
    "canvas.kind.start": () => STARTED, "canvas.project.list": () => ({ projects: [{ id: "cnv_otherrepo1", name: "Other", root: "/tmp/other/design/signup-flow", rev: 1, boards: 1, index_error: null }] }),
    "run.get": () => ({ run: RUN, steps: [{ ...row("system", "running"), runId: "run_1" }], definition: def, questions: [] }), "run.list": () => [],
  });
  await fire(button(root, /^New design$/), "click");
  await typeInto(textarea(root), "Sign-up flow");
  await submit(root);
  await until(() => text(root).includes("Design run started."), 2000);
  const count = () => calls.filter(c => c.op === "run.get" || c.op === "canvas.project.list").length;
  const before = count();
  await act(async () => { await new Promise(r => setTimeout(r, 1000)); });
  expect(count() - before).toBeLessThanOrEqual(4);
});

test("a refusal that is not a clean one (a 500) does not claim nothing was created", async () => {
  const { root } = await open({ "canvas.kind.start": () => { throw Object.assign(new Error("internal error"), { code: "internal" }); } });
  await fire(button(root, /^New design$/), "click");
  await typeInto(textarea(root), "A brief");
  await submit(root);
  expect(text(root)).toContain("The run may have started");
  expect(text(root)).not.toContain("Nothing was created");
});

test("a design run that ended at the person's approve says to build its boards from the canvas, never that a pull request is open", () => {
  const steps = [row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "done"), row("critique", "done"), row("review", "done")];
  const m = read(steps, { runStatus: "done" });
  expect(m.sentence).toBe("Done. You approved the design; build its boards from the canvas's Build tab.");
  expect(m.status).toEqual({ label: "Done", tone: "good" });
});

test("on the run's own page the strip never tells the person to open the run", async () => {
  dom = installDom();
  const steps = [row("system", "done"), row("variants", "waiting", { branch: "a", taskId: "tsk_a", result: { boards: ["x"] } }), row("variants", "waiting", { branch: "b", taskId: "tsk_b", result: { boards: ["y"] } })].map(r => ({ ...r, runId: "run_1" }));
  const fake = fakeClient({ "run.get": () => ({ run: RUN, steps, definition: def, questions: [] }), "run.list": () => [] });
  const strip = (open: boolean) => <TaskContext.Provider value={{ state: stateWith(), api: fake.client as never }}><RunStrip runId="run_1" query={{ repo: null, scope: null }} showOpenRun={open} /></TaskContext.Provider>;
  await mount(dom, strip(false));
  const root = dom.container as unknown;
  await until(() => text(root).includes("Step 2 of 7"), 2000);
  expect(text(root)).toContain("waiting on you to accept the variant you choose and reject the others. Review them here.");
  expect(text(root)).not.toContain("Open the run");
  // On the canvas the same sentence sends the person to the run.
  await mount(dom, strip(true));
  await until(() => text(root).includes("Open the run to review them."), 2000);
  const failed = read([row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "failed", { branch: "b" }), row("variants", "done"), row("critique", "failed")], { onRunPage: true });
  expect(failed.sentence).toBe("Step 3 of 7, Critique failed. See why, then retry the step or stop the run here.");
});

test("on the run view the strip has no second status pill and its name is not a link to itself", async () => {
  dom = installDom();
  const fake = fakeClient({ "run.get": () => ({ run: RUN, steps: [{ ...row("system", "running"), runId: "run_1" }], definition: def, questions: [] }), "run.list": () => [] });
  const strip = (open: boolean) => <TaskContext.Provider value={{ state: stateWith(), api: fake.client as never }}><RunStrip runId="run_1" query={{ repo: null, scope: null }} showOpenRun={open} /></TaskContext.Provider>;
  await mount(dom, strip(false));
  const root = dom.container as unknown;
  await until(() => text(root).includes("Step 1 of 7"), 2000);
  expect(all(root).some(n => n.tagName === "a")).toBe(false);
  expect(text(root)).not.toContain("DESIGN RUN");
  expect(all(root).filter(n => /pc-pill/.test(attr(n, "class") ?? ""))).toHaveLength(0);
  await mount(dom, strip(true));
  await until(() => all(root).some(n => /pc-pill/.test(attr(n, "class") ?? "")), 2000);
  expect(all(root).some(n => n.tagName === "a" && /Sign-up flow/.test(text(n)))).toBe(true);
});

test("a failed branch gets a slot that says Failed, and a row in the Boards list", async () => {
  const project = { ...projectState({ boards: [boardState("sign-in-a", { title: "Sign in · A" })] }), check_kinds: ["design"], run: { runId: "run_1", step: "critique", status: "running", openQuestion: null, revisionPending: false, failedBranches: ["b"], boardsByBranch: { a: ["sign-in-a"] } } };
  const steps = [row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "failed", { branch: "b", taskId: "tsk_b" }), row("variants", "done"), row("critique", "running")].map(r => ({ ...r, runId: "run_1" }));
  const { root } = await open({ "run.get": () => ({ run: RUN, steps, definition: def, questions: [] }), "run.list": () => [] }, { project });
  await until(() => all(root).some(n => attr(n, "data-failed-branch") === "b"), 3000);
  expect(text(all(root).find(n => attr(n, "data-failed-branch") === "b")).replace(/\s+/g, " ")).toContain("Branch b failed");
  expect(text(all(root).find(n => attr(n, "data-failed-branch") === "b"))).toContain("No board was written. The run goes on with the others.");
  expect(text(all(root).find(n => attr(n, "data-failed-row") === "b"))).toContain("branch b failed, no board");
  expect(text(root)).toContain("Branch b failed. The variants step settled with branch a, so the run went on to Critique.");
  expect(all(root).some(n => attr(n, "data-step") === "variants" && /Settled · branch b failed/.test(text(n)))).toBe(true);
});

test("a variant the person rejected is not chosen, never failed: a neutral slot and row named by its board, and the strip says the person chose a (frame 04)", async () => {
  const project = { ...projectState({ boards: [boardState("sign-in-a", { title: "Sign in · A" })] }), check_kinds: ["design"], run: { runId: "run_1", step: "critique", status: "running", openQuestion: null, revisionPending: false, failedBranches: [], boardsByBranch: { a: ["sign-in-a"], b: ["sign-in-b"] }, boardTitles: { "sign-in-a": "Sign in", "sign-in-b": "Sign in" } } };
  const steps = [row("system", "done"), row("variants", "done", { branch: "a", taskId: "tsk_a" }), row("variants", "failed", { branch: "b", taskId: "tsk_b", error: "review rejected" }), row("variants", "done"), row("critique", "running")].map(r => ({ ...r, runId: "run_1" }));
  const { root } = await open({ "run.get": () => ({ run: RUN, steps, definition: def, questions: [] }), "run.list": () => [] }, { project });
  await until(() => text(root).includes("You chose variant A") && all(root).some(n => attr(n, "data-not-chosen-branch") === "b"), 3000);
  expect(text(root)).toContain("You chose variant A, so the run went on to Critique.");
  expect(all(root).some(n => attr(n, "data-step") === "variants" && /Done · you chose a/.test(text(n)))).toBe(true);
  // The slot is neutral and named by the variant's board: Not chosen, never Failed.
  const slot = must(all(root).find(n => attr(n, "data-not-chosen-branch") === "b"), "not chosen slot");
  expect(attr(slot, "class")).toContain("cv-failed--none");
  expect(attr(slot, "aria-label")).toBe("Sign in · B, not chosen");
  expect(text(slot).replace(/\s+/g, " ")).toContain("Sign in · B");
  expect(text(slot)).toContain("Not chosen");
  expect(text(slot)).toContain("You chose variant A, so the run went on without this one.");
  const rowEl = must(all(root).find(n => attr(n, "data-not-chosen-row") === "b"), "not chosen row");
  expect(text(rowEl)).toContain("Sign in · B");
  expect(text(rowEl)).toContain("not chosen, not used");
  expect(text(rowEl)).toContain("Not chosen");
  expect(all(root).some(n => attr(n, "data-failed-branch") === "b" || attr(n, "data-failed-row") === "b")).toBe(false);
  expect(text(root)).not.toContain("failed");
});

test("once the run is done the variant set aside is no longer named; the strip reads as frame 05: review answered, revision skipped", () => {
  const steps = [row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "failed", { branch: "b", error: "review rejected" }), row("variants", "done"), row("critique", "done"), row("review", "done")];
  // The design workflow as it is now: the person's approve ends the run.
  const design = { entry: "system", edges: [["system", "variants"], ["variants", "critique"], ["critique", "review"], ["review", "done"], ["review", "revise"], ["revise", "review"]].map(([from, to]) => ({ from: from!, to: to! })),
    steps: { system: { type: "agent" }, variants: { type: "fanout", branches: ["a", "b"] }, critique: { type: "agent" }, review: { type: "human" }, revise: { type: "agent" }, done: { type: "end" } } };
  const m = read(steps, { definition: design, runStatus: "done", questions: [{ stepId: "review", status: "answered", answer: "approve", answerer: "person" }] });
  expect(m.notChosen).toEqual([]);
  expect(m.chips.map(c => [c.label, `${c.word}${c.detail ? ` ${c.detail}` : ""}`])).toEqual([
    ["Design system", "Done"], ["Variants", "Done you chose a"], ["Critique", "Done"], ["Your review", "Answered: approve"], ["Revision", "Skipped"],
  ]);
  expect(chip(m, "review").now).toBe(true);
  expect(m.sentence).toBe("Done. You approved the design; build its boards from the canvas's Build tab.");
  // While it ran, the variant set aside was named.
  expect(read(steps.slice(0, 5).concat(row("review", "waiting")), { definition: design, runStatus: "waiting" }).notChosen).toEqual([{ branch: "b" }]);
});

test("the strip reads a rejected variant as a choice; a real failure beside it keeps its failure words", () => {
  const chosen = read([row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "failed", { branch: "b", taskId: "tsk_b", error: "review rejected" }), row("variants", "done"), row("critique", "running")]);
  expect(words(chosen, "variants")).toBe("Done you chose a");
  expect(chip(chosen, "variants")).toMatchObject({ state: "done", tone: "good" });
  expect(chosen.failedBranches).toEqual([]);
  expect(chosen.status).toEqual({ label: "Running", tone: "info" });
  // While the other variant still waits for its verdict, the person's turn is not over.
  const deciding = read([row("system", "done"), row("variants", "failed", { branch: "b", error: "review rejected" }), row("variants", "waiting", { branch: "a", taskId: "tsk_a", result: { boards: ["x"] } })]);
  expect(words(deciding, "variants")).toBe("Needs you 1 to review");
  // An agent that failed is still a failure.
  const lost = read([row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "failed", { branch: "b", taskId: "tsk_b", error: "task failed" }), row("variants", "done"), row("critique", "running")]);
  expect(words(lost, "variants")).toBe("Settled branch b failed");
  expect(lost.failedBranches).toEqual([{ branch: "b", taskId: "tsk_b" }]);
  // Rejecting every variant leaves nothing to critique, in the person's own terms.
  const none = read([row("system", "done"), row("variants", "failed", { branch: "a", error: "review rejected" }), row("variants", "failed", { branch: "b", error: "review rejected" })]);
  expect(words(none, "variants")).toBe("Failed none chosen");
  expect(none.failedBranches).toEqual([]);
  expect(none.sentence).toBe("You rejected every variant, so there is nothing to critique. Open the run to retry the step or stop the run.");
});

test("on a phone the fit a failed branch's slot causes is not announced as a move to Board i of N", async () => {
  const boards = [0, 1, 2, 3].map(i => boardState(`w${i}`, { title: `W${i}`, x: i * 1250, y: 0, w: 1170, h: 780 }));
  const run = (failed: string[]) => ({ runId: "run_1", step: "critique", status: "running", openQuestion: null, revisionPending: false, failedBranches: failed, boardsByBranch: { a: ["w0"] } });
  let project = { ...projectState({ boards }), check_kinds: ["design"], run: run([]) };
  let steps = [row("system", "done"), row("variants", "running", { branch: "a" }), row("variants", "running", { branch: "b", taskId: "tsk_b" })].map(r => ({ ...r, runId: "run_1" }));
  const { root, client } = await open({ "canvas.project.get": () => project, "run.get": () => ({ run: RUN, steps, definition: def, questions: [] }), "run.list": () => [] }, { narrow: true, project });
  const chip = () => all(root).map(text).find(t => /scroll sideways/.test(t) && t.length < 60);
  const said = () => all(root).filter(n => attr(n, "role") === "status").map(text);
  // Branch b is still drawing: its placeholder sits beyond the four boards.
  await until(() => /of 5/.test(chip() ?? ""), 3000);
  expect(chip()).toMatch(/^Board \d of 5 · scroll sideways$/);
  expect(all(root).some(n => attr(n, "data-drawing-branch") === "b")).toBe(true);
  // Branch b fails: its failed slot takes the placeholder's place, and the canvas fits itself again.
  project = { ...project, run: run(["b"]) };
  steps = [row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "failed", { branch: "b", taskId: "tsk_b" }), row("variants", "done"), row("critique", "running")].map(r => ({ ...r, runId: "run_1" }));
  await mount(dom!, <TaskContext.Provider value={{ state: { ...stateWith(), invalidations: { runs: 1, canvas: 1 } } as StoreState, api: client as never }}><CanvasPage projectId={PROJECT_ID} board="sign-in-a" query={{ repo: null, scope: null }} /></TaskContext.Provider>);
  await until(() => all(root).some(n => attr(n, "data-failed-branch") === "b"), 3000);
  expect(chip()).toMatch(/^Board \d of 5 · scroll sideways$/);
  expect(said().some(t => /^Board \d/.test(t))).toBe(false);
});

test("the desktop toolbar is one row as the Canvas board draws it: project, View caption, then zoom, Comment, theme, viewport, and New design last", async () => {
  const { root } = await open({});
  const bar = must(all(root).find(n => attr(n, "role") === "group" && attr(n, "aria-label") === "Canvas tools"), "toolbar");
  const order = all(bar).filter(n => n.tagName === "button").map(n => attr(n, "aria-label") ?? text(n));
  const at = (re: RegExp) => order.findIndex(l => re.test(l));
  expect(at(/^Project/)).toBe(0);
  expect(at(/^Zoom out/)).toBeGreaterThan(0);
  expect(at(/^Fit all/)).toBeGreaterThan(at(/^Zoom in/));
  expect(at(/^Light/)).toBeGreaterThan(at(/^Fit all/));
  expect(at(/^New design/)).toBe(order.length - 1);
  expect(at(/^Turn off/)).toBeGreaterThan(0);
  expect(at(/^Turn off/)).toBeLessThan(at(/^Zoom out/));
  const css = require("node:fs").readFileSync("app/src/screens/canvas/canvas.css", "utf8") as string;
  expect(css).toMatch(/\.cv-toolbar \{[^}]*flex-wrap: nowrap/);
  expect(css).toContain(".cv-toolbar__caption { overflow: hidden; text-overflow: ellipsis");
});

test("a read-only export offers neither Turn off nor Turn on Design, in the toolbar or the View menu", async () => {
  const project = { ...projectState({ boards: [boardState("sign-in-a", { title: "Sign in · A" })] }), check_kinds: ["design"], read_only: true };
  const { root } = await open({}, { project });
  expect(hasButton(root, /^Turn off Design$/)).toBe(false);
  const off = await open({}, { project, enabled: false });
  expect(hasButton(off.root, /^Turn on Design$/)).toBe(false);
  // On a phone the same actions live in the View menu: open it.
  const phone = await open({}, { project, narrow: true });
  await fire(button(phone.root, /^View$/), "click");
  const menu = must(all(phone.root).find(n => attr(n, "id") === "cv-view-menu"), "menu");
  expect(all(menu).some(n => n.tagName === "button" && /^Turn (on|off) Design$/.test(text(n)))).toBe(false);
});

test("the run strip announces a state change in a live region, not its first reading", async () => {
  const drawn = [row("system", "done"), row("variants", "done", { branch: "a" }), row("variants", "done", { branch: "b" }), row("variants", "done")];
  let steps = [...drawn, row("critique", "running")].map(r => ({ ...r, runId: "run_1" }));
  const project = { ...projectState({ boards: [boardState("sign-in-a")] }), check_kinds: ["design"], run: { runId: "run_1", step: "critique", status: "running", openQuestion: null, revisionPending: false, failedBranches: [], boardsByBranch: { a: ["sign-in-a"], b: ["sign-in-a"] } } };
  const { root, client } = await open({ "run.get": () => ({ run: RUN, steps, definition: def, questions: [] }), "run.list": () => [] }, { project });
  await until(() => text(root).includes("Step 3 of 7"), 3000);
  const live = () => all(root).filter(n => attr(n, "role") === "status" && attr(n, "aria-live") === "polite").map(n => text(n)).join("|");
  expect(live()).not.toContain("Running. Run");
  steps = [...drawn, row("critique", "failed")].map(r => ({ ...r, runId: "run_1" }));
  // The next load of the run (a run event bumps the invalidation) is news.
  const bumped: StoreState = { ...stateWith(), invalidations: { runs: 1 } };
  await mount(dom!, <TaskContext.Provider value={{ state: bumped, api: client as never }}><CanvasPage projectId={PROJECT_ID} board="sign-in-a" query={{ repo: null, scope: null }} /></TaskContext.Provider>);
  await until(() => live().includes("Critique Failed"), 3000);
  expect(live()).toContain("Sign-up flow: Critique Failed. Run needs you.");
});

// --- The run view's link ---------------------------------------------------------------

test("the canvas link is off before the project exists, on after, and off with its reason when the folder is closed", async () => {
  dom = installDom();
  const listed: { id: string }[] = [];
  const fake = fakeClient({ "canvas.project.list": () => ({ projects: listed }) });
  const link = (steps: { stepId: string; attempt: number; result?: unknown }[], revision: number) =>
    <CanvasLink run={{ brief: RUN.brief }} steps={steps} api={fake.client as never} canList query={{ repo: null, scope: null }} revision={revision} />;
  await mount(dom, link([{ stepId: "system", attempt: 1 }], 1));
  const root = dom.container as unknown;
  expect(text(root)).toContain("design/signup-flow/");
  expect(text(root)).toContain("The canvas opens once the Design system step has made the project.");
  expect(isOff(button(root, /^Open canvas$/))).toBe(true);
  listed.push({ id: PROJECT_ID });
  await mount(dom!, link([{ stepId: "system", attempt: 1, result: { project: PROJECT_ID } }], 2));
  await until(() => all(root).some(n => n.tagName === "a" && /Open canvas/.test(text(n))), 2000);
  expect(all(root).find(n => n.tagName === "a" && /Open canvas/.test(text(n)))!.getAttribute("href")).toContain(`#/canvas/${PROJECT_ID}`);
  listed.length = 0;
  await mount(dom!, link([{ stepId: "system", attempt: 1, result: { project: PROJECT_ID } }], 3));
  await until(() => text(root).includes("This canvas is not open. The project folder is closed or gone."), 2000);
  expect(isOff(button(root, /^Open canvas$/))).toBe(true);
});

test("the strip shows on the project page for the whole run: a project read before the run was linked gets its run on the next run event", async () => {
  // Live: the page read the project while the run had nothing in it yet, and no strip came back until the review.
  let project: Record<string, unknown> = { ...projectState({ boards: [boardState("sign-in-a")] }), check_kinds: ["design"], run: null };
  const steps = [row("system", "done"), row("variants", "running", { branch: "a" }), row("variants", "running", { branch: "b" })].map(r => ({ ...r, runId: "run_1" }));
  const { root, client } = await open({ "canvas.project.get": () => project, "run.get": () => ({ run: RUN, steps, definition: def, questions: [] }), "run.list": () => [] }, { project: project as never });
  expect(all(root).some(n => attr(n, "data-run") === "run_1")).toBe(false);
  project = { ...project, run: { runId: "run_1", step: "variants", status: "running", openQuestion: null, revisionPending: false, failedBranches: [], boardsByBranch: {} } };
  const bumped: StoreState = { ...stateWith(), invalidations: { runs: 1 } };
  await mount(dom!, <TaskContext.Provider value={{ state: bumped, api: client as never }}><CanvasPage projectId={PROJECT_ID} board="sign-in-a" query={{ repo: null, scope: null }} /></TaskContext.Provider>);
  // While the variants are drawn the status line speaks for the run, with a placeholder per variant.
  await until(() => all(root).some(n => attr(n, "data-start-status") === "run_1"), 3000);
  await until(() => text(root).includes("Waiting for agents to draw 2 variants"), 3000);
  // The placeholders follow the status line's reading on the next render.
  await until(() => all(root).filter(n => attr(n, "data-drawing-branch") !== null).length === 2, 3000);
  expect(all(root).filter(n => attr(n, "data-drawing-branch") !== null).map(n => attr(n, "data-drawing-branch"))).toEqual(["a", "b"]);
});

test("after a start the strip stays on the run's project until the project read names the run", async () => {
  const steps: unknown[] = [{ ...row("system", "done", { result: { project: PROJECT_ID } }), runId: "run_1" }];
  const { root, client } = await open({
    "canvas.kind.start": () => STARTED, "canvas.project.list": () => ({ projects: [] }),
    "run.get": () => ({ run: RUN, steps, definition: def, questions: [] }), "run.list": () => [],
  });
  await fire(button(root, /^New design$/), "click");
  await typeInto(textarea(root), "Sign-up flow");
  await submit(root);
  // Between the design system and the variants the status line speaks for the run (the strip is quiet while the variants are drawn).
  const followed = () => all(root).some(n => attr(n, "data-run") === "run_1" || attr(n, "data-start-status") === "run_1");
  await until(followed, 3000);
  expect(text(root)).toContain("Starting 2 agents");
  // The page is already on the run's project (state.run is still null): further run events keep following the run.
  for (const runs of [1, 2, 3]) {
    await mount(dom!, <TaskContext.Provider value={{ state: { ...stateWith(), invalidations: { runs } }, api: client as never }}><CanvasPage projectId={PROJECT_ID} board="sign-in-a" query={{ repo: null, scope: null }} /></TaskContext.Provider>);
    for (let i = 0; i < 3; i++) await act(async () => { await tick(); });
    expect(followed()).toBe(true);
  }
});

// --- On a phone (board CanvasPhone) ---------------------------------------------------

const cls = (n: Node) => attr(n, "class") ?? "";
const toolbar = (root: unknown) => must(all(root).find(n => attr(n, "aria-label") === "Canvas tools"), "toolbar");

test("phone: the toolbar is one row (project, New design, View); the rest is in the View menu", async () => {
  const { root } = await open({}, { narrow: true });
  const bar = toolbar(root);
  expect(cls(bar)).toContain("cv-toolbar--phone");
  const names = all(bar).filter(n => n.tagName === "button").map(n => attr(n, "aria-label") ?? text(n).trim());
  expect(names.map(n => n.replace(/^Project: .*/, "Project"))).toEqual(["Project", "New design", "View"]);
  // Nothing of zoom, theme, viewport or Turn off Design is in the row until the menu opens.
  expect(hasButton(root, /Zoom out/)).toBe(false);
  expect(hasButton(root, /^Turn off Design$/)).toBe(false);
});

test("phone: the View menu holds zoom, theme, viewport and Turn off Design last; Escape closes it and focus returns to View", async () => {
  const { root } = await open({}, { narrow: true });
  const view = button(root, /^View$/);
  let focused = 0;
  (view as unknown as { focus: () => void }).focus = () => { focused++; };
  expect(attr(view, "aria-expanded")).toBe("false");
  await fire(view, "click");
  expect(attr(button(root, /^View$/), "aria-expanded")).toBe("true");
  const menu = must(all(root).find(n => attr(n, "id") === "cv-view-menu"), "menu");
  const groups = all(menu).filter(n => attr(n, "role") === "group" || attr(n, "role") === "radiogroup").map(n => attr(n, "aria-label"));
  expect(groups).toEqual(expect.arrayContaining(["Zoom", "Theme"]));
  expect(groups.some(g => /^Viewport of /.test(g ?? ""))).toBe(true);
  const buttons = all(menu).filter(n => n.tagName === "button").map(n => attr(n, "aria-label") ?? text(n).trim());
  expect(buttons.at(-1)).toBe("Turn off Design");
  expect(text(menu)).toContain("Hides New design and Build");
  await fire(must(all(root).find(n => (cls(n)).includes("cv-viewmenu")), "wrapper"), "keydown", { key: "Escape" });
  expect(all(root).some(n => attr(n, "id") === "cv-view-menu")).toBe(false);
  expect(focused).toBeGreaterThan(0);
});

test("phone: Turn off Design from the View menu opens its dialog", async () => {
  const { root } = await open({}, { narrow: true });
  await fire(button(root, /^View$/), "click");
  await fire(button(root, /^Turn off Design$/), "click");
  expect(text(root)).toContain("Turn off Design");
  expect(all(root).some(n => n.tagName === "dialog")).toBe(true);
});

test("desktop: the toolbar keeps its controls; a narrow toolbar (container query) moves Turn off, Comment, theme and viewport into a View menu, New design stays", async () => {
  const { root } = await open();
  expect(hasButton(root, /Zoom out/)).toBe(true);
  expect(hasButton(root, /^Turn off Design$/)).toBe(true);
  const ancestors = (n: Node & { parentNode?: Node | null }): string[] => { const out: string[] = []; for (let p: (Node & { parentNode?: Node | null }) | null | undefined = n.parentNode; p; p = p.parentNode) out.push(String(attr(p, "class") ?? "")); return out; };
  // Wide: Turn off sits in the wide group; the View menu is in the narrow group. The stylesheet shows one of them by the toolbar's width.
  expect(ancestors(button(root, /^Turn off Design$/)).some(c => /cv-toolbar__wide/.test(c))).toBe(true);
  const view = button(root, /^View$/);
  expect(ancestors(view).some(c => /cv-toolbar__narrow/.test(c))).toBe(true);
  // New design is in neither group, so it is always in view.
  expect(ancestors(button(root, /^New design$/)).some(c => /cv-toolbar__(wide|narrow)/.test(c))).toBe(false);
  const css = require("node:fs").readFileSync("app/src/screens/canvas/canvas.css", "utf8") as string;
  expect(css).toMatch(/@container \(max-width: \d+px\) \{ \.cv-toolbar__wide \{ display: none; \} \.cv-toolbar__narrow \{ display: contents; \} \}/);
  expect(css).toMatch(/\.cv-toolbar__narrow \{ display: none; \}/);
  // The menu holds what the narrow toolbar dropped.
  await fire(view, "click");
  const menu = text(root);
  expect(menu).toContain("Theme");
  expect(menu).toContain("Viewport");
  expect(menu).toContain("Turn off Design");
});

test("if the toolbar widens while the narrow View menu is open, the menu closes and focus goes to the wide Turn off Design control; the project picker has a title", async () => {
  const observers: (() => void)[] = [];
  const g3 = globalThis as Record<string, unknown>;
  g3.ResizeObserver = class { constructor(cb: () => void) { observers.push(cb); } observe() {} unobserve() {} disconnect() {} };
  const { root } = await open();
  expect(attr(button(root, /^Project/), "title")).toBe("Sign-up flow");
  const view = button(root, /^View$/);
  await fire(view, "click");
  const menuOpen = () => all(root).some(n => attr(n, "id") === "cv-view-menu");
  expect(menuOpen()).toBe(true);
  // The narrow group goes display: none (a zero-size box): the observer reports it.
  const wrap = must(all(root).find(n => /cv-viewmenu\b/.test(cls(n))), "menu wrapper") as Node & { getBoundingClientRect?: () => unknown };
  wrap.getBoundingClientRect = () => ({ width: 0, height: 0, left: 0, top: 0, right: 0, bottom: 0 });
  await act(async () => { for (const cb of observers) cb(); await tick(); });
  expect(menuOpen()).toBe(false);
  const doc = (globalThis as unknown as { document: { activeElement: unknown } }).document;
  expect(doc.activeElement).toBe(button(root, /^Turn off Design$/));
});

test("phone: New design is a full-height sheet: only the form scrolls, the hint, Cancel and Start are a footer", async () => {
  const { root } = await open({}, { narrow: true });
  await fire(button(root, /^New design$/), "click");
  const dialog = must(all(root).find(n => n.tagName === "dialog"), "dialog");
  expect(cls(dialog)).toContain("pc-dialog--fill");
  const body = must(all(dialog).find(n => cls(n).includes("cv-new__body")), "scrolling body");
  const actions = must(all(dialog).find(n => cls(n).includes("cv-new__actions")), "footer");
  expect(all(body).includes(actions)).toBe(false);
  expect(all(body).some(n => n.tagName === "textarea")).toBe(true);
  expect(text(actions)).toContain("Write a brief to start.");
  expect(all(actions).some(n => n.tagName === "button" && /^Cancel$/.test(text(n).trim()))).toBe(true);
  expect(all(actions).some(n => n.tagName === "button" && /^Start$/.test(text(n).trim()))).toBe(true);
});

test("desktop: New design is a centred dialog, not a full-height sheet", async () => {
  const { root } = await open();
  await fire(button(root, /^New design$/), "click");
  expect(cls(must(all(root).find(n => n.tagName === "dialog"), "dialog"))).not.toContain("pc-dialog--fill");
});

test("phone: the View button is a disclosure: aria-expanded and aria-controls, no aria-haspopup", async () => {
  const { root } = await open({}, { narrow: true });
  const view = button(root, /^View$/);
  expect(attr(view, "aria-haspopup")).toBeNull();
  expect(attr(view, "aria-controls")).toBeNull();
  await fire(view, "click");
  expect(attr(button(root, /^View$/), "aria-controls")).toBe("cv-view-menu");
  expect(attr(button(root, /^View$/), "aria-expanded")).toBe("true");
});

test("phone: the View menu closes on a press outside it and when focus Tabs out, but not while focus moves inside it", async () => {
  dom = null;
  const heard: Record<string, ((e: unknown) => void)[]> = {};
  const listen = (type: string, fn: (e: unknown) => void) => { (heard[type] ??= []).push(fn); };
  const { root } = await (async () => { const o = await open({}, { narrow: true }); return o; })();
  (dom!.doc as unknown as Record<string, unknown>).addEventListener = listen;
  const menuOpen = () => all(root).some(n => attr(n, "id") === "cv-view-menu");
  const wrapper = () => must(all(root).find(n => cls(n).includes("cv-viewmenu") && !cls(n).includes("__")), "wrapper");
  // The test DOM has no layout or containment: give the wrapper `contains` over its own subtree.
  const wrap = wrapper() as unknown as { contains: (n: unknown) => boolean };
  wrap.contains = n => n === wrap || all(wrap).includes(n as Node);
  // Focus moving to a control inside the menu keeps it open.
  await fire(button(root, /^View$/), "click");
  expect(menuOpen()).toBe(true);
  const inside = must(all(root).find(n => attr(n, "id") === "cv-view-menu"), "menu");
  await fire(wrapper(), "focusout", { relatedTarget: inside });
  expect(menuOpen()).toBe(true);
  // Focus Tabs to a known element outside: it closes (and does not steal focus back).
  await fire(wrapper(), "focusout", { relatedTarget: button(root, /^New design$/) });
  expect(menuOpen()).toBe(false);
  // A pointer press outside closes it; one inside does not. (The listener is on the document, in the capture phase.)
  await fire(button(root, /^View$/), "click");
  expect(menuOpen()).toBe(true);
  const press = (target: unknown) => act(async () => { for (const fn of heard["pointerdown"] ?? []) fn({ type: "pointerdown", target }); await tick(); });
  await press(must(all(root).find(n => attr(n, "id") === "cv-view-menu"), "reopened menu"));
  expect(menuOpen()).toBe(true);
  await press(button(root, /^New design$/));
  expect(menuOpen()).toBe(false);
});

test("phone: the New design sheet is modal and traps Tab: from the last control it wraps to the first, backwards the other way", async () => {
  const { root } = await open({}, { narrow: true });
  await fire(button(root, /^New design$/), "click");
  const dialog = must(all(root).find(n => n.tagName === "dialog"), "dialog");
  expect(attr(dialog, "aria-modal")).toBe("true");
  const controls = all(dialog).filter(n => ["button", "textarea", "input"].includes(n.tagName) && attr(n, "disabled") === null && attr(n, "tabindex") !== "-1");
  const first = controls[0]!, last = controls.at(-1)!;
  const focused: string[] = [];
  // What a browser gives the focus cycle: the focusable controls, whether they are shown, and the active element.
  for (const c of controls) Object.assign(c, { matches: () => false, closest: () => null, getClientRects: () => [1] });
  Object.assign(dialog, { querySelectorAll: () => controls, ownerDocument: dom!.doc });
  for (const c of controls) (c as unknown as { focus: () => void }).focus = () => { focused.push(c === first ? "first" : c === last ? "last" : "middle"); (dom!.doc as unknown as { activeElement: unknown }).activeElement = c; };
  (dom!.doc as unknown as { activeElement: unknown }).activeElement = last;
  const forward = await fire(dialog, "keydown", { key: "Tab", shiftKey: false });
  expect(forward.defaultPrevented).toBe(true);
  expect(focused.at(-1)).toBe("first");
  (dom!.doc as unknown as { activeElement: unknown }).activeElement = first;
  await fire(dialog, "keydown", { key: "Tab", shiftKey: true });
  expect(focused.at(-1)).toBe("last");
});

test("phone: tab order through the New design sheet is the form, then the footer (Cancel, then Start)", async () => {
  const { root } = await open({}, { narrow: true });
  await fire(button(root, /^New design$/), "click");
  const dialog = must(all(root).find(n => n.tagName === "dialog"), "dialog");
  const order = all(dialog).filter(n => ["button", "textarea", "input"].includes(n.tagName) && attr(n, "tabindex") !== "-1").map(n => cls(n).includes("pc-btn--primary") ? "start" : n.tagName === "textarea" ? "brief" : /^Cancel$/.test(text(n).trim()) ? "cancel" : attr(n, "aria-label") === "Close" ? "close" : "other");
  expect(order[0]).toBe("close");
  expect(order.indexOf("brief")).toBeLessThan(order.indexOf("cancel"));
  expect(order.indexOf("cancel")).toBe(order.indexOf("start") - 1);
  expect(order.at(-1)).toBe("start");
});

// The phone layout's sizes are CSS: asserted from the source, since the test DOM has no layout.
test("phone CSS: board headers and their title buttons are 44 px, the panel reserves 72 px, a fit leaves room for the header", async () => {
  const css = require("node:fs").readFileSync("app/src/screens/canvas/canvas.css", "utf8") as string;
  const tokens = require("node:fs").readFileSync("app/src/ds/tokens.css", "utf8") as string;
  expect(tokens).toMatch(/--size-44:\s*44px/);
  expect(tokens).toMatch(/--size-72:\s*72px/);
  const phone = css.slice(css.indexOf("Canvas on a phone (board CanvasPhone)"));
  const block = phone.slice(phone.indexOf("@media (width <= 767px)"));
  expect(block).toMatch(/\.cv-board__head \{[^}]*height: var\(--size-44\)/);
  expect(block).toMatch(/\.cv-board \.cv-board__head > button\.pc-btn \{[^}]*min-height: var\(--size-44\)[^}]*min-width: var\(--size-44\)/);
  expect(block).toMatch(/\.cv-inline-panel \{[^}]*padding-bottom: var\(--size-72\)/);
  const { LABEL_ROOM, LABEL_ROOM_PHONE } = await import("../app/src/screens/canvas/canvas-layout");
  expect(LABEL_ROOM_PHONE).toBeGreaterThanOrEqual(44);
  expect(LABEL_ROOM_PHONE).toBeGreaterThan(LABEL_ROOM);
});
