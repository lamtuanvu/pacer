// Planner-session resume: the first orchestrator turn starts a native session,
// later turns resume it through the runner's resume launch, and a turn that
// cannot resume falls back to a fresh handover. run.set_planner always starts over.
import { describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { runAttempt } from "../src/exec/direct";
import { adoptCreatedOpencodeSession, createdOpencodeSession, observeOpencodeSessionList, OPENCODE_SESSIONS_BEFORE, snapshotOpencodeSessions } from "../src/exec/opencode-session";
import { startRunMonitor } from "../src/plugins/executor-run-monitor";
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
import { adoptDiscoveredPlannerSession, orchestrateRuns, readPlannerSessionLifecycle, settleTurn, startTurn } from "../src/workflow/orchestrator";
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

  test("an owned OpenCode orchestrator turn resumes only the id the orchestrator stored", async () => {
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
    expect(argv).toContain("--session");
    expect(argv).toContain("kept-id");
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
  test("the first turn starts a fresh session and stores it", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    expect(turn.sessionId).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/);
    expect(getRun(ctx, runId)!.sessionId).toBe(turn.sessionId);
    const task = readTask(ctx, turn.taskId!)!;
    expect(task.orchestratorSession).toEqual({ id: turn.sessionId!, resume: false });
    expect(task.brief.goal).not.toContain("planner handover");
    expect(parseSpent(getRun(ctx, runId)!.spent).orchestratorTurns).toBe(1);
  });

  test("a later turn resumes the stored session and counts the budget once", async () => {
    const ctx = fakeCtx({ now: NOW });
    const spawn: SpawnRunner = () => 1;
    const { runId, turn } = await firstTurn(ctx, spawn);
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, { spawn, plannerEligible: () => true });
    expect(again).not.toBeNull();
    expect(again!.sessionId).toBe(turn.sessionId);
    const task = readTask(ctx, again!.taskId!)!;
    expect(task.orchestratorSession).toEqual({ id: turn.sessionId!, resume: true });
    expect(task.brief.goal).not.toContain("planner handover");
    expect(parseSpent(getRun(ctx, runId)!.spent).orchestratorTurns).toBe(2);
    expect(listDecisions(ctx, runId).some(d => d.kind === "session_fallback")).toBe(false);
  });

  test("a runner that cannot resume falls back to a fresh handover and run show says why", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, {
      spawn: () => 1,
      plannerEligible: () => true,
      runnerSupportsResume: () => false,
    });
    expect(again!.sessionId).not.toBe(turn.sessionId);
    const task = readTask(ctx, again!.taskId!)!;
    expect(task.orchestratorSession?.resume).toBe(false);
    expect(task.brief.goal).toContain("planner handover");
    expect(Buffer.byteLength(task.brief.goal, "utf8")).toBeLessThanOrEqual(32 * 1024);
    const decision = listDecisions(ctx, runId).find(d => d.kind === "session_fallback");
    expect(decision?.reason).toContain("cannot resume");
    const shown = await runCmd(["show", runId], ctx);
    expect(shown.out).toContain(decision!.reason);
    expect(shown.out).toContain(again!.sessionId!);
  });

  test("a stored session that is not resumable falls back to a fresh handover", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, {
      spawn: () => 1,
      plannerEligible: () => true,
      sessionResumable: () => false,
    });
    expect(again!.sessionId).not.toBe(turn.sessionId);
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

  test("a failed resume does not lose the wake-up and does not count the budget twice", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    let launches = 0;
    const spawn: SpawnRunner = () => {
      launches++;
      if (launches === 1) throw new Error("No conversation found");
      return 1;
    };
    const again = await startTurn({ ...ctx, now: READY }, runId, {
      spawn, plannerEligible: () => true, sessionResumable: () => true,
    });
    expect(again).not.toBeNull();
    expect(again!.status).toBe("running");
    expect(claimedWakeups(ctx, again!.id)).toHaveLength(1);
    expect(readTask(ctx, again!.taskId!)!.brief.goal).toContain("planner handover");
    expect(again!.sessionId).not.toBe(turn.sessionId);
    expect(parseSpent(getRun(ctx, runId)!.spent).orchestratorTurns).toBe(2);
    expect(listDecisions(ctx, runId).some(d => /gone|No conversation/i.test(d.reason))).toBe(true);
    expect(launches).toBe(2);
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
    expect(getRun(ctx, run.id)!.sessionId).toBe("codex-sess-1");
    await settleTurn(ctx, turn!.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, run.id, { spawn: () => 1, plannerEligible: () => true });
    expect(again!.sessionId).toBe("codex-sess-1");
    expect(readTask(ctx, again!.taskId!)!.orchestratorSession).toEqual({ id: "codex-sess-1", resume: true });
    expect(readTask(ctx, again!.taskId!)!.brief.goal).not.toContain("planner handover");
  });

  test("an ordinary execution abort does not retire a resumed session", () => {
    expect(resumeRejected("No conversation found with session ID")).toBe(true);
    expect(resumeRejected("could not resume")).toBe(true);
    expect(resumeRejected('{"subtype":"error_during_execution","is_error":true}')).toBe(false);
  });

  test("a planner change queued during an active turn does not resume the old session", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    const firstId = turn.sessionId!;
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
    expect(getRun(ctx, run.id)!.sessionId).toBe("oc-old");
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
    expect(task.brief.goal).not.toContain("planner handover");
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
    expect(getRun(ctx, run.id)!.sessionId).toBe("real-interactive");
    await settleTurn(ctx, turn!.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const headless = await startTurn({ ...ctx, now: READY }, run.id, { spawn: () => 1, plannerEligible: () => true });
    expect(headless!.sessionId).toBe("real-interactive");
    expect(readTask(ctx, headless!.taskId!)!.orchestratorSession).toEqual({ id: "real-interactive", resume: true });
    expect(readTask(ctx, headless!.taskId!)!.brief.goal).not.toContain("planner handover");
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
    const stored = first!.sessionId!;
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
    expect(next!.sessionId).toBe("from-interactive");
    expect(next!.sessionId).not.toBe(stored);
  });

  test("a failed resume is retired from the runner signal, then the same turn hands over once", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    const dead = turn.sessionId!;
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
    await settleTurn({ ...ctx, now: READY + 1 }, again!.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#3", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const fresh = await startTurn({ ...ctx, now: READY + 2 }, runId, { spawn, plannerEligible: () => true });
    expect(fresh!.sessionId).toBe(task.orchestratorSession?.id ?? getRun(ctx, runId)!.sessionId);
    expect(fresh!.sessionId).not.toBe(dead);
    expect(readTask(ctx, fresh!.taskId!)!.orchestratorSession?.resume).toBe(true);
  });

  test("a limit and an ordinary failure do not retire a session whose report mentions a missing session", async () => {
    const limitCtx = fakeCtx({ now: NOW });
    const limitRun = await firstTurn(limitCtx);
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
    expect(getRun(limitCtx, limitRun.runId)!.sessionId).toBe(limitRun.turn.sessionId);
    expect(plannerSessionMarked(limitCtx, limitRun.turn.sessionId!)).toBe(true);
    expect(listDecisions(limitCtx, limitRun.runId).some(d => d.kind === "session_fallback")).toBe(false);

    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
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
    expect(getRun(ctx, runId)!.sessionId).toBe(turn.sessionId);
    expect(plannerSessionMarked(ctx, turn.sessionId!)).toBe(true);
    expect(listDecisions(ctx, runId).some(d => d.kind === "session_fallback")).toBe(false);
    expect(readTask(ctx, again!.taskId!)!.brief.goal).not.toContain("planner handover");
  });

  test("resume rejection is the attempt diagnostic, including stderr beside stdout", () => {
    expect(nativeResumeRejected({
      resumed: true, code: 1, stdout: "ordinary stdout from the agent", stderr: "No conversation found",
    })).toBe(true);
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
    expect(readTask(ctx, turn!.taskId!)!.brief.goal).not.toContain("planner handover");
    await settleTurn(ctx, turn!.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, run.id, { spawn: () => 1, plannerEligible: () => true });
    expect(again!.sessionId).toBeUndefined();
    expect(readTask(ctx, again!.taskId!)!.brief.goal).toContain("planner handover");
    expect(listDecisions(ctx, run.id).some(d => d.kind === "session_fallback" && /not stored|no planner session/i.test(d.reason))).toBe(true);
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
    expect(again!.sessionId).not.toBe("not a valid id");
    expect(again!.sessionId).toMatch(/^[0-9a-f-]{36}$/);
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
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, { spawn: () => 1, plannerEligible: () => true });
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
  });

  test("switching back during a handover does not resume the other planner's session", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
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
    expect(getRun(ctx, runId)!.sessionId).toBe(native);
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
    expect(task.orchestratorSession?.id).not.toBe(native);
    expect(task.orchestratorSession?.resume).not.toBe(true);
    expect(task.brief.goal).toContain("planner handover");
  });

  test("a failed handover keeps the session for the planner that created it", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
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
    expect(getRun(ctx, runId)!.sessionId).toBe(native);
    expect(getRun(ctx, runId)!.pendingPlanner).toBe("codex");
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#3", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const retry = await startTurn({ ...ctx, now: READY + 120 }, runId, { spawn: () => 1, plannerEligible: () => true });
    expect(retry!.planner).toBe("codex");
    expect(retry!.sessionId).toBe(native);
    expect(readTask(ctx, retry!.taskId!)!.orchestratorSession).toEqual({ id: native, resume: true });
    expect(readTask(ctx, retry!.taskId!)!.brief.goal).not.toContain("planner handover");
  });

  test("a fresh OpenCode attempt adopts the session it created, then the next turn resumes it", async () => {
    const bin = tmpDir();
    const sessions = join(bin, "sessions.json");
    const log = join(bin, "invocations.log");
    const ctx = fakeCtx({ now: NOW });
    ctx.env = {
      ...ctx.env, PATH: `${bin}:/usr/bin:/bin`, HOME: ctx.home,
      PACER_HOME: ctx.pacerHome, PACER_LOGIN_ENV: "off",
    };
    mkdirSync(ctx.pacerHome, { recursive: true });
    writeFileSync(join(ctx.pacerHome, "strategy.yaml"),
      "planner: opencode\nexecution: { backend: direct, launch_mode: headless, worktree: never }\nproviders:\n  opencode: { via: opencode, model: ollama/q, usage: unmetered }\n  claude-code: {}\n  codex: {}\n  cursor: {}\n");
    addDefinition(ctx, chain, "source");
    const run = insertRun(ctx, { workflow: "t/orch-chain", version: 1, repo: tmpDir(), brief: "secret brief" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const turn = await startTurn(ctx, run.id, { spawn: () => 1, plannerEligible: () => true });
    const taskId = turn!.taskId!;
    writeFileSync(sessions, JSON.stringify([{ id: "oc-old", title: `pacer ${taskId}`, time: { created: 1 } }]));
    const created = JSON.stringify([
      { id: "oc-old", title: `pacer ${taskId}`, time: { created: 1 } },
      { id: "oc-new", title: `pacer ${taskId}`, time: { created: 2 } },
    ]);
    writeFileSync(join(bin, "opencode"), `#!/bin/sh
printf '%s\\n' "$1" >> ${JSON.stringify(log)}
if [ "$1" = session ]; then cat ${JSON.stringify(sessions)}; exit 0; fi
if [ "$1" = run ]; then printf '%s\\n' ${JSON.stringify(created)} > ${JSON.stringify(sessions)}; exit 0; fi
exit 0
`);
    chmodSync(join(bin, "opencode"), 0o755);
    const cfg = { ...loadStrategy(ctx).providers.opencode!, session: "headless" as const };
    updateTask(ctx, taskId, t => { t.state = "running"; });
    const out = await runAttempt(ctx, cfg, readTask(ctx, taskId)!);
    expect(out.exec.code).toBe(0);
    expect(readFileSync(log, "utf8")).toContain("session");
    expect(readFileSync(log, "utf8")).toContain("run");
    expect(readTask(ctx, taskId)!.run?.agentSession?.id).toBe("oc-new");
    updateTask(ctx, taskId, t => { t.state = "done"; });
    await orchestrateRuns(ctx, { spawn: () => 1, plannerEligible: () => true });
    expect(getRun(ctx, run.id)!.sessionId).toBe("oc-new");
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const next = await startTurn({ ...ctx, now: READY }, run.id, { spawn: () => 1, plannerEligible: () => true });
    const resumed = await ownedArgv(ctx, readTask(ctx, next!.taskId!)!, cfg);
    expect(resumed).toContain("--session");
    expect(resumed).toContain("oc-new");
    expect(resumed).not.toContain("oc-old");
    await settleTurn({ ...ctx, now: READY }, next!.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#3", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const fallback = await startTurn({ ...ctx, now: READY + 1 }, run.id, {
      spawn: () => 1, plannerEligible: () => true, sessionResumable: () => false,
    });
    const fresh = await ownedArgv(ctx, readTask(ctx, fallback!.taskId!)!, cfg);
    expect(fresh.join(" ")).not.toContain("--session");
    expect(fresh).not.toContain("oc-old");
    expect(fresh).not.toContain("oc-new");
  }, 30_000);

  test("OpenCode discovery keeps only an id this attempt added", async () => {
    const listed = JSON.stringify([
      { id: "oc-old", title: "pacer T", time: { created: 1 } },
      { id: "oc-new", title: "pacer T", time: { created: 2 } },
      { id: "oc-b", title: "pacer T", time: { created: 9 } },
      { id: "oc-a", title: "pacer T", time: { created: 9 } },
    ]);
    expect(createdOpencodeSession(JSON.stringify([
      { id: "oc-old", title: "pacer T", time: { created: 1 } },
      { id: "oc-new", title: "pacer T", time: { created: 2 } },
    ]), "T", new Set(["oc-old"]))).toBe("oc-new");
    expect(createdOpencodeSession(JSON.stringify([{ id: "oc-old", title: "pacer T", time: { created: 1 } }]), "T", new Set(["oc-old"]))).toBeUndefined();
    expect(createdOpencodeSession(JSON.stringify([{ id: "oc-new", title: "pacer T", time: { created: 2 } }]), "T", new Set())).toBe("oc-new");
    expect(createdOpencodeSession(listed, "T", new Set(["oc-old", "oc-new"]))).toBe("oc-a");

    const ctx = fakeCtx({ now: NOW });
    const repo = tmpDir();
    const dir = tmpDir();
    const task = createTask(ctx, { brief: { goal: "orch", repo }, kind: "orchestrate", requestedExecutor: null, timeoutS: 30 });
    updateTask(ctx, task.id, t => {
      t.state = "running";
      t.run = {
        dir, attempt: 1, executor: "opencode", startedAt: NOW, mode: "current",
        workdir: repo, logFile: join(dir, "log"),
      };
    });
    writeFileSync(join(dir, "opencode-sessions-before.json"), JSON.stringify({ ok: false, ids: [], path: "" }), { mode: 0o600 });
    await adoptCreatedOpencodeSession(ctx, task.id, readTask(ctx, task.id)!.run!);
    expect(readTask(ctx, task.id)!.run?.agentSession).toBeUndefined();
  });

  test("an owned OpenCode monitor records a session that exited before the first poll", async () => {
    const bin = tmpDir();
    const dir = tmpDir();
    const repo = tmpDir();
    const ctx = fakeCtx({ now: NOW });
    ctx.env = { ...ctx.env, PATH: `${bin}:/usr/bin:/bin`, HOME: ctx.home, PACER_LOGIN_ENV: "off" };
    const task = createTask(ctx, { brief: { goal: "orch", repo }, kind: "orchestrate", requestedExecutor: null, timeoutS: 30 });
    writeFileSync(join(bin, "opencode"), `#!/bin/sh
if [ "$1" = session ]; then
  printf '%s\\n' '[{"id":"oc-old","title":"pacer ${task.id}","time":{"created":1}},{"id":"oc-new","title":"pacer ${task.id}","time":{"created":2}}]'
  exit 0
fi
exit 0
`);
    chmodSync(join(bin, "opencode"), 0o755);
    writeFileSync(join(dir, "opencode-sessions-before.json"), JSON.stringify({ ok: true, ids: ["oc-old"], path: `${bin}:/usr/bin:/bin` }), { mode: 0o600 });
    writeFileSync(join(dir, "exit"), "0");
    updateTask(ctx, task.id, t => {
      t.state = "running";
      t.run = {
        dir, attempt: 1, executor: "opencode", startedAt: NOW, mode: "current",
        workdir: repo, logFile: join(dir, "log"),
      };
    });
    const monitor = startRunMonitor(ctx, task.id, dir, { pollMs: 50 });
    try {
      for (let i = 0; i < 40 && readTask(ctx, task.id)?.run?.agentSession?.id !== "oc-new"; i++) {
        await new Promise(resolve => setTimeout(resolve, 25));
      }
    } finally {
      await monitor.stop();
    }
    expect(readTask(ctx, task.id)!.run?.agentSession).toEqual({ id: "oc-new", source: "lookup" });
  });

  test("the engine stores an interactive session before the next headless step starts", async () => {
    const ctx = fakeCtx({ now: NOW });
    writePlanner(ctx);
    const flow: WorkflowDef = {
      id: "t/orch-live",
      version: 1,
      entry: "plan",
      steps: {
        plan: { type: "agent", role: "orchestrator", interactive: true, prompt: "Think" },
        work: { type: "agent", role: "orchestrator", prompt: "Do the work" },
        end: { type: "end" },
      },
      edges: [{ from: "plan", to: "work" }, { from: "work", to: "end" }],
    };
    addDefinition(ctx, flow, "source");
    const spawn: SpawnRunner = () => 1;
    const orch = { spawn, plannerEligible: () => true };
    const started = await startRun(ctx, { workflow: flow.id, repo: tmpDir(), brief: "Build it" }, spawn);
    ctx.now = READY;
    await advanceRuns(ctx, spawn, undefined, orch);
    const plan = stepsOfRun(ctx, started.id).find(step => step.stepId === "plan")!;
    expect(plan.status).toBe("running");
    const taskId = plan.taskId!;
    expect(getRun(ctx, started.id)!.sessionId ?? "").toBe("");
    expect(liveTurn(ctx, started.id)).not.toBeNull();
    updateTask(ctx, taskId, t => {
      t.run = {
        dir: tmpDir(), attempt: 1, executor: "claude-code", startedAt: READY, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(),
        agentSession: { id: "real-native-interactive", source: "header" },
      };
    });
    recordStepResult(ctx, taskId, { ok: true });
    updateTask(ctx, taskId, t => { t.state = "done"; });
    await advanceRuns(ctx, spawn, undefined, orch);
    const steps = stepsOfRun(ctx, started.id);
    expect(steps.find(step => step.stepId === "plan")!.status).toBe("done");
    expect(steps.find(step => step.stepId === "work")!.status).toBe("running");
    expect(getRun(ctx, started.id)!.sessionId).toBe("real-native-interactive");
    expect(liveTurn(ctx, started.id)).toBeNull();
    ctx.now = READY + COALESCE_WINDOW_S;
    await advanceRuns(ctx, spawn, undefined, orch);
    const next = liveTurn(ctx, started.id)!;
    expect(next.sessionId).toBe("real-native-interactive");
    const task = readTask(ctx, next.taskId!)!;
    expect(task.orchestratorSession).toEqual({ id: "real-native-interactive", resume: true });
    expect(task.brief.goal).not.toContain("planner handover");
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
    recordStepResult(ctx, again!.taskId!, { ok: true });
    updateTask(ctx, again!.taskId!, t => { t.state = "done"; });
    await advanceRuns(ctx, spawn, undefined, orch);
    expect(stepsOfRun(ctx, started.id).find(row => row.stepId === "plan")!.status).toBe("done");
    expect(getRun(ctx, started.id)!.status).toBe("done");
  });

  test("the attempt records a refused resume only from the CLI diagnostic", async () => {
    const positive = await refusedResumeAttempt(
      "ordinary stdout from the agent",
      "No conversation found",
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
      "unrelated process failure",
    );
    expect(logged.resumeRejected).toBeUndefined();
  }, 30_000);

  test("a diagnostic names the CLI line or Claude's result, not ordinary output", () => {
    expect(resumeRejected("No conversation found with session ID")).toBe(true);
    expect(resumeRejected("could not resume")).toBe(true);
    expect(resumeRejected("No conversation found with session ID: wanted", "wanted")).toBe(true);
    expect(resumeRejected("No conversation found with session ID: other", "wanted")).toBe(false);
    expect(resumeRejected('{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["No conversation found with session ID: sid-1"]}')).toBe(true);
    expect(resumeRejected('{"subtype":"error_during_execution","is_error":true}')).toBe(false);
    expect(resumeRejected("Test assertion failed; expected error text No conversation found with session ID example-id but got a different message")).toBe(false);
    expect(resumeRejected("Unexpected application log:\nSession not found: cache-entry")).toBe(false);
    expect(resumeRejected("Session not found: cache-entry")).toBe(false);
    expect(nativeResumeRejected({
      resumed: true, code: 1,
      stdout: "Test assertion failed; expected error text No conversation found with session ID example-id but got a different message",
      stderr: "unrelated process failure",
    })).toBe(false);
    expect(nativeResumeRejected({
      resumed: true, code: 1,
      stdout: "Unexpected application log:\nSession not found: cache-entry",
      stderr: "unrelated process failure",
    })).toBe(false);
    expect(nativeResumeRejected({
      resumed: true, code: 1,
      stdout: '{"type":"result","is_error":true,"errors":["No conversation found with session ID: dead-session-id"]}',
      stderr: "unrelated process failure",
      sessionId: "dead-session-id",
    })).toBe(true);
  });

  test("an unreadable OpenCode list is unknown and is not an empty store", async () => {
    const bin = tmpDir();
    const ctx = fakeCtx({ now: NOW });
    ctx.env = { ...ctx.env, PATH: `${bin}:/usr/bin:/bin`, HOME: ctx.home, PACER_LOGIN_ENV: "off" };
    const task = createTask(ctx, { brief: { goal: "orch", repo: tmpDir() }, kind: "orchestrate", requestedExecutor: null, timeoutS: 30 });
    const dir = tmpDir();
    writeFileSync(join(bin, "opencode"), `#!/bin/sh
if [ "$1" = session ]; then printf '%s\\n' 'not JSON'; exit 0; fi
exit 0
`);
    chmodSync(join(bin, "opencode"), 0o755);
    await snapshotOpencodeSessions(dir, task.id, task.brief.repo, { PATH: ctx.env.PATH, HOME: ctx.home });
    const snap = JSON.parse(readFileSync(join(dir, OPENCODE_SESSIONS_BEFORE), "utf8")) as { ok: boolean; ids: string[]; complete: boolean };
    expect(snap.ok).toBe(false);
    expect(snap.complete).toBe(false);
    updateTask(ctx, task.id, t => {
      t.state = "running";
      t.run = {
        dir, attempt: 1, executor: "opencode", startedAt: NOW, mode: "current",
        workdir: task.brief.repo, logFile: join(dir, "log"),
      };
    });
    await adoptCreatedOpencodeSession(ctx, task.id, readTask(ctx, task.id)!.run!);
    expect(readTask(ctx, task.id)!.run?.agentSession).toBeUndefined();
    expect(observeOpencodeSessionList("not JSON", task.id)).toEqual({ ok: false });
    expect(observeOpencodeSessionList("[]", task.id)).toEqual({ ok: true, ids: [], complete: true });
    const page = JSON.stringify(Array.from({ length: 20 }, (_, i) => ({ id: `oc-${i}`, title: `pacer ${task.id}`, time: { created: i } })));
    const full = observeOpencodeSessionList(page, task.id);
    expect(full.ok).toBe(true);
    if (full.ok) expect(full.complete).toBe(false);
  });

  test("OpenCode adoption uses the launch store and ignores an incomplete page", async () => {
    const bin = tmpDir();
    const storeA = tmpDir();
    const storeB = tmpDir();
    const ctx = fakeCtx({ now: NOW });
    const repo = tmpDir();
    const dir = tmpDir();
    const task = createTask(ctx, { brief: { goal: "orch", repo }, kind: "orchestrate", requestedExecutor: null, timeoutS: 30 });
    writeFileSync(join(bin, "opencode"), `#!/bin/sh
dir="\${XDG_DATA_HOME:-/missing}"
if [ "$1" = session ]; then cat "$dir/sessions.json"; exit 0; fi
exit 0
`);
    chmodSync(join(bin, "opencode"), 0o755);
    writeFileSync(join(storeA, "sessions.json"), "[]");
    writeFileSync(join(storeB, "sessions.json"), JSON.stringify([
      { id: "oc-unrelated", title: `pacer ${task.id}`, time: { created: 1 } },
    ]));
    ctx.env = {
      ...ctx.env, PATH: `${bin}:/usr/bin:/bin`, HOME: ctx.home,
      XDG_DATA_HOME: storeB, PACER_LOGIN_ENV: "off",
    };
    await snapshotOpencodeSessions(dir, task.id, repo, {
      PATH: `${bin}:/usr/bin:/bin`, HOME: ctx.home, XDG_DATA_HOME: storeA,
    });
    const snap = JSON.parse(readFileSync(join(dir, OPENCODE_SESSIONS_BEFORE), "utf8")) as { env?: { XDG_DATA_HOME?: string } };
    expect(snap.env?.XDG_DATA_HOME).toBe(storeA);
    writeFileSync(join(storeA, "sessions.json"), JSON.stringify([
      { id: "oc-new", title: `pacer ${task.id}`, time: { created: 2 } },
    ]));
    updateTask(ctx, task.id, t => {
      t.state = "running";
      t.run = {
        dir, attempt: 1, executor: "opencode", startedAt: NOW, mode: "current",
        workdir: repo, logFile: join(dir, "log"),
      };
    });
    await adoptCreatedOpencodeSession(ctx, task.id, readTask(ctx, task.id)!.run!);
    expect(readTask(ctx, task.id)!.run?.agentSession).toEqual({ id: "oc-new", source: "lookup" });

    const truncated = tmpDir();
    writeFileSync(join(truncated, OPENCODE_SESSIONS_BEFORE), JSON.stringify({
      ok: true, ids: ["oc-old"], complete: false, path: `${bin}:/usr/bin:/bin`,
      env: { PATH: `${bin}:/usr/bin:/bin`, XDG_DATA_HOME: storeA },
    }));
    const other = createTask(ctx, { brief: { goal: "orch", repo }, kind: "orchestrate", requestedExecutor: null, timeoutS: 30 });
    updateTask(ctx, other.id, t => {
      t.state = "running";
      t.run = {
        dir: truncated, attempt: 1, executor: "opencode", startedAt: NOW, mode: "current",
        workdir: repo, logFile: join(truncated, "log"),
      };
    });
    await adoptCreatedOpencodeSession(ctx, other.id, readTask(ctx, other.id)!.run!);
    expect(readTask(ctx, other.id)!.run?.agentSession).toBeUndefined();
  });
});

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

const RUNNERS = ["claude-code", "codex", "cursor", "opencode"] as const;

function writeAllPlanners(ctx: Ctx, planner: string): void {
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"),
    `planner: ${planner}\nexecution: { backend: direct, launch_mode: headless, worktree: never }\nproviders:\n  claude-code: {}\n  codex: {}\n  cursor: {}\n  opencode: { via: opencode, model: ollama/q, usage: unmetered }\n`);
}

function otherPlanner(runner: string): string {
  return runner === "claude-code" ? "codex" : "claude-code";
}

/** Put a session on the attempt the way a launched runner would, then adopt it if the run does not have one yet. */
function ownSession(ctx: Ctx, runId: string, turn: { id: string; taskId?: string | null; startedAt: number; planner: string }, sessionId: string): void {
  updateTask(ctx, turn.taskId!, t => {
    t.run = {
      dir: tmpDir(), attempt: 1, executor: turn.planner, startedAt: turn.startedAt, mode: "current",
      workdir: tmpDir(), logFile: tmpDir(), agentSession: { id: sessionId, source: "header" },
    };
  });
  adoptDiscoveredPlannerSession(ctx, runId, turn.id, readTask(ctx, turn.taskId!)!);
}

async function ownedFirstTurn(ctx: Ctx, planner: string) {
  writeAllPlanners(ctx, planner);
  addDefinition(ctx, chain, "source");
  const run = insertRun(ctx, { workflow: "t/orch-chain", version: 1, repo: tmpDir(), brief: "secret brief" });
  addWakeup(workflowDatabase(ctx), {
    runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
  });
  const turn = await startTurn(ctx, run.id, { spawn: () => 1, plannerEligible: () => true });
  expect(turn).not.toBeNull();
  const sessionId = turn!.sessionId ?? "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
  ownSession(ctx, run.id, turn!, sessionId);
  expect(getRun(ctx, run.id)!.sessionId).toBe(sessionId);
  await settleTurn(ctx, turn!.id, { outcome: "done" });
  return { runId: run.id, sessionId, taskId: turn!.taskId! };
}

describe("planner session lifecycle across runners", () => {
  for (const runner of RUNNERS) {
    test(`planner change × ${runner} does not resume the other planner's session`, async () => {
      const ctx = fakeCtx({ now: NOW });
      const prior = await ownedFirstTurn(ctx, otherPlanner(runner));
      const rev = getRun(ctx, prior.runId)!.rev;
      await callOp(ctx, "run.set_planner", { id: prior.runId, planner: runner, expect_rev: rev });
      addWakeup(workflowDatabase(ctx), {
        runId: prior.runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
      });
      const turn = await startTurn({ ...ctx, now: READY }, prior.runId, { spawn: () => 1, plannerEligible: () => true });
      expect(turn!.planner).toBe(runner);
      adoptDiscoveredPlannerSession(ctx, prior.runId, turn!.id, readTask(ctx, turn!.taskId!)!);
      const task = readTask(ctx, turn!.taskId!)!;
      expect(task.brief.goal).toContain("planner handover");
      expect(task.orchestratorSession?.resume).not.toBe(true);
      expect(task.orchestratorSession?.id ?? "").not.toBe(prior.sessionId);
      expect(getRun(ctx, prior.runId)!.sessionId ?? "").not.toBe(prior.sessionId);
      const life = readPlannerSessionLifecycle(ctx, prior.runId, turn!.id);
      if (life.state === "owned") {
        expect(life.planner).toBe(runner);
        expect(life.sessionId).not.toBe(prior.sessionId);
      } else {
        expect(life.state).toBe("pending-handover");
      }
    });

    test(`launch failure × ${runner} does not adopt the previous planner's session`, async () => {
      const ctx = fakeCtx({ now: NOW });
      const prior = await ownedFirstTurn(ctx, otherPlanner(runner));
      const rev = getRun(ctx, prior.runId)!.rev;
      await callOp(ctx, "run.set_planner", { id: prior.runId, planner: runner, expect_rev: rev });
      addWakeup(workflowDatabase(ctx), {
        runId: prior.runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
      });
      const failed = await startTurn({ ...ctx, now: READY }, prior.runId, {
        spawn: () => { throw new Error("spawn failed before the runner started"); },
        plannerEligible: () => true,
      });
      expect(failed!.status).toBe("failed");
      expect(failed!.sessionId ?? "").not.toBe(prior.sessionId);
      expect(getRun(ctx, prior.runId)!.sessionId ?? "").not.toBe(prior.sessionId);
      const failedLife = readPlannerSessionLifecycle(ctx, prior.runId);
      expect(failedLife.state === "owned" && failedLife.sessionId === prior.sessionId).toBe(false);
      const retry = await startTurn({ ...ctx, now: READY + 120 }, prior.runId, { spawn: () => 1, plannerEligible: () => true });
      expect(retry!.planner).toBe(runner);
      const task = readTask(ctx, retry!.taskId!)!;
      expect(task.orchestratorSession?.id ?? retry!.sessionId ?? "").not.toBe(prior.sessionId);
      if (runner !== "claude-code") {
        expect(task.orchestratorSession?.resume).not.toBe(true);
        expect(task.brief.goal).toContain("planner handover");
        expect(readPlannerSessionLifecycle(ctx, prior.runId, retry!.id).state).toBe("pending-handover");
      }
    });

    test(`refusal timing × ${runner} keeps the step until the handover reports it`, async () => {
      const ctx = fakeCtx({ now: NOW });
      writeAllPlanners(ctx, runner);
      const flow: WorkflowDef = {
        id: `t/refuse-${runner}`,
        version: 1,
        entry: "plan",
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
      if (!first.sessionId) ownSession(ctx, started.id, first, "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
      expect(getRun(ctx, started.id)!.sessionId).toBeTruthy();
      await settleTurn(ctx, first.id, { outcome: "done" });
      const plan = stepsOfRun(ctx, started.id).find(step => step.stepId === "plan")!;
      addWakeup(workflowDatabase(ctx), {
        runId: started.id, cause: "orchestrator_step",
        ref: stepWakeRef(started.id, plan.stepId, plan.attempt), createdAt: NOW - COALESCE_WINDOW_S,
      });
      const again = await startTurn(ctx, started.id, orch);
      expect(readTask(ctx, again!.taskId!)!.orchestratorSession?.resume).toBe(true);
      const tick = advanceRuns(ctx, spawn, undefined, orch);
      updateTask(ctx, again!.taskId!, t => {
        t.state = "failed";
        t.result = {
          status: "failed", executor: runner, model: null, files: "", backend: "direct",
          report: "ordinary stdout from the agent", resumeRejected: true,
        };
      });
      await tick;
      const step = stepsOfRun(ctx, started.id).find(row => row.stepId === "plan")!;
      expect(step.status).toBe("running");
      const task = readTask(ctx, again!.taskId!)!;
      expect(task.state).toBe("queued");
      expect(task.brief.goal).toContain("PLAN-PROMPT-UNIQUE");
      expect(task.brief.goal).toContain("planner handover");
      expect(getTurn(ctx, again!.id)!.status).toBe("running");
      expect(claimedWakeups(ctx, again!.id).some(wake => wake.cause === "orchestrator_step")).toBe(true);
      recordStepResult(ctx, again!.taskId!, { ok: true });
      updateTask(ctx, again!.taskId!, t => { t.state = "done"; });
      await advanceRuns(ctx, spawn, undefined, orch);
      expect(stepsOfRun(ctx, started.id).find(row => row.stepId === "plan")!.status).toBe("done");
      expect(getRun(ctx, started.id)!.status).toBe("done");
    }, 20_000);

    test(`fast settlement × ${runner} records the session and the next turn resumes it`, async () => {
      const ctx = fakeCtx({ now: NOW });
      writeAllPlanners(ctx, runner);
      const bin = tmpDir();
      ctx.env = {
        ...ctx.env, PATH: `${bin}:/usr/bin:/bin`, HOME: ctx.home,
        PACER_HOME: ctx.pacerHome, PACER_LOGIN_ENV: "off",
      };
      addDefinition(ctx, chain, "source");
      const run = insertRun(ctx, { workflow: "t/orch-chain", version: 1, repo: tmpDir(), brief: "secret brief" });
      addWakeup(workflowDatabase(ctx), {
        runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
      });
      const turn = await startTurn(ctx, run.id, { spawn: () => 1, plannerEligible: () => true });
      const dir = tmpDir();
      const repo = tmpDir();
      const discovered = runner === "opencode"
        ? "oc-new"
        : runner === "claude-code"
          ? turn!.sessionId!
          : "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
      if (runner === "codex") {
        writeFileSync(join(dir, "stderr"), `session id: ${discovered}\n`);
      } else if (runner === "opencode") {
        writeFileSync(join(bin, "opencode"), `#!/bin/sh
if [ "$1" = session ]; then
  printf '%s\\n' '[{"id":"oc-old","title":"pacer ${turn!.taskId}","time":{"created":1}},{"id":"oc-new","title":"pacer ${turn!.taskId}","time":{"created":2}}]'
  exit 0
fi
exit 0
`);
        chmodSync(join(bin, "opencode"), 0o755);
        writeFileSync(join(dir, OPENCODE_SESSIONS_BEFORE), JSON.stringify({
          ok: true, ids: ["oc-old"], complete: true, path: `${bin}:/usr/bin:/bin`,
          env: { PATH: `${bin}:/usr/bin:/bin` },
        }));
      } else {
        writeFileSync(join(dir, "agent-session-id"), discovered);
      }
      writeFileSync(join(dir, "exit"), "0");
      updateTask(ctx, turn!.taskId!, t => {
        t.state = "running";
        t.run = {
          dir, attempt: 1, executor: runner, startedAt: turn!.startedAt, mode: "current",
          workdir: repo, logFile: join(dir, "log"),
        };
      });
      const monitor = startRunMonitor(ctx, turn!.taskId!, dir, { pollMs: 20 });
      try {
        for (let i = 0; i < 40 && readTask(ctx, turn!.taskId!)?.run?.agentSession?.id !== discovered; i++) {
          await new Promise(resolve => setTimeout(resolve, 25));
        }
      } finally {
        await monitor.stop();
      }
      expect(readTask(ctx, turn!.taskId!)!.run?.agentSession?.id).toBe(discovered);
      updateTask(ctx, turn!.taskId!, t => { t.state = "done"; });
      await orchestrateRuns(ctx, { spawn: () => 1, plannerEligible: () => true });
      expect(getRun(ctx, run.id)!.sessionId).toBe(discovered);
      addWakeup(workflowDatabase(ctx), {
        runId: run.id, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
      });
      const next = await startTurn({ ...ctx, now: READY }, run.id, { spawn: () => 1, plannerEligible: () => true });
      expect(next!.sessionId).toBe(discovered);
      expect(readTask(ctx, next!.taskId!)!.orchestratorSession).toEqual({ id: discovered, resume: true });
      expect(readTask(ctx, next!.taskId!)!.brief.goal).not.toContain("planner handover");
    }, 20_000);
  }
});
