// A blocking question holds its orchestrator step and the answer resumes it; a
// person can retry or skip a failed step; a plan approval is a visible question;
// a resolved decision unblocks the planner. Real engine, tick and ops; only task
// delegation and process launch are faked.
import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, tmpDir } from "./helpers";
import type { Ctx } from "../src/types";
import { callOp } from "../src/api/ops";
import { runCmd, stepCmd } from "../src/commands/run";
import { questionCmd } from "../src/commands/question";
import type { DelegateInput, SpawnRunner } from "../src/tasks/api";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import type { TaskState } from "../src/tasks/types";
import {
  addDefinition, getRun, listQuestions, setRunBranch, stepsOfRun, updateRun, updateStep, workflowDatabase,
} from "../src/workflow/store";
import { chooseWorkflow, recordStepResult, startRun, type EngineDeps } from "../src/workflow/engine";
import { submitGraph } from "../src/workflow/generate";
import { advanceRuns } from "../src/workflow/tick";
import { askQuestion } from "../src/workflow/questions";
import { getQuestion } from "../src/workflow/store";
import { issueRunGrant } from "../src/workflow/run-grant";
import { claimedWakeups, enqueueWakeup, liveTurn, openWakeups } from "../src/workflow/wakeups";
import { buildHandoverPrompt, buildTurnPrompt } from "../src/workflow/orchestrator";
import { deriveWorkflowAttention } from "../src/workflow/attention";
import { freshRunAction } from "../src/view-model/run-action";
import type { WorkflowDef } from "../src/workflow/schema";
import { shellCommand, shq } from "../src/install/fsx";

function world() {
  const ctx = fakeCtx({ now: 1_700_000_000 });
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders:\n  claude-code: {}\n  codex: {}\n");
  workflowDatabase(ctx);
  const byRequest = new Map<string, string>();
  const delegate: EngineDeps["delegate"] = async (c, input: DelegateInput) => {
    const prior = input.requestId ? byRequest.get(input.requestId) : undefined;
    if (prior) return readTask(c, prior)!;
    const task = createTask(c, {
      brief: input.brief, kind: input.kind ?? null, requestedExecutor: null, timeoutS: 600,
      ...(input.requestId !== undefined ? { requestId: input.requestId } : {}),
    });
    if (input.requestId) byRequest.set(input.requestId, task.id);
    return task;
  };
  const deps: EngineDeps = { delegate, stopTask: (c, id) => { updateTask(c, id, t => { t.state = "stopped"; }); } };
  const spawn: SpawnRunner = () => 4242;
  const repo = tmpDir();
  const tick = async (seconds = 31) => {
    ctx.now += seconds;
    await advanceRuns(ctx, spawn, deps, { skipDefaultPacing: true, pacingMode: "normal" });
  };
  const install = (def: WorkflowDef) => { addDefinition(ctx, def, `id: ${def.id}\n`); return def; };
  const start = async (def: WorkflowDef) => startRun(ctx, { workflow: def.id, repo, brief: "B" }, spawn, deps);
  const rows = (runId: string, stepId: string) => stepsOfRun(ctx, runId).filter(s => s.stepId === stepId);
  const row = (runId: string, stepId: string) => rows(runId, stepId).sort((a, b) => b.attempt - a.attempt)[0]!;
  const finish = (taskId: string, state: TaskState = "done") => updateTask(ctx, taskId, t => {
    t.state = state;
    t.result = { status: state as "done", executor: "claude-code", model: null, files: "", report: "", backend: "direct" };
  });
  /** The run's live orchestrator turn, started by the tick. */
  const turn = async (runId: string) => {
    if (!liveTurn(ctx, runId)) await tick();
    const live = liveTurn(ctx, runId);
    if (!live) throw new Error(`no live turn: ${JSON.stringify(getRun(ctx, runId))}`);
    return live;
  };
  const grantCtx = (runId: string): Ctx => {
    const live = liveTurn(ctx, runId)!;
    const bearer = issueRunGrant(ctx, { runId, turnId: live.id, deadline: live.deadline });
    return { ...ctx, env: { ...ctx.env, PACER_ROLE: "orchestrator", PACER_RUN_GRANT: bearer, PACER_TASK_ID: live.taskId! } };
  };
  const person = (name: string, params: Record<string, unknown>) =>
    callOp(ctx, name, params, { spawnRunner: spawn, delegate });
  const agent = (c: Ctx, name: string, params: Record<string, unknown>) =>
    callOp(c, name, params, { spawnRunner: spawn, delegate });
  return { ctx, deps, spawn, repo, tick, install, start, rows, row, finish, turn, grantCtx, person, agent };
}

type World = ReturnType<typeof world>;

const brainstorm: WorkflowDef = {
  id: "t/ask-orch", version: 1, entry: "brainstorm",
  steps: {
    brainstorm: { type: "agent", role: "orchestrator", prompt: "Brainstorm {{brief}}" },
    done: { type: "end" },
  },
  edges: [{ from: "brainstorm", to: "done" }],
};

const question = { text: "Which database?", answerType: "single" as const, options: [{ value: "sqlite" }, { value: "postgres" }], blocks: "step" as const };

/** Starts the run, then has its first turn ask a question. */
async function asked(w: World, blocks: "step" | "branch" | "nothing" = "step") {
  w.install(brainstorm);
  const run = await w.start(brainstorm);
  const first = await w.turn(run.id);
  const q = await askQuestion(w.grantCtx(run.id), { ...question, blocks, stepId: "brainstorm" });
  return { run, first, q };
}

test("a blocking orchestrator question holds the step when the turn ends", async () => {
  for (const blocks of ["step", "branch"] as const) {
    const w = world();
    const { run, first } = await asked(w, blocks);
    w.finish(first.taskId!);
    await w.tick();
    expect(w.row(run.id, "brainstorm").status).toBe("waiting");
    expect(w.row(run.id, "brainstorm").error).toBeUndefined();
    // Nothing owes a turn: no retry, no failure wake, and the planner is not blocked.
    await w.tick();
    await w.tick();
    expect(liveTurn(w.ctx, run.id)).toBeNull();
    expect(openWakeups(w.ctx, run.id)).toEqual([]);
    expect(getRun(w.ctx, run.id)!.orchestratorState).toBe("idle");
    expect(getRun(w.ctx, run.id)!.status).toBe("waiting");
    expect(deriveWorkflowAttention(w.ctx).map(i => i.kind)).toEqual(["question"]);
  }
});

test("the answer resumes the held step in a new turn that carries it as data", async () => {
  const w = world();
  const { run, first, q } = await asked(w);
  w.finish(first.taskId!);
  await w.tick();
  await w.person("question.answer", { id: q.id, answer: "sqlite", expect_rev: q.rev });
  expect(w.row(run.id, "brainstorm").status).toBe("running");
  const second = await w.turn(run.id);
  expect(second.id).not.toBe(first.id);
  const prompt = readTask(w.ctx, second.taskId!)!.brief.goal;
  expect(prompt).toContain("Orchestrator step");
  expect(prompt).toMatch(/--- data \w+ answers .*brainstorm#1 ---\n[\s\S]*sqlite/);
  recordStepResult(w.ctx, second.taskId!, { ok: true });
  w.finish(second.taskId!);
  await w.tick();
  expect(getRun(w.ctx, run.id)!.status).toBe("done");
});

test("the person's note reaches the resumed turn and any later turn", async () => {
  const w = world();
  const { run, first, q } = await asked(w);
  w.finish(first.taskId!);
  await w.tick();
  await w.person("question.answer", { id: q.id, answer: "sqlite", note: "keep it in one file", expect_rev: q.rev });
  const second = await w.turn(run.id);
  const answers = () => /--- data \w+ answers [^\n]*---\n([\s\S]*?)\n--- end data/.exec(readTask(w.ctx, second.taskId!)!.brief.goal)?.[1];
  expect(answers()).toContain("keep it in one file");
});

test("an answer given before the asking turn settles still resumes the step", async () => {
  const w = world();
  const { run, first, q } = await asked(w);
  await w.person("question.answer", { id: q.id, answer: "sqlite", expect_rev: q.rev });
  w.finish(first.taskId!);
  await w.tick();
  expect(w.row(run.id, "brainstorm").status).toBe("running");
  const second = await w.turn(run.id);
  expect(second.id).not.toBe(first.id);
  recordStepResult(w.ctx, second.taskId!, { ok: true });
  w.finish(second.taskId!);
  await w.tick();
  expect(getRun(w.ctx, run.id)!.status).toBe("done");
});

test("a turn that asks twice in a row is held each time and never blocks the planner", async () => {
  const w = world();
  const { run, first, q } = await asked(w);
  w.finish(first.taskId!);
  await w.tick();
  await w.person("question.answer", { id: q.id, answer: "sqlite", expect_rev: q.rev });
  const second = await w.turn(run.id);
  await askQuestion(w.grantCtx(run.id), { ...question, text: "Which cache?", stepId: "brainstorm" });
  w.finish(second.taskId!);
  await w.tick();
  expect(w.row(run.id, "brainstorm").status).toBe("waiting");
  expect(getRun(w.ctx, run.id)!.orchestratorState).toBe("idle");
});

test("a turn that gets its answer and still reports nothing fails the step", async () => {
  const w = world();
  const { run, first, q } = await asked(w);
  w.finish(first.taskId!);
  await w.tick();
  await w.person("question.answer", { id: q.id, answer: "sqlite", expect_rev: q.rev });
  const second = await w.turn(run.id);
  w.finish(second.taskId!);
  await w.tick();
  expect(w.row(run.id, "brainstorm")).toMatchObject({ status: "failed", error: "no step result" });
});

test("a question that blocks nothing does not hold the step", async () => {
  const w = world();
  const { run, first } = await asked(w, "nothing");
  w.finish(first.taskId!);
  await w.tick();
  expect(w.row(run.id, "brainstorm")).toMatchObject({ status: "failed", error: "no step result" });
});

test("the tick resumes a held step whose answer or withdrawal landed without a resume", async () => {
  for (const status of ["answered", "withdrawn"] as const) {
    const w = world();
    const { run, first, q } = await asked(w);
    w.finish(first.taskId!);
    await w.tick();
    // As after a restart between the record and the resume: only the row changed.
    workflowDatabase(w.ctx).query("UPDATE workflow_questions SET status = ?, answer = ?, rev = rev + 1 WHERE id = ?")
      .run(status, status === "answered" ? "sqlite" : null, q.id);
    await w.tick();
    expect(w.row(run.id, "brainstorm").status).toBe("running");
    const second = await w.turn(run.id);
    recordStepResult(w.ctx, second.taskId!, { ok: true });
    w.finish(second.taskId!);
    await w.tick();
    expect(getRun(w.ctx, run.id)!.status).toBe("done");
  }
});

test("a question without --attempt binds to the step's current attempt", async () => {
  const w = world();
  w.install(brainstorm);
  const run = await w.start(brainstorm);
  const first = await w.turn(run.id);
  w.finish(first.taskId!);
  await w.tick();
  const live = getRun(w.ctx, run.id)!;
  await w.person("step.retry", { id: run.id, step: "brainstorm", expect_rev: live.rev });
  const second = await w.turn(run.id);
  const q = await askQuestion(w.grantCtx(run.id), { ...question, stepId: "brainstorm" });
  expect(q.attempt).toBe(2);
  w.finish(second.taskId!);
  await w.tick();
  expect(w.row(run.id, "brainstorm")).toMatchObject({ attempt: 2, status: "waiting" });
});

test("a choose_workflow step that asked is not retried until the answer arrives", async () => {
  const w = world();
  w.install(brainstorm);
  const router = w.install({
    id: "t/router", version: 1, entry: "pick",
    steps: { pick: { type: "choose_workflow", from: ["t/ask-orch"] }, done: { type: "end" } },
    edges: [{ from: "pick", to: "done" }],
  });
  const run = await w.start(router);
  const first = await w.turn(run.id);
  const q = await askQuestion(w.grantCtx(run.id), { ...question, stepId: "pick" });
  w.finish(first.taskId!);
  await w.tick();
  await w.tick();
  expect(liveTurn(w.ctx, run.id)).toBeNull();
  expect(getRun(w.ctx, run.id)!.orchestratorState).toBe("idle");
  await w.person("question.answer", { id: q.id, answer: "sqlite", expect_rev: q.rev });
  const second = await w.turn(run.id);
  expect(readTask(w.ctx, second.taskId!)!.brief.goal).toContain("## choose_workflow");
  await chooseWorkflow(w.ctx, { runId: run.id, stepId: "pick", workflow: "t/ask-orch", reason: "r" }, w.spawn, w.deps);
});

test("an executor that asked keeps its step running while its task needs input", async () => {
  const w = world();
  const def = w.install({
    id: "t/ask-exec", version: 1, entry: "work",
    steps: { work: { type: "agent", kind: "research", prompt: "W" }, done: { type: "end" } },
    edges: [{ from: "work", to: "done" }],
  });
  const run = await w.start(def);
  const taskId = w.row(run.id, "work").taskId!;
  updateTask(w.ctx, taskId, t => { t.state = "running"; });
  await askQuestion({ ...w.ctx, env: { ...w.ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: taskId } }, question);
  updateTask(w.ctx, taskId, t => { t.state = "needs_input"; });
  await w.tick();
  expect(w.row(run.id, "work").status).toBe("running");
});

test("a step result is refused while the step's own blocking question is open", async () => {
  for (const blocks of ["step", "branch"] as const) {
    const w = world();
    const { run, first, q } = await asked(w, blocks);
    await expect(w.agent(w.grantCtx(run.id), "step.result", { result: { ok: true } }))
      .rejects.toMatchObject({ code: "conflict", message: expect.stringContaining("blocking question") });
    expect(w.row(run.id, "brainstorm").result).toBeUndefined();
    // Ending the turn then holds the step; the answer resumes it and the result is accepted.
    w.finish(first.taskId!);
    await w.tick();
    expect(w.row(run.id, "brainstorm").status).toBe("waiting");
    await w.person("question.answer", { id: q.id, answer: "sqlite", expect_rev: q.rev });
    const second = await w.turn(run.id);
    await w.agent(w.grantCtx(run.id), "step.result", { result: { ok: true } });
    w.finish(second.taskId!);
    await w.tick();
    expect(getRun(w.ctx, run.id)!.status).toBe("done");
  }
});

test("a question that blocks nothing does not refuse the step result", async () => {
  const w = world();
  const { run } = await asked(w, "nothing");
  await w.agent(w.grantCtx(run.id), "step.result", { result: { ok: true } });
  expect(w.row(run.id, "brainstorm").result).toEqual({ ok: true });
});

test("an executor's open blocking question cannot be passed by a result: its task waits for input", async () => {
  const w = world();
  const def = w.install({
    id: "t/ask-exec-result", version: 1, entry: "work",
    steps: { work: { type: "agent", kind: "research", prompt: "W" }, done: { type: "end" } },
    edges: [{ from: "work", to: "done" }],
  });
  const run = await w.start(def);
  const taskId = w.row(run.id, "work").taskId!;
  updateTask(w.ctx, taskId, t => { t.state = "running"; });
  await askQuestion({ ...w.ctx, env: { ...w.ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: taskId } }, question);
  recordStepResult(w.ctx, taskId, { ok: true });
  updateTask(w.ctx, taskId, t => { t.state = "needs_input"; });
  await w.tick();
  expect(w.row(run.id, "work").status).toBe("running");
  expect(getRun(w.ctx, run.id)!.status).not.toBe("done");
});

test("a run grant cannot answer the step's own question past the planner's open blocking question; the person can", async () => {
  const w = world();
  const def = w.install({
    id: "t/ask-human", version: 1, entry: "sign",
    steps: { sign: { type: "human", decision: "auto", question: { text: "Sign?", kind: "approve_revise" } }, done: { type: "end" } },
    edges: [{ from: "sign", to: "done" }],
  });
  const run = await w.start(def);
  await w.person("run.set_auto", { id: run.id, auto: true, expect_rev: getRun(w.ctx, run.id)!.rev });
  await w.turn(run.id);
  const own = listQuestions(w.ctx, run.id, "open").find(q => q.askerKind === "human_step")!;
  expect(own.answerer).toBe("orchestrator");
  const asked = await askQuestion(w.grantCtx(run.id), { ...question, stepId: "sign" });
  await expect(w.agent(w.grantCtx(run.id), "question.answer", { id: own.id, answer: "approve", expect_rev: own.rev }))
    .rejects.toMatchObject({ code: "conflict", message: expect.stringContaining("blocking question") });
  expect(w.row(run.id, "sign").status).toBe("waiting");
  expect(getQuestion(w.ctx, asked.id)!.status).toBe("open");
  const now = getQuestion(w.ctx, own.id)!;
  await w.person("question.answer", { id: own.id, answer: "approve", expect_rev: now.rev });
  expect(getRun(w.ctx, run.id)!.status).toBe("done");
});

test("choosing a workflow is refused while the planner's blocking question on that step is open", async () => {
  const w = world();
  w.install(brainstorm);
  const router = w.install({
    id: "t/router-ask", version: 1, entry: "pick",
    steps: { pick: { type: "choose_workflow", from: ["t/ask-orch"] }, done: { type: "end" } },
    edges: [{ from: "pick", to: "done" }],
  });
  const run = await w.start(router);
  await w.turn(run.id);
  await askQuestion(w.grantCtx(run.id), { ...question, stepId: "pick" });
  await expect(w.agent(w.grantCtx(run.id), "run.choose", { id: run.id, step: "pick", workflow: "t/ask-orch", reason: "r" }))
    .rejects.toMatchObject({ code: "conflict", message: expect.stringContaining("blocking question") });
  expect(w.row(run.id, "pick").result).toBeUndefined();
});

const plain: WorkflowDef = {
  id: "t/plain", version: 1, entry: "work",
  steps: { work: { type: "agent", kind: "research", prompt: "W" }, done: { type: "end" } },
  edges: [{ from: "work", to: "done" }],
};

async function failedStep(w: World) {
  w.install(plain);
  const run = await w.start(plain);
  w.finish(w.row(run.id, "work").taskId!, "failed");
  await w.tick(1);
  expect(w.row(run.id, "work").status).toBe("failed");
  return getRun(w.ctx, run.id)!;
}

test("a person retries a failed step with the run's rev", async () => {
  const w = world();
  const run = await failedStep(w);
  await expect(w.person("step.retry", { id: run.id, step: "work" })).rejects.toMatchObject({ code: "invalid_input" });
  await expect(w.person("step.retry", { id: run.id, step: "work", expect_rev: run.rev - 1 })).rejects.toMatchObject({ code: "conflict" });
  expect(w.rows(run.id, "work")).toHaveLength(1);
  await w.person("step.retry", { id: run.id, step: "work", expect_rev: run.rev });
  expect(w.row(run.id, "work")).toMatchObject({ attempt: 2, status: "running" });
  expect(workflowDatabase(w.ctx).query("SELECT actor, kind FROM workflow_decisions WHERE run_id = ?").all(run.id))
    .toEqual([{ actor: "person", kind: "retry" }]);
});

test("two people retrying with one rev start one new attempt", async () => {
  const w = world();
  const run = await failedStep(w);
  const both = await Promise.allSettled([1, 2].map(() =>
    w.person("step.retry", { id: run.id, step: "work", expect_rev: run.rev })));
  expect(both.map(r => r.status).sort()).toEqual(["fulfilled", "rejected"]);
  expect(w.rows(run.id, "work")).toHaveLength(2);
});

test("a person skips a failed step and the run advances", async () => {
  const w = world();
  const run = await failedStep(w);
  await w.person("step.skip", { id: run.id, step: "work", expect_rev: run.rev });
  expect(getRun(w.ctx, run.id)!.status).toBe("done");
});

test("executors, scoped grants and a foreign run grant cannot retry or skip", async () => {
  const w = world();
  const run = await failedStep(w);
  const taskId = w.row(run.id, "work").taskId!;
  w.install(brainstorm);
  const other = await w.start(brainstorm);
  await w.turn(other.id);
  const foreign = w.grantCtx(other.id);
  const callers: Ctx[] = [
    { ...w.ctx, env: { ...w.ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: taskId } },
    { ...w.ctx, env: { ...w.ctx.env, PACER_TASK_ID: taskId, PACER_ROLE: "executor", PACER_WORK_GRANT: `pwg_${"0".repeat(64)}` } },
    { ...w.ctx, env: { ...w.ctx.env, PACER_ASSISTANT_GRANT: `pag_${"0".repeat(64)}` } },
    { ...w.ctx, env: { ...w.ctx.env, PACER_ROLE: "orchestrator" } },
    { ...w.ctx, env: { ...w.ctx.env, PACER_ROLE: "orchestrator", PACER_RUN_GRANT: `prg_${"0".repeat(64)}` } },
    foreign,
  ];
  for (const caller of callers) {
    for (const name of ["step.retry", "step.skip"]) {
      await expect(w.agent(caller, name, { id: run.id, step: "work", expect_rev: getRun(w.ctx, run.id)!.rev }))
        .rejects.toMatchObject({ code: "not_allowed" });
    }
  }
  expect(w.rows(run.id, "work")).toHaveLength(1);
});

test("a person retries a rejected fan-out branch without restarting the others", async () => {
  const w = world();
  const def = w.install({
    id: "t/fan", version: 1, entry: "review",
    steps: {
      review: { type: "fanout", branches: ["a", "b"], each: { type: "agent", kind: "research", prompt: "R" }, join: "all" },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const run = await w.start(def);
  const branch = (name: string) => w.rows(run.id, "review").filter(s => s.branch === name).sort((x, y) => y.attempt - x.attempt)[0]!;
  const a = branch("a");
  updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: a.attempt, branch: "a" }, { status: "failed", error: "review rejected" });
  const live = getRun(w.ctx, run.id)!;
  const out = await stepCmd(["retry", run.id, "review"], w.ctx, { spawnRunner: w.spawn, delegate: w.deps.delegate });
  expect(out).toMatchObject({ code: 0 });
  expect(branch("a")).toMatchObject({ attempt: a.attempt + 1, status: "running" });
  expect(w.rows(run.id, "review").filter(s => s.branch === "b")).toHaveLength(1);
  expect(getRun(w.ctx, run.id)!.rev).toBeGreaterThan(live.rev);
});

test("Skip and Retry on the second of two rejected branches name and act on that branch", async () => {
  const w = world();
  const def = w.install({
    id: "t/two-fail", version: 1, entry: "review",
    steps: {
      review: { type: "fanout", branches: ["a", "b"], each: { type: "agent", kind: "research", prompt: "R" }, join: "all" },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const run = await w.start(def);
  for (const name of ["a", "b"] as const) {
    updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: 1, branch: name }, {
      status: "failed", error: "review rejected", endedAt: w.ctx.now,
    });
  }
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { status: "waiting", orchestratorState: "idle" });
  const items = deriveWorkflowAttention(w.ctx).filter(i => i.id.startsWith("step_failed:"));
  expect(items.map(i => i.id).sort()).toEqual([
    `step_failed:${run.id}:review#1/a`,
    `step_failed:${run.id}:review#1/b`,
  ].sort());
  const second = items.find(i => i.id.endsWith("/b"))!;
  for (const action of second.actions) {
    expect(action.params).toMatchObject({ id: run.id, step: "review", branch: "b" });
  }
  expect(second.actions.find(a => a.op === "step.skip")!.confirm).toContain("review/b");

  await expect(w.person("step.skip", { id: run.id, step: "review", expect_rev: getRun(w.ctx, run.id)!.rev }))
    .rejects.toMatchObject({ code: "invalid_input" });
  await expect(w.person("step.skip", { id: run.id, step: "review", expect_rev: getRun(w.ctx, run.id)!.rev }))
    .rejects.toThrow(/branch/);

  const skip = second.actions.find(a => a.op === "step.skip")!;
  await w.person(skip.op, skip.params as Record<string, unknown>);
  expect(w.rows(run.id, "review").find(s => s.branch === "b" && s.attempt === 1)).toMatchObject({
    status: "done", result: { skipped: true },
  });
  expect(w.rows(run.id, "review").find(s => s.branch === "a" && s.attempt === 1)!.status).toBe("failed");

  // Retry the second branch of a fresh pair.
  const w2 = world();
  const def2 = w2.install(def);
  const run2 = await w2.start(def2);
  for (const name of ["a", "b"] as const) {
    updateStep(w2.ctx, { runId: run2.id, stepId: "review", attempt: 1, branch: name }, {
      status: "failed", error: "review rejected", endedAt: w2.ctx.now,
    });
  }
  updateRun(w2.ctx, run2.id, getRun(w2.ctx, run2.id)!.rev, { status: "waiting", orchestratorState: "idle" });
  const retry = deriveWorkflowAttention(w2.ctx).find(i => i.id.endsWith("/b"))!
    .actions.find(a => a.op === "step.retry")!;
  await w2.person(retry.op, retry.params as Record<string, unknown>);
  expect(w2.rows(run2.id, "review").find(s => s.branch === "b" && s.attempt === 2)).toMatchObject({
    status: "running",
  });
  expect(w2.rows(run2.id, "review").find(s => s.branch === "a" && s.attempt === 1)!.status).toBe("failed");

  const shown = await runCmd(["show", run2.id], w2.ctx, {});
  expect(shown.out).toContain(`pacer step retry ${run2.id} review --branch a`);
  const cli = await stepCmd(["retry", run2.id, "review", "--branch", "a"], w2.ctx, {
    spawnRunner: w2.spawn, delegate: w2.deps.delegate,
  });
  expect(cli).toMatchObject({ code: 0 });
  const retriedA = w2.rows(run2.id, "review")
    .filter(s => s.branch === "a")
    .sort((x, y) => y.attempt - x.attempt)[0]!;
  expect(retriedA.attempt).toBeGreaterThan(1);
  expect(retriedA.status).toBe("running");
});

test("planner generate prompt shell-quotes the run id and step id in submit-graph", async () => {
  const w = world();
  const def = w.install({
    id: "t/gen-quote", version: 1, entry: "plan",
    steps: {
      plan: {
        type: "generate", prompt: "P",
        limits: { step_types: ["agent"], max_steps: 4, kinds: ["research"] },
      },
      done: { type: "end" },
    },
    edges: [{ from: "plan", to: "done" }],
  });
  const run = await w.start(def);
  // Ensure the generate step is the open work the prompt names.
  const row = w.row(run.id, "plan");
  expect(row.status).toBe("waiting");
  const prompt = buildTurnPrompt(w.ctx, getRun(w.ctx, run.id)!, [], def, w.rows(run.id, "plan"));
  expect(prompt).toContain(
    `pacer run submit-graph --file <path> --id ${shq(run.id)} --step ${shq("plan")}`,
  );
});

test("pacer run show shell-quotes hostile branch names in suggested retry and skip commands", async () => {
  const hostile = [
    "sp ace",
    "it's",
    "$(echo hi)",
    "`echo hi`",
    "a;rm",
    "-leading",
  ];
  const w = world();
  const def = w.install({
    id: "t/hostile-branch", version: 1, entry: "review",
    steps: {
      review: { type: "fanout", branches: hostile, each: { type: "agent", kind: "research", prompt: "R" }, join: "all" },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const run = await w.start(def);
  for (const name of hostile) {
    updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: 1, branch: name }, {
      status: "failed", error: "review rejected", endedAt: w.ctx.now,
    });
  }
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { status: "waiting", orchestratorState: "idle" });
  const shown = await runCmd(["show", run.id], w.ctx, {});
  expect(shown.code).toBe(0);
  for (const name of hostile) {
    const retry = shellCommand(["pacer", "step", "retry", run.id, "review", "--branch", name]);
    const skip = shellCommand(["pacer", "step", "skip", run.id, "review", "--branch", name]);
    expect(shown.out).toContain(retry);
    expect(shown.out).toContain(skip);
    // Unquoted metacharacters must not appear as a bare --branch value.
    if (shq(name) !== name) {
      expect(shown.out).not.toContain(`--branch ${name}`);
    }
    // Pasting the quoted value into a shell must keep the literal branch name.
    const roundTrip = Bun.spawnSync(["/bin/sh", "-c", `printf %s ${shq(name)}`]);
    expect(roundTrip.exitCode).toBe(0);
    expect(roundTrip.stdout.toString()).toBe(name);
  }
});

test("run show lists retry+skip for ordinary and held failures while the join waits", async () => {
  const w = world();
  const def = w.install({
    id: "t/mixed-fail", version: 1, entry: "review",
    steps: {
      review: { type: "fanout", branches: ["a", "b", "c"], each: { type: "agent", kind: "research", prompt: "R" }, join: "any" },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const run = await w.start(def);
  updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: 1, branch: "a" }, {
    status: "failed", error: "executor error: boom", endedAt: w.ctx.now,
  });
  updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: 1, branch: "b" }, {
    status: "failed", error: "review rejected", endedAt: w.ctx.now,
  });
  // c stays running
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { status: "waiting", orchestratorState: "idle" });
  const items = deriveWorkflowAttention(w.ctx).filter(i => i.id.startsWith("step_failed:"));
  expect(items.map(i => i.id).sort()).toEqual([
    `step_failed:${run.id}:review#1/a`,
    `step_failed:${run.id}:review#1/b`,
  ].sort());
  const ordinary = items.find(i => i.id.endsWith("/a"))!;
  expect(ordinary.actions.map(a => a.op)).toEqual(["step.retry", "step.skip"]);
  const ordinarySkip = ordinary.actions.find(a => a.op === "step.skip")!;
  expect(ordinarySkip.label).toBe("Dismiss failure");
  expect(ordinarySkip.confirm).toMatch(/stays failed/i);
  expect(ordinarySkip.confirm).toMatch(/no longer be retried|can no longer be retried/i);
  expect(ordinarySkip.confirm).toMatch(/no other branch succeeds|run fails/i);
  expect(ordinarySkip.confirm).not.toMatch(/wake clears|join is unchanged/i);
  expect(ordinary.detail).toMatch(/dismiss/i);
  expect(ordinary.detail).toMatch(/If dismissed,/i);
  expect(ordinary.detail).not.toMatch(/wake clears/i);
  expect(ordinary.detail).toMatch(/Boom\.|Executor error/i);
  const held = items.find(i => i.id.endsWith("/b"))!;
  expect(held.actions.map(a => a.op)).toEqual(["step.retry", "step.skip"]);
  expect(held.actions.find(a => a.op === "step.skip")!.confirm).toMatch(/continues as if it had finished/);
  const shown = await runCmd(["show", run.id], w.ctx, {});
  expect(shown.code).toBe(0);
  expect(shown.out).toContain(`pacer step retry ${run.id} review --branch a`);
  expect(shown.out).toContain(`pacer step skip ${run.id} review --branch a`);
  expect(shown.out).toMatch(/dismiss/i);
  expect(shown.out).toContain(`pacer step retry ${run.id} review --branch b`);
  expect(shown.out).toContain(`pacer step skip ${run.id} review --branch b`);

  const skipped = await stepCmd(
    ["skip", run.id, "review", "--branch", "a"],
    w.ctx,
    { spawnRunner: w.spawn, delegate: w.deps.delegate },
  );
  expect(skipped.code).toBe(0);
  expect(skipped.out).toMatch(/Failure dismissed.*review\/a/i);
  expect(skipped.out).not.toMatch(/\bskip review\/a\b/);
  const { listDecisions } = await import("../src/workflow/store");
  const decisions = listDecisions(w.ctx, run.id);
  const dismiss = decisions.find(d => d.kind === "dismiss");
  expect(dismiss).toBeTruthy();
  expect(dismiss!.choice).toMatch(/review\/a/);

  // Without --branch, the engine-chosen row still drives CLI text, decision, and op result.
  const alone = world();
  const aloneDef = alone.install({
    id: "t/dismiss-no-branch", version: 1, entry: "review",
    steps: {
      review: { type: "fanout", branches: ["a", "b"], each: { type: "agent", kind: "research", prompt: "R" }, join: "all" },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const aloneRun = await alone.start(aloneDef);
  updateStep(alone.ctx, { runId: aloneRun.id, stepId: "review", attempt: 1, branch: "a" }, {
    status: "failed", error: "executor error: boom", endedAt: alone.ctx.now,
  });
  updateRun(alone.ctx, aloneRun.id, getRun(alone.ctx, aloneRun.id)!.rev, { status: "waiting", orchestratorState: "idle" });
  const viaOp = await alone.person("step.skip", {
    id: aloneRun.id, step: "review", expect_rev: getRun(alone.ctx, aloneRun.id)!.rev,
  }) as { id: string; action?: { mode: string; step: string; branch?: string; attempt: number } };
  expect(viaOp.action).toEqual({ mode: "dismiss", step: "review", branch: "a", attempt: 1 });
  expect(listDecisions(alone.ctx, aloneRun.id).find(d => d.kind === "dismiss")?.choice).toBe("review/a");

  const aloneCli = world();
  const aloneCliDef = aloneCli.install(aloneDef);
  const aloneCliRun = await aloneCli.start(aloneCliDef);
  updateStep(aloneCli.ctx, { runId: aloneCliRun.id, stepId: "review", attempt: 1, branch: "b" }, {
    status: "failed", error: "boom", endedAt: aloneCli.ctx.now,
  });
  updateRun(aloneCli.ctx, aloneCliRun.id, getRun(aloneCli.ctx, aloneCliRun.id)!.rev, {
    status: "waiting", orchestratorState: "idle",
  });
  const cliOut = await stepCmd(
    ["skip", aloneCliRun.id, "review"],
    aloneCli.ctx,
    { spawnRunner: aloneCli.spawn, delegate: aloneCli.deps.delegate },
  );
  expect(cliOut.code).toBe(0);
  expect(cliOut.out).toMatch(/Failure dismissed.*review\/b/i);
  expect(cliOut.out).not.toMatch(/\bskip review\b/);
  expect(listDecisions(aloneCli.ctx, aloneCliRun.id).find(d => d.kind === "dismiss")?.choice).toBe("review/b");
});

test("ordinary dismiss confirm for quorum names how many branches must succeed", async () => {
  const w = world();
  const def = w.install({
    id: "t/quorum-dismiss-copy", version: 1, entry: "review",
    steps: {
      review: {
        type: "fanout", branches: ["a", "b", "c"],
        each: { type: "agent", kind: "research", prompt: "R" },
        join: { quorum: 2 },
      },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const run = await w.start(def);
  updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: 1, branch: "a" }, {
    status: "failed", error: "boom", endedAt: w.ctx.now,
  });
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { status: "waiting", orchestratorState: "idle" });
  const item = deriveWorkflowAttention(w.ctx).find(i => i.id.endsWith("/a"))!;
  const confirm = item.actions.find(a => a.op === "step.skip")!.confirm!;
  expect(confirm).toContain("At least 2 branches must succeed, or the run fails.");
  expect(confirm).not.toMatch(/still needs its successes/i);
  expect(confirm).not.toMatch(/wake clears|join is unchanged/i);
  expect(item.detail).toMatch(/If dismissed,/i);
  expect(item.detail).not.toMatch(/Skip or dismiss/i);
});

test("ordinary dismiss confirm for quorum 1 uses singular branch", async () => {
  const w = world();
  const def = w.install({
    id: "t/quorum1-dismiss-copy", version: 1, entry: "review",
    steps: {
      review: {
        type: "fanout", branches: ["a", "b"],
        each: { type: "agent", kind: "research", prompt: "R" },
        join: { quorum: 1 },
      },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const run = await w.start(def);
  updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: 1, branch: "a" }, {
    status: "failed", error: "boom", endedAt: w.ctx.now,
  });
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { status: "waiting", orchestratorState: "idle" });
  const item = deriveWorkflowAttention(w.ctx).find(i => i.id.endsWith("/a"))!;
  const confirm = item.actions.find(a => a.op === "step.skip")!.confirm!;
  expect(confirm).toContain("At least 1 branch must succeed, or the run fails.");
  expect(confirm).not.toContain("At least 1 branches must succeed");
});

test("ordinary dismiss confirm for join all does not say every other branch", async () => {
  const w = world();
  const def = w.install({
    id: "t/all-dismiss-copy", version: 1, entry: "review",
    steps: {
      review: {
        type: "fanout", branches: ["a", "b"],
        each: { type: "agent", kind: "research", prompt: "R" },
        join: "all",
      },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const run = await w.start(def);
  updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: 1, branch: "a" }, {
    status: "failed", error: "boom", endedAt: w.ctx.now,
  });
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { status: "waiting", orchestratorState: "idle" });
  const item = deriveWorkflowAttention(w.ctx).find(i => i.id.endsWith("/a"))!;
  const confirm = item.actions.find(a => a.op === "step.skip")!.confirm!;
  expect(confirm).toContain("All branches must succeed, or the run fails.");
  expect(confirm).not.toMatch(/Every other branch must still succeed/i);
});

test("child fan-out dismiss confirm uses the child's join, not the root's", async () => {
  const { startRun } = await import("../src/workflow/engine");
  const w = world();
  const rootDef = w.install({
    id: "t/root-any", version: 1, entry: "pick",
    steps: {
      pick: { type: "agent", kind: "research", prompt: "P" },
      done: { type: "end" },
    },
    edges: [{ from: "pick", to: "done" }],
  });
  const childDef = w.install({
    id: "t/child-quorum", version: 1, entry: "review",
    steps: {
      review: {
        type: "fanout", branches: ["a", "b", "c"],
        each: { type: "agent", kind: "research", prompt: "R" },
        join: { quorum: 2 },
      },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const root = await w.start(rootDef);
  const child = await startRun(w.ctx, {
    workflow: childDef.id, repo: w.repo, brief: "child",
  }, w.spawn, w.deps, { parentRunId: root.id, parentStep: "pick" });
  updateStep(w.ctx, { runId: child.id, stepId: "review", attempt: 1, branch: "a" }, {
    status: "failed", error: "boom", endedAt: w.ctx.now,
  });
  updateRun(w.ctx, child.id, getRun(w.ctx, child.id)!.rev, { status: "waiting", orchestratorState: "idle" });
  const item = deriveWorkflowAttention(w.ctx).find(i => i.id.includes(child.id) && i.id.endsWith("/a"))!;
  const confirm = item.actions.find(a => a.op === "step.skip")!.confirm!;
  expect(confirm).toContain("At least 2 branches must succeed, or the run fails.");
  expect(confirm).not.toMatch(/no other branch succeeds/i);
});

test("after dismiss with a sibling still running, waits_on is executors not you", async () => {
  const { composeSnapshotRuns } = await import("../src/api/read-model/runs");
  const { attentionStatus, runBlocked } = await import("../src/view-model/words");
  const { runWaitsOn, runPersonNote } = await import("../src/view-model/run-gate");
  const { waitsOnLabel } = await import("../src/view-model/runs");
  const w = world();
  const def = w.install({
    id: "t/dismiss-waits", version: 1, entry: "review",
    steps: {
      review: {
        type: "fanout", branches: ["a", "b"],
        each: { type: "agent", kind: "research", prompt: "R" },
        join: "any",
      },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const run = await w.start(def);
  updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: 1, branch: "a" }, {
    status: "failed", error: "boom", endedAt: w.ctx.now,
  });
  // Sibling b stays running with its delegated task from start.
  expect(stepsOfRun(w.ctx, run.id).some(s => s.branch === "b" && s.status === "running" && s.taskId)).toBe(true);
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { status: "running", orchestratorState: "idle" });
  const before = deriveWorkflowAttention(w.ctx).find(i => i.id.endsWith("/a"));
  expect(before).toBeTruthy();
  expect(composeSnapshotRuns(w.ctx).find(r => r.id === run.id)!.waits_on).toBe("you");

  await w.person("step.skip", {
    id: run.id, step: "review", branch: "a", expect_rev: getRun(w.ctx, run.id)!.rev,
  });

  const snap = composeSnapshotRuns(w.ctx).find(r => r.id === run.id)!;
  expect(snap.waits_on).toBe("executors");
  const attention = deriveWorkflowAttention(w.ctx);
  expect(attention.some(i => i.id.includes(`${run.id}:review`) && i.id.endsWith("/a"))).toBe(false);
  expect(attention.some(i => i.id.startsWith(`step_failed:${run.id}:`))).toBe(false);
  expect(runWaitsOn({ id: run.id, status: "running", waitsOn: snap.waits_on }, attention)).toBe("executors");
  expect(waitsOnLabel(snap.waits_on)).toBe("Executors");
  expect(runPersonNote(run.id, attention, snap.waits_on)).toBe("Nothing waits on you");
  expect(attention.every(i => attentionStatus(i).label !== runBlocked.label || i.run?.id !== run.id)).toBe(true);
});

test("retries spent on an ordinary fan-out failure offer only dismiss wording", async () => {
  const w = world();
  const def = w.install({
    id: "t/cap-dismiss-copy", version: 1, entry: "review",
    steps: {
      review: {
        type: "fanout", branches: ["a", "b"],
        each: { type: "agent", kind: "research", prompt: "R" },
        join: "any",
      },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const run = await w.start(def);
  const { MAX_STEP_RETRIES } = await import("../src/workflow/retries");
  const { retryFailedStep } = await import("../src/workflow/engine");
  for (let i = 0; i < MAX_STEP_RETRIES; i++) {
    const cur = stepsOfRun(w.ctx, run.id)
      .filter(s => s.stepId === "review" && s.branch === "a")
      .sort((a, b) => b.attempt - a.attempt)[0]!;
    updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: cur.attempt, branch: "a" }, {
      status: "failed", error: "boom", endedAt: w.ctx.now,
    });
    updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { status: "waiting", orchestratorState: "idle" });
    await retryFailedStep(w.ctx, { runId: run.id, stepId: "review", branch: "a" }, undefined, w.deps);
  }
  const latest = stepsOfRun(w.ctx, run.id)
    .filter(s => s.stepId === "review" && s.branch === "a")
    .sort((a, b) => b.attempt - a.attempt)[0]!;
  updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: latest.attempt, branch: "a" }, {
    status: "failed", error: "boom", endedAt: w.ctx.now,
  });
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { status: "waiting", orchestratorState: "idle" });
  const item = deriveWorkflowAttention(w.ctx).find(i => i.id.includes("/a"))!;
  expect(item.actions.map(a => a.op)).toEqual(["step.skip"]);
  expect(item.detail).toMatch(/Dismiss it/i);
  expect(item.detail).not.toMatch(/Skip or dismiss/i);
});

test("run show omits retry/skip commands when sanitising would change a branch argument", async () => {
  const spoof = "a\rb";
  const zw = "a\u200Bb";
  const w = world();
  const def = w.install({
    id: "t/sanitize-branch", version: 1, entry: "review",
    steps: {
      review: { type: "fanout", branches: [spoof, zw], each: { type: "agent", kind: "research", prompt: "R" }, join: "all" },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const run = await w.start(def);
  for (const name of [spoof, zw]) {
    updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: 1, branch: name }, {
      status: "failed", error: "review rejected", endedAt: w.ctx.now,
    });
  }
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { status: "waiting", orchestratorState: "idle" });
  const shown = await runCmd(["show", run.id], w.ctx, {});
  expect(shown.code).toBe(0);
  // Must not print a command whose --branch would collapse to another name.
  expect(shown.out).not.toContain(`--branch ab`);
  expect(shown.out).not.toContain(shellCommand(["pacer", "step", "retry", run.id, "review", "--branch", "ab"]));
  expect(shown.out).not.toContain(shellCommand(["pacer", "step", "retry", run.id, "review", "--branch", spoof]));
  expect(shown.out).not.toContain(shellCommand(["pacer", "step", "skip", run.id, "review", "--branch", zw]));
  expect(shown.out).toMatch(/omitted|cannot print|sanitis/i);
});

test("run show keeps a branch label with a newline on one line", async () => {
  const name = "a\nb";
  const w = world();
  const def = w.install({
    id: "t/nl-branch", version: 1, entry: "review",
    steps: {
      review: { type: "fanout", branches: [name], each: { type: "agent", kind: "research", prompt: "R" }, join: "all" },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const run = await w.start(def);
  updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: 1, branch: name }, {
    status: "failed", error: "review rejected", endedAt: w.ctx.now,
  });
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { status: "waiting", orchestratorState: "idle" });
  const shown = await runCmd(["show", run.id], w.ctx, {});
  expect(shown.code).toBe(0);
  // The unquoted label must not forge a separate line that looks like another command.
  expect(shown.out.split("\n").some(line => /^b:/.test(line) || line === "b")).toBe(false);
  const failedLines = shown.out.split("\n").filter(line => line.includes("failed step"));
  expect(failedLines.length).toBeGreaterThanOrEqual(1);
  for (const line of failedLines) {
    expect(line).not.toMatch(/\n/);
  }
});

/** A waiting fan-out run with branch `a` rejected, and a live planner turn. */
async function rejectedBranch() {
  const w = world();
  const def = w.install({
    id: "t/race", version: 1, entry: "review",
    steps: {
      review: { type: "fanout", branches: ["a", "b"], each: { type: "agent", kind: "research", prompt: "R" }, join: "all" },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const run = await w.start(def);
  updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: 1, branch: "a" }, { status: "failed", error: "review rejected" });
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { status: "waiting" });
  enqueueWakeup(w.ctx, { runId: run.id, cause: "message", ref: "m1", byPerson: true });
  await w.turn(run.id);
  const planner = w.grantCtx(run.id);
  const person = (name: "step.retry" | "step.skip") =>
    w.person(name, { id: run.id, step: "review", expect_rev: getRun(w.ctx, run.id)!.rev });
  const a = () => w.rows(run.id, "review").filter(s => s.branch === "a")
    .sort((x, y) => x.attempt - y.attempt).map(s => `${s.attempt} ${s.status}`);
  const items = () => deriveWorkflowAttention(w.ctx).filter(i => i.id.startsWith("step_failed:"));
  return { w, run, planner, person, a, items };
}

test("a second retry while the first publishes starts nothing, and no item offers it", async () => {
  const { person, a, items } = await rejectedBranch();
  const first = person("step.retry");
  await Promise.resolve();
  expect(items()).toEqual([]);
  const second = person("step.retry");
  await expect(second).rejects.toMatchObject({ code: "conflict" });
  await first;
  expect(a()).toEqual(["1 failed", "2 running"]);
});

test("a person and the planner retrying one rejected branch start it once", async () => {
  const { w, run, planner, person, a } = await rejectedBranch();
  const both = await Promise.allSettled([
    person("step.retry"), w.agent(planner, "step.retry", { id: run.id, step: "review" }),
  ]);
  expect(both.map(r => r.status).sort()).toEqual(["fulfilled", "rejected"]);
  expect(a()).toEqual(["1 failed", "2 running"]);
});

test("a rejected branch is either retried or skipped, never both", async () => {
  for (const retryFirst of [true, false]) {
    const { w, run, planner, person, a } = await rejectedBranch();
    const retry = () => person("step.retry");
    const skip = () => w.agent(planner, "step.skip", { id: run.id, step: "review" });
    const both = await Promise.allSettled(retryFirst ? [retry(), skip()] : [skip(), retry()]);
    expect(both.map(r => r.status).sort()).toEqual(["fulfilled", "rejected"]);
    expect([["1 failed", "2 running"], ["1 done"]]).toContainEqual(a());
  }
});

test("a retry whose delegation throws leaves a row the tick delegates again", async () => {
  const { w, run, a } = await rejectedBranch();
  await expect(callOp(w.ctx, "step.retry", { id: run.id, step: "review", expect_rev: getRun(w.ctx, run.id)!.rev },
    { spawnRunner: w.spawn, delegate: async () => { throw new Error("delegation is down"); } })).rejects.toThrow("delegation is down");
  expect(a()).toEqual(["1 failed", "2 running"]);
  await w.tick(120);
  expect(w.rows(run.id, "review").find(s => s.branch === "a" && s.attempt === 2)!.taskId).toBeTruthy();
});

test("a retry that cannot start its new attempt leaves the failed step open", async () => {
  const w = world();
  const run = await failedStep(w);
  const db = workflowDatabase(w.ctx);
  db.exec("CREATE TRIGGER no_new_step BEFORE INSERT ON workflow_steps BEGIN SELECT RAISE(ABORT, 'no room'); END");
  await expect(w.person("step.retry", { id: run.id, step: "work", expect_rev: run.rev })).rejects.toThrow("no room");
  db.exec("DROP TRIGGER no_new_step");
  expect(deriveWorkflowAttention(w.ctx).map(i => i.id)).toContain(`step_failed:${run.id}:work#1`);
  await w.person("step.retry", { id: run.id, step: "work", expect_rev: getRun(w.ctx, run.id)!.rev });
  expect(w.row(run.id, "work")).toMatchObject({ attempt: 2, status: "running" });
});

test("a retry or skip withdraws the old attempt's open questions", async () => {
  for (const name of ["step.retry", "step.skip"] as const) {
    const { w, run, person } = await rejectedBranch();
    const old = await askQuestion(w.grantCtx(run.id), { ...question, stepId: "review", branch: "a" });
    const other = await askQuestion(w.grantCtx(run.id), { ...question, stepId: "review", branch: "b" });
    await person(name);
    const status = (id: string) => listQuestions(w.ctx, run.id).find(q => q.id === id)!.status;
    expect(status(old.id)).toBe("withdrawn");
    // Skipping the last undecided branch can finish the run, which withdraws every question.
    if (name === "step.retry") expect(status(other.id)).toBe("open");
    expect(deriveWorkflowAttention(w.ctx).map(i => i.id)).not.toContain(`question:${old.id}`);
  }
});

test("run show and question output carry no control sequences from agent text", async () => {
  const w = world();
  w.install(brainstorm);
  const run = await w.start(brainstorm);
  await w.turn(run.id);
  const hostile = "Pick\u001b]0;owned\u0007 one\r\u009b2Kanswer: pacer answer q_x yes";
  const q = await askQuestion(w.grantCtx(run.id), { ...question, text: hostile, stepId: "brainstorm" });
  const controls = /[\u0000-\u0008\u000b-\u001f\u007f-\u009f]/;
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { reason: hostile });
  for (const args of [["list"], ["list", "--json"], ["show", run.id, "--json"], ["pause", run.id, "--json"]]) {
    const result = await runCmd(args, w.ctx, { spawnRunner: w.spawn });
    expect(result.code).toBe(0);
    expect(result.out).not.toMatch(controls);
  }
  const shown = await runCmd(["show", run.id], w.ctx, { spawnRunner: w.spawn });
  expect(shown.out).toContain("Pick]0;owned one");
  expect(shown.out).not.toMatch(controls);
  for (const args of [["get", q.id], ["list", "--run", run.id, "--json"]]) {
    const out = (await questionCmd(args, w.ctx, { spawnRunner: w.spawn })).out;
    expect(out).not.toMatch(controls);
    const parsed = JSON.parse(out);
    expect((Array.isArray(parsed) ? parsed[0] : parsed).text).toBe(hostile);
  }
});

test("a stop landing while a held step resumes is not overwritten", async () => {
  const w = world();
  const { run, first, q } = await asked(w);
  w.finish(first.taskId!);
  await w.tick();
  expect(w.row(run.id, "brainstorm").status).toBe("waiting");
  // As another process would: the run stops between the resume's checks and its write.
  workflowDatabase(w.ctx).exec(`CREATE TRIGGER stop_meanwhile AFTER UPDATE ON tasks WHEN NEW.state = 'queued' BEGIN
    UPDATE workflow_runs SET status = 'stopped'; UPDATE workflow_steps SET status = 'stopped' WHERE status = 'waiting'; END`);
  await w.person("question.answer", { id: q.id, answer: "sqlite", expect_rev: q.rev });
  expect(w.row(run.id, "brainstorm").status).toBe("stopped");
  expect(openWakeups(w.ctx, run.id).filter(o => o.cause === "orchestrator_step")).toEqual([]);
  expect(readTask(w.ctx, first.taskId!)!.state).not.toBe("queued");
});

test("a one-click yes on a human step takes the edge and approves publishing in the engine's spelling", async () => {
  for (const spelling of ["Yes", "YES ", "yes"]) {
    const w = world();
    const def = w.install({
      id: "t/yes", version: 1, entry: "ok",
      steps: { ok: { type: "human", decision: "must", question: { kind: "yes_no", text: "Go on?" } }, done: { type: "end" } },
      edges: [{ from: "ok", to: "done", when: "result.answer == 'yes'" }],
    });
    const run = await w.start(def);
    const [item] = deriveWorkflowAttention(w.ctx);
    expect(item!.actions[0]!.params.answer).toBe("Yes");
    const [q] = listQuestions(w.ctx, run.id, "open");
    await w.person("question.answer", { id: q!.id, answer: spelling.trim(), expect_rev: q!.rev });
    expect(getRun(w.ctx, run.id)!.status).toBe("done");
    expect(w.row(run.id, "ok").result).toEqual({ answer: "yes" });
    expect(listQuestions(w.ctx, run.id, "answered")[0]!.answer).toBe("yes");
    const other = await w.start(def);
    await w.person("run.answer", { id: other.id, step: "ok", answer: spelling, expect_rev: getRun(w.ctx, other.id)!.rev });
    expect(getRun(w.ctx, other.id)!.status).toBe("done");
  }
});

test("the planner cannot ask about a step or attempt that does not exist", async () => {
  const w = world();
  w.install(brainstorm);
  const run = await w.start(brainstorm);
  await w.turn(run.id);
  const caller = w.grantCtx(run.id);
  for (const target of [{ stepId: "nope" }, { stepId: "brainstorm", attempt: 7 }, { stepId: "brainstorm", branch: "x" }, { stepId: "done" }]) {
    await expect(askQuestion(caller, { ...question, ...target })).rejects.toMatchObject({ code: "not_found" });
  }
  expect(listQuestions(w.ctx, run.id)).toEqual([]);
});

test("the planner may ask about a fan-out step without naming a branch", async () => {
  const w = world();
  const def = w.install({
    id: "t/fan-ask", version: 1, entry: "review",
    steps: {
      review: { type: "fanout", branches: ["a", "b"], each: { type: "agent", kind: "research", prompt: "R" }, join: "all" },
      think: { type: "agent", role: "orchestrator", prompt: "T" },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "think" }, { from: "think", to: "done" }],
  });
  const run = await w.start(def);
  for (const row of w.rows(run.id, "review")) w.finish(row.taskId!, "failed");
  await w.tick(1);
  if (getRun(w.ctx, run.id)!.status === "failed") return;
  await w.turn(run.id);
  await expect(askQuestion(w.grantCtx(run.id), { ...question, stepId: "review" })).resolves.toMatchObject({ stepId: "review", attempt: 1 });
});

test("the planner asks about a chosen workflow's failed step without naming the run", async () => {
  const w = world();
  w.install(plain);
  const router = w.install({
    id: "t/route", version: 1, entry: "pick",
    steps: { pick: { type: "choose_workflow", from: ["t/plain"] }, done: { type: "end" } },
    edges: [{ from: "pick", to: "done" }],
  });
  const run = await w.start(router);
  await w.turn(run.id);
  const child = await chooseWorkflow(w.ctx, { runId: run.id, stepId: "pick", workflow: "t/plain", reason: "r" }, w.spawn, w.deps);
  w.finish(w.row(child.id, "work").taskId!, "failed");
  await w.tick(1);
  expect(w.row(child.id, "work").status).toBe("failed");
  await w.turn(run.id);
  const q = await askQuestion(w.grantCtx(run.id), { ...question, stepId: "work" });
  expect(q).toMatchObject({ runId: child.id, stepId: "work", attempt: 1 });
});

test("an unnamed fan-out question binds after a branch retry", async () => {
  const w = world();
  const def = w.install({
    id: "t/fan-retry", version: 1, entry: "review",
    steps: {
      review: { type: "fanout", branches: ["a", "b"], each: { type: "agent", kind: "research", prompt: "R" }, join: "all" },
      done: { type: "end" },
    },
    edges: [{ from: "review", to: "done" }],
  });
  const run = await w.start(def);
  updateStep(w.ctx, { runId: run.id, stepId: "review", attempt: 1, branch: "b" }, { status: "failed", error: "review rejected" });
  await w.person("step.retry", { id: run.id, step: "review", expect_rev: getRun(w.ctx, run.id)!.rev });
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, {});
  enqueueWakeup(w.ctx, { runId: run.id, cause: "message", ref: "m1", byPerson: true });
  await w.turn(run.id);
  await expect(askQuestion(w.grantCtx(run.id), { ...question, stepId: "review" }))
    .resolves.toMatchObject({ runId: run.id, stepId: "review", attempt: 2 });
});

test("a paused run refuses a retry before anything changes", async () => {
  for (const by of ["person", "planner"] as const) {
    const w = world();
    const run = await failedStep(w);
    let caller: Ctx = w.ctx;
    if (by === "planner") {
      await w.turn(run.id);
      caller = w.grantCtx(run.id);
    }
    await w.person("run.pause", { id: run.id, expect_rev: getRun(w.ctx, run.id)!.rev });
    const before = { run: getRun(w.ctx, run.id), rows: stepsOfRun(w.ctx, run.id), wakes: openWakeups(w.ctx, run.id) };
    await expect(w.agent(caller, "step.retry", {
      id: run.id, step: "work", ...(by === "person" ? { expect_rev: before.run!.rev } : {}),
    })).rejects.toMatchObject({ code: "not_allowed", message: expect.stringContaining("paused") });
    expect({ run: getRun(w.ctx, run.id), rows: stepsOfRun(w.ctx, run.id), wakes: openWakeups(w.ctx, run.id) }).toEqual(before);
  }
});

const planned: WorkflowDef = {
  id: "t/planned", version: 1, entry: "plan",
  steps: {
    plan: { type: "generate", prompt: "P", approval: "auto", limits: { step_types: ["agent"], max_steps: 4 } },
    done: { type: "end" },
  },
  edges: [{ from: "plan", to: "done" }],
};

const graph: WorkflowDef = {
  id: "g/one", version: 1, entry: "build",
  steps: { build: { type: "agent", kind: "research", prompt: "Build" }, end: { type: "end" } },
  edges: [{ from: "build", to: "end" }],
};

async function submitted(w: World, o: { auto?: boolean } = {}) {
  w.install(planned);
  let run = await w.start(planned);
  if (o.auto) run = updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { auto: true });
  const first = await w.turn(run.id);
  const out = await submitGraph(w.ctx, { runId: run.id, stepId: "plan", source: graph }, w.deps, w.spawn);
  expect(out.ok).toBe(true);
  w.finish(first.taskId!);
  await w.tick();
  return run;
}
const openQs = (w: World, runId: string) => listQuestions(w.ctx, runId, "open");
const children = (w: World, runId: string) =>
  workflowDatabase(w.ctx).query<{ id: string }, [string]>("SELECT id FROM workflow_runs WHERE parent_run_id = ?").all(runId);

test("approval: auto with auto mode off asks the person, visibly", async () => {
  const w = world();
  const run = await submitted(w);
  const [q] = openQs(w, run.id);
  expect(q).toMatchObject({ stepId: "plan", answerType: "approve_revise", answerer: "person", blocks: "step", status: "open" });
  expect(q!.text).toContain("build");
  // Every client shows this text: plain words only, no command and no run id.
  expect(q!.text).not.toMatch(/pacer |--json|run_[a-z2-7]{10}/);
  const [shownItem] = deriveWorkflowAttention(w.ctx);
  expect(`${shownItem!.title} ${shownItem!.actions[0]!.confirm}`).not.toMatch(/pacer |--json|run_[a-z2-7]{10}/);
  expect(openQs(w, run.id)).toHaveLength(1);
  expect(await w.person("question.list", {})).toMatchObject([{ id: q!.id }]);
  expect(deriveWorkflowAttention(w.ctx).map(i => i.id)).toEqual([`question:${q!.id}`]);
  const shown = await runCmd(["show", run.id], w.ctx, { spawnRunner: w.spawn });
  expect(shown.out).toContain(q!.id);
  expect(shown.out).toContain(`pacer answer ${q!.id}`);
  expect(shown.out).toContain(`full plan: pacer run show ${run.id} --json`);
});

test("answering the plan question starts the child run once", async () => {
  const w = world();
  const run = await submitted(w);
  const [q] = openQs(w, run.id);
  await w.person("question.answer", { id: q!.id, answer: "approve", expect_rev: q!.rev });
  expect(children(w, run.id)).toHaveLength(1);
  expect(openQs(w, run.id)).toEqual([]);
  await expect(w.person("run.answer", { id: run.id, step: "plan", answer: "approve", expect_rev: getRun(w.ctx, run.id)!.rev }))
    .rejects.toMatchObject({ code: "conflict" });
  expect(children(w, run.id)).toHaveLength(1);
});

test("run.answer resolves the plan question", async () => {
  const w = world();
  const run = await submitted(w);
  const [q] = openQs(w, run.id);
  await w.person("run.answer", { id: run.id, step: "plan", answer: "approve", expect_rev: getRun(w.ctx, run.id)!.rev });
  expect(openQs(w, run.id)).toEqual([]);
  expect(listQuestions(w.ctx, run.id, "answered").map(x => x.id)).toEqual([q!.id]);
});

test("revise sends the note back and the next graph raises a new question", async () => {
  const w = world();
  const run = await submitted(w);
  const [q] = openQs(w, run.id);
  await w.person("question.answer", { id: q!.id, answer: "revise", note: "add tests", expect_rev: q!.rev });
  expect(openQs(w, run.id)).toEqual([]);
  expect(w.row(run.id, "plan").result).toMatchObject({ reviseNote: "add tests" });
  await w.turn(run.id);
  await submitGraph(w.ctx, { runId: run.id, stepId: "plan", source: graph }, w.deps, w.spawn);
  expect(openQs(w, run.id)).toHaveLength(1);
  expect(openQs(w, run.id)[0]!.id).not.toBe(q!.id);
});

test("with auto mode on the planner is asked, sees the plan and may approve", async () => {
  const w = world();
  const run = await submitted(w, { auto: true });
  const [q] = openQs(w, run.id);
  expect(q!.answerer).toBe("orchestrator");
  expect(deriveWorkflowAttention(w.ctx)).toEqual([]);
  const second = await w.turn(run.id);
  expect(readTask(w.ctx, second.taskId!)!.brief.goal).toContain(q!.id);
  await w.agent(w.grantCtx(run.id), "question.answer", { id: q!.id, answer: "approve", expect_rev: q!.rev });
  expect(children(w, run.id)).toHaveLength(1);
  expect(openQs(w, run.id)).toEqual([]);
});

test("run.decide approves the plan and resolves the question", async () => {
  const w = world();
  const run = await submitted(w, { auto: true });
  await w.turn(run.id);
  await w.agent(w.grantCtx(run.id), "run.decide", { id: run.id, step: "plan", choice: "approve", reason: "ok" });
  expect(children(w, run.id)).toHaveLength(1);
  expect(openQs(w, run.id)).toEqual([]);
});

test("turning auto mode off hands the open plan question to the person", async () => {
  const w = world();
  const run = await submitted(w, { auto: true });
  await w.person("run.set_auto", { id: run.id, auto: false, expect_rev: getRun(w.ctx, run.id)!.rev });
  const [q] = openQs(w, run.id);
  expect(q!.answerer).toBe("person");
  await w.turn(run.id).catch(() => undefined);
  if (liveTurn(w.ctx, run.id)) {
    await expect(w.agent(w.grantCtx(run.id), "question.answer", { id: q!.id, answer: "approve", expect_rev: q!.rev }))
      .rejects.toMatchObject({ code: "not_allowed" });
  }
});

test("an escalated plan question stays the person's", async () => {
  const w = world();
  const run = await submitted(w, { auto: true });
  await w.turn(run.id);
  const [q] = openQs(w, run.id);
  await w.agent(w.grantCtx(run.id), "question.escalate", { id: q!.id, suggested: "approve", reason: "unsure", expect_rev: q!.rev });
  await expect(w.agent(w.grantCtx(run.id), "run.decide", { id: run.id, step: "plan", choice: "approve", reason: "r" }))
    .rejects.toMatchObject({ code: "not_allowed" });
  expect(openQs(w, run.id)[0]).toMatchObject({ answerer: "person" });
});

test("a re-plan that asks goes to the person even for an auto step", async () => {
  const w = world();
  w.install(planned);
  const run = await w.start(planned);
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { auto: true });
  updateStep(w.ctx, { runId: run.id, stepId: "plan", attempt: 1 }, { result: { replanMode: "ask" } });
  await w.turn(run.id);
  await submitGraph(w.ctx, { runId: run.id, stepId: "plan", source: graph }, w.deps, w.spawn);
  expect(openQs(w, run.id)[0]).toMatchObject({ answerer: "person" });
  await expect(w.agent(w.grantCtx(run.id), "run.decide", { id: run.id, step: "plan", choice: "approve", reason: "r" }))
    .rejects.toMatchObject({ code: "not_allowed" });
});

test("the tick raises the question for a plan that waits without one", async () => {
  const w = world();
  const run = await submitted(w);
  workflowDatabase(w.ctx).query("DELETE FROM workflow_questions WHERE run_id = ?").run(run.id);
  await w.tick();
  await w.tick();
  expect(openQs(w, run.id)).toHaveLength(1);
});

/** A code step waiting for review that two turns leave unreviewed. */
async function blockedOnReview(w: World) {
  const def = w.install({
    id: "t/code", version: 1, entry: "work",
    steps: { work: { type: "agent", kind: "feature", prompt: "W" }, done: { type: "end" } },
    edges: [{ from: "work", to: "done" }],
  });
  const run = await w.start(def);
  setRunBranch(w.ctx, run.id, { branch: "pacer/run-x", base_ref: "main", base_sha: "0".repeat(40) });
  const taskId = w.row(run.id, "work").taskId!;
  recordStepResult(w.ctx, taskId, { summary: "ok" });
  w.finish(taskId);
  await w.tick();
  for (let i = 0; i < 2; i++) {
    const turn = await w.turn(run.id);
    w.finish(turn.taskId!);
    await w.tick();
  }
  expect(getRun(w.ctx, run.id)!.orchestratorState).toBe("blocked");
  return { run: getRun(w.ctx, run.id)!, taskId };
}

test("a review verdict unblocks a planner that left the review open", async () => {
  const w = world();
  const { run, taskId } = await blockedOnReview(w);
  await w.tick();
  expect(getRun(w.ctx, run.id)!.orchestratorState).toBe("blocked");
  updateTask(w.ctx, taskId, t => { t.review = { accepted: false, at: w.ctx.now } as NonNullable<typeof t.review>; });
  await w.tick();
  const after = getRun(w.ctx, run.id)!;
  expect(after.reason ?? "").not.toContain("unresolved");
  expect(after.orchestratorState).not.toBe("blocked");
  expect(deriveWorkflowAttention(w.ctx).filter(i => i.id.startsWith("unresolved_wake"))).toEqual([]);
  // The planner takes the rejected step's decision without a manual retry.
  await w.turn(run.id);
});

test("pacer run retry-orchestrator clears a blocked planner", async () => {
  const w = world();
  const { run } = await blockedOnReview(w);
  const out = await runCmd(["retry-orchestrator", run.id], w.ctx, {});
  expect(out).toMatchObject({ code: 0 });
  expect(getRun(w.ctx, run.id)!.orchestratorState).toBe("idle");
});

test("a failed step nobody is working on asks the person to retry or skip it", async () => {
  const w = world();
  const run = await failedStep(w);
  // The planner's turn for the failure is pending, then live: nothing to ask yet.
  expect(deriveWorkflowAttention(w.ctx)).toEqual([]);
  const turn = await w.turn(run.id);
  expect(deriveWorkflowAttention(w.ctx)).toEqual([]);
  w.finish(turn.taskId!);
  await w.tick();
  const [item] = deriveWorkflowAttention(w.ctx);
  expect(item).toMatchObject({ id: `step_failed:${run.id}:work#1`, severity: "blocked" });
  expect(item!.actions.map(a => a.op)).toEqual(["step.retry", "step.skip"]);
  // Row and Skip confirmation name the run and step so two failed runs are not identical.
  expect(item!.detail).toMatch(new RegExp(`${run.title || run.workflow}`));
  expect(item!.detail).toContain("Retry it, or skip it to continue.");
  const skip = item!.actions.find(a => a.op === "step.skip")!;
  expect(skip.confirm).toContain("work");
  expect(skip.confirm).toMatch(new RegExp(`${run.title || run.workflow}`));
  const shown = await runCmd(["show", run.id], w.ctx, {});
  expect(shown.out).toContain(`pacer step retry ${run.id} work`);
  await w.person(item!.actions[0]!.op!, item!.actions[0]!.params as Record<string, unknown>);
  expect(w.row(run.id, "work")).toMatchObject({ attempt: 2, status: "running" });
  expect(deriveWorkflowAttention(w.ctx)).toEqual([]);
});

test("a failed step's detail and Skip confirmation clip a long run title with an ellipsis", async () => {
  const w = world();
  const run = await failedStep(w);
  const long = "R".repeat(100);
  updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, { title: long });
  const turn = await w.turn(run.id);
  w.finish(turn.taskId!);
  await w.tick();
  const [item] = deriveWorkflowAttention(w.ctx);
  const clipped = `${"R".repeat(80)}…`;
  expect(item!.detail.startsWith(`${clipped}. `)).toBe(true);
  expect(item!.actions.find(a => a.op === "step.skip")!.confirm).toContain(clipped);
});

test("opening a run starts a summary turn without taking its failed step away: the first press still works", async () => {
  const w = world();
  const run = await failedStep(w);
  const first = await w.turn(run.id);
  w.finish(first.taskId!);
  await w.tick();
  const [offered] = deriveWorkflowAttention(w.ctx);
  await w.person("run.seen", { id: run.id });
  const summary = await w.turn(run.id);
  expect(claimedWakeups(w.ctx, summary.id).map(wake => wake.cause)).toEqual(["returned"]);
  expect(deriveWorkflowAttention(w.ctx)).toMatchObject([{ id: offered!.id }]);
  const sent = await freshRunAction(offered!, offered!.actions[0]!, async () => ({ snapshot: { attention: deriveWorkflowAttention(w.ctx).map(item => ({ ...item, since: offered!.since })) } }));
  await w.person(sent.op, sent.params);
  expect(w.row(run.id, "work")).toMatchObject({ attempt: 2, status: "running" });
});

const attended: WorkflowDef = {
  id: "t/attended", version: 1, entry: "brainstorm",
  steps: {
    brainstorm: { type: "agent", role: "orchestrator", interactive: true, prompt: "B" },
    open_pr: { type: "agent", role: "orchestrator", prompt: "O" },
    done: { type: "end" },
  },
  edges: [{ from: "brainstorm", to: "open_pr" }, { from: "open_pr", to: "done" }],
};

test("only the turn of an interactive step takes the interactive lane and its deadline", async () => {
  const w = world();
  w.install(attended);
  const run = await w.start(attended);
  const first = await w.turn(run.id);
  expect(readTask(w.ctx, first.taskId!)).toMatchObject({ interactive: true, timeoutS: 7200 });
  expect(first.deadline - first.startedAt).toBe(7200);
  recordStepResult(w.ctx, first.taskId!, {});
  w.finish(first.taskId!);
  await w.tick();
  const second = await w.turn(run.id);
  expect(readTask(w.ctx, second.taskId!)).toMatchObject({ interactive: false, timeoutS: 1200 });
  expect(second.deadline - second.startedAt).toBe(1200);
});

test("the first turn of a headless step creates a headless task", async () => {
  const w = world();
  w.install(brainstorm);
  const run = await w.start(brainstorm);
  const first = await w.turn(run.id);
  expect(readTask(w.ctx, first.taskId!)).toMatchObject({ interactive: false, timeoutS: 1200 });
});

test("every one-click answer to a human step or plan approval asks first", async () => {
  const w = world();
  await submitted(w);
  const [item] = deriveWorkflowAttention(w.ctx);
  expect(item!.actions).toHaveLength(1);
  expect(item!.actions[0]!.confirm).toContain('Answer "approve" to: Approve the plan');
  const own = world();
  await asked(own);
  expect(deriveWorkflowAttention(own.ctx)[0]!.actions.map(a => a.confirm)).toEqual([undefined, undefined]);
});

test("each planner lane is told what to do after a blocking ask", async () => {
  for (const [interactive, backend, instruction] of [
    [false, "", "This turn is headless."],
    [true, "", "end your reply and wait at your prompt"],
    [true, "orca", "an answer cannot be typed into this session"],
  ] as const) {
    const w = world();
    if (backend) w.ctx.env.PACER_BACKEND = backend;
    const def = w.install({ ...brainstorm, id: `t/ask-lane-${interactive}`, steps: {
      ...brainstorm.steps,
      brainstorm: { type: "agent", role: "orchestrator", interactive, prompt: "Brainstorm {{brief}}" },
    } });
    const run = await w.start(def);
    const turn = await w.turn(run.id);
    const prompts = [
      readTask(w.ctx, turn.taskId!)!.brief.goal,
      // A planner switch builds its own prompt for the same claimed wake-ups.
      buildHandoverPrompt(w.ctx, getRun(w.ctx, run.id)!, claimedWakeups(w.ctx, turn.id), def, stepsOfRun(w.ctx, run.id)),
    ];
    for (const prompt of prompts) expect(prompt).toContain(instruction);
  }
});
