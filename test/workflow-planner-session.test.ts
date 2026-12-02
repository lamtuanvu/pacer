// Planner-session resume: the first orchestrator turn starts a native session,
// later turns resume it through the runner's resume launch, and a turn that
// cannot resume falls back to a fresh handover. run.set_planner always starts over.
import { describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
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
  addDefinition, getRun, insertRun, listDecisions, updateRun, workflowDatabase,
} from "../src/workflow/store";
import { addWakeup, claimedWakeups, getTurn, stepWakeRef } from "../src/workflow/wakeups";
import { adoptDiscoveredPlannerSession, orchestrateRuns, settleTurn, startTurn } from "../src/workflow/orchestrator";
import { COALESCE_WINDOW_S, parseSpent } from "../src/workflow/budget";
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
        dir: tmpDir(), attempt: 1, executor: "claude-code", startedAt: READY, mode: "current",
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
});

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
