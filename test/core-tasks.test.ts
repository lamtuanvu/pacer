import { shortTitle } from "../src/core/short-title";
import { readActivity } from "../src/activity/log";
import { parseDelegateBrief, delegateSchema } from "../src/tasks/api";
import { z } from "zod";
import { expect, test } from "bun:test";
import { existsSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { validateStrategy } from "../src/config/strategy";
import { CoreError } from "../src/core/errors";
import { withLock } from "../src/core/lock";
import * as tasks from "../src/core/tasks";
import { readTask, updateTask } from "../src/tasks/store";
import { fakeCtx, tmpDir } from "./helpers";

const s = validateStrategy({ planner: "claude-code", providers: { "claude-code": {}, codex: {} } }, "/x");
const mk = async (ctx = fakeCtx()) => ({ ctx, t: (await tasks.delegate(ctx, { brief: { goal: "g", repo: tmpDir() } }, () => 1, s)) });

test("get throws unknown_task for a missing id", async () => {
  const { ctx } = await mk();
  expect(() => tasks.get(ctx, "t-20261014-000000-0000")).toThrow(CoreError);
  try { tasks.get(ctx, "nope"); } catch (e) { expect((e as CoreError).code).toBe("unknown_task"); }
});

test("delegate maps validation failures to invalid_input", async () => {
  const ctx = fakeCtx();
  try { (await tasks.delegate(ctx, { brief: { goal: "", repo: "rel" } }, () => 1, s)); throw new Error("no throw"); }
  catch (e) { expect((e as CoreError).code).toBe("invalid_input"); }
});

test("list is newest first and honours limit", async () => {
  const ctx = fakeCtx();
  const a = (await tasks.delegate(ctx, { brief: { goal: "a", repo: tmpDir() } }, () => 1, s));
  const b = (await tasks.delegate(ctx, { brief: { goal: "b", repo: tmpDir() } }, () => 1, s));
  expect(tasks.list(ctx).map((t) => t.id).slice(0, 2)).toEqual([b.id, a.id].sort().reverse());
  expect(tasks.list(ctx, { limit: 1 })).toHaveLength(1);
});

test("wait refuses timeouts outside 1..3000", async () => {
  const { ctx, t } = await mk();
  for (const bad of [0, 0.5, 3001, Number.NaN]) {
    await expect(tasks.wait(ctx, t.id, bad)).rejects.toMatchObject({ code: "invalid_input" });
  }
});

test("stop marks a queued task stopped", async () => {
  const { ctx, t } = await mk();
  expect(tasks.stop(ctx, t.id).state).toBe("stopped");
});

test("review records the verdict and refuses unknown kinds", async () => {
  const { ctx, t } = await mk();
  tasks.stop(ctx, t.id);
  expect(await tasks.review(ctx, t.id, { accepted: true })).toMatchObject({ task: { id: t.id, review: { accepted: true } } });
  expect(readTask(ctx, t.id)?.review?.accepted).toBe(true);
  await expect(tasks.review(ctx, t.id, { accepted: true, kind: "dance" })).rejects.toThrow(/unknown kind/);
});

test("dismiss reports unknown ids and still dismisses known ones", async () => {
  const { ctx, t } = await mk();
  const r = await tasks.dismiss(ctx, ["missing-1", t.id, "missing-2"]);
  expect(r.dismissed.map((x) => x.id)).toEqual([t.id]);
  expect(r.unknown).toEqual(["missing-1", "missing-2"]);
  expect(readTask(ctx, t.id)?.dismissed).toBe(true);
});

test("retry re-delegates the stored brief, links both tasks, and passes the executor", async () => {
  const { ctx, t } = await mk();
  const inputs: unknown[] = [];
  const r = await tasks.retry(ctx, t.id, { executor: "codex" }, { delegate: async (c, input) => { inputs.push(input); return (await tasks.delegate(c, input, () => 1, s)); } });
  expect(inputs[0]).toMatchObject({ brief: t.brief, kind: t.kind, timeoutMin: t.timeoutS / 60, retryOf: t.id, executor: "codex" });
  expect(readTask(ctx, t.id)?.retriedBy).toBe(r.retry.id);
  expect(readTask(ctx, r.retry.id)?.retryOf).toBe(t.id);
});

test("retry of a task whose worktree pacer removed starts fresh; one removed out of band is refused", async () => {
  const { ctx, t } = await mk();
  const kept = tmpDir(), gone = join(tmpDir(), "removed-lane");
  const inputs: Parameters<typeof tasks.delegate>[1][] = [];
  const retryOnce = async (id: string) => tasks.retry(ctx, id, {}, { delegate: (c, input) => { inputs.push(input); return tasks.delegate(c, input, () => 1, s); } });
  // Pacer forgets a lane worktree it removes, so the retry has no path to reuse.
  updateTask(ctx, t.id, (x) => { x.state = "stopped"; delete x.worktree; x.baseSha = "c".repeat(40); });
  await retryOnce(t.id);
  expect(inputs[0].reuseWorktree).toBeUndefined();
  const other = await tasks.delegate(ctx, { brief: { goal: "g", repo: t.brief.repo } }, () => 1, s);
  updateTask(ctx, other.id, (x) => { x.state = "stopped"; x.worktree = kept; });
  await retryOnce(other.id);
  expect(inputs[1].reuseWorktree).toBe(kept);
  const lost = await tasks.delegate(ctx, { brief: { goal: "g", repo: t.brief.repo } }, () => 1, s);
  updateTask(ctx, lost.id, (x) => { x.state = "stopped"; x.worktree = gone; });
  await expect(retryOnce(lost.id)).rejects.toMatchObject({ code: "conflict", message: expect.stringContaining("restore it before retrying") });
  expect(inputs).toHaveLength(2);
  expect(readTask(ctx, lost.id)?.retriedBy).toBeUndefined();
});

test("retry without executor lets routing choose", async () => {
  const { ctx, t } = await mk();
  const inputs: Parameters<typeof tasks.delegate>[1][] = [];
  await tasks.retry(ctx, t.id, {}, { delegate: async (c, input) => { inputs.push(input); return (await tasks.delegate(c, input, () => 1, s)); } });
  expect(inputs[0].executor).toBeUndefined();
});

for (const worktree of ["current", "new"] as const) {
  test(`retry preserves explicit ${worktree} placement and its reason`, async () => {
    const ctx = fakeCtx();
    const t = (await tasks.delegate(ctx, {
      brief: { goal: "g", repo: tmpDir() }, worktree, worktree_reason: "keep this placement",
    }, () => 1, s));
    const inputs: Parameters<typeof tasks.delegate>[1][] = [];
    const r = await tasks.retry(ctx, t.id, {}, { delegate: async (c, input) => {
      inputs.push(input);
      return (await tasks.delegate(c, input, () => 1, s));
    } });
    expect(inputs[0]).toMatchObject({ worktree, worktree_reason: "keep this placement" });
    expect(r.retry.placement).toEqual(t.placement);
  });
}

test("retry preserves force", async () => {
  const ctx = fakeCtx();
  const t = (await tasks.delegate(ctx, { brief: { goal: "g", repo: tmpDir() }, force: true }, () => 1, s));
  const r = await tasks.retry(ctx, t.id, {}, { delegate: async (c, input) => (await tasks.delegate(c, input, () => 1, s)) });
  expect(r.retry.force).toBe(true);
});

test("retry rejects traversal ids before creating a lock or files outside pacerHome", async () => {
  const ctx = fakeCtx();
  const before = readdirSync(ctx.home, { recursive: true });
  await expect(tasks.retry(ctx, "../../x")).rejects.toMatchObject({ code: "unknown_task" });
  expect(readdirSync(ctx.home, { recursive: true })).toEqual(before);
  expect(existsSync(join(ctx.pacerHome, "orca"))).toBe(false);
});

for (const name of ["../escape", "nested/lock", "nested\\lock", "retry-..-lock"]) {
  test(`withLock rejects unsafe name ${JSON.stringify(name)} before filesystem access`, async () => {
    const ctx = fakeCtx();
    let called = false;
    await expect(withLock(ctx, name, async () => { called = true; })).rejects.toThrow();
    expect(called).toBe(false);
    expect(existsSync(ctx.pacerHome)).toBe(false);
  });
}

test("concurrent retries create exactly one retry", async () => {
  const { ctx, t } = await mk();
  let created = 0;
  const d = async (c: typeof ctx, input: Parameters<typeof tasks.delegate>[1]) => { created++; return (await tasks.delegate(c, input, () => 1, s)); };
  const results = await Promise.allSettled([tasks.retry(ctx, t.id, {}, { delegate: d }), tasks.retry(ctx, t.id, {}, { delegate: d })]);
  expect(created).toBe(1);
  expect(results.filter((r) => r.status === "rejected").map((r) => (r as PromiseRejectedResult).reason.code)).toEqual(["conflict"]);
});

test("retry of an unknown task is unknown_task", async () => {
  const ctx = fakeCtx();
  await expect(tasks.retry(ctx, "missing")).rejects.toMatchObject({ code: "unknown_task" });
});

test("shortTitle removes code, paths and URLs before selecting the first clause", () => {
  expect(shortTitle("  Fix `task.run()` in src/core/tasks.ts at https://example.com/a. Then test. ")).toBe("Fix");
  expect(shortTitle("Fix the queue; then update docs")).toBe("Fix the queue");
  expect(shortTitle("Fix /README.md. Then test")).toBe("Fix");
  expect(shortTitle("Fix src/core/tasks.ts. Then test")).toBe("Fix");
  expect(shortTitle("Repair queue, then document changes")).toBe("Repair queue");
  expect(shortTitle("Fix /tmp/work/file.ts and C:\\work\\file.ts: then test")).toBe("Fix");
  expect(shortTitle("x".repeat(100))).toBe("X" + "x".repeat(58) + "…");
  const title=shortTitle("Repair " + "queue handling ".repeat(10));
  expect(title.length).toBeLessThanOrEqual(60);
  expect(title).toEndWith("…");
  expect(shortTitle("`code` https://example.com /tmp/file")).toBe("Task");
});
test("delegate stores trimmed titles and derives absent ones, including activity and retries", async () => {
  const ctx=fakeCtx(), brief={goal:"Fix queue. Then test everything",repo:tmpDir()};
  const t=(await tasks.delegate(ctx,{brief,title:"  Queue fix  "},()=>1,s));
  expect(t.title).toBe("Queue fix");
  expect(readTask(ctx,t.id)?.title).toBe("Queue fix");
  expect(readActivity(ctx,{}).entries[0]?.text).toContain("“Queue fix”");
  expect((await tasks.delegate(ctx,{brief},()=>1,s)).title).toBe("Fix queue");
  await expect(tasks.delegate(ctx,{brief,title:"x".repeat(61)},()=>1,s)).rejects.toThrow(/title/);
  await expect(tasks.delegate(ctx,{brief,title:"   "},()=>1,s)).rejects.toThrow(/title/);
  expect(parseDelegateBrief({...brief,title:"  Short  "},brief.repo).title).toBe("Short");
  expect(z.object(delegateSchema).safeParse({...brief,title:"x".repeat(61)}).success).toBe(false);
  const r=await tasks.retry(ctx,t.id,{}, {delegate:async (c,i)=>(await tasks.delegate(c,i,()=>1,s))});
  expect(r.retry.title).toBe("Queue fix");
});
test("--interactive and --group are parsed and set on the delegated task", async () => {
  const ctx=fakeCtx(), brief={goal:"Interactive lane",repo:tmpDir()};
  const parsed=parseDelegateBrief({...brief,interactive:true,group:"feature-x"},brief.repo);
  expect(parsed).toMatchObject({interactive:true,group:"feature-x"});
  const t=await tasks.delegate(ctx,{brief,interactive:true,group:"feature-x"},()=>1,s);
  expect(t.interactionMode).toBe("conversation");
  expect(t.conversation).toEqual({activity:"starting"});
  expect(t.interactive).toBe(true);
  expect(t.group).toBe("feature-x");
});
test("retrying an interactive, grouped task keeps it interactive and in its group", async () => {
  const ctx=fakeCtx(), brief={goal:"Interactive lane",repo:tmpDir()};
  const t=await tasks.delegate(ctx,{brief,interactive:true,group:"feature-x"},()=>1,s);
  const retried=await tasks.retry(ctx,t.id,{},{delegate:(c,i)=>tasks.delegate(c,i,()=>1,s)});
  expect(readTask(ctx,retried.retry.id)?.interactionMode).toBe("conversation");
  expect(readTask(ctx,retried.retry.id)?.interactive).toBe(true);
  expect(readTask(ctx,retried.retry.id)?.group).toBe("feature-x");
});
test("retrying a session chat does not turn it into an interactive lane", async () => {
  const ctx=fakeCtx(), brief={goal:"Chat",repo:tmpDir()};
  const t=await tasks.delegate(ctx,{brief},()=>1,s);
  updateTask(ctx,t.id,x=>{x.interactionMode="conversation";x.state="failed";});
  const retried=await tasks.retry(ctx,t.id,{},{delegate:(c,i)=>tasks.delegate(c,i,()=>1,s)});
  expect(readTask(ctx,retried.retry.id)?.interactive).toBeUndefined();
});
test("group rejects invalid names", async () => {
  const ctx=fakeCtx(), brief={goal:"g",repo:tmpDir()};
  await expect((async()=>tasks.delegate(ctx,{brief,group:"-bad"},()=>1,s))()).rejects.toThrow(/group must be/);
  await expect((async()=>tasks.delegate(ctx,{brief,group:"x".repeat(41)},()=>1,s))()).rejects.toThrow(/group must be/);
});
test("parseDelegateBrief maps acceptance_pipefail onto brief.pipefail, off by default", () => {
  const brief={goal:"g",repo:tmpDir(),acceptance:"test -f x"};
  expect(parseDelegateBrief(brief,brief.repo).brief.pipefail).toBeUndefined();
  expect(parseDelegateBrief({...brief,acceptance_pipefail:true},brief.repo).brief.pipefail).toBe(true);
  expect(parseDelegateBrief({...brief,acceptance_pipefail:false},brief.repo).brief.pipefail).toBe(false);
});

test("a retry keeps the original task's origin, whoever retries it", async () => {
  const ctx = fakeCtx();
  const t = await tasks.delegate(ctx, { brief: { goal: "g", repo: tmpDir() }, origin: "human" }, () => 1, s);
  // An unidentified local caller (empty env) retries it: the retry still belongs to the human.
  const r = await tasks.retry({ ...ctx, env: {} }, t.id, {}, { delegate: (c, input) => tasks.delegate(c, input, () => 1, s) });
  expect(readTask(ctx, r.retry.id)?.origin).toBe("human");
});

test("acceptance_timeout_min validates integer bounds and persists through retry", async () => {
  const ctx = fakeCtx(), brief = { goal: "g", repo: tmpDir(), acceptance: "true" };
  expect(parseDelegateBrief(brief, brief.repo).brief.acceptanceTimeoutMin).toBeUndefined();
  for (const value of [1, 10, 120]) {
    expect(parseDelegateBrief({ ...brief, acceptance_timeout_min: value }, brief.repo).brief.acceptanceTimeoutMin).toBe(value);
  }
  for (const value of [0, 121, 1.5, "20"]) {
    expect(() => parseDelegateBrief({ ...brief, acceptance_timeout_min: value }, brief.repo)).toThrow(/acceptance_timeout_min/);
  }
  const t = await tasks.delegate(ctx, parseDelegateBrief({ ...brief, acceptance_timeout_min: 20 }, brief.repo), () => 1, s);
  expect(readTask(ctx, t.id)?.brief.acceptanceTimeoutMin).toBe(20);
  expect(readTask(ctx, t.id)?.brief).not.toHaveProperty("acceptance_timeout_min");
  const retried = await tasks.retry(ctx, t.id, {}, { delegate: (c, i) => tasks.delegate(c, i, () => 1, s) });
  expect(readTask(ctx, retried.retry.id)?.brief.acceptanceTimeoutMin).toBe(20);
});

test("retry preserves difficulty provenance and model pin", async () => {
  const {ctx, t} = await mk();
  updateTask(ctx, t.id, task => {task.difficulty = "complex"; task.difficultySource = "brief"; task.model = "custom-pin";});
  const r = await tasks.retry(ctx, t.id, {}, {delegate: (c, input) => tasks.delegate(c, input, () => 1, s)});
  expect(r.retry).toMatchObject({difficulty: "complex", difficultySource: "brief", model: "custom-pin"});
  const {summarizeTask} = await import("../src/tasks/api");
  expect(summarizeTask(r.retry)).not.toHaveProperty("warnings");
});

test("task.clean op mirrors core.tasks.clean", async () => {
  const { callOp } = await import("../src/api/ops");
  const ctx = fakeCtx();
  expect(await callOp(ctx, "task.clean", { dry_run: true })).toEqual(await tasks.clean(ctx, { dryRun: true }));
});
