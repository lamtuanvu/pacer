/** Run actions offered by an attention item, read again just before they are sent. Framework-free. */
import type { Action, AttentionItem } from "../attention/types";

/** Attention operations that carry the run's revision. */
const RUN_REV_OPS = new Set(["step.retry", "step.skip", "run.retry_orchestrator", "run.stop", "run.set_planner", "run.set_budget", "run.sync_base"]);

/** An action without its revision: the operation and every other parameter. */
const asked = (action: Action) =>
  JSON.stringify([action.op, Object.entries(action.params).filter(([key]) => key !== "expect_rev").sort(([a], [b]) => a < b ? -1 : 1)]);
/** Same item episode and actions: the stable since stamp plus every pressable action.
 *  Title and live detail text can move (budget counts) without refusing the refresh;
 *  a new since means a later episode of the same item id and keeps the offered revision. */
const offered = (item: AttentionItem) => JSON.stringify([item.since, item.actions.map(asked)]);

/**
 * An attention action carries the run's revision as last published, which trails the service by up to one pass of
 * its pump (opening a run alone moves the revision), so the first press would be refused. This reads the attention
 * items again, after any confirmation, and takes the newer revision only when the same item still has the same since
 * and offers the same actions with the same parameters (apart from the revision). A moved-on title or live count in
 * the detail does not by itself refuse the refresh. Otherwise, or when nothing can be read, the action is sent as it
 * was offered, and the service refuses it if the run has changed since.
 */
export async function freshRunAction(item: AttentionItem, action: Action, call: (op: string, params: Record<string, unknown>) => Promise<unknown>): Promise<Action> {
  if (!RUN_REV_OPS.has(action.op) || typeof action.params.expect_rev !== "number") return action;
  let read: { snapshot?: { attention?: AttentionItem[] } } | null;
  try { read = await call("snapshot.get", {}) as typeof read; }
  catch { return action; }
  const current = read?.snapshot?.attention?.find(other => other.id === item.id);
  if (!current || offered(current) !== offered(item)) return action;
  const rev = current.actions.find(other => asked(other) === asked(action))?.params.expect_rev;
  return typeof rev === "number" ? { ...action, params: { ...action.params, expect_rev: rev } } : action;
}
