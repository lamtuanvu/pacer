import type { Action } from "../../../src/api/read-model/types";
import { isReviewGate, OutcomeError, outcomeProblem } from "../../../src/view-model/run-gate";
import { ApiError, type BrowserApi } from "./api";
import type { StoreState } from "./store";

export type ActionState =
  | { status: "idle" } | { status: "pending" } | { status: "done" }
  | { status: "error"; message: string; hint?: string; /** The call answered, but did nothing: see `OutcomeError`. */ problem?: true }
  | { status: "handled"; message: string }
  | { status: "job"; jobId: string };
export interface ActionDeps {
  call: BrowserApi["call"];
  connected?: () => boolean;
  /** Resolves true once match holds for the store, false after timeoutMs. */
  waitFor: (match: (s: StoreState) => boolean, timeoutMs: number) => Promise<boolean>;
  refetch: () => Promise<void> | void;
  reviewAccepted?: (id: string) => void;
  navigate: (hash: string) => void;
}
const CONFIRM_TIMEOUT_MS = 10_000;

import { settingsPath } from "../router";
/** ui.open is the one client-side action: every client maps it to its own screen. */
export function uiHref(params: Record<string, unknown>): string {
  const id = typeof params.id === "string" ? encodeURIComponent(params.id) : "";
  switch (params.view) {
    case "review": return id ? `#/tasks/${id}` : "#/needs-you";
    case "run": return id ? `#/runs/${id}` : "#/runs";
    // The thread lives in the workspace's Messages panel.
    case "task": return id ? params.tab === "messages" ? `#/workspace?task=${id}&panel=messages` : `#/tasks/${id}${params.tab === "answer" ? "?tab=answer" : ""}` : "#/tasks";
    case "session": return id ? `#/workspace?task=${id}${params.tab === "messages" ? "&panel=messages" : ""}` : "#/tasks";
    case "settings": {
      const path = settingsPath(params.section);
      // An item about one agent opens that agent in Dispatcher › Agents.
      return path === "/settings/agents" && typeof params.agent === "string" ? `#${path}?${new URLSearchParams({ agent: params.agent })}` : `#${path}`;
    }
    default: return "#/";
  }
}

/** Runs the service's actions. Success is shown only when the resulting event arrives, never optimistically. */
export function createActionRunner(deps: ActionDeps) {
  const errors = new Map<string, unknown>();
  let sequence = 0;
  const results = new Map<string, unknown>();
  const states = new Map<string, ActionState>();
  const listeners = new Set<() => void>();
  const set = (key: string, state: ActionState) => { states.set(key, state); for (const l of listeners) l(); return state; };
  return {
    async call<T>(op: string, params: unknown = {}): Promise<T> {
      const key = `service:${++sequence}`;
      const outcome = await this.run(key, { label: op, op, params: params as Record<string, unknown> });
      const result = results.get(key), error = errors.get(key);
      results.delete(key); errors.delete(key); states.delete(key);
      if (outcome.status === 'error' || outcome.status === 'handled') throw error ?? new Error(outcome.message);
      return result as T;
    },
    result: (key: string): unknown => results.get(key),
    state: (key: string): ActionState => states.get(key) ?? { status: "idle" },
    subscribe(listener: () => void) { listeners.add(listener); return () => { listeners.delete(listener); }; },
    unavailable: (action?: Action) => action?.op !== "ui.open" && deps.connected && !deps.connected() ? "Reconnecting… Service actions are available when pacer reconnects." : undefined,
    needsConfirm: (action: Action): string | null => action.confirm ?? null,
    /** Fetches the snapshot again, for a screen that changed state outside run(). */
    refetch: () => deps.refetch(),
    async run(key: string, action: Action, confirmDone?: (s: StoreState) => boolean): Promise<ActionState> {
      if (action.op === "ui.open") { deps.navigate(uiHref(action.params)); return set(key, { status: "done" }); }
      // A review gate stays until its work is decided: a dismiss shortcut does nothing to it.
      if ((action.op === "attention.dismiss" || action.op === "attention.snooze") && isReviewGate(String(action.params.id))) return set(key, { status: "idle" });
      if (deps.connected && !deps.connected()) return set(key, { status: "error", message: "Reconnecting… Service actions are available when pacer reconnects." });
      set(key, { status: "pending" });
      results.delete(key);
      let result: unknown;
      try { result = await deps.call(action.op, action.params); }
      catch (error) {
        if (key.startsWith('service:')) errors.set(key, error);
        // The service's conflict says the state moved on (another client acted first); it names no client.
        if (error instanceof ApiError && error.code === "conflict" && action.op !== "mode.hold" && action.op !== "mode.release" && action.op !== "task.takeover" && action.op !== "agent.connect" && action.op !== "runner.settings.save" && !action.op.startsWith("desktop.update.") && !action.op.startsWith("project.strategy.")) {
          // A stale expect_rev on Retry step looked like "already handled"; refresh so the next press works (R2).
          if (action.op.startsWith("step.") || action.op.startsWith("run.") || action.op.startsWith("question.")) void deps.refetch();
          return set(key, { status: "handled", message: "Already handled elsewhere" });
        }
        const e = error instanceof ApiError ? error : null;
        return set(key, { status: "error", message: e?.message ?? (error instanceof Error ? error.message : String(error)), ...(e?.hint ? { hint: e.hint } : {}) });
      }
      results.set(key, result);
      const problem = outcomeProblem(action.op, result);
      if (problem) {
        if (key.startsWith('service:')) errors.set(key, new OutcomeError(problem));
        void deps.refetch();
        return set(key, { status: "error", message: problem, problem: true });
      }
      if ((action.op === "task.review" || action.op === "dispatch.review") && (action.params.verdict === "accept" || action.params.accepted === true) && typeof action.params.id === "string") deps.reviewAccepted?.(action.params.id);
      if (action.op === "task.takeover" && !key.startsWith("service:")) {
        const state = (result as {state?: string})?.state;
        deps.navigate(`${uiHref({view:"session",id:action.params.id})}${state === "starting" || state === "driving" ? `&panel=session&takeover=${state}` : ""}`);
      }
      const job = (result as { job?: { id?: unknown } } | null)?.job;
      if (job && typeof job.id === "string") return set(key, { status: "job", jobId: job.id });
      const workflowOp = action.op.startsWith("step.") || action.op.startsWith("run.") || action.op.startsWith("question.");
      // Show done as soon as the call succeeds; still wait for the snapshot so callers know the effect landed (R2).
      if (!confirmDone) {
        if (workflowOp) void deps.refetch();
        return set(key, { status: "done" });
      }
      set(key, { status: "done" });
      if (await deps.waitFor(confirmDone, CONFIRM_TIMEOUT_MS)) {
        if (workflowOp) void deps.refetch();
        return states.get(key) ?? { status: "done" };
      }
      if (workflowOp) void deps.refetch();
      return states.get(key) ?? { status: "done" };
    },
  };
}
export type ActionRunner = ReturnType<typeof createActionRunner>;

/** waitFor over a store: checks now, then on every change, up to timeoutMs. */
export function storeWaiter(store: { getState: () => StoreState; subscribe: (l: () => void) => () => void }): ActionDeps["waitFor"] {
  return (match, timeoutMs) => new Promise(resolve => {
    if (match(store.getState())) { resolve(true); return; }
    const off = store.subscribe(() => { if (match(store.getState())) { clearTimeout(timer); off(); resolve(true); } });
    const timer = setTimeout(() => { off(); resolve(false); }, timeoutMs);
  });
}
