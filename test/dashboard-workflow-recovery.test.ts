/** The terminal around failed workflow steps and workflow planners, through the screen functions and the controller. */
import { describe, expect, test } from "bun:test";
import fixture from "./fixtures/ui/snapshot.json";
import { renderDashboard } from "../src/dashboard/render";
import { PLAIN_THEME } from "../src/dashboard/theme";
import { runsScreen } from "../src/dashboard/screens/runs";
import { homeScreen } from "../src/dashboard/screens/home";
import { threadActs, threadRows } from "../src/dashboard/screens/thread";
import { initialState } from "../src/dashboard/state";
import { Dashboard } from "../src/dashboard/controller";
import { lineText } from "../src/dashboard/frame";
import { runPersonNote, runWaitsOn } from "../src/view-model/run-gate";
import type { ClientSnapshot } from "../src/view-model/snapshot";
import type { DashData, RunSummary, ScreenCtx } from "../src/dashboard/screens/types";
import type { AttentionItem } from "../src/attention/types";
import type { ApiClient } from "../src/api/client-types";

const snapshot = () => structuredClone(fixture) as unknown as ClientSnapshot;
const at = snapshot().at;
const run: RunSummary = { id: "run_1", workflow: "feature", version: 1, title: "Ship the frame", status: "waiting", rev: 4, createdAt: at - 120, updatedAt: at, priority: "normal", letter: "A" };
const failed = (rev = 4): AttentionItem => ({
  id: "step_failed:run_1:build#1", kind: "orchestrator_failed", severity: "blocked", repo: null, title: "Step \"build\" failed",
  detail: "Retry it, or skip it to continue.", raisedAt: at - 10, since: at - 10, notify: "important", run: { id: "run_1", letter: "A", title: "Ship the frame", priority: "normal" },
  actions: [{ label: "Retry step", op: "step.retry", params: { id: "run_1", step: "build", expect_rev: rev }, style: "primary" }],
});

function ctxOf(attention: AttentionItem[], over: Partial<ScreenCtx> = {}): ScreenCtx {
  const s = snapshot();
  s.attention = attention;
  const data: DashData = { details: new Map(), settings: {}, runs: { value: [{ ...run, waits_on: "planner" } as never] }, runDetails: new Map() };
  return { s, state: { ...initialState(), screen: "runs" }, data, theme: PLAIN_THEME, width: 140, height: 40, now: at, wide: true, supports: () => true, ...over } as ScreenCtx;
}

describe("terminal Runs list", () => {
  test("says You, not Orchestrator, for a failed step that waits on the person", () => {
    const row = runsScreen(ctxOf([failed()])).list.map(r => lineText(r.line)).find(line => line.includes("Ship the frame"))!;
    expect(row).toContain("You");
    expect(row).not.toContain("Orchestrator");
  });

  test("the shared rule: a question, then a review, then anything the person must act on", () => {
    const gate = { run: { id: "run_1" }, kind: "review", id: "run_review:t", gate: { kind: "step_review" } };
    expect(runWaitsOn({ id: "run_1", status: "waiting", waitsOn: "planner" }, [failed()])).toBe("you");
    expect(runWaitsOn({ id: "run_1", status: "waiting" }, [gate, failed()])).toBe("review");
    expect(runWaitsOn({ id: "run_1", status: "waiting" }, [{ run: { id: "run_1" }, kind: "question", id: "budget_spent:run_1" }])).toBe("you");
    expect(runWaitsOn({ id: "run_1", status: "waiting", waitsOn: "nothing" }, [{ run: { id: "run_1" }, kind: "question", id: "budget_warn:run_1" }])).toBe("orchestrator");
    expect(runWaitsOn({ id: "run_1", status: "running", waitsOn: "executors" }, [])).toBe("executors");
    expect(runPersonNote("run_1", [failed()])).toBe("A failed step waits for you");
    expect(runPersonNote("run_1", [{
      run: { id: "run_1" }, kind: "orchestrator_failed", id: "missing_tool:run_1:build#1",
    }])).toBe("A failed step waits for you");
    expect(runPersonNote("run_1", [{ run: { id: "run_1" }, kind: "orchestrator_failed", id: "orchestrator_failed:run_1" }])).toBe("The planner waits for you");
    expect(runPersonNote("run_1", [{ run: { id: "run_2" }, kind: "orchestrator_failed", id: "step_failed:run_2:a#1" }])).toBe("Nothing waits on you");
    expect(runPersonNote("run_1", [], "you")).toBe("This run waits for you");
  });
});

describe("workflow planners in the terminal", () => {
  const detail = { id: "t_orch", kind: "orchestrate", messages: { value: [
    { id: "m_1", from: "human", to: "task:t_orch", kind: "message", body: "Keep it small.", status: "pending", createdAt: at - 5, replyTo: null, readAt: null },
    { id: "m_q", from: "task:t_orch", to: "human", kind: "question", body: "Which?", status: "pending", createdAt: at - 4, replyTo: null, readAt: null },
  ] } } as never;

  test("offers no reply or message answer, and marks the held message", () => {
    const ctx = ctxOf([]);
    expect(threadActs(ctx, "t_orch", detail)).toEqual({});
    const text = threadRows(ctx, detail, (detail as { messages: { value: never[] } }).messages.value, 120).map(r => lineText(r.line)).join("\n");
    expect(text).toContain("Not delivered");
    expect(text.match(/Not delivered/g)).toHaveLength(1);
    expect(text).toContain("takes no messages");
    expect(threadActs(ctx, "t_x", { ...(detail as object), kind: "implement" } as never).reply).toBeDefined();
  });

  test("the Runs help lists no message to the orchestrator", () => {
    const help = renderDashboard(snapshot(), 120, 40, at, { theme: PLAIN_THEME, state: { screen: "runs", overlay: { kind: "help" } as never }, ops: ["run.list", "run.get", "run.pause", "msg.send"] });
    expect(help).toContain("Pause or resume");
    expect(help).not.toContain("Message orchestrator");
  });
});

describe("terminal Retry step", () => {
  test("Home carries the offer, and the first press sends the revision read just before it", async () => {
    const ctx = ctxOf([failed(22)], { state: { ...initialState(), screen: "home" } });
    const item = homeScreen(ctx).items.find(i => i.id.includes("step_failed"))!;
    expect(item.primary?.effect).toMatchObject({ type: "action", offer: { id: "step_failed:run_1:build#1", since: at - 10 } });

    const s = snapshot();
    s.attention = [failed(22)];
    const calls: [string, unknown][] = [];
    const client: ApiClient = {
      kind: "http",
      hello: async () => ({ protocol: "3.0.0", pacer: "0", ops: ["step.retry", "snapshot.get"], events: [] }),
      snapshot: async () => ({ protocol: "3.0.0", seq: 1, snapshot: s }),
      call: async <T,>(op: string, params?: unknown) => {
        if (op === "snapshot.get" || op === "step.retry") calls.push([op, params]);
        return (op === "snapshot.get" ? { snapshot: { attention: [failed(26)] } } : {}) as T;
      },
      subscribe: () => () => {}, close: () => {},
    };
    const dash = new Dashboard({ client, theme: PLAIN_THEME, version: "0", cwd: "/tmp/repo", timeZone: "UTC", now: () => at, size: () => ({ width: 140, height: 40 }), write: () => {}, attachHere: async () => {}, handoff: async () => 0 });
    await dash.refresh();
    await dash.run(item.primary!.effect);
    await dash.settle();
    expect(calls).toEqual([["snapshot.get", {}], ["step.retry", { id: "run_1", step: "build", expect_rev: 26 }]]);
  });
});

describe("terminal run view r/x match the selected branch", () => {
  test("r and x bind the second failed branch, never a substring sibling", async () => {
    const { runViewScreen } = await import("../src/dashboard/screens/run");
    const rebuild: AttentionItem = {
      id: "step_failed:run_1:rebuild#1/a", kind: "orchestrator_failed", severity: "blocked", repo: null,
      title: "Step \"rebuild/a\" failed", detail: "Retry it.", raisedAt: at - 10, since: at - 10, notify: "important",
      run: { id: "run_1", letter: "A", title: "Ship the frame", priority: "normal" },
      actions: [{ label: "Retry step", op: "step.retry", params: { id: "run_1", step: "rebuild", branch: "a", expect_rev: 4 }, style: "primary" }],
    };
    const buildB: AttentionItem = {
      id: "step_failed:run_1:build#1/b", kind: "orchestrator_failed", severity: "blocked", repo: null,
      title: "Step \"build/b\" failed", detail: "Retry it.", raisedAt: at - 9, since: at - 9, notify: "important",
      run: { id: "run_1", letter: "A", title: "Ship the frame", priority: "normal" },
      actions: [
        { label: "Retry step", op: "step.retry", params: { id: "run_1", step: "build", branch: "b", expect_rev: 4 }, style: "primary" },
        { label: "Skip step", op: "step.skip", params: { id: "run_1", step: "build", branch: "b", expect_rev: 4 }, confirm: "Skip step \"build/b\"?" },
      ],
    };
    const detail = {
      run: { ...run, status: "waiting", rev: 4 },
      steps: [
        { stepId: "rebuild", attempt: 1, branch: "a", status: "failed", startedAt: at - 20, endedAt: at - 10 },
        { stepId: "build", attempt: 1, branch: "a", status: "failed", startedAt: at - 19, endedAt: at - 9 },
        { stepId: "build", attempt: 1, branch: "b", status: "failed", startedAt: at - 18, endedAt: at - 8 },
      ],
      definition: {
        entry: "rebuild",
        edges: [],
        steps: {
          rebuild: { type: "fanout", branches: ["a"] },
          build: { type: "fanout", branches: ["a", "b"] },
        },
      },
      questions: [],
      decisions: [],
      graphs: [],
    };
    const state = { ...initialState(), screen: "runs" as const, selected: { ...initialState().selected, runs: "step:build:1:b" } };
    const ctx = ctxOf([rebuild, buildB, failed()], {
      state,
      data: {
        details: new Map(),
        settings: {},
        runs: { value: [run as never] },
        runDetails: new Map([["run_1", { value: detail as never }]]),
      },
    });
    const screen = runViewScreen(ctx, "run_1");
    const selected = screen.items.find(i => i.id === "step:build:1:b")!;
    expect(selected.keys.r?.effect).toMatchObject({
      type: "action", action: { op: "step.retry", params: { step: "build", branch: "b" } },
    });
    expect(selected.keys.x?.effect).toMatchObject({
      type: "action", action: { op: "step.skip", params: { step: "build", branch: "b" } },
    });
    // build#1 must not match rebuild#1/a via substring.
    const rebuildRow = screen.items.find(i => i.id === "step:rebuild:1:a")!;
    expect(rebuildRow.keys.r?.effect).toMatchObject({
      action: { params: { step: "rebuild", branch: "a" } },
    });
    expect(JSON.stringify(rebuildRow.keys.r?.effect)).not.toContain('"step":"build"');
  });

  test("r and x bind a missing-tool step the same way as a failed step", async () => {
    const { runViewScreen } = await import("../src/dashboard/screens/run");
    const missing: AttentionItem = {
      id: "missing_tool:run_1:build#1", kind: "orchestrator_failed", severity: "blocked", repo: null,
      title: "Step \"build\" is missing desktop", detail: "No executor advertises desktop.",
      raisedAt: at - 10, since: at - 10, notify: "important",
      run: { id: "run_1", letter: "A", title: "Ship the frame", priority: "normal" },
      actions: [
        { label: "Open run", op: "ui.open", params: { view: "run", id: "run_1" }, style: "primary" },
        { label: "Retry step", op: "step.retry", params: { id: "run_1", step: "build", expect_rev: 4 }, style: "primary" },
        { label: "Skip step", op: "step.skip", params: { id: "run_1", step: "build", expect_rev: 4 }, confirm: "Skip step \"build\"?" },
      ],
    };
    const detail = {
      run: { ...run, status: "waiting", rev: 4 },
      steps: [{ stepId: "build", attempt: 1, status: "failed", startedAt: at - 20, endedAt: at - 10 }],
      definition: { entry: "build", edges: [], steps: { build: { type: "agent", prompt: "Build" } } },
      questions: [], decisions: [], graphs: [],
    };
    const state = { ...initialState(), screen: "runs" as const, selected: { ...initialState().selected, runs: "step:build:1:" } };
    const ctx = ctxOf([missing], {
      state,
      data: {
        details: new Map(), settings: {}, runs: { value: [run as never] },
        runDetails: new Map([["run_1", { value: detail as never }]]),
      },
    });
    const selected = runViewScreen(ctx, "run_1").items.find(i => i.id === "step:build:1:")!;
    expect(selected.keys.r?.effect).toMatchObject({
      type: "action", action: { op: "step.retry", params: { step: "build" } },
    });
    expect(selected.keys.x?.effect).toMatchObject({
      type: "action", action: { op: "step.skip", params: { step: "build" } },
    });
  });
});
