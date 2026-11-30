/** Needs you, the run view, the thread and the Live board around workflow answers and failed steps: each test
 *  asserts what is sent, when, and where focus is, not only what the page shows in the end. */
import { expect, test } from "bun:test";
import { act } from "preact/test-utils";
import fixture from "./fixtures/ui/snapshot.json";
import type { ClientSnapshot } from "../src/view-model/snapshot";
import type { AttentionItem } from "../src/attention/types";
import { createActionRunner, storeWaiter, type ActionDeps } from "../app/src/data/actions";
import { ActionContext } from "../app/src/data/action-context";
import { initialState, type StoreState } from "../app/src/data/store";
import { ApiError, type BrowserApi } from "../app/src/data/api";
import { buildRunsListState, initialRunsStore } from "../app/src/data/runs";
import { NeedsYouPage } from "../app/src/screens/needs-you/NeedsYou";
import { RunView } from "../app/src/screens/runs/RunView";
import { LiveBoard } from "../app/src/screens/runs/LiveBoard";
import { ConversationRail } from "../app/src/screens/runs/ConversationRail";
import { Thread } from "../app/src/screens/session/Thread";
import { Tray } from "../app/src/tray/Tray";
import { TaskContext } from "../app/src/screens/task-shared";
import { messageQuestion } from "../app/src/model/task-answer";
import { threadView } from "../app/src/model/thread";
import { domText, installDom, mount, tick, until, unmount } from "./app-setup-health-dom";
import { ALL_OPS, apiFor, plain, stateFor, type Calls, type Fixture } from "./app-run-view-fixtures";

const query = { repo: null, scope: null };

/** The fake DOM with what the app's tabs, announcements and tray measuring touch. */
function appDom() {
  const dom = installDom();
  const globals = globalThis as Record<string, unknown>;
  const kept = { ResizeObserver: globals.ResizeObserver, cancelAnimationFrame: globals.cancelAnimationFrame };
  Object.assign(globals, { ResizeObserver: class { observe() {} disconnect() {} }, cancelAnimationFrame: () => {} });
  const regions: { id?: string; textContent?: string }[] = [];
  const doc = dom.doc as unknown as Record<string, unknown>;
  const create = doc.createElement as (tag: string) => Record<string, unknown>;
  const box = () => ({ scrollHeight: 0, getBoundingClientRect: () => ({ height: 0, width: 0 }), querySelector: () => null, querySelectorAll: () => [] });
  /** Connected as a browser reads it: the page's container is among the ancestors. */
  function laidOut(node: Record<string, unknown>) {
    Object.defineProperty(node, "isConnected", { configurable: true, get() {
      for (let at = node as { parentNode?: unknown } | null; at; at = at.parentNode as typeof at) if (at === dom.container) return true;
      return false;
    } });
    return Object.assign(node, { ownerDocument: doc, children: [], querySelector: box, querySelectorAll: () => [], clientWidth: 0, scrollHeight: 0, getBoundingClientRect: () => ({ height: 0, width: 0 }) });
  }
  Object.assign(doc, {
    body: { append: (region: { id?: string }) => { regions.push(region); } },
    getElementById: (id: string) => regions.find(r => r.id === id) ?? null,
    createElement: (tag: string) => laidOut(create(tag)),
    createElementNS: (_namespace: string, tag: string) => laidOut(create(tag)),
  });
  const restore = dom.restore;
  return Object.assign(dom, { spoken: () => regions[0]?.textContent ?? "", restore: () => { restore(); Object.assign(globals, kept); } });
}
type Node = { childNodes?: Node[]; nodeType: number; tagName?: string; data?: string; getAttribute?: (n: string) => string | null; click?: () => void; focus?: () => void; parentNode?: unknown };
const all = (root: unknown): Node[] => {
  const out: Node[] = [];
  const walk = (n: Node) => { if (n.nodeType === 1) out.push(n); for (const c of n.childNodes ?? []) walk(c); };
  walk(root as Node);
  return out;
};
const text = (n: Node): string => n.nodeType === 3 ? String(n.data ?? "") : (n.childNodes ?? []).map(text).join("");
const buttons = (root: unknown) => all(root).filter(n => n.tagName?.toLowerCase() === "button");
const button = (root: unknown, label: string) => buttons(root).find(n => text(n).trim() === label);
/** Not pressable, yet still focusable: a natively disabled control drops focus to the page body. */
const disabled = (n: Node) => {
  expect(n.getAttribute?.("disabled") ?? null).toBeNull();
  return String(n.getAttribute?.("aria-disabled")) === "true";
};
/** What `snapshot.get` answers with. */
const snapshotOf = (attention: AttentionItem[]) => ({ seq: 1, snapshot: { attention } });
const sleep = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));
const press = async (n: Node) => { await act(async () => { n.focus?.(); n.click!(); await tick(); }); };

const runRef = { id: "run_1", letter: "A", title: "Ship the board", priority: "normal" as const };
const question: AttentionItem = {
  id: "question:q_1", kind: "question", severity: "blocked", repo: null, title: "Publish?", detail: "Needs your approval.",
  raisedAt: 10, since: 10, notify: "important", run: runRef,
  question: { id: "q_1", text: "Publish?", answerType: "yes_no", rev: 1 },
  actions: [
    { label: "Yes", op: "question.answer", params: { id: "q_1", expect_rev: 1, answer: "Yes" } },
    { label: "No", op: "question.answer", params: { id: "q_1", expect_rev: 1, answer: "No" } },
  ],
};
const failedStep = (rev: number): AttentionItem => ({
  id: "step_failed:run_1:build#1", kind: "orchestrator_failed", severity: "blocked", repo: null,
  title: "Step \"build\" failed", detail: "Retry it, or skip it to continue.", raisedAt: 20, since: 20, notify: "important", run: runRef,
  actions: [{ label: "Retry step", op: "step.retry", params: { id: "run_1", step: "build", expect_rev: rev } }],
});

function storeOf(attention: AttentionItem[]) {
  const snapshot = structuredClone(fixture) as unknown as ClientSnapshot;
  snapshot.attention = attention;
  let state: StoreState = { ...initialState(), connected: true, snapshot: snapshot as never, features: { readModel: true, ops: new Set(ALL_OPS) } as never };
  const listeners = new Set<() => void>();
  return {
    getState: () => state,
    subscribe: (l: () => void) => { listeners.add(l); return () => { listeners.delete(l); }; },
    set(next: AttentionItem[]) { state = { ...state, snapshot: { ...state.snapshot!, attention: next } }; for (const l of listeners) l(); },
  };
}

/** Needs you over a live store: the row leaves only when a refetch brings a snapshot without it. */
async function needsYou(over: { removeOnRefetch?: boolean; items?: AttentionItem[] } = {}) {
  const dom = appDom();
  const store = storeOf(over.items ?? [question]);
  const log: { what: string; at: number }[] = [];
  const started = Date.now();
  const note = (what: string) => log.push({ what, at: Date.now() - started });
  const deps: ActionDeps = {
    call: async <T,>(op: string) => { note(op); return {} as T; },
    waitFor: storeWaiter(store),
    refetch: () => { note("refetch"); if (over.removeOnRefetch !== false) setTimeout(() => act(() => store.set([])), 150); },
    navigate: () => {},
  };
  const runner = createActionRunner(deps);
  const view = () => <ActionContext.Provider value={runner}><TaskContext.Provider value={{ state: store.getState(), api: {} as never }}><NeedsYouPage query={query} /></TaskContext.Provider></ActionContext.Provider>;
  await mount(dom, view());
  const off = store.subscribe(() => { void mount(dom, view()); });
  return { dom, store, log, runner, spoken: dom.spoken, done: async () => { off(); await unmount(dom); dom.restore(); } };
}

test("Needs you Yes: the refetch follows the call at once, both choices are disabled, and the answer is announced without waiting", async () => {
  const view = await needsYou({ removeOnRefetch: false });
  try {
    await press(button(view.dom.container, "Yes")!);
    await sleep(120);
    expect(view.log.map(e => e.what).slice(0, 2)).toEqual(["question.answer", "refetch"]);
    expect(view.log[1]!.at - view.log[0]!.at).toBeLessThan(100);
    expect(view.spoken()).toBe("Answered Yes.");
    // The row has not left yet: its choices cannot be pressed again, and it says what happened.
    expect(disabled(button(view.dom.container, "Yes")!)).toBe(true);
    expect(disabled(button(view.dom.container, "No")!)).toBe(true);
    const visible = all(view.dom.container).filter(n => n.getAttribute?.("role") === "status" && !(n.getAttribute?.("class") ?? "").includes("sr-only"));
    expect(visible.map(text)).toContain("Done");
  } finally { await view.done(); }
});

test("Needs you Yes: the row leaves with the refetched snapshot, well before any confirmation timeout", async () => {
  const view = await needsYou();
  try {
    await press(button(view.dom.container, "Yes")!);
    await until(() => !button(view.dom.container, "Yes"), 1500);
    expect(view.log.filter(e => e.what === "question.answer")).toHaveLength(1);
  } finally { await view.done(); }
});

test("focus the person moved after an action stays there when the row leaves, and later", async () => {
  const view = await needsYou();
  try {
    const main = fakeMain(view.dom);
    await press(button(view.dom.container, "Yes")!);
    const elsewhere = button(view.dom.container, "All") ?? buttons(view.dom.container)[0]!;
    elsewhere.focus!();
    await until(() => !button(view.dom.container, "Yes"), 1500);
    await sleep(700);
    expect(view.dom.doc.activeElement).toBe(elsewhere as never);
    expect(main.focused).toBe(0);
  } finally { await view.done(); }
});

function fakeMain(dom: ReturnType<typeof installDom>) {
  const seen = { focused: 0 };
  const main = { tabIndex: 0, hasAttribute: () => true, isConnected: true, focus: () => { seen.focused++; (dom.doc as unknown as { activeElement: unknown }).activeElement = main; } };
  (dom.doc as unknown as { querySelector: (s: string) => unknown }).querySelector = s => s === "main" ? main : null;
  return seen;
}

test("focus goes to the page only when it was on the control that left", async () => {
  const view = await needsYou();
  try {
    const main = fakeMain(view.dom);
    await press(button(view.dom.container, "Yes")!);
    expect(main.focused).toBe(0);
    await until(() => !button(view.dom.container, "Yes"), 1500);
    await until(() => main.focused === 1, 1500);
  } finally { await view.done(); }
});

test("an action whose row stays moves no focus, however long it waits", async () => {
  const { afterAction } = await import("../app/src/data/announce");
  const dom = appDom();
  try {
    const main = fakeMain(dom);
    const control = { isConnected: true };
    afterAction(question.actions[0]!, { doc: dom.doc as never, control: control as never });
    await sleep(900);
    expect(main.focused).toBe(0);
  } finally { dom.restore(); }
});

test("while the row waits, focus stays on the pressed control and pressing again sends nothing", async () => {
  const view = await needsYou({ removeOnRefetch: false });
  try {
    const yes = button(view.dom.container, "Yes")!;
    await press(yes);
    await sleep(120);
    expect(view.dom.doc.activeElement).toBe(yes as never);
    await press(button(view.dom.container, "Yes")!);
    await press(button(view.dom.container, "No")!);
    expect(view.log.filter(e => e.what === "question.answer")).toHaveLength(1);
  } finally { await view.done(); }
});

test("focus leaves the removed control for the page at once, never waiting on the body", async () => {
  const view = await needsYou();
  try {
    const main = fakeMain(view.dom);
    await press(button(view.dom.container, "Yes")!);
    await until(() => !button(view.dom.container, "Yes"), 1500);
    await sleep(20);
    expect(main.focused).toBe(1);
  } finally { await view.done(); }
});

test("Needs you says so when Done shows and the row never changes, and its choices work again", async () => {
  const dom = appDom();
  const store = storeOf([question]);
  const runner = createActionRunner({ call: async () => ({}) as never, waitFor: async () => false, refetch: () => {}, navigate: () => {} });
  await mount(dom, <ActionContext.Provider value={runner}><TaskContext.Provider value={{ state: store.getState(), api: {} as never }}><NeedsYouPage query={query} /></TaskContext.Provider></ActionContext.Provider>);
  try {
    await press(button(dom.container, "Yes")!);
    await sleep(150);
    expect(domText(dom.container)).toContain("Nothing has changed yet. You can try again.");
    expect(dom.spoken()).toBe("Nothing has changed yet. You can try again.");
    expect(disabled(button(dom.container, "Yes")!)).toBe(false);
  } finally { await unmount(dom); dom.restore(); }
});

test("Needs you Retry step sends the offer's revision read just before sending, once", async () => {
  const calls: { op: string; params: Record<string, unknown> }[] = [];
  const runner = createActionRunner({
    call: async <T,>(op: string, params: unknown) => {
      calls.push({ op, params: params as Record<string, unknown> });
      return (op === "snapshot.get" ? snapshotOf([failedStep(26)]) : {}) as T;
    },
    waitFor: async () => true, refetch: () => {}, navigate: () => {},
  });
  expect((await runner.run("k", failedStep(22).actions[0]!, () => true, failedStep(22))).status).toBe("done");
  expect(calls).toEqual([
    { op: "snapshot.get", params: {} },
    { op: "step.retry", params: { id: "run_1", step: "build", expect_rev: 26 } },
  ]);
});

test("an offer that moved on keeps its revision, so the service refuses the stale press", async () => {
  // Gone, or the same id with different actions: keep the offered revision. A moved since or detail alone does not.
  for (const now of [[], [{ ...failedStep(30), actions: [] }], [{ ...failedStep(30), actions: [{ label: "Skip step", op: "step.skip", params: { id: "run_1", step: "build", expect_rev: 30 } }] }]]) {
    const sent: Record<string, unknown>[] = [];
    const runner = createActionRunner({
      call: async <T,>(op: string, params: unknown) => {
        if (op === "snapshot.get") return snapshotOf(now) as T;
        sent.push(params as Record<string, unknown>);
        throw new ApiError("conflict", "run changed", undefined, 409);
      },
      waitFor: async () => true, refetch: () => {}, navigate: () => {},
    });
    expect((await runner.run("k", failedStep(22).actions[0]!, () => true, failedStep(22))).status).toBe("handled");
    expect(sent).toEqual([{ id: "run_1", step: "build", expect_rev: 22 }]);
  }
});

test("a moved since or detail alone still refreshes the revision", async () => {
  for (const now of [[{ ...failedStep(30), since: 21 }], [{ ...failedStep(30), detail: "Another failure." }]]) {
    const sent: Record<string, unknown>[] = [];
    const runner = createActionRunner({
      call: async <T,>(op: string, params: unknown) => {
        if (op === "snapshot.get") return snapshotOf(now) as T;
        sent.push(params as Record<string, unknown>);
        return {} as T;
      },
      waitFor: async () => true, refetch: () => {}, navigate: () => {},
    });
    expect((await runner.run("k", failedStep(22).actions[0]!, () => true, failedStep(22))).status).toBe("done");
    expect(sent).toEqual([{ id: "run_1", step: "build", expect_rev: 30 }]);
  }
});

test("the run view's first Retry step is accepted although its own run read is older than the service", async () => {
  const failed: Fixture = { ...plain, get: { ...plain.get, run: { ...plain.get.run, rev: 7, status: "waiting" }, steps: [{ runId: "run_1", stepId: "build", attempt: 1, status: "failed", startedAt: 900 }] }, questions: [] };
  const dom = appDom();
  const calls: Calls = { ops: [] };
  const retried: unknown[] = [];
  const api: BrowserApi = apiFor(failed, calls, {
    // The page's cached run read is revision 7; its offer carries 11; the service offers 12 by the time of the press.
    "snapshot.get": () => snapshotOf([failedStep(12)]),
    "step.retry": p => {
      retried.push(p);
      if ((p as { expect_rev: number }).expect_rev !== 12) throw new ApiError("conflict", "stale", undefined, 409);
      return {};
    },
  });
  const store = storeOf([failedStep(11)]);
  const runner = createActionRunner({ call: api.call, waitFor: async () => true, refetch: () => {}, navigate: () => {} });
  const state = { ...stateFor(failed, ALL_OPS), snapshot: { ...stateFor(failed, ALL_OPS).snapshot!, attention: store.getState().snapshot!.attention } };
  await mount(dom, <ActionContext.Provider value={runner}><TaskContext.Provider value={{ state, api }}><RunView runId="run_1" query={query} /></TaskContext.Provider></ActionContext.Provider>);
  try {
    await until(() => !!button(dom.container, "Retry step"), 3000);
    await act(async () => { await sleep(130); });
    await press(button(dom.container, "Retry step")!);
    await until(() => retried.length > 0, 2000);
    await sleep(50);
    expect(retried).toEqual([{ id: "run_1", step: "build", expect_rev: 12 }]);
    expect(domText(dom.container)).not.toContain("Already handled elsewhere");
  } finally { await unmount(dom); dom.restore(); }
});

test("focus leaves a removed tray row for the popover at once", async () => {
  const api = { call: async <T,>(op: string) => (op === "snapshot.get" ? snapshotOf([failedStep(4)]) : {}) as T } as unknown as BrowserApi;
  const dom = appDom();
  const store = storeOf([failedStep(4)]);
  const tray = () => <Tray snapshot={store.getState().snapshot as never} api={api} ipc={{ resize: async () => {}, desktop: false } as never} ops={new Set(["step.retry"])} />;
  await mount(dom, tray());
  try {
    const main = fakeMain(dom);
    await press(buttons(dom.container).find(n => n.getAttribute?.("title") === "Retry step")!);
    await sleep(40);
    expect(main.focused).toBe(0);
    store.set([]);
    await mount(dom, tray());
    await sleep(20);
    expect(main.focused).toBe(1);
  } finally { await unmount(dom); dom.restore(); }
});

test("after Retry removes a tray row, focus stays on the popover and never lands on another row's Yes", async () => {
  const below = failedStep(4);
  const api = { call: async <T,>(op: string) => (op === "snapshot.get" ? snapshotOf([question, below]) : {}) as T } as unknown as BrowserApi;
  const dom = appDom();
  const store = storeOf([question, below]);
  const tray = () => <Tray snapshot={store.getState().snapshot as never} api={api} ipc={{ resize: async () => {}, desktop: false } as never} ops={new Set(["step.retry", "question.answer"])} />;
  await mount(dom, tray());
  try {
    const main = fakeMain(dom);
    const yes = () => buttons(dom.container).find(n => n.getAttribute?.("title") === "Yes");
    await press(buttons(dom.container).find(n => n.getAttribute?.("title") === "Retry step")!);
    await sleep(40);
    store.set([question]);
    await mount(dom, tray());
    // The interval that watched the acted control may take a few 200 ms ticks.
    await sleep(450);
    expect(yes()).toBeDefined();
    expect(dom.doc.activeElement).not.toBe(yes() as never);
    expect(main.focused).toBeGreaterThanOrEqual(1);
  } finally { await unmount(dom); dom.restore(); }
});

test("the tray says so when its Done row never changes, and keeps focus on the pressed button", async () => {
  const api = { call: async <T,>(op: string) => (op === "snapshot.get" ? snapshotOf([failedStep(4)]) : {}) as T } as unknown as BrowserApi;
  const dom = appDom();
  const snapshot = storeOf([failedStep(4)]).getState().snapshot!;
  await mount(dom, <Tray snapshot={snapshot as never} api={api} ipc={{ resize: async () => {}, desktop: false } as never} ops={new Set(["step.retry"])} settleMs={150} />);
  try {
    const retry = () => buttons(dom.container).find(n => n.getAttribute?.("title") === "Retry step")!;
    const pressed = retry();
    await press(pressed);
    await sleep(40);
    expect([disabled(retry()), dom.doc.activeElement === pressed as never]).toEqual([true, true]);
    await until(() => domText(dom.container).includes("Nothing has changed yet. You can try again."), 1000);
    expect(disabled(retry())).toBe(false);
  } finally { await unmount(dom); dom.restore(); }
});

test("the tray reads the revision before a Retry step, refetches at once and disables the row's button", async () => {
  const calls: { op: string; params: unknown }[] = [];
  let refetched = 0;
  const api = { call: async <T,>(op: string, params: unknown) => {
    calls.push({ op, params });
    return (op === "snapshot.get" ? snapshotOf([failedStep(9)]) : {}) as T;
  } } as unknown as BrowserApi;
  const dom = appDom();
  const snapshot = storeOf([failedStep(4)]).getState().snapshot!;
  await mount(dom, <Tray snapshot={snapshot as never} api={api} ipc={{ resize: async () => {}, desktop: false } as never} ops={new Set(["step.retry", "snapshot.get"])} onRefresh={() => { refetched++; }} />);
  try {
    const retry = () => buttons(dom.container).find(n => n.getAttribute?.("title") === "Retry step")!;
    await press(retry());
    await until(() => refetched > 0, 1000);
    expect(calls.at(-1)).toEqual({ op: "step.retry", params: { id: "run_1", step: "build", expect_rev: 9 } });
    await sleep(30);
    expect(disabled(retry())).toBe(true);
    expect(text(retry())).toContain("Done");
  } finally { await unmount(dom); dom.restore(); }
});

const planner = { id: "t_orch", kind: "orchestrate" };
const held = { id: "m_1", from: "human", to: "task:t_orch", kind: "message", body: "Keep it small.", status: "pending", createdAt: 915, readAt: null, replyTo: null };

test("a workflow planner's messages panel offers no box and marks each message that never arrives", async () => {
  const dom = installDom();
  const calls: string[] = [];
  const api = { call: async <T,>(op: string) => { calls.push(op); return { messages: [held, { ...held, id: "m_2", body: "And docs.", status: "held" }, { ...held, id: "m_3", body: "An answer.", status: "read" }] } as T; } } as unknown as BrowserApi;
  await mount(dom, <TaskContext.Provider value={{ state: { ...initialState(), connected: true }, api }}><Thread id="t_orch" closed={false} noMessages /></TaskContext.Provider>);
  try {
    await until(() => domText(dom.container).includes("Keep it small."), 2000);
    expect(all(dom.container).some(n => ["textarea", "form"].includes(n.tagName!.toLowerCase()))).toBe(false);
    expect(button(dom.container, "Send")).toBeUndefined();
    expect(domText(dom.container)).toContain("takes no messages");
    expect(all(dom.container).filter(n => n.tagName!.toLowerCase() === "article").map(n => text(n).includes("Not delivered"))).toEqual([true, true, false]);
    expect(calls).not.toContain("msg.send");
  } finally { await unmount(dom); dom.restore(); }
});

test("a planner's question to the person offers no message answer, and its thread opens none", () => {
  const task = { ...planner, work: undefined, state: "running", question: undefined, retriedBy: undefined, dismissed: false, review: undefined, messages: { unreadForHuman: 1, question: { id: "m_q", text: "?", at: 1 } } };
  expect(messageQuestion(task as never)).toBeUndefined();
  expect(messageQuestion({ ...task, kind: "implement" } as never)?.id).toBe("m_q");
  const view = threadView([{ ...held, id: "m_q", from: "task:t_orch", to: "human", kind: "question" } as never], { now: 1000, noMessagesTask: "t_orch" });
  expect(view.openQuestion).toBeNull();
});

test("the run view's empty conversation promises no messages to the planner", async () => {
  const dom = installDom();
  await mount(dom, <ConversationRail entries={[]} now={1} />);
  try {
    expect(domText(dom.container)).toContain("Decisions and questions appear here.");
    expect(domText(dom.container)).not.toContain("your messages");
  } finally { await unmount(dom); dom.restore(); }
});

test("an undelivered planner message uses a short Not delivered pill and wrapping reason text", async () => {
  const { PLANNER_HOLD, notDeliveredWords } = await import("../src/view-model/words");
  const dom = installDom();
  await mount(dom, <ConversationRail entries={[{
    kind: "message", id: "m_1", at: 915, from: "human", to: "task:t_orch", body: "Keep it small.", mine: true, undelivered: true,
  }]} now={1000} />);
  try {
    const pill = all(dom.container).find(n => (n.getAttribute?.("class") ?? "").includes("pc-pill") && text(n).includes(notDeliveredWords));
    expect(pill).toBeDefined();
    expect(text(pill!)).toBe(notDeliveredWords);
    expect(domText(dom.container)).toContain(PLANNER_HOLD);
    // The long reason is not jammed into the pill.
    expect(text(pill!)).not.toContain(PLANNER_HOLD);
  } finally { await unmount(dom); dom.restore(); }
});

const idleFailed: Fixture = { ...plain, get: { ...plain.get, run: { ...plain.get.run, status: "waiting", orchestrator: { state: "idle" } }, steps: [{ runId: "run_1", stepId: "build", attempt: 1, status: "failed", startedAt: 900 }] }, questions: [] };

async function board(fixtureOf: Fixture, attention: AttentionItem[], ops = [...ALL_OPS, "task.log"]) {
  const dom = installDom();
  const calls: Calls = { ops: [] };
  const base = stateFor(fixtureOf, ops);
  const state = { ...base, snapshot: { ...base.snapshot!, attention } };
  await mount(dom, <TaskContext.Provider value={{ state, api: apiFor(fixtureOf, calls) }}><LiveBoard runId="run_1" query={query} /></TaskContext.Provider>);
  await until(() => domText(dom.container).includes("Steps on the board"), 3000);
  await act(async () => { await sleep(130); });
  return { dom, done: async () => { await unmount(dom); dom.restore(); } };
}

test("the Live board's You station agrees with Waits on: You beside a failed step", async () => {
  const view = await board(idleFailed, [failedStep(4)]);
  try {
    const t = domText(view.dom.container);
    expect(t).toContain("Waits on: You");
    expect(t).not.toContain("Nothing waits on you");
    expect(t).toContain("A failed step waits for you");
  } finally { await view.done(); }
});

test("the Live board offers a workflow planner no lane, even while it performs a step", async () => {
  const working: Fixture = { ...plain, get: { ...plain.get, run: { ...plain.get.run, status: "running" }, steps: [
    { runId: "run_1", stepId: "brainstorm", attempt: 1, status: "running", taskId: "t_orch", startedAt: 900 },
  ] }, questions: [] };
  const view = await board(working, [], [...ALL_OPS, "task.log", "msg.send"]);
  try {
    expect(all(view.dom.container).some(n => n.tagName!.toLowerCase() === "textarea")).toBe(false);
    expect(all(view.dom.container).some(n => n.getAttribute?.("value") === "planner")).toBe(false);
  } finally { await view.done(); }
});

test("the web runs list says You for a failed step even before the snapshot's waits_on moves", () => {
  const list = buildRunsListState({
    ops: new Set(["run.list"]), attention: [failedStep(4)], now: 1000, store: initialRunsStore(),
    snapshotRuns: [{ id: "run_1", letter: "A", title: "Ship", workflow: "f", status: "waiting", priority: "normal", waits_on: "planner", steps: { running: 0, waiting: 0, done: 0, failed: 1 }, orchestrator: { state: "idle" } } as never],
  });
  expect(list.runs.map(r => r.waitsOn)).toEqual(["You"]);
});
