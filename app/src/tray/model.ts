import { agentInfo, markAgent } from "../../../src/view-model/agents";
import { policyCaption } from "../../../src/view-model/words";
import { usageView, windowWords, resetWords } from "../../../src/view-model/usage";
import { desktopUpdateIndicator } from "../../../src/view-model/updates";
import { appUpdateAttention, appUpdateView, type AppUpdateState } from "../../../src/view-model/app-update";
import { OutcomeError } from "../../../src/view-model/run-gate";
import { settingsPath } from "../router";
import type { Action } from "../../../src/attention/types";
import type { ClientSnapshot } from "../../../src/view-model/snapshot";
import type { ActivityEntry } from "../../../src/activity/log";
import type { ExecutorRow } from "../../../src/api/read-model/types";
import { capacity, needsYou, running, counts } from "../../../src/view-model/selectors";

export { displayTitle as shortTitle } from "../../../src/view-model/titles";
/**
 * Tray routes are checked by the native shell (`logic::route`): no query string, and task views use the
 * `/sessions/<id>` form, which the app redirects to the task view. `/sessions/<id>/answer` opens it with the answer box focused.
 */
export const taskRoute = (id: string, answer = false) => answer ? `/sessions/${encodeURIComponent(id)}/answer` : `/sessions/${encodeURIComponent(id)}`;
export function actionRoute(action: Action): string {
  const { route, view, id, section } = action.params;
  if (typeof route === "string" && /^#?\//.test(route)) return route.replace(/^#/, "");
  if (view === "session" && typeof id === "string") return `/workspace?task=${encodeURIComponent(id)}&panel=session`;
  // The native shell opens no run view; Needs you links to the run.
  if (view === "run") return "/needs-you";
  if ((view === "task" || view === "review") && typeof id === "string") return taskRoute(id, view === "task" && action.params.tab === "answer");
  if (view === "settings" && typeof section === "string") return settingsPath(section);
  return ({ overview: "/", home: "/", delegate: "/", settings: "/settings", executors: "/settings/agents", accounts: "/settings/agents", hosts: "/settings/hosts", setup: "/", tasks: "/sessions", strategy: "/settings/dispatcher" } as Record<string, string>)[String(view)] ?? "/";
}
/** Plain reason and next step for a tray action that did not work. */
export function actionError(error: unknown): string {
  if (error instanceof OutcomeError) return error.message;
  const reason = error instanceof Error ? error.message : typeof error === "string" ? error : "";
  const plain = !reason || /^invalid route$/i.test(reason.trim()) ? "pacer could not open that" : reason.trim().replace(/\.+$/, "");
  return `${plain}. Try again, or open pacer to finish there.`;
}
/** A failed row action's message shows only while that row is still listed; general failures always show. */
export function visibleFailure(failure: { message: string; item?: string } | null, attention: Array<{ id: string }> | undefined): string {
  return failure && (!failure.item || !!attention?.some(item => item.id === failure.item)) ? failure.message : "";
}
export const actionSupported = (action: Action, ops: ReadonlySet<string>) => !["dispatch.retry", "dispatch.answer"].includes(action.op) || ops.has(action.op);
export const primaryAction = (actions: Action[]) => actions.find(a => a.style === "primary") ?? actions[0];
/** The row's figure for compact labels: the record's, or a legacy row's meter fields. */
export function executorUsage(executor: ExecutorRow, now: number): { meter: number | null; figure: string; summaryUsed: string } {
  const view = usageView(executor.usageState, now);
  if (executor.usageState) return { meter: view.meter, figure: view.figure, summaryUsed: view.summaryUsed };
  const figure = executor.usedPct != null ? `${Math.round(executor.usedPct)}%` : "Usage unknown";
  return { meter: executor.usedPct != null ? Math.round(executor.usedPct) : null, figure, summaryUsed: executor.usedPct != null ? `${figure} used` : figure };
}

/** Compact capacity values never invent an unknown usage percentage; the figure comes from the row's record. */
const OFF_STATES = new Set(["disabled", "down", "failing", "blocked"]);
export function executorValue(executor: ExecutorRow, now: number): string {
  // Eligibility is authoritative; operational failures and old prose can coexist
  // with a permitted budget. Never let those legacy hints hide a real reading.
  if (!executor.enabled || executor.state === "disabled") return "off";
  // Freshness words never matter in the strip; the figure and verdict come from the one record (ADR 0030).
  const { meter } = executorUsage(executor, now);
  const exhausted = executor.usageState ? executor.usageState.verdict === "EXHAUSTED" : executor.state === "exhausted";
  if (executor.eligibility?.state === "eligible" && meter !== null) return `${meter}%`;
  if (executor.eligibility?.state === "uncertain") return "?";
  if (executor.eligibility?.state === "ineligible") return executor.eligibility.budget === "exhausted" ? "out" : "off";
  if (OFF_STATES.has(executor.state) || /no (active )?(coding[- ])?plan|no subscription/i.test(`${executor.sub} ${executor.reason ?? ""}`)) return "off";
  if (executor.state === "exhausted" || exhausted) return "out";
  if (executor.state === "checking" || (meter === null && executor.paceReason !== "unmetered")) return "?";
  if (meter !== null) return `${meter}%`;
  if (executor.slots.max > 0 && executor.slots.used >= executor.slots.max) return `${executor.slots.used}/${executor.slots.max}`;
  return executor.slots.used > 0 ? `${executor.slots.used}/${executor.slots.max}` : "—";
}
/** Off rows use state, never stale eligibility prose, to explain availability. */
export function offExecutorLabel(executor: ExecutorRow): string {
  const name = agentInfo(markAgent(executor.id, executor.account)).name;
  const reason = !executor.enabled || executor.state === "disabled" ? "turned off"
    : executor.reason ?? (executor.state === "down" ? "unavailable" : /eligible/i.test(executor.sub) ? "unable to take work" : executor.sub);
  return `${name}: ${reason || "unable to take work"}`;
}
/** `null`: this shell has no updater of its own. `"loading"`: not answered yet, so nothing is claimed. */
export type TrayAppUpdate = AppUpdateState | "loading" | null;
/** A service adoption is the service's own flow: read it without the record's update fields. */
function adoptionIndicator(updates: ClientSnapshot["desktopUpdates"]) {
  return desktopUpdateIndicator(updates?.filter(item => item.adoption).map(item => ({ ...item, phase: "idle" as const, target: null, error: null })));
}
/**
 * The popover's update row. With the app's own updater (ADR 0034) the update comes from the app and only a
 * service adoption from the service; an older shell keeps the service's status.
 */
export function trayUpdate(updates: ClientSnapshot["desktopUpdates"], app: TrayAppUpdate = null) {
  if (!app) return desktopUpdateIndicator(updates);
  const adoption = adoptionIndicator(updates);
  if (app === "loading" || !appUpdateAttention(app)) return adoption;
  const { label, tone, glyph } = appUpdateView(app);
  return adoption && (adoption.tone === "bad" || tone !== "bad") ? adoption : { label, tone, glyph, route: "/settings/updates" };
}
export function trayModel(snapshot: ClientSnapshot, activity: ActivityEntry[] = [], appUpdate: TrayAppUpdate = null) {
  const attention = needsYou(snapshot, { repo: null });
  const recommendedId = attention.slice(0, 3).find(item => {
    const action = primaryAction(item.actions);
    return (item.kind === "failed" || item.kind === "limit") && action?.op === "task.retry" && typeof action.params.executor === "string" && action.params.executor.trim().length > 0;
  })?.id;
  const tasks = running(snapshot, { repo: null });
  const active = tasks.filter(t => t.state === "running");
  const queued = tasks.filter(t => t.state === "queued").sort((a, b) => (a.queue?.position ?? Infinity) - (b.queue?.position ?? Infinity) || (a.queue?.since ?? a.updatedAt) - (b.queue?.since ?? b.updatedAt));
  const reviews = [...snapshot.tasks.flatMap(t => t.review?.accepted ? [t.review.at] : []),
    ...activity.filter(e => e.kind === "verdict" && /^Accepted\b/.test(e.text)).map(e => e.at)];
  return { policy: policyCaption(snapshot.policy), update: trayUpdate(snapshot.desktopUpdates, appUpdate), attention, recommendedId, active, queued, waiting: queued.length, needsCount: counts(snapshot)?.attention ?? attention.length,
    done: snapshot.today?.done ?? 0, lastReview: reviews.length ? Math.max(...reviews) : null, executors: capacity(snapshot).filter(row => row.rank !== "planner" && row.id !== snapshot.planner?.runner) };
}
