import { expect, test } from "bun:test";
import { ApiError } from "../app/src/data/api";
import { createActionRunner, uiHref } from "../app/src/data/actions";
import type { Action } from "../src/api/read-model/types";

function deps(over: Partial<Parameters<typeof createActionRunner>[0]> = {}) {
  const calls: [string, unknown][] = [], navigated: string[] = [];
  let refetched = 0;
  const d = {
    call: async <T>(op: string, params: unknown) => { calls.push([op, params]); return {} as T; },
    waitFor: async () => true,
    refetch: async () => { refetched++; },
    navigate: (hash: string) => { navigated.push(hash); },
    ...over,
  };
  return { d, calls, navigated, refetches: () => refetched };
}
const retry: Action = { label: "Retry on Codex", op: "task.retry", params: { id: "t1", executor: "codex" }, style: "primary" };

test("ui.open navigates without calling the service", async () => {
  const { d, calls, navigated } = deps();
  const runner = createActionRunner(d);
  expect(await runner.run("k", { label: "Review", op: "ui.open", params: { view: "review", id: "t 1" } })).toEqual({ status: "done" });
  expect(calls).toEqual([]);
  expect(navigated).toEqual(["#/tasks/t%201"]);
  expect(uiHref({ view: "task", id: "t1" })).toBe("#/tasks/t1");
  expect(uiHref({ view: "session", id: "t1" })).toBe("#/workspace?task=t1");
  expect(uiHref({ view: "task", id: "t1", tab: "answer" })).toBe("#/tasks/t1?tab=answer");
  expect(uiHref({ view: "settings", section: "executors" })).toBe("#/settings/agents");
  // An item about one agent opens that agent.
  expect(uiHref({ view: "settings", section: "executors", agent: "codex#team" })).toBe("#/settings/agents?agent=codex%23team");
  expect(uiHref({ view: "settings", section: "planner", agent: "codex" })).toBe("#/settings/planner");
  expect(uiHref({ view: "settings" })).toBe("#/settings");
});

test("success returns done at once, and the item settles until the resulting event arrives", async () => {
  let release!: (v: boolean) => void;
  const { d, calls, refetches } = deps({ waitFor: () => new Promise<boolean>(r => { release = r; }) });
  const runner = createActionRunner(d);
  // Not waiting for the event: the call succeeded, so the outcome is known.
  expect(await runner.run("item:retry", retry, () => false)).toEqual({ status: "done" });
  expect(calls).toEqual([["task.retry", { id: "t1", executor: "codex" }]]);
  expect(runner.settling("item")).toBe(true);
  expect(runner.state("item:retry")).toEqual({ status: "done" });
  release(true);
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(runner.settling("item")).toBe(false);
  expect(runner.state("item:retry")).toEqual({ status: "idle" });
  // An ordinary task's rows move by themselves: no global refetch.
  expect(refetches()).toBe(0);
});

test("a workflow action refetches at once and again until its row leaves; one that never leaves can be pressed again", async () => {
  const waits: number[] = [];
  const { d, refetches } = deps({ waitFor: async (_match, ms) => { waits.push(ms); return false; } });
  const runner = createActionRunner(d);
  await runner.run("item:go", { label: "Yes", op: "question.answer", params: { id: "q", answer: "Yes", expect_rev: 1 } }, () => false);
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(refetches()).toBe(waits.length);
  expect(waits[0]).toBeLessThanOrEqual(500);
  expect(waits.reduce((sum, ms) => sum + ms, 0)).toBe(10_000);
  expect(runner.settling("item")).toBe(false);
  expect(runner.state("item:go")).toEqual({ status: "unconfirmed", message: expect.stringContaining("Nothing has changed yet") });
});

test("no event within the timeout still leaves the action accepted without a global refetch for non-workflow ops", async () => {
  const { d, refetches } = deps({ waitFor: async () => false });
  const runner = createActionRunner(d);
  expect(await runner.run("k", retry, () => false)).toEqual({ status: "done" });
  expect(refetches()).toBe(0);
});

test("a reconnect during a service action releases the item for retry", async () => {
  const { d } = deps({ call: async () => { throw new ApiError("connecting", "Service is connecting", undefined, 503); } });
  const runner = createActionRunner(d);
  const result = await runner.run("item:retry", retry, () => false);
  expect(result).toEqual({ status: "error", message: "Reconnecting… Service actions are available when pacer reconnects." });
  expect(runner.settling("item")).toBe(false);
});

test("a conflict means another client acted first and is not a failure", async () => {
  const { d } = deps({ call: async () => { throw new ApiError("conflict", "task changed", undefined, 409); } });
  const runner = createActionRunner(d);
  expect(await runner.run("k", retry)).toEqual({ status: "handled", message: "Already handled elsewhere" });
});

test("a step.retry conflict refetches so the next press sees a fresh expect_rev", async () => {
  const { d, refetches } = deps({ call: async () => { throw new ApiError("conflict", "run changed", undefined, 409); } });
  const runner = createActionRunner(d);
  const action = { label: "Retry step", op: "step.retry", params: { id: "run_1", step: "code", expect_rev: 1 } };
  expect(await runner.run("k", action)).toEqual({ status: "handled", message: "Already handled elsewhere" });
  expect(refetches()).toBe(1);
});

test("a refused run action with a row refetches until the row leaves, holding its choices meanwhile", async () => {
  let release!: (v: boolean) => void;
  const { d, refetches } = deps({ call: async () => { throw new ApiError("conflict", "run changed", undefined, 409); }, waitFor: () => new Promise<boolean>(r => { release = r; }) });
  const runner = createActionRunner(d);
  const action = { label: "Skip step", op: "step.skip", params: { id: "run_1", step: "code", expect_rev: 1 } };
  expect(await runner.run("item:skip", action, () => false)).toEqual({ status: "handled", message: "Already handled elsewhere" });
  expect([refetches(), runner.settling("item")]).toEqual([1, true]);
  release(true);
  await new Promise(resolve => setTimeout(resolve, 0));
  expect([runner.settling("item"), runner.state("item:skip").status]).toEqual([false, "handled"]);
});

test("a refused run action whose row still waits says it was not applied and can be tried again", async () => {
  const { d } = deps({ call: async () => { throw new ApiError("conflict", "run changed", undefined, 409); }, waitFor: async () => false });
  const runner = createActionRunner(d);
  const action = { label: "Retry step", op: "step.retry", params: { id: "run_1", step: "code", expect_rev: 1 } };
  expect(await runner.run("item:retry", action, () => false)).toEqual({ status: "handled", message: "Already handled elsewhere" });
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(runner.settling("item")).toBe(false);
  expect(runner.state("item:retry")).toEqual({ status: "unconfirmed", message: expect.stringContaining("wasn't applied") });
});

test("other errors keep the service's message and hint", async () => {
  const { d } = deps({ call: async () => { throw new ApiError("invalid_input", "Executor is busy", "Pick another", 400); } });
  expect(await createActionRunner(d).run("k", retry)).toEqual({ status: "error", message: "Executor is busy", hint: "Pick another" });
});

test("an op that returns a job binds the control to it", async () => {
  const { d } = deps({ call: async <T>() => ({ job: { id: "j1" } }) as T });
  expect(await createActionRunner(d).run("k", { label: "Run checks", op: "host.check", params: { alias: "a" } })).toEqual({ status: "job", jobId: "j1" });
});

test("pending is per button", async () => {
  let releaseCall!: () => void;
  const { d } = deps({
    call: async <T>() => new Promise<T>(r => { releaseCall = () => r({} as T); }),
    waitFor: async () => true,
  });
  const runner = createActionRunner(d);
  const seen: string[] = [];
  runner.subscribe(() => seen.push(`${runner.state("a").status}/${runner.state("b").status}`));
  const a = runner.run("a", retry, () => true);
  await Promise.resolve();
  expect(runner.state("a").status).toBe("pending");
  expect(runner.state("b").status).toBe("idle");
  releaseCall();
  await a;
  expect(seen.at(-1)).toBe("done/idle");
});

test("actions that ask first say so", () => {
  const runner = createActionRunner(deps().d);
  expect(runner.needsConfirm({ ...retry, confirm: "Retry on Codex?" })).toBe("Retry on Codex?");
  expect(runner.needsConfirm(retry)).toBeNull();
});

test("storeWaiter resolves on the matching change, or false after the timeout", async () => {
  const { storeWaiter } = await import("../app/src/data/actions");
  const { initialState } = await import("../app/src/data/store");
  let state = initialState();
  const listeners = new Set<() => void>();
  const store = { getState: () => state, subscribe: (l: () => void) => { listeners.add(l); return () => listeners.delete(l); } };
  const waiting = storeWaiter(store)(s => s.connected, 1000);
  state = { ...state, connected: true };
  for (const l of listeners) l();
  expect(await waiting).toBe(true);
  expect(listeners.size).toBe(0);
  expect(await storeWaiter(store)(s => s.sessionEnded, 5)).toBe(false);
});

test('takeover row action navigates only after success and preserves conflict reason', async () => {
  const { d, calls, navigated } = deps({call:async <T>()=>({state:'starting'}) as T});
  const runner=createActionRunner(d);
  await runner.run('takeover', {label:'Take over',op:'task.takeover',params:{id:'t 1'}});
  expect(navigated).toEqual(['#/workspace?task=t%201&panel=session&takeover=starting']);
  const failed=deps({call:async()=>{throw new ApiError('conflict','No agent session id',undefined,409);}});
  expect(await createActionRunner(failed.d).run('takeover',{label:'Take over',op:'task.takeover',params:{id:'t1'}})).toEqual({status:'error',message:'No agent session id'});
  expect(failed.navigated).toEqual([]);
});

test('integration conflicts preserve the reason and instruction to review a fresh preview', async () => {
 const {d}=deps({call:async()=>{throw new ApiError('conflict','Integration target changed','Review a fresh preview',409);}});
 expect(await createActionRunner(d).run('repair',{label:'Repair',op:'agent.connect',params:{agent:'codex',consent:true,preview_revision:'old'}})).toEqual({status:'error',message:'Integration target changed',hint:'Review a fresh preview'});
});

test('review verdicts use entity events without a global refetch', async () => {
  for (const op of ['task.review', 'dispatch.review']) {
    const {d, refetches} = deps();
    const runner = createActionRunner(d);
    expect(await runner.run(op, {label:'Accept result',op,params:{id:'task',accepted:true}})).toEqual({status:'done'});
    expect(refetches()).toBe(0);
  }
});

test('successful acceptance acknowledges attention before refreshing a delayed service snapshot',async()=>{
 const recorded:string[]=[];
 const {d}=deps({reviewAccepted:id=>recorded.push(id),refetch:()=>{expect(recorded).toEqual(['task']);}});
 const runner=createActionRunner(d);
 await runner.run('accept',{label:'Accept',op:'task.review',params:{id:'task',verdict:'accept'}});
 expect(recorded).toEqual(['task']);
 const failed=createActionRunner({...d,call:async()=>{throw Error('Cannot accept');}});
 await failed.run('fail',{label:'Accept',op:'task.review',params:{id:'other',verdict:'accept'}});
 expect(recorded).toEqual(['task']);
});
