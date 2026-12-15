import { childEnv, fakeServiceManager } from "./child-env";
import { expect, test } from "bun:test";
import { cpSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { eventsSince } from "../src/api/events";
import { taskReviewProbe } from "../src/api/task-review-bridge";
import { fakeCtx } from "./helpers";
import { createTask, readTask, updateTask } from "../src/tasks/store";

const front = process.env.PACER_TEST_NATIVE_FRONT_DOOR;
const core = JSON.stringify([process.execPath, join(import.meta.dir, "../src/cli.ts")]);

async function reviewExchange(
  home: string,
  taskId: string,
  rev: number,
  forward: boolean,
  verdict: "accept" | "reject" = "accept",
  native = !forward,
  extraEnv: Record<string, string> = {},
) {
  const request = JSON.stringify({
    jsonrpc: "2.0",
    id: 2,
    method: "task.review",
    params: { id: taskId, expect_rev: rev, verdict },
  });
  const child = Bun.spawn([front!, "api", "--stdio"], {
    env: {
      ...childEnv(home),
      PATH: `${fakeServiceManager(home)}:${process.env.PATH ?? "/usr/bin:/bin"}`,
      PACER_CORE_ARGV: core,
      PACER_NO_UPDATE_CHECK: "1",
      PACER_NO_SELF_REPAIR: "1",
      PACER_DISCOVERY: "off",
      PACER_DEBUG_NATIVE: "1",
      ...(forward ? { PACER_FORWARD_OPS: "task.review" } : {}),
      ...extraEnv,
    },
    stdin: "pipe",
    stdout: "pipe",
    stderr: "pipe",
  });
  try {
    await child.stdin.write(
      JSON.stringify({ jsonrpc: "2.0", id: 1, method: "hello", params: { protocol: 3 } }) + "\n" + request + "\n",
    );
    await child.stdin.end();
    const [code, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    expect(code, stderr).toBe(0);
    const replies = stdout.trim().split("\n").map(line => JSON.parse(line));
    const markers = stderr.split("\n").filter(line => /^native task\.review \d+$/.test(line));
    expect(markers).toEqual(native ? ["native task.review 2"] : []);
    return replies[1];
  } finally {
    if (child.exitCode === null) {
      child.kill("SIGTERM");
      await child.exited;
    }
  }
}

test("taskReviewProbe allows native accept for a simple done task", () => {
  const ctx = fakeCtx();
  const task = createTask(ctx, { brief: { goal: "g", repo: ctx.home }, kind: null, requestedExecutor: null, timeoutS: 60 });
  updateTask(ctx, task.id, t => { t.state = "done"; });
  expect(taskReviewProbe(ctx, task.id, { verdict: "accept" })).toEqual({ forward: false });
});

test("taskReviewProbe forwards accepting a diagnostics fix so TypeScript reruns its check", () => {
  const ctx = fakeCtx();
  const task = createTask(ctx, { brief: { goal: "g", repo: ctx.home }, kind: "debug", requestedExecutor: null, timeoutS: 60 });
  updateTask(ctx, task.id, t => { t.state = "done"; t.diagnosticCheck = "CLI codex"; });
  expect(taskReviewProbe(ctx, task.id, { verdict: "accept" })).toEqual({ forward: true, reason: "diagnostic recheck" });
  expect(taskReviewProbe(ctx, task.id, { verdict: "reject" })).toEqual({ forward: false });
});

// SKIPPED until S1.16.3 merges (branch s1/16-3-review-verbs): step 7 made task.review native with the core on, but the
// native accept does not rerun the diagnostics check, so no `diagnosticRecheck` is recorded. S1.16.3 adds the native
// recheck (crates/server-ops/src/native/diagnostic_recheck.rs); then this test, which now asserts the native answer and
// the recorded recheck, must pass: replace `test.skip` with `test.skipIf(!front)`.
test.skip("native task.review of a diagnostics fix answers natively and records the recheck (expected to pass after S1.16.3)", async () => {
  const ctx = fakeCtx();
  mkdirSync(join(ctx.pacerHome, "state"), { recursive: true, mode: 0o700 });
  const task = createTask(ctx, { brief: { goal: "Fix check", repo: ctx.home }, kind: "debug", requestedExecutor: null, timeoutS: 60 });
  updateTask(ctx, task.id, t => { t.state = "done"; t.diagnosticCheck = "CLI codex"; });
  const rev = readTask(ctx, task.id)!.rev;
  const home = mkdtempSync(join(tmpdir(), "pacer-task-review-diagnostic-"));
  cpSync(ctx.home, home, { recursive: true });
  try {
    const reply = await reviewExchange(home, task.id, rev, false, "accept", true);
    expect(reply?.result?.task?.review?.accepted).toBe(true);
    const stored = readTask({ ...ctx, home, pacerHome: join(home, ".pacer") }, task.id)!;
    expect(stored.diagnosticCheck).toBe("CLI codex");
    expect(stored.review?.accepted).toBe(true);
    // The native recheck (S1.16.3) records it.
    expect(stored.diagnosticRecheck).toMatchObject({ passed: expect.any(Boolean) });
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
});

test("taskReviewProbe forwards send_back and retry", () => {
  const ctx = fakeCtx();
  const task = createTask(ctx, { brief: { goal: "g", repo: ctx.home }, kind: null, requestedExecutor: null, timeoutS: 60 });
  expect(taskReviewProbe(ctx, task.id, { verdict: "send_back" })).toEqual({ forward: true, reason: "verdict" });
  expect(taskReviewProbe(ctx, task.id, { verdict: "retry" })).toEqual({ forward: true, reason: "verdict" });
});

test.skipIf(!front)("native task.review matches TypeScript for accept on a non-managed task", async () => {
  const ctx = fakeCtx();
  mkdirSync(join(ctx.pacerHome, "state"), { recursive: true, mode: 0o700 });
  const task = createTask(ctx, { brief: { goal: "Review me", repo: ctx.home }, kind: null, requestedExecutor: null, timeoutS: 60 });
  updateTask(ctx, task.id, t => { t.state = "done"; });
  const rev = readTask(ctx, task.id)!.rev;
  const nativeHome = mkdtempSync(join(tmpdir(), "pacer-task-review-native-"));
  const forwardHome = mkdtempSync(join(tmpdir(), "pacer-task-review-forward-"));
  cpSync(ctx.home, nativeHome, { recursive: true });
  cpSync(ctx.home, forwardHome, { recursive: true });
  const reference = await callOp(ctx, "task.review", { id: task.id, expect_rev: rev, verdict: "accept" }) as { task: { rev: number } };
  try {
    const native = await reviewExchange(nativeHome, task.id, rev, false, "accept");
    const forwarded = await reviewExchange(forwardHome, task.id, rev, true, "accept");
    expect(native?.result?.task?.id).toBe(task.id);
    expect(native?.result?.task?.review?.accepted).toBe(true);
    expect(forwarded?.result?.task?.review?.accepted).toBe(true);
    expect(native?.result?.task?.rev).toBe(reference.task.rev);
  } finally {
    rmSync(nativeHome, { recursive: true, force: true });
    rmSync(forwardHome, { recursive: true, force: true });
  }
});

test.skipIf(!front)("native task.review reject of a settled step keeps runStep", async () => {
  const ctx = fakeCtx();
  mkdirSync(join(ctx.pacerHome, "state"), { recursive: true, mode: 0o700 });
  const step = createTask(ctx, { brief: { goal: "settled step", repo: ctx.home }, kind: "research", requestedExecutor: null, timeoutS: 60, workflowStep: true });
  updateTask(ctx, step.id, t => { t.state = "done"; });
  const rev = readTask(ctx, step.id)!.rev;
  const nativeHome = mkdtempSync(join(tmpdir(), "pacer-task-review-step-"));
  cpSync(ctx.home, nativeHome, { recursive: true });
  try {
    const native = await reviewExchange(nativeHome, step.id, rev, false, "reject");
    expect(native?.result?.task?.review?.accepted).toBe(false);
    const reviewed = fakeCtx({ home: nativeHome, pacerHome: join(nativeHome, ".pacer"), now: ctx.now });
    const event = eventsSince(reviewed, 0).events.find(item => item.type === "task" && (item.data as { id?: string }).id === step.id);
    const data = event?.data as { runStep?: boolean; review?: { accepted?: boolean } };
    expect(data.runStep).toBe(true);
    expect(data.review?.accepted).toBe(false);
  } finally {
    rmSync(nativeHome, { recursive: true, force: true });
  }
});

test.skipIf(!front)("native task.review refuses an executor session for a plain task", async () => {
  const ctx = fakeCtx();
  mkdirSync(join(ctx.pacerHome, "state"), { recursive: true, mode: 0o700 });
  const task = createTask(ctx, { brief: { goal: "Review me", repo: ctx.home }, kind: null, requestedExecutor: null, timeoutS: 60 });
  updateTask(ctx, task.id, t => { t.state = "done"; });
  const rev = readTask(ctx, task.id)!.rev;
  const home = mkdtempSync(join(tmpdir(), "pacer-task-review-executor-"));
  cpSync(ctx.home, home, { recursive: true });
  try {
    const reply = await reviewExchange(home, task.id, rev, false, "accept", true, { PACER_ROLE: "executor" });
    expect(reply?.result).toBeUndefined();
    expect(JSON.stringify(reply?.error?.message ?? reply?.error)).toContain("cannot review their own task");
    const stored = readTask({ ...ctx, home, pacerHome: join(home, ".pacer") }, task.id)!;
    expect(stored.review?.accepted).toBeUndefined();
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
});

test.skipIf(!front)("native task.review still allows the same review without an executor role", async () => {
  const ctx = fakeCtx();
  mkdirSync(join(ctx.pacerHome, "state"), { recursive: true, mode: 0o700 });
  const task = createTask(ctx, { brief: { goal: "Review me", repo: ctx.home }, kind: null, requestedExecutor: null, timeoutS: 60 });
  updateTask(ctx, task.id, t => { t.state = "done"; });
  const rev = readTask(ctx, task.id)!.rev;
  const home = mkdtempSync(join(tmpdir(), "pacer-task-review-human-"));
  cpSync(ctx.home, home, { recursive: true });
  try {
    const reply = await reviewExchange(home, task.id, rev, false, "accept", true);
    expect(reply?.error).toBeUndefined();
    expect(reply?.result?.task?.review?.accepted).toBe(true);
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
});
