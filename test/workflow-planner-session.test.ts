// Planner-session resume: the first orchestrator turn starts a native session,
// later turns resume it through the runner's resume launch, and a turn that
// cannot resume falls back to a fresh handover. run.set_planner always starts over.
import { describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { runAttempt } from "../src/exec/direct";
import { fakeCtx, tmpDir } from "./helpers";
import type { Ctx } from "../src/types";
import type { SpawnRunner } from "../src/tasks/api";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { runCmd } from "../src/commands/run";
import { planOrchestratorLaunch } from "../src/exec/orchestrator-launch";
import {
  clearPlannerSession, markPlannerSession, nativeResumeRejected, plannerSessionMarked, plannerSessionPath, resumeRejected,
} from "../src/workflow/planner-session";
import { EXECUTOR_ARGV_BYTES, headlessTurnPath } from "../src/exec/launch";
import { planOwnedLaunch } from "../src/plugins/executor-launch-plan";
import { loadStrategy } from "../src/config/strategy";
import { validateExecution } from "../src/config/execution";
import { callOp } from "../src/api/ops";
import {
  addDefinition, getRun, insertRun, listDecisions, stepsOfRun, updateRun, workflowDatabase,
} from "../src/workflow/store";
import { addWakeup, claimedWakeups, getTurn, liveTurn, stepWakeRef } from "../src/workflow/wakeups";
import { recordStepResult, startRun } from "../src/workflow/engine";
import { advanceRuns } from "../src/workflow/tick";
import { adoptDiscoveredPlannerSession, orchestrateRuns, readPlannerSessionLifecycle, recoverOrphanTurns, recoverRejectedResumes, settleTurn, startTurn } from "../src/workflow/orchestrator";
import { COALESCE_WINDOW_S, parseSpent, serializeBudget } from "../src/workflow/budget";
import type { WorkflowDef } from "../src/workflow/schema";
import type { ProviderCfg } from "../src/config/strategy";
import type { TaskRecord } from "../src/tasks/types";

const NOW = 1_700_000_000;
const READY = NOW + COALESCE_WINDOW_S;

const chain: WorkflowDef = {
  id: "t/orch-chain",
  version: 1,
  entry: "one",
  steps: {
    one: { type: "agent", kind: "research", prompt: "One" },
    two: { type: "end" },
  },
  edges: [{ from: "one", to: "two", when: "result.ok == true" }],
};

function writePlanner(ctx: Ctx, agent = "claude-code"): void {
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), `planner: ${agent}\nproviders:\n  ${agent}: {}\n  codex: {}\n`);
}

function claudeCfg(): ProviderCfg {
  return {
    id: "claude-code", via: null, model: null, usage: "quota", allowPaid: false,
    cooldownS: 0, quotaSource: null, weeklyTokens: null, weeklyUsd: null,
  };
}

async function firstTurn(ctx: Ctx, spawn: SpawnRunner = () => 1) {
  writePlanner(ctx);
  addDefinition(ctx, chain, "source");
  const run = insertRun(ctx, { workflow: "t/orch-chain", version: 1, repo: tmpDir(), brief: "secret brief" });
  addWakeup(workflowDatabase(ctx), {
    runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
  });
  const turn = await startTurn(ctx, run.id, { spawn, plannerEligible: () => true });
  expect(turn).not.toBeNull();
  return { runId: run.id, turn: turn! };
}

/** The attempt recorded the id this turn assigned. Ownership follows that record. */
function recordAssignedSession(ctx: Ctx, runId: string, turn: { id: string; taskId?: string | null; startedAt: number; planner: string }): string | undefined {
  const assigned = readTask(ctx, turn.taskId!)?.orchestratorSession?.id;
  if (!assigned) return undefined;
  updateTask(ctx, turn.taskId!, t => {
    t.run = {
      dir: tmpDir(), attempt: 1, executor: turn.planner, startedAt: turn.startedAt, mode: "current",
      workdir: tmpDir(), logFile: tmpDir(),
      agentSession: { id: assigned, source: "assigned" },
    };
  });
  adoptDiscoveredPlannerSession(ctx, runId, turn.id, readTask(ctx, turn.taskId!)!);
  return assigned;
}

describe("orchestrator launch uses the runner resume path", () => {
  test("a resumed session uses headless resume; a fresh session assigns the id", () => {
    expect(headlessTurnPath({ id: "claude-code", via: null })).toBe("resume");
    expect(headlessTurnPath({ id: "agy", via: null })).toBe("replay");
    const resumed = planOrchestratorLaunch(claudeCfg(), { id: "sess-1", resume: true }, "wake", "/repo", "/run", "task");
    expect(resumed.argv).toContain("--resume");
    expect(resumed.argv).toContain("sess-1");
    expect(resumed.argv).not.toContain("--session-id");
    const fresh = planOrchestratorLaunch(claudeCfg(), { id: "sess-2", resume: false }, "wake", "/repo", "/run", "task");
    expect(fresh.argv).toContain("--session-id");
    expect(fresh.argv).toContain("sess-2");
    expect(fresh.argv).not.toContain("--resume");
  });

  test("an owned orchestrator launch spills an oversize prompt and keeps the session flag", async () => {
    const bin = tmpDir();
    writeFileSync(join(bin, "claude"), "#!/bin/sh\nexit 0\n");
    chmodSync(join(bin, "claude"), 0o755);
    const ctx = fakeCtx({ now: NOW, env: { PATH: `${bin}:${process.env.PATH ?? ""}`, HOME: process.env.HOME } });
    writePlanner(ctx);
    const repo = tmpDir();
    const created = createTask(ctx, {
      brief: { goal: "orch", repo }, kind: "orchestrate", requestedExecutor: null, timeoutS: 600,
    });
    const task = updateTask(ctx, created.id, t => {
      t.orchestratorSession = { id: "sess-spill", resume: true };
    });
    const brief = `wake ${"y".repeat(8000)}`;
    const plan = await planOwnedLaunch(ctx, {
      cfg: { ...loadStrategy(ctx).providers["claude-code"]!, session: "headless" },
      task, execution: validateExecution(undefined), placement: "current",
      workdir: repo, dir: tmpDir(), brief, repoRoots: [repo],
    });
    if (plan.refused !== undefined) throw new Error(plan.refused);
    expect(plan.files.some(file => file.name === "prompt.md" && file.content.includes(brief))).toBe(true);
    expect(plan.launch.argv.every(arg => Buffer.byteLength(arg, "utf8") <= EXECUTOR_ARGV_BYTES)).toBe(true);
    expect(plan.launch.argv).toContain("--resume");
    expect(plan.launch.argv).toContain("sess-spill");
    expect(plan.launch.argv.join("\n")).not.toContain(brief.slice(0, 80));
  });

  test("an OpenCode orchestrator turn does not resume a stored id", async () => {
    const bin = tmpDir();
    const repo = tmpDir();
    const ctx = fakeCtx({ now: NOW, env: { PATH: `${bin}:${process.env.PATH ?? ""}`, HOME: process.env.HOME } });
    mkdirSync(ctx.pacerHome, { recursive: true });
    const created = createTask(ctx, {
      brief: { goal: "orch", repo }, kind: "orchestrate", requestedExecutor: null, timeoutS: 600,
    });
    writeFileSync(join(bin, "opencode"), `#!/bin/sh
if [ "$1" = "session" ]; then
  printf '%s\\n' '[{"id":"newer-title-match","title":"pacer ${created.id}"},{"id":"kept-id","title":"pacer ${created.id}"}]'
  exit 0
fi
exit 0
`);
    chmodSync(join(bin, "opencode"), 0o755);
    const task = updateTask(ctx, created.id, t => {
      t.orchestratorSession = { id: "kept-id", resume: true };
    });
    const argv = await ownedArgv(ctx, task, { ...claudeCfg(), id: "local", via: "opencode", model: "ollama/q", session: "headless" });
    expect(argv).not.toContain("--session");
    expect(argv).not.toContain("kept-id");
    expect(argv).not.toContain("newer-title-match");
  });

  test("a fresh OpenCode orchestrator launch does not resume a title match", async () => {
    const bin = tmpDir();
    const repo = tmpDir();
    const ctx = fakeCtx({ now: NOW, env: { PATH: `${bin}:${process.env.PATH ?? ""}`, HOME: process.env.HOME } });
    const created = createTask(ctx, {
      brief: { goal: "orch", repo }, kind: "orchestrate", requestedExecutor: null, timeoutS: 600,
    });
    writeFileSync(join(bin, "opencode"), `#!/bin/sh
if [ "$1" = "session" ]; then
  printf '%s\\n' '[{"id":"oc-old","title":"pacer ${created.id}"}]'
  exit 0
fi
exit 0
`);
    chmodSync(join(bin, "opencode"), 0o755);
    const argv = await ownedArgv(ctx, created, { ...claudeCfg(), id: "local", via: "opencode", model: "ollama/q", session: "headless" });
    expect(argv.join(" ")).not.toContain("--session");
    expect(argv).not.toContain("oc-old");
    expect(argv).toContain("run");
  });
});

describe("planner session across orchestrator turns", () => {
  test("the first turn assigns a session and owns it only once the attempt records it", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    const task = readTask(ctx, turn.taskId!)!;
    expect(task.orchestratorSession?.id).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/);
    expect(task.orchestratorSession?.resume).toBe(false);
    expect(turn.sessionId ?? "").toBe("");
    expect(getRun(ctx, runId)!.sessionId ?? "").toBe("");
    expect(plannerSessionMarked(ctx, task.orchestratorSession!.id)).toBe(false);
    expect(readPlannerSessionLifecycle(ctx, runId).state).not.toBe("owned");
    expect(task.brief.goal).not.toContain("planner handover");
    const owned = recordAssignedSession(ctx, runId, turn);
    expect(getRun(ctx, runId)!.sessionId).toBe(owned);
    expect(plannerSessionMarked(ctx, owned!)).toBe(true);
    expect(parseSpent(getRun(ctx, runId)!.spent).orchestratorTurns).toBe(1);
  });

  test("a launch that never starts does not resume the assigned id", async () => {
    const ctx = fakeCtx({ now: NOW });
    writePlanner(ctx);
    addDefinition(ctx, chain, "source");
    const run = insertRun(ctx, { workflow: "t/orch-chain", version: 1, repo: tmpDir(), brief: "secret brief" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const failed = await startTurn(ctx, run.id, {
      spawn: () => { throw new Error("No conversation found"); },
      plannerEligible: () => true,
    });
    expect(failed!.status).toBe("failed");
    const phantom = readTask(ctx, failed!.taskId!)?.orchestratorSession?.id;
    expect(getRun(ctx, run.id)!.sessionId ?? "").toBe("");
    expect(phantom).toBeTruthy();
    expect(plannerSessionMarked(ctx, phantom!)).toBe(false);
    expect(readPlannerSessionLifecycle(ctx, run.id).state).not.toBe("owned");
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY + 120 }, run.id, { spawn: () => 1, plannerEligible: () => true });
    const next = readTask(ctx, again!.taskId!)!.orchestratorSession!;
    expect(next.resume).toBe(false);
    expect(next.id).not.toBe(phantom);
    expect(getRun(ctx, run.id)!.sessionId ?? "").toBe("");
  });

  test("a later turn resumes the session the attempt recorded and counts the budget once", async () => {
    const ctx = fakeCtx({ now: NOW });
    const spawn: SpawnRunner = () => 1;
    const { runId, turn } = await firstTurn(ctx, spawn);
    const owned = recordAssignedSession(ctx, runId, turn)!;
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, { spawn, plannerEligible: () => true });
    expect(again).not.toBeNull();
    expect(again!.sessionId).toBe(owned);
    const task = readTask(ctx, again!.taskId!)!;
    expect(task.orchestratorSession).toEqual({ id: owned, resume: true });
    expect(task.brief.goal).not.toContain("planner handover");
    expect(parseSpent(getRun(ctx, runId)!.spent).orchestratorTurns).toBe(2);
    expect(listDecisions(ctx, runId).some(d => d.kind === "session_fallback")).toBe(false);
  });

  test("a runner that cannot resume falls back to a fresh handover and run show says why", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    const owned = recordAssignedSession(ctx, runId, turn)!;
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, {
      spawn: () => 1,
      plannerEligible: () => true,
      runnerSupportsResume: () => false,
    });
    expect(again!.sessionId ?? "").not.toBe(owned);
    const task = readTask(ctx, again!.taskId!)!;
    expect(task.orchestratorSession).toBeUndefined();
    expect(task.brief.goal).toContain("planner handover");
    expect(Buffer.byteLength(task.brief.goal, "utf8")).toBeLessThanOrEqual(32 * 1024);
    const decision = listDecisions(ctx, runId).find(d => d.kind === "session_fallback");
    expect(decision?.reason).toContain("cannot resume");
    const shown = await runCmd(["show", runId], ctx);
    expect(shown.out).toContain(decision!.reason);
  });

  test("a stored session that is not resumable falls back to a fresh handover", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    const owned = recordAssignedSession(ctx, runId, turn)!;
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, {
      spawn: () => 1,
      plannerEligible: () => true,
      sessionResumable: () => false,
    });
    const fresh = readTask(ctx, again!.taskId!)!.orchestratorSession!;
    expect(fresh.resume).toBe(false);
    expect(fresh.id).not.toBe(owned);
    expect(readTask(ctx, again!.taskId!)!.brief.goal).toContain("planner handover");
    expect(listDecisions(ctx, runId).some(d => d.kind === "session_fallback" && /not resumable|gone/i.test(d.reason))).toBe(true);
    expect(parseSpent(getRun(ctx, runId)!.spent).orchestratorTurns).toBe(2);
  });

  test("run.set_planner starts a new session with the handover", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    await settleTurn(ctx, turn.id, { outcome: "done" });
    const rev = getRun(ctx, runId)!.rev;
    await callOp(ctx, "run.set_planner", { id: runId, planner: "codex", expect_rev: rev });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, { spawn: () => 1, plannerEligible: () => true });
    expect(again!.sessionId).toBeUndefined();
    expect(getRun(ctx, runId)!.sessionId).toBeUndefined();
    expect(readTask(ctx, again!.taskId!)!.orchestratorSession).toBeUndefined();
    expect(readTask(ctx, again!.taskId!)!.brief.goal).toContain("planner handover");
    await settleTurn({ ...ctx, now: READY + 1 }, again!.id, { outcome: "done" });
    expect(getRun(ctx, runId)!.planner).toBe("codex");
    expect(getRun(ctx, runId)!.pendingPlanner).toBeUndefined();
  });

  test("a launcher exception is not a native refusal and does not retire the session", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    const owned = recordAssignedSession(ctx, runId, turn)!;
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    let launches = 0;
    const spawn: SpawnRunner = () => {
      launches++;
      throw new Error("No conversation found");
    };
    const again = await startTurn({ ...ctx, now: READY }, runId, {
      spawn, plannerEligible: () => true,
    });
    expect(again!.status).toBe("failed");
    expect(launches).toBe(1);
    expect(getRun(ctx, runId)!.sessionId).toBe(owned);
    expect(plannerSessionMarked(ctx, owned)).toBe(true);
    expect(listDecisions(ctx, runId).some(d => d.kind === "session_fallback" && d.choice === owned)).toBe(false);
    expect(parseSpent(getRun(ctx, runId)!.spent).orchestratorTurns).toBe(1);
  });

  test("a planner that cannot be given an id does not resume one it never created", async () => {
    const ctx = fakeCtx({ now: NOW });
    writePlanner(ctx, "codex");
    addDefinition(ctx, chain, "source");
    const run = insertRun(ctx, { workflow: "t/orch-chain", version: 1, repo: tmpDir(), brief: "secret brief" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const turn = await startTurn(ctx, run.id, { spawn: () => 1, plannerEligible: () => true });
    expect(turn!.sessionId).toBeUndefined();
    expect(getRun(ctx, run.id)!.sessionId).toBeUndefined();
    expect(readTask(ctx, turn!.taskId!)!.orchestratorSession).toBeUndefined();
    updateTask(ctx, turn!.taskId!, t => {
      t.run = {
        dir: tmpDir(), attempt: 1, executor: "codex", startedAt: NOW, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(), agentSession: { id: "codex-sess-1", source: "header" },
      };
    });
    adoptDiscoveredPlannerSession(ctx, run.id, turn!.id, readTask(ctx, turn!.taskId!)!);
    expect(getRun(ctx, run.id)!.sessionId ?? "").toBe("");
    await settleTurn(ctx, turn!.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, run.id, { spawn: () => 1, plannerEligible: () => true });
    expect(again!.sessionId ?? "").toBe("");
    expect(readTask(ctx, again!.taskId!)!.orchestratorSession).toBeUndefined();
    expect(readTask(ctx, again!.taskId!)!.brief.goal).toContain("planner handover");
    expect(listDecisions(ctx, run.id).some(d => d.kind === "session_fallback" && /cannot resume/.test(d.reason))).toBe(true);
  });

  test("an ordinary execution abort does not retire a resumed session", () => {
    const named = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    expect(resumeRejected("No conversation found with session ID")).toBe(false);
    expect(resumeRejected("could not resume")).toBe(false);
    expect(resumeRejected("No conversation found", named)).toBe(false);
    expect(resumeRejected(`{"type":"result","is_error":true,"errors":["No conversation found with session ID: ${named}"]}`, named)).toBe(true);
    expect(resumeRejected('{"subtype":"error_during_execution","is_error":true}')).toBe(false);
  });

  test("a planner change queued during an active turn does not resume the old session", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    const firstId = recordAssignedSession(ctx, runId, turn)!;
    const rev = getRun(ctx, runId)!.rev;
    await callOp(ctx, "run.set_planner", { id: runId, planner: "codex", expect_rev: rev });
    await settleTurn(ctx, turn.id, { outcome: "done" });
    const after = getRun(ctx, runId)!;
    expect(after.planner).toBe("claude-code");
    expect(after.pendingPlanner).toBe("codex");
    expect(after.sessionId).toBe(firstId);
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, { spawn: () => 1, plannerEligible: () => true });
    expect(again!.planner).toBe("codex");
    const task = readTask(ctx, again!.taskId!)!;
    expect(task.brief.goal).toContain("planner handover");
    expect(task.orchestratorSession?.id).not.toBe(firstId);
    expect(task.orchestratorSession?.resume).not.toBe(true);
    expect(again!.sessionId).not.toBe(firstId);
  });

  test("a planner change during a handover stays queued until that planner launches", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    await settleTurn(ctx, turn.id, { outcome: "done" });
    let rev = getRun(ctx, runId)!.rev;
    await callOp(ctx, "run.set_planner", { id: runId, planner: "codex", expect_rev: rev });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const handover = await startTurn({ ...ctx, now: READY }, runId, { spawn: () => 1, plannerEligible: () => true });
    expect(handover!.planner).toBe("codex");
    rev = getRun(ctx, runId)!.rev;
    await callOp(ctx, "run.set_planner", { id: runId, planner: "cursor", expect_rev: rev });
    await settleTurn({ ...ctx, now: READY + 1 }, handover!.id, { outcome: "done" });
    const after = getRun(ctx, runId)!;
    expect(after.pendingPlanner).toBe("cursor");
    expect(after.planner).toBe("claude-code");
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#3", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const next = await startTurn({ ...ctx, now: READY + 2 }, runId, { spawn: () => 1, plannerEligible: () => true });
    expect(next!.planner).toBe("cursor");
    expect(readTask(ctx, next!.taskId!)!.brief.goal).toContain("planner handover");
    expect(readTask(ctx, next!.taskId!)!.orchestratorSession?.resume).not.toBe(true);
  });

  test("switching back to OpenCode does not resume a retired title match", async () => {
    const ctx = fakeCtx({ now: NOW, env: { PATH: `${process.env.PATH ?? ""}`, HOME: process.env.HOME } });
    writeOpencodePlanner(ctx);
    addDefinition(ctx, chain, "source");
    const run = insertRun(ctx, { workflow: "t/orch-chain", version: 1, repo: tmpDir(), brief: "secret brief" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const spawn: SpawnRunner = () => 1;
    const first = await startTurn(ctx, run.id, { spawn, plannerEligible: () => true });
    const taskId = first!.taskId!;
    updateTask(ctx, taskId, t => {
      t.run = {
        dir: tmpDir(), attempt: 1, executor: "opencode", startedAt: NOW, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(), agentSession: { id: "oc-old", source: "lookup" },
      };
    });
    adoptDiscoveredPlannerSession(ctx, run.id, first!.id, readTask(ctx, taskId)!);
    expect(getRun(ctx, run.id)!.sessionId ?? "").toBe("");
    await settleTurn(ctx, first!.id, { outcome: "done" });
    let rev = getRun(ctx, run.id)!.rev;
    await callOp(ctx, "run.set_planner", { id: run.id, planner: "claude-code", expect_rev: rev });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const claude = await startTurn({ ...ctx, now: READY }, run.id, { spawn, plannerEligible: () => true });
    expect(readTask(ctx, claude!.taskId!)!.brief.goal).toContain("planner handover");
    await settleTurn({ ...ctx, now: READY + 1 }, claude!.id, { outcome: "done" });
    rev = getRun(ctx, run.id)!.rev;
    await callOp(ctx, "run.set_planner", { id: run.id, planner: "opencode", expect_rev: rev });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#3", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const back = await startTurn({ ...ctx, now: READY + 2 }, run.id, { spawn, plannerEligible: () => true });
    const task = readTask(ctx, back!.taskId!)!;
    expect(task.orchestratorSession?.resume).not.toBe(true);
    expect(task.orchestratorSession?.id).not.toBe("oc-old");
    const bin = tmpDir();
    writeFileSync(join(bin, "opencode"), `#!/bin/sh
if [ "$1" = "session" ]; then
  printf '%s\\n' '[{"id":"oc-old","title":"pacer ${task.id}"}]'
  exit 0
fi
exit 0
`);
    chmodSync(join(bin, "opencode"), 0o755);
    const argv = await ownedArgv(
      { ...ctx, env: { ...ctx.env, PATH: `${bin}:${process.env.PATH ?? ""}`, HOME: process.env.HOME } },
      task,
      { ...claudeCfg(), id: "opencode", via: "opencode", model: "ollama/q", session: "headless" },
    );
    expect(argv).not.toContain("--session");
    expect(argv).not.toContain("oc-old");
  });

  test("an OpenCode fallback does not resume a retired session that is still listed", async () => {
    const ctx = fakeCtx({ now: NOW });
    writeOpencodePlanner(ctx);
    addDefinition(ctx, chain, "source");
    const run = insertRun(ctx, { workflow: "t/orch-chain", version: 1, repo: tmpDir(), brief: "secret brief" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const first = await startTurn(ctx, run.id, { spawn: () => 1, plannerEligible: () => true });
    updateTask(ctx, first!.taskId!, t => {
      t.run = {
        dir: tmpDir(), attempt: 1, executor: "opencode", startedAt: NOW, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(), agentSession: { id: "oc-old", source: "lookup" },
      };
    });
    adoptDiscoveredPlannerSession(ctx, run.id, first!.id, readTask(ctx, first!.taskId!)!);
    await settleTurn(ctx, first!.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, run.id, {
      spawn: () => 1, plannerEligible: () => true, sessionResumable: () => false,
    });
    const task = readTask(ctx, again!.taskId!)!;
    expect(task.brief.goal).toContain("planner handover");
    expect(task.orchestratorSession?.id).not.toBe("oc-old");
    const bin = tmpDir();
    writeFileSync(join(bin, "opencode"), `#!/bin/sh
if [ "$1" = "session" ]; then
  printf '%s\\n' '[{"id":"oc-old","title":"pacer ${task.id}"}]'
  exit 0
fi
exit 0
`);
    chmodSync(join(bin, "opencode"), 0o755);
    const argv = await ownedArgv(
      { ...ctx, env: { ...ctx.env, PATH: `${bin}:${process.env.PATH ?? ""}`, HOME: process.env.HOME } },
      task,
      { ...claudeCfg(), id: "opencode", via: "opencode", model: "ollama/q", session: "headless" },
    );
    expect(argv).not.toContain("oc-old");
    expect(argv).not.toContain("--session");
  });

  test("an interactive turn does not persist a native id the launch does not use", async () => {
    const ctx = fakeCtx({ now: NOW, env: { PATH: process.env.PATH, HOME: process.env.HOME } });
    writePlanner(ctx);
    addDefinition(ctx, attended, "source");
    const run = insertRun(ctx, { workflow: "t/attended", version: 1, repo: tmpDir(), brief: "secret brief" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "orchestrator_step", ref: stepWakeRef(run.id, "brainstorm", 1),
      createdAt: NOW - COALESCE_WINDOW_S,
    });
    const turn = await startTurn(ctx, run.id, { spawn: () => 1, plannerEligible: () => true });
    const task = readTask(ctx, turn!.taskId!)!;
    expect(task.interactive).toBe(true);
    expect(turn!.sessionId).toBeUndefined();
    expect(task.orchestratorSession?.id).toBeUndefined();
    expect(task.brief.goal).toContain("planner handover");
    expect(listDecisions(ctx, run.id).some(d => d.kind === "session_fallback" && /interactive/i.test(d.reason))).toBe(true);
    const argv = await ownedArgv(ctx, task, { ...claudeCfg(), session: "interactive" });
    expect(argv).not.toContain("--resume");
    expect(argv).not.toContain("--session-id");
    updateTask(ctx, task.id, t => {
      t.run = {
        dir: tmpDir(), attempt: 1, executor: "claude-code", startedAt: NOW, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(), agentSession: { id: "real-interactive", source: "lookup" },
      };
    });
    adoptDiscoveredPlannerSession(ctx, run.id, turn!.id, readTask(ctx, task.id)!);
    expect(getRun(ctx, run.id)!.sessionId ?? "").toBe("");
    await settleTurn(ctx, turn!.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const headless = await startTurn({ ...ctx, now: READY }, run.id, { spawn: () => 1, plannerEligible: () => true });
    expect(headless!.sessionId ?? "").not.toBe("real-interactive");
    expect(readTask(ctx, headless!.taskId!)!.orchestratorSession?.id).not.toBe("real-interactive");
    expect(readTask(ctx, headless!.taskId!)!.orchestratorSession?.resume).not.toBe(true);
  });

  test("a headless session is not reused as the id of an interactive turn that does not resume it", async () => {
    const interactive = fakeCtx({ now: READY, env: { PATH: process.env.PATH, HOME: process.env.HOME } });
    writePlanner(interactive);
    addDefinition(interactive, attended, "source");
    const run = insertRun(interactive, { workflow: "t/attended", version: 1, repo: tmpDir(), brief: "secret brief" });
    addWakeup(workflowDatabase(interactive), {
      runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const first = await startTurn(interactive, run.id, { spawn: () => 1, plannerEligible: () => true });
    const stored = recordAssignedSession(interactive, run.id, first!)!;
    await settleTurn(interactive, first!.id, { outcome: "done" });
    addWakeup(workflowDatabase(interactive), {
      runId: run.id, cause: "orchestrator_step", ref: stepWakeRef(run.id, "brainstorm", 1),
      createdAt: NOW - COALESCE_WINDOW_S,
    });
    const live = await startTurn({ ...interactive, now: READY + 1 }, run.id, { spawn: () => 1, plannerEligible: () => true });
    const task = readTask(interactive, live!.taskId!)!;
    expect(task.interactive).toBe(true);
    expect(task.brief.goal).toContain("planner handover");
    expect(task.orchestratorSession?.id).not.toBe(stored);
    expect(live!.sessionId).not.toBe(stored);
    const argv = await ownedArgv(interactive, task, { ...claudeCfg(), session: "interactive" });
    expect(argv).not.toContain(stored);
    expect(listDecisions(interactive, run.id).some(d => d.kind === "session_fallback" && /interactive/i.test(d.reason))).toBe(true);
    updateTask(interactive, task.id, t => {
      t.run = {
        dir: tmpDir(), attempt: 1, executor: "claude-code", startedAt: READY + 1, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(), agentSession: { id: "from-interactive", source: "lookup" },
      };
    });
    adoptDiscoveredPlannerSession(interactive, run.id, live!.id, readTask(interactive, task.id)!);
    await settleTurn({ ...interactive, now: READY + 2 }, live!.id, { outcome: "done" });
    addWakeup(workflowDatabase(interactive), {
      runId: run.id, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const next = await startTurn({ ...interactive, now: READY + 3 }, run.id, { spawn: () => 1, plannerEligible: () => true });
    expect(next!.sessionId).toBe(stored);
    expect(next!.sessionId).not.toBe("from-interactive");
    expect(readTask(interactive, next!.taskId!)!.orchestratorSession).toEqual({ id: stored, resume: true });
  });

  test("a failed resume is retired from the runner signal, then the same turn hands over once", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    const dead = recordAssignedSession(ctx, runId, turn)!;
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    let launches = 0;
    const spawn: SpawnRunner = () => {
      launches++;
      return 1;
    };
    const again = await startTurn({ ...ctx, now: READY }, runId, { spawn, plannerEligible: () => true });
    expect(readTask(ctx, again!.taskId!)!.orchestratorSession).toEqual({ id: dead, resume: true });
    updateTask(ctx, again!.taskId!, t => {
      t.state = "failed";
      t.result = {
        status: "failed", executor: "claude-code", model: null, files: "", backend: "direct",
        report: "ordinary stdout from the agent",
        resumeRejected: true,
      };
    });
    await orchestrateRuns({ ...ctx, now: READY }, { spawn, plannerEligible: () => true });
    const continued = getTurn(ctx, again!.id)!;
    expect(continued.status).toBe("running");
    expect(claimedWakeups(ctx, again!.id)).toHaveLength(1);
    const task = readTask(ctx, again!.taskId!)!;
    expect(task.state).toBe("queued");
    expect(task.brief.goal).toContain("planner handover");
    expect(task.orchestratorSession?.id).not.toBe(dead);
    expect(task.orchestratorSession?.resume).not.toBe(true);
    expect(parseSpent(getRun(ctx, runId)!.spent).orchestratorTurns).toBe(2);
    expect(listDecisions(ctx, runId).some(d => d.kind === "session_fallback" && d.choice === dead)).toBe(true);
    expect(plannerSessionMarked(ctx, dead)).toBe(false);
    expect(launches).toBe(2);
    const replacement = task.orchestratorSession!.id;
    updateTask(ctx, again!.taskId!, t => {
      t.run = {
        dir: tmpDir(), attempt: 2, executor: "claude-code", startedAt: READY, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(),
        agentSession: { id: replacement, source: "assigned" },
      };
    });
    adoptDiscoveredPlannerSession(ctx, runId, again!.id, readTask(ctx, again!.taskId!)!);
    await settleTurn({ ...ctx, now: READY + 1 }, again!.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#3", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const fresh = await startTurn({ ...ctx, now: READY + 2 }, runId, { spawn, plannerEligible: () => true });
    expect(fresh!.sessionId).toBe(replacement);
    expect(fresh!.sessionId).not.toBe(dead);
    expect(readTask(ctx, fresh!.taskId!)!.orchestratorSession?.resume).toBe(true);
  });

  test("a limit and an ordinary failure do not retire a session whose report mentions a missing session", async () => {
    const limitCtx = fakeCtx({ now: NOW });
    const limitRun = await firstTurn(limitCtx);
    const limitId = recordAssignedSession(limitCtx, limitRun.runId, limitRun.turn)!;
    await settleTurn(limitCtx, limitRun.turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(limitCtx), {
      runId: limitRun.runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const limited = await startTurn({ ...limitCtx, now: READY }, limitRun.runId, { spawn: () => 1, plannerEligible: () => true });
    updateTask(limitCtx, limited!.taskId!, t => {
      t.state = "limit";
      t.result = {
        status: "limit", executor: "claude-code", model: null, files: "", backend: "direct",
        report: "No conversation found\nusage limit",
      };
    });
    await orchestrateRuns({ ...limitCtx, now: READY }, { spawn: () => 1, plannerEligible: () => true });
    expect(getRun(limitCtx, limitRun.runId)!.sessionId).toBe(limitId);
    expect(plannerSessionMarked(limitCtx, limitId)).toBe(true);
    expect(listDecisions(limitCtx, limitRun.runId).some(d => d.kind === "session_fallback")).toBe(false);

    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    const owned = recordAssignedSession(ctx, runId, turn)!;
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, { spawn: () => 1, plannerEligible: () => true });
    updateTask(ctx, again!.taskId!, t => {
      t.state = "failed";
      t.result = {
        status: "failed", executor: "claude-code", model: null, files: "", backend: "direct",
        report: "No conversation found while summarising the failure",
      };
    });
    await orchestrateRuns({ ...ctx, now: READY }, { spawn: () => 1, plannerEligible: () => true });
    expect(getTurn(ctx, again!.id)!.status).toBe("failed");
    expect(getRun(ctx, runId)!.sessionId).toBe(owned);
    expect(plannerSessionMarked(ctx, owned)).toBe(true);
    expect(listDecisions(ctx, runId).some(d => d.kind === "session_fallback")).toBe(false);
    expect(readTask(ctx, again!.taskId!)!.brief.goal).not.toContain("planner handover");
  });

  test("resume rejection is Claude's structured result naming the requested session", () => {
    const named = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    const structured = `{"type":"result","is_error":true,"errors":["No conversation found with session ID: ${named}"]}`;
    expect(nativeResumeRejected({
      resumed: true, code: 1, stdout: "ordinary stdout from the agent", stderr: "No conversation found",
      sessionId: named,
    })).toBe(false);
    expect(nativeResumeRejected({
      resumed: true, code: 1, stdout: structured, stderr: "Application log:\nSession not found\nExit 1",
      sessionId: named,
    })).toBe(true);
    expect(resumeRejected(structured, "bbbbbbbb-cccc-dddd-eeee-ffffffffffff")).toBe(false);
    expect(resumeRejected("could not resume", named)).toBe(false);
    expect(resumeRejected(structured)).toBe(false);
    expect(nativeResumeRejected({
      resumed: true, code: 1, stdout: "No conversation found", stderr: "", limitHit: true,
    })).toBe(false);
    expect(nativeResumeRejected({
      resumed: false, code: 1, stdout: "", stderr: "session not found",
    })).toBe(false);
    expect(nativeResumeRejected({
      resumed: true, code: 0, stdout: "", stderr: "could not resume",
    })).toBe(false);
    expect(nativeResumeRejected({
      resumed: true, code: 1, stdout: "unrelated failure", stderr: "error_during_execution",
    })).toBe(false);
    expect(nativeResumeRejected({
      resumed: true, code: 1,
      stdout: "Test suite failed: expected session not found on missing cache entries",
      stderr: "Unrelated process failure",
    })).toBe(false);
    expect(resumeRejected("No conversation found while summarising the failure")).toBe(false);
  });

  test("a prior turn with no discovered session id hands over instead of looking like the first turn", async () => {
    const ctx = fakeCtx({ now: NOW });
    writePlanner(ctx, "codex");
    addDefinition(ctx, chain, "source");
    const run = insertRun(ctx, { workflow: "t/orch-chain", version: 1, repo: tmpDir(), brief: "secret brief" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const turn = await startTurn(ctx, run.id, { spawn: () => 1, plannerEligible: () => true });
    expect(turn!.sessionId).toBeUndefined();
    expect(readTask(ctx, turn!.taskId!)!.brief.goal).toContain("planner handover");
    expect(listDecisions(ctx, run.id).some(d => d.kind === "session_fallback" && /cannot resume/.test(d.reason))).toBe(true);
    await settleTurn(ctx, turn!.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, run.id, { spawn: () => 1, plannerEligible: () => true });
    expect(again!.sessionId).toBeUndefined();
    expect(readTask(ctx, again!.taskId!)!.brief.goal).toContain("planner handover");
    expect(listDecisions(ctx, run.id).filter(d => d.kind === "session_fallback" && /cannot resume/.test(d.reason))).toHaveLength(2);
  });

  test("an unusable stored session id hands over instead of being skipped", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    await settleTurn(ctx, turn.id, { outcome: "done" });
    const rev = getRun(ctx, runId)!.rev;
    updateRun(ctx, runId, rev, { sessionId: "not a valid id" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, { spawn: () => 1, plannerEligible: () => true });
    expect(again!.sessionId ?? "").not.toBe("not a valid id");
    expect(readTask(ctx, again!.taskId!)!.orchestratorSession?.id).toMatch(/^[0-9a-f-]{36}$/);
    expect(readTask(ctx, again!.taskId!)!.brief.goal).toContain("planner handover");
    expect(listDecisions(ctx, runId).some(d => d.kind === "session_fallback" && /not usable/i.test(d.reason))).toBe(true);
  });

  test("the session marker is replaced atomically and a marker failure does not block settlement", async () => {
    const ctx = fakeCtx({ now: NOW });
    markPlannerSession(ctx, "sess-atomic");
    const path = plannerSessionPath(ctx, "sess-atomic")!;
    expect(readFileSync(path, "utf8")).toBe("resumable\n");
    expect(statSync(path).mode & 0o777).toBe(0o600);
    expect(statSync(join(ctx.pacerHome, "planner-sessions")).mode & 0o777).toBe(0o700);
    const blocked = fakeCtx({ now: NOW });
    mkdirSync(blocked.pacerHome, { recursive: true });
    writeFileSync(join(blocked.pacerHome, "planner-sessions"), "not-a-directory");
    expect(() => markPlannerSession(blocked, "sess-atomic")).not.toThrow();
    expect(() => clearPlannerSession(blocked, "sess-atomic")).not.toThrow();

    const { runId, turn } = await firstTurn(ctx);
    recordAssignedSession(ctx, runId, turn);
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, { spawn: () => 1, plannerEligible: () => true });
    expect(readTask(ctx, again!.taskId!)!.orchestratorSession?.resume).toBe(true);
    const markerDir = join(ctx.pacerHome, "planner-sessions");
    rmSync(markerDir, { recursive: true, force: true });
    writeFileSync(markerDir, "not-a-directory");
    updateTask(ctx, again!.taskId!, t => {
      t.state = "failed";
      t.result = {
        status: "failed", executor: "claude-code", model: null, files: "", backend: "direct",
        report: "ordinary stdout", resumeRejected: true,
      };
      t.run = {
        dir: tmpDir(), attempt: 1, executor: "claude-code", startedAt: NOW, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(), agentSession: { id: "discovered-but-unwritable", source: "header" },
      };
    });
    await orchestrateRuns({ ...ctx, now: READY }, { spawn: () => 1, plannerEligible: () => true });
    expect(getTurn(ctx, again!.id)!.status).toBe("running");
    expect(readTask(ctx, again!.taskId!)!.brief.goal).toContain("planner handover");
    expect(getRun(ctx, runId)!.sessionId ?? "").not.toBe("discovered-but-unwritable");
  });

  test("switching away and back never resumes the earlier session", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    const owned = recordAssignedSession(ctx, runId, turn)!;
    const native = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    let rev = getRun(ctx, runId)!.rev;
    await callOp(ctx, "run.set_planner", { id: runId, planner: "codex", expect_rev: rev });
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const handover = await startTurn({ ...ctx, now: READY }, runId, { spawn: () => 1, plannerEligible: () => true });
    expect(handover!.planner).toBe("codex");
    updateTask(ctx, handover!.taskId!, t => {
      t.run = {
        dir: tmpDir(), attempt: 1, executor: "codex", startedAt: READY, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(), agentSession: { id: native, source: "header" },
      };
    });
    adoptDiscoveredPlannerSession(ctx, runId, handover!.id, readTask(ctx, handover!.taskId!)!);
    expect(getRun(ctx, runId)!.sessionId).toBe(owned);
    rev = getRun(ctx, runId)!.rev;
    await callOp(ctx, "run.set_planner", { id: runId, planner: "claude-code", expect_rev: rev });
    await settleTurn({ ...ctx, now: READY + 1 }, handover!.id, { outcome: "done" });
    const after = getRun(ctx, runId)!;
    expect(after.planner).toBe("claude-code");
    expect(after.pendingPlanner).toBe("claude-code");
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#3", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const third = await startTurn({ ...ctx, now: READY + 2 }, runId, { spawn: () => 1, plannerEligible: () => true });
    const task = readTask(ctx, third!.taskId!)!;
    expect(third!.planner).toBe("claude-code");
    // run.set_planner always starts a new session: the original id is never resumed again.
    expect(task.orchestratorSession?.resume).not.toBe(true);
    expect(task.orchestratorSession?.id).not.toBe(owned);
    expect(task.orchestratorSession?.id).not.toBe(native);
    expect(task.brief.goal).toContain("planner handover");
  });

  test("a failed handover keeps the session for the planner that created it", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    const owned = recordAssignedSession(ctx, runId, turn)!;
    const native = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff";
    let rev = getRun(ctx, runId)!.rev;
    await callOp(ctx, "run.set_planner", { id: runId, planner: "codex", expect_rev: rev });
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const handover = await startTurn({ ...ctx, now: READY }, runId, { spawn: () => 1, plannerEligible: () => true });
    updateTask(ctx, handover!.taskId!, t => {
      t.run = {
        dir: tmpDir(), attempt: 1, executor: "codex", startedAt: READY, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(), agentSession: { id: native, source: "header" },
      };
    });
    adoptDiscoveredPlannerSession(ctx, runId, handover!.id, readTask(ctx, handover!.taskId!)!);
    await settleTurn({ ...ctx, now: READY + 1 }, handover!.id, { outcome: "failed", reason: "crash" });
    expect(getRun(ctx, runId)!.sessionId).toBe(owned);
    expect(getRun(ctx, runId)!.pendingPlanner).toBe("codex");
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#3", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const retry = await startTurn({ ...ctx, now: READY + 120 }, runId, { spawn: () => 1, plannerEligible: () => true });
    expect(retry!.planner).toBe("codex");
    expect(retry!.sessionId ?? "").not.toBe(native);
    expect(readTask(ctx, retry!.taskId!)!.orchestratorSession?.resume).not.toBe(true);
    expect(readTask(ctx, retry!.taskId!)!.brief.goal).toContain("planner handover");
    expect(getRun(ctx, runId)!.sessionId).toBe(owned);
  });

  test("a refused resume is recovered before the claimed step fails, including the last budgeted turn", async () => {
    const ctx = fakeCtx({ now: NOW });
    writePlanner(ctx);
    const flow: WorkflowDef = {
      id: "t/refuse-step",
      version: 1,
      entry: "plan",
      policy: { budget: { orchestrator_turns: 2 } },
      steps: {
        plan: { type: "agent", role: "orchestrator", prompt: "PLAN-PROMPT-UNIQUE" },
        end: { type: "end" },
      },
      edges: [{ from: "plan", to: "end" }],
    };
    addDefinition(ctx, flow, "source");
    const spawn: SpawnRunner = () => 1;
    const orch = { spawn, plannerEligible: () => true };
    const started = await startRun(ctx, { workflow: flow.id, repo: tmpDir(), brief: "Build it" }, spawn);
    ctx.now = READY;
    await advanceRuns(ctx, spawn, undefined, orch);
    const first = liveTurn(ctx, started.id)!;
    expect(stepsOfRun(ctx, started.id).find(step => step.stepId === "plan")!.status).toBe("running");
    recordAssignedSession(ctx, started.id, first);
    await settleTurn(ctx, first.id, { outcome: "done" });
    const plan = stepsOfRun(ctx, started.id).find(step => step.stepId === "plan")!;
    addWakeup(workflowDatabase(ctx), {
      runId: started.id, cause: "orchestrator_step",
      ref: stepWakeRef(started.id, plan.stepId, plan.attempt), createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn(ctx, started.id, orch);
    expect(readTask(ctx, again!.taskId!)!.orchestratorSession?.resume).toBe(true);
    updateTask(ctx, again!.taskId!, t => {
      t.state = "failed";
      t.result = {
        status: "failed", executor: "claude-code", model: null, files: "", backend: "direct",
        report: "ordinary stdout from the agent",
        resumeRejected: true,
      };
    });
    await advanceRuns(ctx, spawn, undefined, orch);
    const step = stepsOfRun(ctx, started.id).find(row => row.stepId === "plan")!;
    expect(step.status).toBe("running");
    const task = readTask(ctx, again!.taskId!)!;
    expect(task.state).toBe("queued");
    expect(task.brief.goal).toContain("PLAN-PROMPT-UNIQUE");
    expect(task.brief.goal).toContain("planner handover");
    expect(getTurn(ctx, again!.id)!.status).toBe("running");
    expect(claimedWakeups(ctx, again!.id).some(wake => wake.cause === "orchestrator_step")).toBe(true);
    expect(parseSpent(getRun(ctx, started.id)!.spent).orchestratorTurns).toBe(2);
    const replacement = task.orchestratorSession!.id;
    recordStepResult(ctx, again!.taskId!, { ok: true });
    updateTask(ctx, again!.taskId!, t => {
      t.state = "done";
      t.run = {
        dir: tmpDir(), attempt: 2, executor: "claude-code", startedAt: again!.startedAt, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(),
        agentSession: { id: replacement, source: "assigned" },
      };
    });
    await advanceRuns(ctx, spawn, undefined, orch);
    expect(stepsOfRun(ctx, started.id).find(row => row.stepId === "plan")!.status).toBe("done");
    expect(getRun(ctx, started.id)!.status).toBe("done");
    expect(getRun(ctx, started.id)!.sessionId).toBe(replacement);
  });

  test("the attempt records a refused resume only from Claude's structured result", async () => {
    const positive = await refusedResumeAttempt(
      '{"type":"result","is_error":true,"errors":["No conversation found with session ID: dead-session-id"]}',
      "ordinary stderr",
    );
    expect(positive.exec.code).toBe(1);
    expect(positive.resumeRejected).toBe(true);
    const negative = await refusedResumeAttempt(
      "Test suite failed: expected session not found on missing cache entries",
      "Unrelated process failure",
    );
    expect(negative.exec.code).toBe(1);
    expect(negative.resumeRejected).toBeUndefined();
    const quoted = await refusedResumeAttempt(
      "Test assertion failed; expected error text No conversation found with session ID example-id but got a different message",
      "unrelated process failure",
    );
    expect(quoted.resumeRejected).toBeUndefined();
    const logged = await refusedResumeAttempt(
      "Unexpected application log:\nSession not found: cache-entry",
      "No conversation found",
    );
    expect(logged.resumeRejected).toBeUndefined();
  }, 30_000);

  test("startup recovery continues a refused resume and does not drop the wake-up", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { started, again } = await refusedLiveResume(ctx);
    let launches = 0;
    const handled = await recoverOrphanTurns(ctx, {
      spawn: () => { launches++; return 1; },
      plannerEligible: () => true,
    });
    expect(handled).toBeGreaterThan(0);
    expect(launches).toBe(1);
    const task = readTask(ctx, again.taskId!)!;
    expect(task.state).toBe("queued");
    expect(task.brief.goal).toContain("PLAN-PROMPT-UNIQUE");
    expect(task.brief.goal).toContain("planner handover");
    expect(getTurn(ctx, again.id)!.status).toBe("running");
    expect(claimedWakeups(ctx, again.id).some(wake => wake.cause === "orchestrator_step")).toBe(true);
    expect(stepsOfRun(ctx, started.id).find(step => step.stepId === "plan")!.status).toBe("running");
    expect(parseSpent(getRun(ctx, started.id)!.spent).orchestratorTurns).toBe(2);
  });

  test("two concurrent recoveries launch one handover", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { started, again } = await refusedLiveResume(ctx);
    let launches = 0;
    const deps = {
      spawn: () => { launches++; return 1; },
      plannerEligible: () => true,
    };
    await Promise.all([
      recoverRejectedResumes(ctx, deps),
      recoverRejectedResumes(ctx, deps),
    ]);
    expect(launches).toBe(1);
    expect(listDecisions(ctx, started.id).filter(d => d.kind === "session_fallback")).toHaveLength(1);
    const task = readTask(ctx, again.taskId!)!;
    expect(task.state).toBe("queued");
    expect(task.orchestratorSession?.resume).toBe(false);
    expect(task.brief.goal).toContain("planner handover");
    expect(getTurn(ctx, again.id)!.status).toBe("running");
  });

});

async function refusedLiveResume(ctx: Ctx) {
  writePlanner(ctx);
  const flow: WorkflowDef = {
    id: "t/refuse-startup",
    version: 1,
    entry: "plan",
    policy: { budget: { orchestrator_turns: 2 } },
    steps: {
      plan: { type: "agent", role: "orchestrator", prompt: "PLAN-PROMPT-UNIQUE" },
      end: { type: "end" },
    },
    edges: [{ from: "plan", to: "end" }],
  };
  addDefinition(ctx, flow, "source");
  const spawn: SpawnRunner = () => 1;
  const orch = { spawn, plannerEligible: () => true };
  const started = await startRun(ctx, { workflow: flow.id, repo: tmpDir(), brief: "Build it" }, spawn);
  ctx.now = READY;
  await advanceRuns(ctx, spawn, undefined, orch);
  const first = liveTurn(ctx, started.id)!;
  recordAssignedSession(ctx, started.id, first);
  await settleTurn(ctx, first.id, { outcome: "done" });
  const plan = stepsOfRun(ctx, started.id).find(step => step.stepId === "plan")!;
  addWakeup(workflowDatabase(ctx), {
    runId: started.id, cause: "orchestrator_step",
    ref: stepWakeRef(started.id, plan.stepId, plan.attempt), createdAt: NOW - COALESCE_WINDOW_S,
  });
  const again = await startTurn(ctx, started.id, orch);
  if (readTask(ctx, again!.taskId!)?.orchestratorSession?.resume !== true) {
    throw new Error("refusedLiveResume did not resume the recorded session");
  }
  updateTask(ctx, again!.taskId!, t => {
    t.state = "failed";
    t.result = {
      status: "failed", executor: "claude-code", model: null, files: "", backend: "direct",
      report: "ordinary stdout",
      resumeRejected: true,
    };
  });
  return { started, again: again! };
}

async function refusedResumeAttempt(stdout: string, stderr: string) {
  const bin = tmpDir();
  const ctx = fakeCtx({ now: NOW });
  ctx.env = {
    ...ctx.env, PATH: `${bin}:/usr/bin:/bin`, HOME: ctx.home,
    PACER_HOME: ctx.pacerHome, PACER_LOGIN_ENV: "off",
  };
  writeFileSync(join(bin, "stdout.txt"), stdout);
  writeFileSync(join(bin, "stderr.txt"), stderr);
  writeFileSync(join(bin, "claude"), `#!/bin/sh
found=0
for arg in "$@"; do [ "$arg" = --resume ] && found=1; done
if [ "$found" = 1 ]; then
  cat ${JSON.stringify(join(bin, "stdout.txt"))}
  cat ${JSON.stringify(join(bin, "stderr.txt"))} >&2
  exit 1
fi
exit 0
`);
  chmodSync(join(bin, "claude"), 0o755);
  const task = createTask(ctx, {
    brief: { goal: "resume me", repo: tmpDir() }, kind: "orchestrate",
    requestedExecutor: "claude-code", timeoutS: 30,
  });
  updateTask(ctx, task.id, t => {
    t.state = "running";
    t.orchestratorSession = { id: "dead-session-id", resume: true };
  });
  return runAttempt(ctx, { ...claudeCfg(), session: "headless" }, readTask(ctx, task.id)!);
}

function writeOpencodePlanner(ctx: Ctx): void {
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"),
    "planner: opencode\nproviders:\n  opencode: { via: opencode, model: ollama/q, usage: unmetered }\n  claude-code: {}\n  codex: {}\n  cursor: {}\n");
}

const attended: WorkflowDef = {
  id: "t/attended",
  version: 1,
  entry: "brainstorm",
  steps: {
    brainstorm: { type: "agent", role: "orchestrator", interactive: true, prompt: "Think" },
    one: { type: "agent", kind: "research", prompt: "One" },
    two: { type: "end" },
  },
  edges: [{ from: "brainstorm", to: "one" }, { from: "one", to: "two" }],
};

async function ownedArgv(ctx: Ctx, task: TaskRecord, cfg: ProviderCfg): Promise<string[]> {
  const repo = task.brief.repo;
  const plan = await planOwnedLaunch(ctx, {
    cfg, task, execution: validateExecution(undefined), placement: "current",
    workdir: repo, dir: tmpDir(), brief: task.brief.goal, repoRoots: [repo],
  });
  if (plan.refused !== undefined) throw new Error(plan.refused);
  return plan.launch.argv;
}

function writeAllPlanners(ctx: Ctx, planner: string): void {
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"),
    `planner: ${planner}\nexecution: { backend: direct, launch_mode: headless, worktree: never }\nproviders:\n  claude-code: {}\n  codex: {}\n  cursor: {}\n  opencode: { via: opencode, model: ollama/q, usage: unmetered }\n`);
}


describe("resume stays on the proved Claude path", () => {
  for (const runner of ["codex", "cursor", "opencode"] as const) {
    test(`${runner} hands over every turn and does not adopt a discovered id`, async () => {
      const ctx = fakeCtx({ now: NOW });
      writeAllPlanners(ctx, runner);
      addDefinition(ctx, chain, "source");
      const run = insertRun(ctx, { workflow: "t/orch-chain", version: 1, repo: tmpDir(), brief: "secret brief" });
      addWakeup(workflowDatabase(ctx), {
        runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
      });
      const turn = await startTurn(ctx, run.id, { spawn: () => 1, plannerEligible: () => true });
      expect(readTask(ctx, turn!.taskId!)!.brief.goal).toContain("planner handover");
      expect(readTask(ctx, turn!.taskId!)!.orchestratorSession).toBeUndefined();
      expect(getRun(ctx, run.id)!.sessionId ?? "").toBe("");
      updateTask(ctx, turn!.taskId!, t => {
        t.run = {
          dir: tmpDir(), attempt: 1, executor: runner, startedAt: turn!.startedAt, mode: "current",
          workdir: tmpDir(), logFile: tmpDir(),
          agentSession: { id: "discovered-foreign-id", source: "header" },
        };
      });
      adoptDiscoveredPlannerSession(ctx, run.id, turn!.id, readTask(ctx, turn!.taskId!)!);
      expect(getRun(ctx, run.id)!.sessionId ?? "").toBe("");
      await settleTurn(ctx, turn!.id, { outcome: "done" });
      addWakeup(workflowDatabase(ctx), {
        runId: run.id, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
      });
      const again = await startTurn({ ...ctx, now: READY }, run.id, { spawn: () => 1, plannerEligible: () => true });
      expect(again!.sessionId ?? "").toBe("");
      expect(readTask(ctx, again!.taskId!)!.orchestratorSession?.resume).not.toBe(true);
      expect(readTask(ctx, again!.taskId!)!.brief.goal).toContain("planner handover");
    });
  }

  test("a settled Claude attempt owns only the id it was assigned", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    const assigned = readTask(ctx, turn.taskId!)!.orchestratorSession!.id;
    updateTask(ctx, turn.taskId!, t => {
      t.state = "done";
      t.run = {
        dir: tmpDir(), attempt: 1, executor: "claude-code", startedAt: turn.startedAt, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(),
        agentSession: { id: "bbbbbbbb-cccc-dddd-eeee-ffffffffffff", source: "header" },
      };
    });
    await orchestrateRuns(ctx, { spawn: () => 1, plannerEligible: () => true });
    expect(getRun(ctx, runId)!.sessionId ?? "").toBe("");

    const matched = fakeCtx({ now: NOW });
    const again = await firstTurn(matched);
    const owned = readTask(matched, again.turn.taskId!)!.orchestratorSession!.id;
    updateTask(matched, again.turn.taskId!, t => {
      t.state = "done";
      t.run = {
        dir: tmpDir(), attempt: 1, executor: "claude-code", startedAt: again.turn.startedAt, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(),
        agentSession: { id: owned, source: "assigned" },
      };
    });
    await orchestrateRuns(matched, { spawn: () => 1, plannerEligible: () => true });
    expect(getRun(matched, again.runId)!.sessionId).toBe(owned);
    addWakeup(workflowDatabase(matched), {
      runId: again.runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const next = await startTurn({ ...matched, now: READY }, again.runId, { spawn: () => 1, plannerEligible: () => true });
    expect(next!.sessionId).toBe(owned);
    expect(readTask(matched, next!.taskId!)!.orchestratorSession).toEqual({ id: owned, resume: true });
    expect(readTask(matched, next!.taskId!)!.brief.goal).not.toContain("planner handover");
    expect(assigned).not.toBe(owned);
  });
});
