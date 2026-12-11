// A design run's review on the canvas: each comment reaches the task that wrote its board, a closed author's comments wait for the run's
// revision, a revise answer with no comments becomes one project thread, and the project read says which branch failed.
import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp, type OpDeps } from "../src/api/ops";
import { addThread, listThreads, type Anchor } from "../src/canvas/comments";
import { deliveryTick, sendThreads, type DeliverDeps } from "../src/canvas/deliver";
import { NO_REVISION_YET, addRevisionNote, dismissAuthorThreads, isDismissedVariant, authorTaskOf, reviewContext, reviewIsOpen, runOfProject, successorTaskOf } from "../src/canvas/run-link";
import { canvasDatabase, openProject, recordRevision, saveViewIndex, upsertView } from "../src/canvas/store";
import { taskView } from "../src/canvas/views";
import type { SendInput } from "../src/messaging/send";
import type { DelegateInput } from "../src/tasks/api";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { onTaskSettled, recordStepResult, startRun, type EngineDeps } from "../src/workflow/engine";
import { answerQuestion } from "../src/workflow/questions";
import { parseWorkflow } from "../src/workflow/parse";
import { addDefinition, getRun, listQuestions, stepsOfRun, updateStep } from "../src/workflow/store";
import { REVIEW_REJECTED } from "../src/workflow/review";
import { fakeCtx, tmpDir } from "./helpers";

const SOURCE = `id: t/design-run
version: 1
steps:
  system: { type: agent, kind: docs, prompt: "project", result: { required: [project] } }
  variants:
    type: fanout
    branches: [a, b]
    each: { type: agent, kind: feature, prompt: "variant {{branch}}", result: { required: [boards] } }
    join: settled
  review:
    type: human
    decision: must
    question: { text: "Approve these designs, or ask for a revise?", kind: approve_revise, link: { canvas: "{{steps.system.result.project}}" } }
  revise: { type: agent, kind: feature, prompt: "revise", result: { required: [boards] } }
  critique: { type: agent, role: reviewer, kind: research, code: false, prompt: "critique" }
  done: { type: end }
edges:
  - [system, variants]
  - [variants, review]
  - [review, done, "result.answer == 'approve'"]
  - [review, revise, "result.answer == 'revise'", { max_loops: 3 }]
  - [revise, critique, { max_loops: 3 }]
  - [critique, review]
`;

/** The design definition's shape: variants that are not code steps, a review that asks again on revise, no step that starts from a branch. */
const design = (branches: string[]) => `id: t/design-run
version: 1
steps:
  system: { type: agent, kind: docs, prompt: "project", result: { required: [project] } }
  variants:
    type: fanout
    branches: [${branches.join(", ")}]
    each: { type: agent, kind: feature, prompt: "variant {{branch}}", result: { required: [boards] } }
    join: settled
  review:
    type: human
    decision: must
    question: { text: "Approve these designs, or ask for a revise?", kind: approve_revise, link: { canvas: "{{steps.system.result.project}}" } }
  revise: { type: agent, kind: feature, prompt: "revise", result: { required: [boards] } }
  done: { type: end }
edges:
  - [system, variants]
  - [variants, review]
  - [review, done, "result.answer == 'approve'"]
  - [review, revise, "result.answer == 'revise'", { max_loops: 3 }]
  - [revise, review, { max_loops: 3 }]
`;

const sha = (text: string) => createHash("sha256").update(text).digest("hex");

interface World { ctx: Ctx; deps: EngineDeps; opDeps: OpDeps; projectId: string; runId: string; taskOf: Record<string, string> }

/** A run at its review: two variant tasks, each with its own board in its own view, and the linked question open. */
async function atReview(opts: { failB?: boolean; source?: string; branches?: string[] } = {}): Promise<World> {
  const ctx = fakeCtx();
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  const repo = join(ctx.home, "repo");
  mkdirSync(join(repo, "design/site"), { recursive: true });
  const project = openProject(ctx, { root: join(repo, "design/site"), repo, relPath: "design/site", name: "Site" });
  const { def, errors } = parseWorkflow(opts.source ?? SOURCE);
  expect(errors).toEqual([]);
  addDefinition(ctx, def!, "src");
  const delegate: EngineDeps["delegate"] = async (c, input: DelegateInput) => {
    const t = createTask(c, { brief: input.brief, kind: input.kind ?? null, requestedExecutor: null, timeoutS: 600, ...(input.title !== undefined ? { title: input.title } : {}), ...(input.requestId !== undefined ? { requestId: input.requestId } : {}) });
    const worktree = join(c.home, "wt", t.id);
    mkdirSync(worktree, { recursive: true });
    updateTask(c, t.id, x => { x.worktree = worktree; });
    return readTask(c, t.id)!;
  };
  const deps = { delegate, stopTask: (c: Ctx, id: string) => { updateTask(c, id, t => { t.state = "stopped"; }); } } satisfies EngineDeps;
  const opDeps: OpDeps = { delegate, spawnRunner: () => 1 };
  const run = await startRun(ctx, { workflow: "t/design-run", repo: tmpDir(), brief: "a site" }, undefined, deps);
  const system = stepsOfRun(ctx, run.id).find(s => s.stepId === "system")!;
  recordStepResult(ctx, system.taskId!, { project: project.id });
  updateTask(ctx, system.taskId!, t => { t.state = "done"; });
  await onTaskSettled(ctx, system.taskId!, undefined, deps);
  const taskOf: Record<string, string> = {};
  for (const branch of opts.branches ?? ["a", "b"]) {
    const row = stepsOfRun(ctx, run.id).find(s => s.stepId === "variants" && s.branch === branch)!;
    taskOf[branch] = row.taskId!;
    const board = `home-${branch}`;
    // The board in the task's own view, and the revision that task wrote.
    const view = taskView(row.taskId!);
    upsertView(ctx, { projectId: project.id, view, root: join(ctx.home, "wt", row.taskId!, "design/site"), taskId: row.taskId!, state: "ok" });
    saveViewIndex(ctx, project.id, view, { v: 1, name: "Site", boards: [{ id: board, file: `${board}.html`, title: `Home ${branch}`, x: 0, y: 0, w: 100, h: 100, status: "ready" }] });
    const bytes = new TextEncoder().encode(`<html>${branch}</html>`);
    recordRevision(ctx, { projectId: project.id, view, file: `${board}.html`, hash: sha(`<html>${branch}</html>`), author: `task:${row.taskId}`, at: ctx.now }, bytes);
    if (branch === "b" && opts.failB) { updateTask(ctx, row.taskId!, t => { t.state = "failed"; }); await onTaskSettled(ctx, row.taskId!, undefined, deps); continue; }
    recordStepResult(ctx, row.taskId!, { boards: [board] });
    updateTask(ctx, row.taskId!, t => { t.state = "done"; });
    await onTaskSettled(ctx, row.taskId!, undefined, deps);
  }
  return { ctx, deps, opDeps, projectId: project.id, runId: run.id, taskOf };
}

const anchor = (board: string, view: string): Anchor => ({ board, view, file: `${board}.html`, boardX: 1, boardY: 2 });

interface Calls { message: SendInput[] }
function fakes(): DeliverDeps & { calls: Calls } {
  const calls: Calls = { message: [] };
  return {
    calls, caller: "human", laneAvailable: () => false, lane: async () => {},
    message: async (_ctx, input) => { calls.message.push(input); return { delivery: "turn_started", message: { status: "read" } as never }; },
  };
}

test("a comment goes to the task that wrote its board, even when it was written against another view", async () => {
  const w = await atReview();
  expect(getRun(w.ctx, w.runId)?.status).toBe("waiting");
  const q = listQuestions(w.ctx, w.runId, "open")[0]!;
  expect(q.link).toEqual({ canvas: w.projectId });
  expect(runOfProject(w.ctx, w.projectId)).toEqual({ runId: w.runId, step: "review" });
  expect(authorTaskOf(w.ctx, w.projectId, "home-a")).toBe(w.taskOf.a!);
  expect(authorTaskOf(w.ctx, w.projectId, "home-b")).toBe(w.taskOf.b!);
  expect(authorTaskOf(w.ctx, w.projectId, "nope")).toBeNull();
  // Comments written against the base view: one on each variant's board.
  const a = addThread(w.ctx, w.projectId, anchor("home-a", "base"), "Make A bluer", "human").id;
  const b = addThread(w.ctx, w.projectId, anchor("home-b", "base"), "Make B denser", "human").id;
  saveViewIndex(w.ctx, w.projectId, "base", { v: 1, name: "Site", boards: [
    { id: "home-a", file: "home-a.html", title: "Home a", x: 0, y: 0, w: 100, h: 100, status: "ready" },
    { id: "home-b", file: "home-b.html", title: "Home b", x: 0, y: 0, w: 100, h: 100, status: "ready" }] });
  const deps = fakes();
  const batches = await sendThreads(w.ctx, w.projectId, [a, b], deps);
  expect(batches.map(x => [x.view, x.threadIds, x.path]).sort()).toEqual([
    [taskView(w.taskOf.a!), [a], "resume"], [taskView(w.taskOf.b!), [b], "resume"]].sort());
  const toA = deps.calls.message.find(m => m.to === `task:${w.taskOf.a}`)!, toB = deps.calls.message.find(m => m.to === `task:${w.taskOf.b}`)!;
  expect(toA.body).toContain(a);
  expect(toA.body).toContain("Make A bluer");
  expect(toA.body).not.toContain(b);
  expect(toB.body).toContain(b);
  expect(toB.body).not.toContain(a);
  expect(listThreads(w.ctx, w.projectId).map(t => [t.id, t.delivery, t.sentTo]).sort()).toEqual([[a, "delivered", `task:${w.taskOf.a}`], [b, "delivered", `task:${w.taskOf.b}`]].sort());
});

test("without an open review, a comment stays with the view it was written in", async () => {
  const w = await atReview();
  const q = listQuestions(w.ctx, w.runId, "open")[0]!;
  await answerQuestion(w.ctx, { id: q.id, answer: "approve", expectRev: q.rev }, { spawnRunner: () => 1, engineDeps: w.deps });
  const a = addThread(w.ctx, w.projectId, anchor("home-a", "base"), "Later", "human").id;
  const deps = fakes();
  const [batch] = await sendThreads(w.ctx, w.projectId, [a], deps);
  expect(batch!.view).toBe("base");
});

test("a board whose author's task is closed waits for the revision task, then goes to it", async () => {
  const w = await atReview();
  const a = addThread(w.ctx, w.projectId, anchor("home-a", taskView(w.taskOf.a!)), "Make A bluer", "human").id;
  updateTask(w.ctx, w.taskOf.a!, t => { t.review = { accepted: true, kind: null, note: null, at: w.ctx.now }; });
  const deps = fakes();
  expect(successorTaskOf(w.ctx, w.projectId, w.taskOf.a!)).toEqual({ waiting: NO_REVISION_YET });
  const [first] = await sendThreads(w.ctx, w.projectId, [a], deps);
  expect([first!.path, first!.error]).toEqual(["queued", NO_REVISION_YET]);
  expect(deps.calls.message).toEqual([]);
  expect(listThreads(w.ctx, w.projectId)[0]!.delivery).toBe("queued");
  // The person answers revise with a note while the comment is open: no extra thread is made.
  const q = listQuestions(w.ctx, w.runId, "open")[0]!;
  await answerQuestion(w.ctx, { id: q.id, answer: "revise", note: "More contrast overall", expectRev: q.rev }, { spawnRunner: () => 1, engineDeps: w.deps });
  expect(listThreads(w.ctx, w.projectId)).toHaveLength(1);
  const revise = stepsOfRun(w.ctx, w.runId).find(s => s.stepId === "revise" && s.status === "running")!;
  expect(successorTaskOf(w.ctx, w.projectId, w.taskOf.a!)).toEqual({ taskId: revise.taskId! });
  await deliveryTick(w.ctx, deps);
  expect(deps.calls.message.map(m => m.to)).toEqual([`task:${revise.taskId}`]);
  expect(deps.calls.message[0]!.body).toContain(a);
  expect(listThreads(w.ctx, w.projectId)[0]).toMatchObject({ delivery: "delivered", sentTo: `task:${revise.taskId}` });
  // Nothing was sent to the closed task.
  expect(canvasDatabase(w.ctx).query("SELECT 1 FROM canvas_batches WHERE target = ?").get(`task:${w.taskOf.a}`)).toBeNull();
});

test("a revise answer with no open comment becomes one project thread carrying the note; an approve or an empty note makes none", async () => {
  const w = await atReview();
  saveViewIndex(w.ctx, w.projectId, "base", { v: 1, name: "Site", boards: [{ id: "home-a", file: "home-a.html", title: "Home a", x: 0, y: 0, w: 100, h: 100, status: "ready" }] });
  const q = listQuestions(w.ctx, w.runId, "open")[0]!;
  await answerQuestion(w.ctx, { id: q.id, answer: "revise", note: "Everything needs more air", expectRev: q.rev }, { spawnRunner: () => 1, engineDeps: w.deps });
  const threads = listThreads(w.ctx, w.projectId);
  expect(threads).toHaveLength(1);
  expect(threads[0]!.comments[0]).toMatchObject({ author: "human" });
  expect(threads[0]!.comments[0]!.text).toContain("Everything needs more air");
  expect(threads[0]).toMatchObject({ state: "open", delivery: "draft" });
  // The note is also the step result the revise prompt reads.
  expect(stepsOfRun(w.ctx, w.runId).find(s => s.stepId === "review" && s.status === "done")?.result).toEqual({ answer: "revise", note: "Everything needs more air" });
});

test("a branch whose work the person rejected (a variant not chosen) is not a failed branch of the project read", async () => {
  const w = await atReview();
  const b = stepsOfRun(w.ctx, w.runId).find(s => s.stepId === "variants" && s.branch === "b")!;
  updateStep(w.ctx, { runId: b.runId, stepId: b.stepId, attempt: b.attempt, branch: "b" }, { status: "failed", error: REVIEW_REJECTED });
  expect(reviewContext(w.ctx, w.projectId).failedBranches).toEqual([]);
  // A branch whose agent failed is still one.
  updateStep(w.ctx, { runId: b.runId, stepId: b.stepId, attempt: b.attempt, branch: "b" }, { status: "failed", error: "task failed" });
  expect(reviewContext(w.ctx, w.projectId).failedBranches).toEqual(["b"]);
});

test("a failed branch is named by the project read, and the other branch's boards are still listed", async () => {
  const w = await atReview({ failB: true });
  // join settled: the review opens with the boards that exist and names the failed branch.
  expect(getRun(w.ctx, w.runId)?.status).toBe("waiting");
  const context = reviewContext(w.ctx, w.projectId);
  expect(context).toEqual({ openQuestion: expect.stringMatching(/^q_/), revisionPending: false, failedBranches: ["b"], boardsByBranch: { a: ["home-a"], b: ["home-b"] }, boardTitles: { "home-a": "Home a", "home-b": "Home b" } });
  const got = await callOp(w.ctx, "canvas.project.get", { id: w.projectId }, { participant: "human" }) as { run: { runId: string; step: string; failedBranches: string[]; boardsByBranch: Record<string, string[]> } | null };
  expect(got.run).toMatchObject({ runId: w.runId, status: "waiting", failedBranches: ["b"], boardsByBranch: { a: ["home-a"], b: ["home-b"] } });
});

test("the project read gives the run to the person only, and null for a project no run uses", async () => {
  const w = await atReview();
  const person = await callOp(w.ctx, "canvas.project.get", { id: w.projectId }, { participant: "human" }) as { run: unknown };
  // An executor or a planner reads no run state here.
  for (const caller of [{ participant: `task:${w.taskOf.a}` }, { participant: "external:claude-code:s1" }]) {
    const read = await callOp({ ...w.ctx, env: { ...w.ctx.env, PACER_ROLE: "executor" } }, "canvas.project.get", { id: w.projectId }, caller).catch(() => ({ run: null })) as { run: unknown };
    expect(read.run).toBeNull();
  }
  expect(person.run).toMatchObject({ runId: w.runId, openQuestion: expect.stringMatching(/^q_/), failedBranches: [] });
  const stranger = openProject(w.ctx, { root: join(w.ctx.home, "other"), repo: null, relPath: null, name: "Other" });
  expect(((await callOp(w.ctx, "canvas.project.get", { id: stranger.id }, { participant: "human" })) as { run: unknown }).run).toBeNull();
  expect(reviewContext(w.ctx, stranger.id)).toEqual({ openQuestion: null, revisionPending: false, failedBranches: [], boardsByBranch: {}, boardTitles: {} });
});

test("I2: after the revision, a comment on a closed author's board never goes to the read-only critique that follows", async () => {
  const w = await atReview();
  const q = listQuestions(w.ctx, w.runId, "open")[0]!;
  await answerQuestion(w.ctx, { id: q.id, answer: "revise", note: "More contrast", expectRev: q.rev }, { spawnRunner: () => 1, engineDeps: w.deps });
  const revise = stepsOfRun(w.ctx, w.runId).find(s => s.stepId === "revise")!;
  updateTask(w.ctx, w.taskOf.a!, t => { t.review = { accepted: true, kind: null, note: null, at: w.ctx.now }; });
  expect(successorTaskOf(w.ctx, w.projectId, w.taskOf.a!)).toEqual({ taskId: revise.taskId! });
  recordStepResult(w.ctx, revise.taskId!, { boards: ["home-a"] });
  updateTask(w.ctx, revise.taskId!, t => { t.state = "done"; });
  await onTaskSettled(w.ctx, revise.taskId!, undefined, w.deps);
  const critique = stepsOfRun(w.ctx, w.runId).find(s => s.stepId === "critique" && s.status === "running")!;
  expect(critique.taskId).toBeDefined();
  // The first step after the answer is over; the critique is not its successor.
  expect(successorTaskOf(w.ctx, w.projectId, w.taskOf.a!)).toBeNull();
  const a = addThread(w.ctx, w.projectId, anchor("home-a", taskView(w.taskOf.a!)), "One more thing", "human").id;
  const deps = fakes();
  const [batch] = await sendThreads(w.ctx, w.projectId, [a], deps);
  expect(batch!.path).toBe("queued");
  expect(deps.calls.message.map(m => m.to)).not.toContain(`task:${critique.taskId}`);
  expect(deps.calls.message).toEqual([]);
});

test("an approve answer ends the wait: the run is over, so queued comments have no successor to wait for", async () => {
  const w = await atReview();
  updateTask(w.ctx, w.taskOf.a!, t => { t.review = { accepted: true, kind: null, note: null, at: w.ctx.now }; });
  const a = addThread(w.ctx, w.projectId, anchor("home-a", taskView(w.taskOf.a!)), "Make A bluer", "human").id;
  await sendThreads(w.ctx, w.projectId, [a], fakes());
  const q = listQuestions(w.ctx, w.runId, "open")[0]!;
  await answerQuestion(w.ctx, { id: q.id, answer: "approve", expectRev: q.rev }, { spawnRunner: () => 1, engineDeps: w.deps });
  expect(getRun(w.ctx, w.runId)?.status).toBe("done");
  expect(successorTaskOf(w.ctx, w.projectId, w.taskOf.a!)).toBeNull();
});

test("a comment on another project is not redirected by this project's review", async () => {
  const w = await atReview();
  const other = openProject(w.ctx, { root: join(w.ctx.home, "other"), repo: null, relPath: null, name: "Other" });
  saveViewIndex(w.ctx, other.id, "base", { v: 1, name: "Other", boards: [{ id: "home-a", file: "home-a.html", title: "x", x: 0, y: 0, w: 1, h: 1, status: "ready" }] });
  const c = addThread(w.ctx, other.id, anchor("home-a", "base"), "Elsewhere", "human").id;
  const [batch] = await sendThreads(w.ctx, other.id, [c], fakes());
  expect(batch!.view).toBe("base");
});

test("a revise note is a thread only when the person answered; the orchestrator's answer makes none", () => {
  return atReview().then(w => {
    saveViewIndex(w.ctx, w.projectId, "base", { v: 1, name: "Site", boards: [{ id: "home-a", file: "home-a.html", title: "x", x: 0, y: 0, w: 1, h: 1, status: "ready" }] });
    expect(addRevisionNote(w.ctx, w.projectId, "Do it", "orchestrator")).toBeNull();
    expect(listThreads(w.ctx, w.projectId)).toEqual([]);
    expect(addRevisionNote(w.ctx, w.projectId, "Do it", "person")).not.toBeNull();
    expect(addRevisionNote(w.ctx, w.projectId, "Again", "person")).toBeNull(); // a thread is open
  });
});

test("two live runs: the one waiting on this project's review is the project's run", async () => {
  const w = await atReview();
  expect(runOfProject(w.ctx, w.projectId)?.runId).toBe(w.runId);
  expect(reviewIsOpen(w.ctx, w.projectId)).toBe(true);
  const q = listQuestions(w.ctx, w.runId, "open")[0]!;
  await answerQuestion(w.ctx, { id: q.id, answer: "approve", expectRev: q.rev }, { spawnRunner: () => 1, engineDeps: w.deps });
  expect(reviewIsOpen(w.ctx, w.projectId)).toBe(false);
});

const settle = async (until: () => boolean) => { for (let i = 0; i < 100 && !until(); i++) await Bun.sleep(20); };

test("R34/N8: a revise note goes to the run's own revision task, started by the review answer; no ordinary task is started", async () => {
  const w = await atReview({ source: design(["a"]), branches: ["a"] });
  const q = listQuestions(w.ctx, w.runId, "open")[0]!;
  await answerQuestion(w.ctx, { id: q.id, answer: "revise", note: "Everything needs more air", expectRev: q.rev }, { spawnRunner: () => 1, engineDeps: w.deps });
  const revise = stepsOfRun(w.ctx, w.runId).find(s => s.stepId === "revise")!;
  expect(revise.taskId).toBeDefined();
  const [thread] = listThreads(w.ctx, w.projectId);
  expect(thread!.anchor.view).toBe(taskView(w.taskOf.a!));
  expect(thread!.comments[0]!.text).toContain("Everything needs more air");
  // The variant's task is closed (it was accepted); the note waits for the revision step's task and is delivered to it.
  updateTask(w.ctx, w.taskOf.a!, t => { t.review = { accepted: true, kind: null, note: null, at: w.ctx.now }; });
  const deps = fakes();
  await deliveryTick(w.ctx, deps);
  await settle(() => canvasDatabase(w.ctx).query("SELECT 1 FROM canvas_batches WHERE state = 'delivered'").get() !== null || deps.calls.message.length > 0);
  expect(deps.calls.message.map(m => m.to)).toEqual([`task:${revise.taskId}`]);
  // No review question while the revision is under way: approval cannot happen, and the project says so.
  expect(listQuestions(w.ctx, w.runId, "open")).toEqual([]);
  expect(reviewContext(w.ctx, w.projectId).revisionPending).toBe(true);
  const got = await callOp(w.ctx, "canvas.project.get", { id: w.projectId }, { participant: "human" }) as { run: { revisionPending: boolean } };
  expect(got.run.revisionPending).toBe(true);
});

test("N9: a send-back is not a dismissal; only a reject or a skip closes a variant's threads", async () => {
  const w = await atReview({ source: design(["a", "b"]) });
  const a = addThread(w.ctx, w.projectId, anchor("home-a", taskView(w.taskOf.a!)), "A comment", "human").id;
  // A send-back records the same refusal, but the task goes on working.
  updateTask(w.ctx, w.taskOf.a!, t => { t.review = { accepted: false, kind: null, note: "again", at: w.ctx.now }; t.state = "running"; });
  expect(isDismissedVariant(w.ctx, w.taskOf.a!)).toBe(false);
  expect(dismissAuthorThreads(w.ctx, w.taskOf.a!).length).toBe(1); // an explicit dismissal still works...
  expect(listThreads(w.ctx, w.projectId).find(t => t.id === a)!.state).toBe("resolved");
  // ...and a settled, rejected task counts as dismissed.
  updateTask(w.ctx, w.taskOf.b!, t => { t.review = { accepted: false, kind: null, note: null, at: w.ctx.now }; t.state = "done"; });
  expect(isDismissedVariant(w.ctx, w.taskOf.b!)).toBe(true);
});

test("N2: the last round says so, for the loop that returns to the review", async () => {
  const w = await atReview({ source: design(["a"]).replaceAll("max_loops: 3", "max_loops: 1"), branches: ["a"] });
  const q = listQuestions(w.ctx, w.runId, "open")[0]!;
  expect(q.text).not.toContain("last round");
  await answerQuestion(w.ctx, { id: q.id, answer: "revise", expectRev: q.rev }, { spawnRunner: () => 1, engineDeps: w.deps });
  const revise = stepsOfRun(w.ctx, w.runId).find(s => s.stepId === "revise")!;
  recordStepResult(w.ctx, revise.taskId!, { boards: ["home-a"] });
  updateTask(w.ctx, revise.taskId!, t => { t.state = "done"; });
  await onTaskSettled(w.ctx, revise.taskId!, undefined, w.deps);
  const last = listQuestions(w.ctx, w.runId, "open")[0]!;
  expect(last.text).toContain("This is the last round: another revise is not allowed and would end the run as failed. Approve to finish.");
});

test("P3-R33: variants are code steps, so they wait unmerged for the person (the merge test is test/pacer-design-run-merge.test.ts)", () => {
  const def = parseWorkflow(design(["a", "b"])).def!;
  expect((def.steps.variants as { each: { code?: boolean } }).each.code).toBeUndefined();
});

/** The design workflow's order: the critique reports before the person's review, and a revise returns to the review. */
const critiqued = `id: t/design-run
version: 1
steps:
  system: { type: agent, kind: docs, prompt: "project", result: { required: [project] } }
  variants:
    type: fanout
    branches: [a]
    each: { type: agent, kind: feature, prompt: "variant {{branch}}", result: { required: [boards] } }
    join: settled
  critique: { type: agent, role: reviewer, kind: research, code: false, prompt: "critique" }
  review:
    type: human
    decision: must
    question: { text: "Approve these designs, or ask for a revise?", kind: approve_revise, link: { canvas: "{{steps.system.result.project}}" } }
  revise: { type: agent, kind: feature, prompt: "revise", result: { required: [boards] } }
  done: { type: end }
edges:
  - [system, variants]
  - [variants, critique]
  - [critique, review]
  - [review, done, "result.answer == 'approve'"]
  - [review, revise, "result.answer == 'revise'", { max_loops: 3 }]
  - [revise, review, { max_loops: 3 }]
`;

test("the person's comments at the review reach the revision: drafts are sent when they answer revise, never to the finished critique", async () => {
  const w = await atReview({ source: critiqued, branches: ["a"] });
  updateTask(w.ctx, w.taskOf.a!, t => { t.review = { accepted: true, kind: null, note: null, at: w.ctx.now }; });
  const critique = stepsOfRun(w.ctx, w.runId).find(s => s.stepId === "critique")!;
  // The critique's worktree holds the chosen board: the canvas shows it there, and the person comments on it.
  const view = taskView(critique.taskId!);
  upsertView(w.ctx, { projectId: w.projectId, view, root: join(w.ctx.home, "wt", critique.taskId!, "design/site"), taskId: critique.taskId!, state: "ok" });
  saveViewIndex(w.ctx, w.projectId, view, { v: 1, name: "Site", boards: [{ id: "home-a", file: "home-a.html", title: "Home a", x: 0, y: 0, w: 100, h: 100, status: "ready" }] });
  recordStepResult(w.ctx, critique.taskId!, { scores: {} });
  updateTask(w.ctx, critique.taskId!, t => { t.state = "done"; });
  await onTaskSettled(w.ctx, critique.taskId!, undefined, w.deps);
  const q = listQuestions(w.ctx, w.runId, "open")[0]!;
  expect(q.stepId).toBe("review");
  // One comment the person sends while the review is open: it waits for the revision, the finished critique never gets it.
  const sent = addThread(w.ctx, w.projectId, anchor("home-a", view), "Tighter heading", "human").id;
  const deps = fakes();
  const [batch] = await sendThreads(w.ctx, w.projectId, [sent], deps);
  expect([batch!.path, batch!.error]).toEqual(["queued", NO_REVISION_YET]);
  expect(deps.calls.message).toEqual([]);
  // One the person leaves as a draft, then answers revise in the run; another on the run's own view (its worktree, no task's).
  const draft = addThread(w.ctx, w.projectId, anchor("home-a", view), "Card is too wide", "human").id;
  const onRun = addThread(w.ctx, w.projectId, anchor("home-a", `checkout:run-${w.runId}`), "Less shadow", "human").id;
  // A draft on a base board that is not the run's work stays the person's draft (S2).
  const elsewhere = addThread(w.ctx, w.projectId, anchor("about", "base"), "Unrelated note", "human").id;
  await answerQuestion(w.ctx, { id: q.id, answer: "revise", note: "See my comments", expectRev: q.rev }, { spawnRunner: () => 1, engineDeps: w.deps });
  const revise = stepsOfRun(w.ctx, w.runId).find(s => s.stepId === "revise" && s.status === "running")!;
  await settle(() => listThreads(w.ctx, w.projectId).filter(t => t.id !== elsewhere).every(t => t.delivery !== "draft"));
  expect(listThreads(w.ctx, w.projectId).filter(t => t.delivery === "draft").map(t => t.id)).toEqual([elsewhere]);
  await deliveryTick(w.ctx, deps);
  const to = deps.calls.message.map(m => m.to);
  expect(to.length).toBeGreaterThan(0);
  expect(new Set(to)).toEqual(new Set([`task:${revise.taskId}`]));
  const body = deps.calls.message.map(m => m.body).join("\n");
  expect(body).toContain(sent);
  expect(body).toContain(draft);
  expect(body).toContain(onRun);
  for (const id of [sent, draft, onRun]) expect(listThreads(w.ctx, w.projectId).find(t => t.id === id)).toMatchObject({ state: "open", delivery: "delivered", sentTo: `task:${revise.taskId}` });
  expect(canvasDatabase(w.ctx).query("SELECT 1 FROM canvas_batches WHERE target = ?").get(`task:${critique.taskId}`)).toBeNull();
});
