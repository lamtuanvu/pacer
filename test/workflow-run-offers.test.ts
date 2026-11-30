// A run action pressed on an offer that another client has since changed is refused: only the same item still
// offering the same action takes a newer revision. Each case runs the real operations.
import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, tmpDir } from "./helpers";
import { callOp } from "../src/api/ops";
import { startRun, type EngineDeps } from "../src/workflow/engine";
import { addDefinition, getRun, updateRun, workflowDatabase } from "../src/workflow/store";
import { parseBudget, parseSpent, serializeSpent } from "../src/workflow/budget";
import { deriveWorkflowAttention } from "../src/workflow/attention";
import { freshRunAction } from "../src/view-model/run-action";
import type { Action, AttentionItem } from "../src/attention/types";
import type { WorkflowDef } from "../src/workflow/schema";

const def: WorkflowDef = {
  id: "t/offers", version: 1, entry: "sign",
  steps: { sign: { type: "human", question: { text: "Sign?", kind: "approve_revise" } }, done: { type: "end" } },
  edges: [{ from: "sign", to: "done" }],
};

async function world(state: "budget" | "blocked") {
  const ctx = fakeCtx({ now: 1_700_000_000, which: () => null });
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders:\n  claude-code: {}\n  codex: {}\n");
  workflowDatabase(ctx);
  addDefinition(ctx, def, `id: ${def.id}\n`);
  const deps: EngineDeps = { delegate: async () => { throw new Error("no agent step"); }, stopTask: () => {} };
  const id = (await startRun(ctx, { workflow: def.id, repo: tmpDir(), brief: "b" }, () => 4242, deps)).id;
  const run = () => getRun(ctx, id)!;
  const call = (op: string, params: Record<string, unknown>) => callOp(ctx, op, params, { spawnRunner: () => 4242 });
  if (state === "budget") {
    const spent = parseSpent(run().spent);
    spent.orchestratorTurns = parseBudget(run().budget).orchestratorTurns;
    updateRun(ctx, id, run().rev, { spent: serializeSpent(spent) });
  } else updateRun(ctx, id, run().rev, { orchestratorState: "blocked", reason: "three failures" });
  const offers = async () => (await call("snapshot.get", {}) as { snapshot: { attention: AttentionItem[] } }).snapshot.attention;
  const offer = async (kind: "budget_spent" | "orchestrator_failed", label: string | RegExp) => {
    const item = (await offers()).find(i => i.id === `${kind}:${id}`)!;
    const action = item.actions.find(a => typeof label === "string" ? a.label === label : label.test(a.label))!;
    expect(action).toBeDefined();
    return { item, action };
  };
  /** What a client sends for a press on `held`, now. */
  const press = async (held: { item: AttentionItem; action: Action }) => {
    const sent = await freshRunAction(held.item, held.action, call);
    return call(sent.op, sent.params);
  };
  const raise = (turns: number) => call("run.set_budget", { id, expect_rev: run().rev, orchestrator_turns: turns });
  return { ctx, id, run, call, offer, press, raise };
}

const refused = { code: "conflict" };

test("an offer to add planning steps cannot lower a budget someone raised meanwhile", async () => {
  const w = await world("budget");
  const held = await w.offer("budget_spent", "Add 20 planning steps");
  await w.raise(500);
  await expect(w.press(held)).rejects.toMatchObject(refused);
  expect(parseBudget(w.run().budget).orchestratorTurns).toBe(500);
});

test("Stop run offered for a spent budget cannot stop the run once the budget was raised", async () => {
  const w = await world("budget");
  const held = await w.offer("budget_spent", "Stop run");
  await w.raise(500);
  await expect(w.press(held)).rejects.toMatchObject(refused);
  expect(w.run().status).not.toBe("stopped");
});

test("a planner switch offered earlier cannot overwrite the planner someone chose meanwhile", async () => {
  const w = await world("blocked");
  const held = await w.offer("orchestrator_failed", /^Switch to /);
  await w.call("run.set_planner", { id: w.id, planner: "cursor", expect_rev: w.run().rev });
  expect(held.action.params.planner).not.toBe("cursor");
  await expect(w.press(held)).rejects.toMatchObject(refused);
  expect(w.run().pendingPlanner).toBe("cursor");
});

test("Stop run offered for a blocked planner cannot stop the run once its planner was switched", async () => {
  const w = await world("blocked");
  const held = await w.offer("orchestrator_failed", "Stop run");
  await w.call("run.set_planner", { id: w.id, planner: "cursor", expect_rev: w.run().rev });
  await expect(w.press(held)).rejects.toMatchObject(refused);
  expect(w.run().status).not.toBe("stopped");
});

test("an item that still shows but offers something else keeps the offered revision", async () => {
  const w = await world("budget");
  const held = await w.offer("budget_spent", "Stop run");
  // The budget is raised and spent again: the same item and Stop run, beside a different offer to add steps.
  await w.raise(500);
  const spent = parseSpent(w.run().spent);
  spent.orchestratorTurns = 500;
  updateRun(w.ctx, w.id, w.run().rev, { spent: serializeSpent(spent) });
  expect(deriveWorkflowAttention(w.ctx).some(i => i.id === held.item.id)).toBe(true);
  await expect(w.press(held)).rejects.toMatchObject(refused);
  expect(w.run().status).not.toBe("stopped");
});

test("an unchanged offer is accepted on the first press although the revision moved", async () => {
  for (const label of ["Add 20 planning steps", "Stop run"]) {
    const w = await world("budget");
    const held = await w.offer("budget_spent", label);
    await w.call("run.seen", { id: w.id });
    expect(w.run().rev).not.toBe(held.action.params.expect_rev);
    await w.press(held);
  }
});

test("a budget warning press is accepted when only its live count text moved", async () => {
  const w = await world("budget");
  // Drop from spent to warn so the detail carries a live used/of count.
  const spent = parseSpent(w.run().spent);
  const budget = parseBudget(w.run().budget);
  spent.orchestratorTurns = Math.floor(budget.orchestratorTurns * 0.85);
  updateRun(w.ctx, w.id, w.run().rev, { spent: serializeSpent(spent) });
  const item = (await w.call("snapshot.get", {}) as { snapshot: { attention: AttentionItem[] } }).snapshot.attention
    .find(i => i.id === `budget_warn:${w.id}`)!;
  const action = item.actions.find(a => a.label === "Add 20 planning steps")!;
  const held = { item, action };
  // Another turn advances the count in the detail without changing the offer's params.
  spent.orchestratorTurns = Math.min(budget.orchestratorTurns - 1, spent.orchestratorTurns + 1);
  updateRun(w.ctx, w.id, w.run().rev, { spent: serializeSpent(spent) });
  await w.call("run.seen", { id: w.id });
  await w.press(held);
});

test("Stop run from an earlier blocked episode cannot stop a later blocked episode", async () => {
  const { clearAttentionAt, stampAttentionAt } = await import("../src/workflow/budget");
  const w = await world("blocked");
  const held = await w.offer("orchestrator_failed", "Stop run");
  // Recover: a snapshot while idle drops the item so the attention store forgets its since.
  updateRun(w.ctx, w.id, w.run().rev, { orchestratorState: "idle", reason: undefined });
  clearAttentionAt(w.ctx, w.id, "orchestrator_failed");
  expect((await w.call("snapshot.get", {}) as { snapshot: { attention: AttentionItem[] } }).snapshot.attention
    .some(i => i.id === held.item.id)).toBe(false);
  w.ctx.now += 3_600_000;
  updateRun(w.ctx, w.id, w.run().rev, { orchestratorState: "blocked", reason: "three failures again" });
  stampAttentionAt(w.ctx, w.id, "orchestrator_failed");
  await w.call("run.seen", { id: w.id });
  const again = (await w.call("snapshot.get", {}) as { snapshot: { attention: AttentionItem[] } }).snapshot.attention
    .find(i => i.id === held.item.id)!;
  expect(again.since).not.toBe(held.item.since);
  await expect(w.press(held)).rejects.toMatchObject(refused);
  expect(w.run().status).not.toBe("stopped");
});
