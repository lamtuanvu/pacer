// The Brainstorm tab once the brainstorm step is done: the spec its result holds is shown, and the planner pane does not say it is starting.
import { expect, test } from "bun:test";
import { BrainstormBoard } from "../app/src/screens/runs/BrainstormBoard";
import type { BrowserApi } from "../app/src/data/api";
import { initialState } from "../app/src/data/store";
import { TaskContext } from "../app/src/screens/task-shared";
import { finishedSpecText } from "../src/view-model/run-board";
import { domText, installDom, mount, tick, unmount, until } from "./app-setup-health-dom";

const step = (stepId: string, status: string, result: unknown, endedAt = 10, attempt = 1) => ({ runId: "run_1", stepId, attempt, status, result, startedAt: 1, endedAt });

test("the finished step's spec comes from its result; a running step or a result without one gives none", () => {
  expect(finishedSpecText([step("brainstorm", "done", { spec: "# Spec\n\nDo it." })])).toBe("# Spec\n\nDo it.");
  expect(finishedSpecText([step("brainstorm", "running", { spec: "# early" })])).toBeUndefined();
  expect(finishedSpecText([step("brainstorm", "done", { notes: "x" }), step("plan", "done", { spec: "  " })])).toBeUndefined();
  expect(finishedSpecText([step("a", "done", { spec: "old" }, 5), step("b", "done", { spec: "new" }, 9)])).toBe("new");
  // A re-run's latest attempt decides: while it runs the old spec is not shown.
  expect(finishedSpecText([step("brainstorm", "done", { spec: "old" }, 5, 1), step("brainstorm", "running", undefined, 9, 2)])).toBeUndefined();
});

test("a finished brainstorm shows its spec in the Spec panel and never says the session is starting", async () => {
  const dom = installDom();
  try {
    const api = { hello: async () => ({}), snapshot: async () => ({}),
      call: async (op: string) => {
        if (op === "task.get") return { id: "tsk_o", state: "running", brief: { goal: "plan" } };
        if (op === "task.session") return { host: "none" };
        return null;
      } } as unknown as BrowserApi;
    const noop = () => {};
    await mount(dom, <TaskContext.Provider value={{ state: { ...initialState(), connected: true }, api }}>
      <BrainstormBoard runId="run_1" taskId="tsk_o" spec={undefined} specText={"# The spec\n\nBuild the thing."} questions={[]} canAnswer api={api} onAnswered={noop} onConflict={noop} />
    </TaskContext.Provider>);
    await until(() => !domText(dom.container as never).includes("Opening the planner"), 2000);
    await tick();
    const text = domText(dom.container as never);
    expect(text).toContain("Build the thing.");
    expect(text).not.toContain("The spec appears here as the planner writes it.");
    expect(text).not.toContain("Starting the session");
  } finally { await unmount(dom); dom.restore(); }
});
