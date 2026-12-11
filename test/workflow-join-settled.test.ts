// join: settled waits for every branch, succeeds when one did, lists the failed branches, and fails only when all failed. `all` is unchanged.
import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import type { DelegateInput } from "../src/tasks/api";
import type { Ctx } from "../src/types";
import { onTaskSettled, recordStepResult, startRun, type EngineDeps } from "../src/workflow/engine";
import { parseWorkflow } from "../src/workflow/parse";
import { addDefinition, getRun, listQuestions, stepsOfRun } from "../src/workflow/store";
import { validateWorkflow } from "../src/workflow/validate";
import { fakeCtx, tmpDir } from "./helpers";

const source = (mode: string) => `id: t/join-${mode}
version: 1
steps:
  fan: { type: fanout, branches: [a, b, c], each: { type: agent, kind: research, prompt: "x {{branch}}" }, join: ${mode} }
  review: { type: human, decision: must, question: { text: "Approve?", kind: approve_revise } }
  done: { type: end }
edges:
  - [fan, review]
  - [review, done, "result.answer == 'approve'"]
  - [review, fan, "result.answer == 'revise'", { max_loops: 2 }]
`;

async function setup(mode: string) {
  const ctx = fakeCtx();
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  const { def, errors } = parseWorkflow(source(mode));
  expect(errors).toEqual([]);
  expect(validateWorkflow(def!)).toEqual([]);
  addDefinition(ctx, def!, "src");
  const delegate: EngineDeps["delegate"] = async (c, input: DelegateInput) => createTask(c, { brief: input.brief, kind: input.kind ?? null, requestedExecutor: null, timeoutS: 600, ...(input.requestId !== undefined ? { requestId: input.requestId } : {}) });
  const deps = { delegate, stopTask: (c: Ctx, id: string) => { updateTask(c, id, t => { t.state = "stopped"; }); } } satisfies EngineDeps;
  const run = await startRun(ctx, { workflow: `t/join-${mode}`, repo: tmpDir(), brief: "x" }, undefined, deps);
  const task = (branch: string) => stepsOfRun(ctx, run.id).find(s => s.stepId === "fan" && s.branch === branch)!.taskId!;
  const finish = async (branch: string, ok: boolean) => {
    const id = task(branch);
    if (ok) recordStepResult(ctx, id, { ok: true });
    updateTask(ctx, id, t => { t.state = ok ? "done" : "failed"; });
    await onTaskSettled(ctx, id, undefined, deps);
  };
  return { ctx, runId: run.id, finish };
}

test("settled: one failure among three still opens the review, with the failed branch named and the others' results kept", async () => {
  const w = await setup("settled");
  await w.finish("a", true);
  await w.finish("b", false);
  // Not joined while c still runs.
  expect(getRun(w.ctx, w.runId)?.status).toBe("running");
  expect(listQuestions(w.ctx, w.runId, "open")).toEqual([]);
  await w.finish("c", true);
  expect(getRun(w.ctx, w.runId)?.status).toBe("waiting");
  expect(listQuestions(w.ctx, w.runId, "open")[0]?.stepId).toBe("review");
  const joined = stepsOfRun(w.ctx, w.runId).find(s => s.stepId === "fan" && s.branch === undefined)!;
  expect(joined.status).toBe("done");
  expect(joined.result).toMatchObject({ done: 2, failed: 1, failedBranches: ["b"], rejectedBranches: [], branches: { a: { ok: true }, b: null, c: { ok: true } } });
});

test("settled: a failure that is last, and a single success among failures, both join; every branch failing fails the run", async () => {
  const last = await setup("settled");
  await last.finish("a", true); await last.finish("c", true); await last.finish("b", false);
  expect(getRun(last.ctx, last.runId)?.status).toBe("waiting");
  const one = await setup("settled");
  await one.finish("a", false); await one.finish("b", false); await one.finish("c", true);
  expect(getRun(one.ctx, one.runId)?.status).toBe("waiting");
  const none = await setup("settled");
  await none.finish("a", false); await none.finish("b", false);
  expect(getRun(none.ctx, none.runId)?.status).toBe("running");
  await none.finish("c", false);
  expect(getRun(none.ctx, none.runId)).toMatchObject({ status: "failed", reason: "step fan failed" });
  expect(listQuestions(none.ctx, none.runId, "open")).toEqual([]);
});

test("all: still fails the run at the first failed branch and adds no failedBranches", async () => {
  const w = await setup("all");
  await w.finish("a", true);
  await w.finish("b", false);
  expect(getRun(w.ctx, w.runId)?.status).toBe("failed");
  const joined = stepsOfRun(w.ctx, w.runId).find(s => s.stepId === "fan" && s.branch === undefined)!;
  expect(Object.keys(joined.result as object)).not.toContain("failedBranches");
});

test("the join literal is validated: only all, any, settled or a quorum", () => {
  expect(parseWorkflow(source("settled")).errors).toEqual([]);
  expect(parseWorkflow(source("sometimes")).errors.length).toBeGreaterThan(0);
});
