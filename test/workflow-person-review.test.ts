// `review: person` (P3-R33): choosing a design variant is the person's decision. The run's orchestrator is not woken to review the
// variants, and its run grant, planners and the variants' own strict grants are refused; the person accepts or rejects from the app
// (an app session) and from their own terminal. Real git, the real engine, the real review operation; step tasks are managed work,
// as the engine registers them (strict).
import { afterEach, expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { main } from "../src/cli";
import { authorizeWorkOperation } from "../src/core/work";
import { gitInfo } from "../src/core/git";
import { issueEnforcementToken } from "../src/dispatch/enforcement-token";
import { issueWorkGrant, registerWork } from "../src/dispatch/work";
import { createTaskWorktree } from "../src/supervisor/worktree";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { recordStepResult, startRun, type EngineDeps } from "../src/workflow/engine";
import { parseWorkflow } from "../src/workflow/parse";
import { PERSON_REVIEW_REFUSAL } from "../src/workflow/person-review";
import { issueRunGrant } from "../src/workflow/run-grant";
import { addDefinition, getRun, stepsOfRun, workflowDatabase } from "../src/workflow/store";
import { deriveWorkflowAttention } from "../src/workflow/attention";
import { advanceRuns } from "../src/workflow/tick";
import { insertTurn, openWakeups } from "../src/workflow/wakeups";
import { runWaitsOn } from "../src/view-model/run-gate";
import { waitsOnLabel } from "../src/view-model/runs";
import { fakeCtx, gitRepo, realRun, tmpDir } from "./helpers";

const SOURCE = `id: t/person-review
version: 1
steps:
  variants:
    type: fanout
    branches: [a, b]
    each: { type: agent, kind: feature, review: person, prompt: "variant {{branch}}", result: { required: [boards] } }
    join: settled
  critique: { type: agent, role: reviewer, kind: research, code: false, prompt: "critique", result: { required: [scores] } }
  done: { type: end }
edges:
  - [variants, critique]
  - [critique, done]
`;

const ttyBefore = Object.getOwnPropertyDescriptor(process.stdin, "isTTY");
afterEach(() => { if (ttyBefore) Object.defineProperty(process.stdin, "isTTY", ttyBefore); else delete (process.stdin as { isTTY?: boolean }).isTTY; });
const terminal = (isTTY: boolean) => Object.defineProperty(process.stdin, "isTTY", { value: isTTY, configurable: true });

async function parked(joinWords = "join: settled") {
  const home = tmpDir();
  const ctx = fakeCtx({ run: realRun, home, pacerHome: join(home, ".pacer"), now: Math.floor(Date.now() / 1000), which: () => "/usr/bin/fake" });
  workflowDatabase(ctx);
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders:\n  codex: {}\n");
  const repo = gitRepo();
  const git = (cwd: string, ...args: string[]) => {
    const r = Bun.spawnSync(["git", "-C", cwd, "-c", "user.email=t@t", "-c", "user.name=t", ...args]);
    if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr.toString()}`);
    return r.stdout.toString().trim();
  };
  // Step tasks are managed work, launched strict, as the engine registers them.
  const delegate: EngineDeps["delegate"] = async (c, input) => {
    const task = createTask(c, { brief: input.brief, kind: input.kind ?? null, requestedExecutor: null, timeoutS: 600, ...(input.requestId !== undefined ? { requestId: input.requestId } : {}) });
    if (input.workParent) registerWork(c, task.id, input.dispatch ?? {}, input.workParent, input.workGrant);
    return task;
  };
  const deps: EngineDeps = { delegate, stopTask: (c, id) => { updateTask(c, id, t => { t.state = "stopped"; }); } };
  const tick = async () => { ctx.now += 6; await advanceRuns(ctx, () => 4242, deps, { skipDefaultPacing: true, pacingMode: "normal" }); };
  const source = SOURCE.replace("join: settled", joinWords);
  const { def, errors } = parseWorkflow(source);
  expect(errors).toEqual([]);
  addDefinition(ctx, def!, source);
  const run = await startRun(ctx, { workflow: "t/person-review", repo, brief: "a site" }, undefined, deps);
  const taskOf = (branch: string) => stepsOfRun(ctx, run.id).find(s => s.stepId === "variants" && s.branch === branch)!.taskId!;
  const [a, b] = [taskOf("a"), taskOf("b")];
  const work = async (taskId: string, branch: string) => {
    const info = await gitInfo(ctx.run, repo);
    if ("error" in info) throw new Error(info.error);
    const base = git(repo, "rev-parse", readTask(ctx, taskId)!.brief.base ?? "main");
    const made = await createTaskWorktree(ctx, info, taskId, base);
    if ("error" in made) throw new Error(made.error);
    updateTask(ctx, taskId, t => { t.state = "running"; t.worktree = made.path; t.baseSha = base; });
    mkdirSync(join(made.path, "design"), { recursive: true });
    writeFileSync(join(made.path, `design/home-${branch}.html`), `<html>${branch}</html>`);
    git(made.path, "add", "-A");
    git(made.path, "commit", "-q", "-m", `variant ${branch}`);
  };
  const finish = async (taskId: string) => {
    recordStepResult(ctx, taskId, { boards: ["x"] });
    updateTask(ctx, taskId, t => {
      t.state = "done";
      t.result = { status: "done", executor: "codex", model: null, files: "", report: "", backend: "direct", ...(t.worktree ? { worktree: t.worktree } : {}) };
    });
    await tick();
  };
  await work(a, "a");
  await work(b, "b");
  // While a still runs, its strict credentials are live: a variant agent holds exactly these.
  const variantA: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: a, PACER_ENFORCEMENT_MODE: "strict",
    PACER_WORK_GRANT: issueWorkGrant(ctx, a, 1), PACER_ENFORCEMENT_TOKEN: issueEnforcementToken(ctx, a, 1) } };
  await finish(b);
  const stepOf = (branch: string) => stepsOfRun(ctx, run.id).find(s => s.stepId === "variants" && s.branch === branch)!;
  // The orchestrator's turn and its prg_ grant, as the engine issues them.
  const orch = createTask(ctx, { brief: { goal: "orch", repo }, kind: "orchestrate", requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, orch.id, t => { t.state = "running"; });
  insertTurn(ctx, { id: "turn_person1", runId: run.id, planner: "claude-code", status: "running", startedAt: ctx.now, deadline: ctx.now + 1200, taskId: orch.id });
  const orchestrator: Ctx = { ...ctx, env: { ...ctx.env, PACER_RUN_GRANT: issueRunGrant(ctx, { runId: run.id, turnId: "turn_person1", deadline: ctx.now + 600 }), PACER_ROLE: "orchestrator", PACER_TASK_ID: orch.id } };
  return { ctx, run, a, b, variantA, orchestrator, finish, tick, stepOf, git, repo };
}

test("a review: person step parks for the person: no review_due wake-up reaches the orchestrator", async () => {
  const w = await parked();
  await w.finish(w.a);
  expect([w.stepOf("a").status, w.stepOf("b").status]).toEqual(["waiting", "waiting"]);
  expect(openWakeups(w.ctx, w.run.id).filter(x => x.cause === "review_due")).toEqual([]);
  expect(getRun(w.ctx, w.run.id)!.status).toBe("waiting");
});

test("a run whose review: person step waits for its verdict waits on you, not on you or the planner", async () => {
  const w = await parked();
  await w.finish(w.a);
  const items = deriveWorkflowAttention(w.ctx).filter(i => i.run?.id === w.run.id && i.gate?.kind === "step_review");
  expect(items).toHaveLength(2);
  expect(items.every(i => i.gate?.reviewer === "person")).toBe(true);
  const waits = runWaitsOn({ id: w.run.id, status: "waiting" }, items);
  expect(waits).toBe("you");
  expect(waitsOnLabel(waits)).toBe("You");
  // A step the planner may review too still reads as a review.
  expect(runWaitsOn({ id: w.run.id, status: "waiting" }, items.map(i => ({ ...i, gate: { kind: "step_review" as const } })))).toBe("review");
});

test("the orchestrator's run grant cannot accept, reject, send back or skip a variant", async () => {
  const w = await parked();
  await w.finish(w.a);
  const rev = (id: string) => readTask(w.ctx, id)!.rev;
  for (const verdict of ["accept", "reject", "send_back"]) {
    const params = { id: w.b, verdict, expect_rev: rev(w.b), ...(verdict === "send_back" ? { note: "again" } : {}) };
    expect(() => authorizeWorkOperation(w.orchestrator, "task.review", params)).toThrow(PERSON_REVIEW_REFUSAL);
    await expect(callOp(w.orchestrator, "task.review", params, { participant: "orchestrator" })).rejects.toMatchObject({ code: "not_allowed" });
  }
  expect(() => authorizeWorkOperation(w.orchestrator, "step.skip", { id: w.run.id, step: "variants", branch: "b" })).toThrow(PERSON_REVIEW_REFUSAL);
  // `pacer review` in the orchestrator's turn, as it ran it live.
  const cli = await main(["review", w.b, "--accept"], w.orchestrator);
  expect(cli.code).not.toBe(0);
  expect(cli.err).toContain("the person's choice");
  expect(readTask(w.ctx, w.a)!.review).toBeUndefined();
  expect(readTask(w.ctx, w.b)!.review).toBeUndefined();
});

test("C7: the orchestrator cannot stop a variant's task while it runs", async () => {
  const w = await parked();
  expect(readTask(w.ctx, w.a)!.state).toBe("running");
  expect(() => authorizeWorkOperation(w.orchestrator, "task.stop", { id: w.a })).toThrow(PERSON_REVIEW_REFUSAL);
  expect(readTask(w.ctx, w.a)!.state).toBe("running");
});

test("C7: a variant the person rejected (failed, held) is not the orchestrator's to skip, with or without a branch", async () => {
  const w = await parked();
  await w.finish(w.a);
  await callOp(w.ctx, "task.review", { id: w.a, verdict: "accept", expect_rev: readTask(w.ctx, w.a)!.rev }, { appAuthenticated: true });
  terminal(true);
  expect((await main(["review", w.b, "--reject"], w.ctx)).code).toBe(0);
  await w.tick();
  expect(w.stepOf("b").status).toBe("failed");
  for (const params of [{ id: w.run.id, step: "variants" }, { id: w.run.id, step: "variants", branch: "b" }]) {
    expect(() => authorizeWorkOperation(w.orchestrator, "step.skip", params)).toThrow(PERSON_REVIEW_REFUSAL);
    await expect(callOp(w.orchestrator, "step.skip", params, { participant: "orchestrator" })).rejects.toMatchObject({ code: "not_allowed" });
  }
  expect(w.stepOf("b").status).toBe("failed");
});

test("C7: a variant whose task failed is not the orchestrator's to skip either, named or not", async () => {
  const w = await parked();
  updateTask(w.ctx, w.a, t => { t.state = "failed"; t.result = { status: "failed", executor: "codex", model: null, files: "", report: "boom", backend: "direct" } as never; });
  await w.tick();
  expect(w.stepOf("a").status).toBe("failed");
  for (const params of [{ id: w.run.id, step: "variants" }, { id: w.run.id, step: "variants", branch: "a" }])
    expect(() => authorizeWorkOperation(w.orchestrator, "step.skip", params)).toThrow(PERSON_REVIEW_REFUSAL);
});

test("a variant's strict grant, a planner session and an unknown local caller are refused; the step still waits", async () => {
  const w = await parked();
  const params = () => ({ id: w.b, verdict: "accept", expect_rev: readTask(w.ctx, w.b)!.rev });
  await expect(callOp(w.variantA, "task.review", params())).rejects.toMatchObject({ code: "not_allowed" });
  await expect(callOp(w.variantA, "dispatch.review", { id: w.b, accepted: true, expect_rev: readTask(w.ctx, w.b)!.rev })).rejects.toMatchObject({ code: "not_allowed" });
  const planner: Ctx = { ...w.ctx, env: { ...w.ctx.env, PACER_PLANNER_SESSION: "claude-code:s1" } };
  await expect(callOp(planner, "task.review", params(), { participant: "human" })).rejects.toThrow(PERSON_REVIEW_REFUSAL);
  await expect(callOp(planner, "dispatch.review", { id: w.b, accepted: true, expect_rev: readTask(w.ctx, w.b)!.rev })).rejects.toThrow(PERSON_REVIEW_REFUSAL);
  await expect(callOp(w.ctx, "task.review", params())).rejects.toThrow(PERSON_REVIEW_REFUSAL);
  terminal(false);
  const piped = await main(["review", w.b, "--accept"], w.ctx);
  expect(piped.code).not.toBe(0);
  expect(piped.err).toContain("the person's choice");
  expect(readTask(w.ctx, w.b)!.review).toBeUndefined();
  expect(w.stepOf("b").status).toBe("waiting");
});

test("the person accepts from the app and rejects from their own terminal; the run goes on", async () => {
  const w = await parked();
  await w.finish(w.a);
  const accepted = await callOp(w.ctx, "task.review", { id: w.a, verdict: "accept", expect_rev: readTask(w.ctx, w.a)!.rev }, { appAuthenticated: true });
  expect(accepted).toMatchObject({ task: { id: w.a } });
  expect(readTask(w.ctx, w.a)!.review?.accepted).toBe(true);
  terminal(true);
  const rejected = await main(["review", w.b, "--reject"], w.ctx);
  expect(rejected.err).toBe("");
  expect(rejected.code).toBe(0);
  expect(readTask(w.ctx, w.b)!.review?.accepted).toBe(false);
  await w.tick();
  expect(w.stepOf("a").status).toBe("done");
  expect(w.stepOf("b").status).toBe("failed");
  // The critique is its own new task: never an author's task, a continuation of one, or an author's worktree or session.
  // Which executor runs it is the dispatcher's best effort (spec decision 16).
  const critique = readTask(w.ctx, stepsOfRun(w.ctx, w.run.id).find(s => s.stepId === "critique")!.taskId!)!;
  expect([w.a, w.b]).not.toContain(critique.id);
  expect(critique.retryOf).toBeUndefined();
  expect(critique.worktree === undefined || ![readTask(w.ctx, w.a)!.worktree, readTask(w.ctx, w.b)!.worktree].includes(critique.worktree)).toBe(true);
  expect(critique.pendingTurn).toBeUndefined();
});

test("an ordinary code step is still the orchestrator's to review", async () => {
  const w = await parked();
  await w.finish(w.a);
  const step = stepsOfRun(w.ctx, w.run.id).find(s => s.stepId === "variants" && s.branch === "a")!;
  expect(() => authorizeWorkOperation(w.orchestrator, "task.review", { id: w.a, verdict: "accept", expect_rev: 1 })).toThrow(PERSON_REVIEW_REFUSAL);
  // Same task id through a definition without review: person is allowed by the grant (it reaches the run-grant target check only).
  const plain = SOURCE.replace("review: person, ", "");
  const { def } = parseWorkflow(plain.replace("t/person-review", "t/plain-review"));
  addDefinition(w.ctx, def!, plain);
  workflowDatabase(w.ctx).query("UPDATE workflow_runs SET workflow = 't/plain-review' WHERE id = ?").run(step.runId);
  expect(() => authorizeWorkOperation(w.orchestrator, "task.review", { id: w.a, verdict: "accept", expect_rev: 1 })).not.toThrow();
});

test("rejecting a variant the person is not choosing says so plainly; the run goes on with the one they accept", async () => {
  const w = await parked();
  await w.finish(w.a);
  const item = deriveWorkflowAttention(w.ctx).find(i => i.id === `run_review:${w.a}`)!;
  const reject = item.actions.find(a => a.label === "Reject")!;
  expect(reject.confirm).toBe("This variant is not used. It is not merged, and the run goes on with the variant you accept.");
  expect(reject.confirm).not.toContain("the step fails");
});

test("F4: right after the person rejects b, before the engine settles its step, rejecting a (the last one left) says the step fails", async () => {
  const GENERIC = "Reject these changes? They are not merged and the step fails.";
  const w = await parked();
  await w.finish(w.a);
  await callOp(w.ctx, "task.review", { id: w.b, verdict: "reject", expect_rev: readTask(w.ctx, w.b)!.rev }, { appAuthenticated: true });
  // No engine tick: b's step row is still parked, but the person's reject is recorded on its task.
  const last = deriveWorkflowAttention(w.ctx).find(i => i.id === `run_review:${w.a}`)!;
  expect(last.actions.find(a => a.label === "Reject")!.confirm).toBe(GENERIC);
});

test("the not-used wording is only for a settled join with another variant left; otherwise the generic reject words stay", async () => {
  const GENERIC = "Reject these changes? They are not merged and the step fails.";
  // The last variant left: rejecting it leaves nothing chosen.
  const w = await parked();
  await w.finish(w.a);
  await callOp(w.ctx, "task.review", { id: w.b, verdict: "reject", expect_rev: readTask(w.ctx, w.b)!.rev }, { appAuthenticated: true });
  await w.tick();
  const last = deriveWorkflowAttention(w.ctx).find(i => i.id === `run_review:${w.a}`)!;
  expect(last.actions.find(a => a.label === "Reject")!.confirm).toBe(GENERIC);
  // A join that is not settled holds the rejected branch: the run does not go on.
  const w2 = await parked("join: all");
  await w2.finish(w2.a);
  const held = deriveWorkflowAttention(w2.ctx).find(i => i.id === `run_review:${w2.a}`)!;
  expect(held.actions.find(a => a.label === "Reject")!.confirm).toBe(GENERIC);
});
