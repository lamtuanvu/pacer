import type { Action } from "../../../src/api/read-model/types";
import { isReviewGate, NOT_APPLIED_WORDS, OutcomeError, outcomeProblem, UNCHANGED_WORDS } from "../../../src/view-model/run-gate";
import type { AttentionItem } from "../../../src/attention/types";
import { freshRunAction } from "../../../src/view-model/run-action";
import { ApiError, isConnectingError, type BrowserApi } from "./api";
import type { StoreState } from "./store";

export type ActionState =
  | { status: "idle" } | { status: "pending" } | { status: "done" }
  | { status: "error"; message: string; hint?: string; /** The call answered, but did nothing: see `OutcomeError`. */ problem?: true }
  | { status: "handled"; message: string }
  /** The service accepted the call and showed done, but the row never changed. */
  | { status: "unconfirmed"; message: string }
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
/** How long each look for the effect waits before the snapshot is fetched again: ten seconds in all. */
const CONFIRM_WAITS_MS = [500, 1000, 1500, 3000, 4000];

/** Fetches the snapshot at once and then again until the effect shows; false when it never does. */
export async function confirmEffect(match: (s: StoreState) => boolean, deps: Pick<ActionDeps, "waitFor" | "refetch">, refresh: boolean): Promise<boolean> {
  for (const wait of CONFIRM_WAITS_MS) {
    if (refresh) void Promise.resolve(deps.refetch()).catch(() => {});
    if (await deps.waitFor(match, wait)) return true;
  }
  return false;
}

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
    case "canvas": return id ? `#/canvas/${id}` : "#/canvas";
    case "settings": {
      const path = settingsPath(params.section);
      // An item about one agent opens that agent in Dispatcher › Agents.
      return path === "/settings/agents" && typeof params.agent === "string" ? `#${path}?${new URLSearchParams({ agent: params.agent })}` : `#${path}`;
    }
    default: return "#/";
  }
}

/** Runs and steps change through events the service publishes late: the page fetches them itself. */
const isWorkflowOp = (op: string) => op.startsWith("step.") || op.startsWith("run.") || op.startsWith("question.");

/** Runs the service's actions. Done means the service accepted the call; the rows follow the store, never optimistically. */
export function createActionRunner(deps: ActionDeps) {
  const errors = new Map<string, unknown>();
  let sequence = 0;
  const results = new Map<string, unknown>();
  const states = new Map<string, ActionState>();
  const listeners = new Set<() => void>();
  /** Keys whose action is under way: pressed, and its effect not yet shown. */
  const unsettled = new Set<string>();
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
    /** Whether an action of this item (keys `<item>:…`) waits for its effect: its choices are not pressed again. */
    settling: (item: string): boolean => [...unsettled].some(key => key.startsWith(`${item}:`)),
    subscribe(listener: () => void) { listeners.add(listener); return () => { listeners.delete(listener); }; },
    unavailable: (action?: Action) => action?.op !== "ui.open" && deps.connected && !deps.connected() ? "Reconnecting… Service actions are available when pacer reconnects." : undefined,
    needsConfirm: (action: Action): string | null => action.confirm ?? null,
    /** Fetches the snapshot again, for a screen that changed state outside run(). */
    refetch: () => deps.refetch(),
    /**
     * `confirmDone` says when the effect shows in the store; the action reads done as soon as the call succeeds.
     * `item` is the attention item that offered the action: a run action reads that offer again first.
     */
    async run(key: string, action: Action, confirmDone?: (s: StoreState) => boolean, item?: AttentionItem): Promise<ActionState> {
      if (action.op === "ui.open") { deps.navigate(uiHref(action.params)); return set(key, { status: "done" }); }
      // A review gate stays until its work is decided: a dismiss shortcut does nothing to it.
      if ((action.op === "attention.dismiss" || action.op === "attention.snooze") && isReviewGate(String(action.params.id))) return set(key, { status: "idle" });
      if (deps.connected && !deps.connected()) return set(key, { status: "error", message: "Reconnecting… Service actions are available when pacer reconnects." });
      if (confirmDone) unsettled.add(key);
      set(key, { status: "pending" });
      results.delete(key);
      /** Ends without an effect to wait for. */
      const end = (state: ActionState) => { unsettled.delete(key); return set(key, state); };
      let result: unknown;
      try {
        const offered = item ? await freshRunAction(item, action, (op, params) => deps.call(op, params)) : action;
        result = await deps.call(offered.op, offered.params);
      }
      catch (error) {
        if (key.startsWith('service:')) errors.set(key, error);
        // Reconnect mid-action: same copy as the connected() guard, not a red "Service is connecting".
        if (isConnectingError(error)) return end({ status: "error", message: "Reconnecting… Service actions are available when pacer reconnects." });
        // The service's conflict says the state moved on (another client acted first); it names no client.
        if (error instanceof ApiError && error.code === "conflict" && action.op !== "mode.hold" && action.op !== "mode.release" && action.op !== "task.takeover" && action.op !== "agent.connect" && action.op !== "runner.settings.save" && !action.op.startsWith("desktop.update.") && !action.op.startsWith("project.strategy.")) {
          // A workflow conflict means the page is behind: read it again, until the refused row leaves if there is one.
          if (isWorkflowOp(action.op) && confirmDone) {
            const handled = set(key, { status: "handled", message: "Already handled elsewhere" });
            // The conflict only means the offered revision moved: if the row is still here, nothing handled it.
            void confirmEffect(confirmDone, deps, true).then(gone => {
              end(gone ? handled : { status: "unconfirmed", message: NOT_APPLIED_WORDS });
            });
            return handled;
          }
          if (isWorkflowOp(action.op)) void deps.refetch();
          return end({ status: "handled", message: "Already handled elsewhere" });
        }
        const e = error instanceof ApiError ? error : null;
        return end({ status: "error", message: e?.message ?? (error instanceof Error ? error.message : String(error)), ...(e?.hint ? { hint: e.hint } : {}) });
      }
      results.set(key, result);
      const problem = outcomeProblem(action.op, result);
      if (problem) {
        if (key.startsWith('service:')) errors.set(key, new OutcomeError(problem));
        void deps.refetch();
        return end({ status: "error", message: problem, problem: true });
      }
      if ((action.op === "task.review" || action.op === "dispatch.review") && (action.params.verdict === "accept" || action.params.accepted === true) && typeof action.params.id === "string") deps.reviewAccepted?.(action.params.id);
      if (action.op === "task.takeover" && !key.startsWith("service:")) {
        const state = (result as {state?: string})?.state;
        deps.navigate(`${uiHref({view:"session",id:action.params.id})}${state === "starting" || state === "driving" ? `&panel=session&takeover=${state}` : ""}`);
      }
      const job = (result as { job?: { id?: unknown } } | null)?.job;
      if (job && typeof job.id === "string") return end({ status: "job", jobId: job.id });
      if (!confirmDone) {
        if (isWorkflowOp(action.op)) void deps.refetch();
        return end({ status: "done" });
      }
      const done = set(key, { status: "done" });
      // Not awaited: the person hears the outcome now, while the page catches up.
      void confirmEffect(confirmDone, deps, isWorkflowOp(action.op)).then(landed => { end(landed ? { status: "idle" } : { status: "unconfirmed", message: UNCHANGED_WORDS }); });
      return done;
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
