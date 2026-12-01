// UI blockers B1–B4 for publish_hold: own kind/status, truthful stop/skip copy.
import { describe, expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { serviceAct } from "../src/dashboard/screens/common";
import { initialState, reduceKey, trigger } from "../src/dashboard/state";
import type { ScreenCtx } from "../src/dashboard/screens/types";
import type { DelegateInput } from "../src/tasks/api";
import { createTask, updateTask } from "../src/tasks/store";
import type { TaskState } from "../src/tasks/types";
import type { Ctx } from "../src/types";
import { attentionStatus } from "../src/view-model/words";
import { actionAnnouncement } from "../src/view-model/run-gate";
import { deriveWorkflowAttention } from "../src/workflow/attention";
import {
  answerHumanStep, chooseWorkflow, startRun, type EngineDeps,
} from "../src/workflow/engine";
import type { WorkflowDef } from "../src/workflow/schema";
import {
  addDefinition, getRun, rootRunId, setRunBranch, stepsOfRun, updateRun, workflowDatabase,
} from "../src/workflow/store";
import { advanceRuns } from "../src/workflow/tick";
import { completeWakeupRef, enqueueWakeup, stepWakeRef } from "../src/workflow/wakeups";
import { fakeCtx, gitRepo, realRun, tmpDir } from "./helpers";

const work = (prompt: string) => ({ type: "agent" as const, code: false, prompt });
const leaf: WorkflowDef = {
  id: "hold-ui/leaf", version: 1, entry: "gate",
  steps: {
    gate: { type: "human", decision: "must", approves: "publish", question: { text: "Ship?", kind: "approve_revise" } },
    ship: work("Ship"),
    done: { type: "end" },
  },
  edges: [{ from: "gate", to: "ship", when: "result.answer == 'approve'" }, { from: "ship", to: "done" }],
};
const router: WorkflowDef = {
  id: "hold-ui/router", version: 1, entry: "pick",
  steps: { pick: { type: "choose_workflow" }, done: { type: "end" } },
  edges: [{ from: "pick", to: "done" }],
};

function world() {
  const home = tmpDir();
  const ctx = fakeCtx({
    run: realRun, home, pacerHome: join(home, ".pacer"),
    now: Math.floor(Date.now() / 1000), which: () => null,
  });
  workflowDatabase(ctx);
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders:\n  codex: {}\n");
  const repo = gitRepo();
  const sha = Bun.spawnSync(["git", "-C", repo, "rev-parse", "main"]).stdout.toString().trim();
  for (const def of [leaf, router]) addDefinition(ctx, def, JSON.stringify(def), { prompts: {} });
  const deps: EngineDeps = {
    delegate: async (c: Ctx, input: DelegateInput) => createTask(c, {
      brief: input.brief, kind: input.kind ?? null, requestedExecutor: null, timeoutS: 600,
      ...(input.requestId !== undefined ? { requestId: input.requestId } : {}),
    }),
    stopTask: (c, id) => { updateTask(c, id, t => { t.state = "stopped"; }); },
  };
  const tick = async () => {
    ctx.now += 6;
    await advanceRuns(ctx, () => 4242, deps, { skipDefaultPacing: true, pacingMode: "normal" });
  };
  const latest = (runId: string, stepId: string) => stepsOfRun(ctx, runId).filter(s => s.stepId === stepId).at(-1)!;
  return { ctx, deps, repo, sha, tick, latest };
}

async function heldLeaf(title = "Billing release") {
  const w = world();
  const run = await startRun(w.ctx, {
    workflow: leaf.id, repo: w.repo, brief: "b", title,
  }, undefined, w.deps);
  setRunBranch(w.ctx, run.id, { branch: "main", base_ref: "main", base_sha: w.sha });
  await answerHumanStep(w.ctx, run.id, "gate", "approve", getRun(w.ctx, run.id)!.rev, w.deps);
  const taskId = w.latest(run.id, "ship").taskId!;
  updateTask(w.ctx, taskId, t => { t.state = "failed"; });
  await w.tick();
  return { w, run: getRun(w.ctx, run.id)! };
}

const emptySupports = { supports: () => true } as unknown as Parameters<typeof reduceKey>[2];

describe("publish_hold UI vocabulary (B1/B2)", () => {
  test("publish_hold uses its own kind and status, not Needs your answer", async () => {
    const { w, run } = await heldLeaf();
    const hold = deriveWorkflowAttention(w.ctx).find(i => i.id === `publish_hold:${run.id}`)!;
    expect(hold).toBeTruthy();
    expect(hold.kind).toBe("publish_hold");
    expect(attentionStatus(hold).label).toBe("Publishing failed");
    expect(attentionStatus(hold).label).not.toBe("Needs your answer");
  });

  test("Stop run confirm names the run; on a chosen child it names the parent it ends", async () => {
    const w = world();
    const root = await startRun(w.ctx, {
      workflow: router.id, repo: w.repo, brief: "b", title: "Release via router",
    }, undefined, w.deps);
    const child = await chooseWorkflow(w.ctx, {
      runId: root.id, stepId: "pick", workflow: leaf.id, reason: "pick leaf",
    }, undefined, w.deps);
    setRunBranch(w.ctx, child.id, { branch: "main", base_ref: "main", base_sha: w.sha });
    updateRun(w.ctx, child.id, getRun(w.ctx, child.id)!.rev, { title: "Billing release" });
    await answerHumanStep(w.ctx, child.id, "gate", "approve", getRun(w.ctx, child.id)!.rev, w.deps);
    const taskId = w.latest(child.id, "ship").taskId!;
    updateTask(w.ctx, taskId, t => { t.state = "failed"; });
    await w.tick();

    const childHold = deriveWorkflowAttention(w.ctx).find(i => i.id === `publish_hold:${child.id}`)!;
    expect(childHold).toBeTruthy();
    const stop = childHold.actions.find(a => a.op === "run.stop")!;
    expect(stop.params.id).toBe(rootRunId(w.ctx, child.id));
    expect(stop.confirm).toMatch(/Release via router/);
    expect(stop.confirm).toMatch(/Billing release|chosen/i);
    expect(stop.confirm).not.toBe("Stop this run?");
  });
});

describe("publish_hold instruction truth (B4)", () => {
  test("with a blocked planner, hold detail does not offer Retry when no retry control exists", async () => {
    const { w, run } = await heldLeaf();
    updateRun(w.ctx, run.id, getRun(w.ctx, run.id)!.rev, {
      orchestratorState: "blocked", reason: "planner failed 4×",
    });
    const hold = deriveWorkflowAttention(w.ctx).find(i => i.id === `publish_hold:${run.id}`)!;
    expect(hold.detail).not.toMatch(/Retry the failed step/i);
    expect(hold.actions.map(a => a.label)).toEqual(["Stop run"]);
  });

  test("an open failed-step wake hides Retry from hold detail (same gate as Skip)", async () => {
    const { w, run } = await heldLeaf();
    const ship = stepsOfRun(w.ctx, run.id).filter(s => s.stepId === "ship").at(-1)!;
    enqueueWakeup(w.ctx, {
      runId: run.id,
      cause: "step_failed",
      ref: stepWakeRef(ship.runId, ship.stepId, ship.attempt, ship.branch),
    });
    const hold = deriveWorkflowAttention(w.ctx).find(i => i.id === `publish_hold:${run.id}`)!;
    expect(hold.detail).not.toMatch(/Retry the failed step/i);
    expect(hold.actions.map(a => a.label)).toEqual(["Stop run"]);
    expect(deriveWorkflowAttention(w.ctx).some(i => i.id.startsWith(`step_failed:${run.id}:`))).toBe(false);
  });

  test("a held chosen child's hold does not claim Retry (Retry is on the parent)", async () => {
    const w = world();
    const root = await startRun(w.ctx, {
      workflow: router.id, repo: w.repo, brief: "b", title: "Release via router",
    }, undefined, w.deps);
    const child = await chooseWorkflow(w.ctx, {
      runId: root.id, stepId: "pick", workflow: leaf.id, reason: "pick leaf",
    }, undefined, w.deps);
    setRunBranch(w.ctx, child.id, { branch: "main", base_ref: "main", base_sha: w.sha });
    updateRun(w.ctx, child.id, getRun(w.ctx, child.id)!.rev, { title: "Billing release" });
    await answerHumanStep(w.ctx, child.id, "gate", "approve", getRun(w.ctx, child.id)!.rev, w.deps);
    const taskId = w.latest(child.id, "ship").taskId!;
    updateTask(w.ctx, taskId, t => { t.state = "failed"; });
    await w.tick();

    const childHold = deriveWorkflowAttention(w.ctx).find(i => i.id === `publish_hold:${child.id}`)!;
    expect(childHold.detail).not.toMatch(/Retry the failed step|Skip the failed step/i);
    expect(childHold.detail).toMatch(/Stop the run/);
    expect(childHold.actions.map(a => a.label)).toEqual(["Stop run"]);
    expect(childHold.actions[0]!.params.id).toBe(rootRunId(w.ctx, child.id));
  });

  test("skip of a failed publishing step that reopens approval does not claim the run continues finished", async () => {
    const { w, run } = await heldLeaf();
    const ship = stepsOfRun(w.ctx, run.id).filter(s => s.stepId === "ship").at(-1)!;
    completeWakeupRef(w.ctx, run.id, "step_failed", stepWakeRef(ship.runId, ship.stepId, ship.attempt, ship.branch));
    const failed = deriveWorkflowAttention(w.ctx).find(i => i.id.startsWith(`step_failed:${run.id}:`));
    expect(failed).toBeTruthy();
    const skip = failed!.actions.find(a => a.op === "step.skip");
    expect(skip).toBeTruthy();
    expect(skip!.confirm).toMatch(/does not publish|approve publishing again/i);
    expect(skip!.confirm).not.toMatch(/continues as if it had finished/);
  });
});

describe("terminal Stop confirm (B3)", () => {
  test("run.stop confirmation takes y, not Enter", () => {
    const ctx = { s: { attention: [] }, supports: () => true } as unknown as ScreenCtx;
    const stop = serviceAct(ctx, {
      label: "Stop run",
      op: "run.stop",
      params: { id: "run_aaaaaaaaaa", expect_rev: 1 },
      confirm: 'Stop run "Billing release"?',
    });
    const state = trigger(initialState("home"), stop).state;
    expect(state.overlay).toMatchObject({ kind: "confirm", defaultNo: true });
    expect(reduceKey(state, "enter", emptySupports).effect).toBeUndefined();
    expect(reduceKey(state, "y", emptySupports).effect).toMatchObject({
      type: "action", action: { op: "run.stop" },
    });
  });

  test("Stop run is announced after it is accepted", () => {
    expect(actionAnnouncement({ label: "Stop run", op: "run.stop", params: { id: "run_1" } }))
      .toMatch(/[Ss]top/);
  });
});
