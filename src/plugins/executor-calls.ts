/**
 * ADR 0016's guard: while a plugin answers a call an executor made, that plugin may not start work. Otherwise an
 * executor, which cannot delegate onward, could have a plugin do it for the executor.
 */
import { CoreError } from "../core/errors";
import type { Ctx } from "../types";

type Home = Pick<Ctx, "pacerHome">;
/** Capabilities that start or drive a task. This pacer serves neither yet; the guard is in place before they are. */
const WORK_METHODS: readonly string[] = ["capability.tasks.create", "capability.tasks.send"];

const inFlight = new Map<string, number>();
const key = (ctx: Home, pluginId: string) => `${ctx.pacerHome}\0${pluginId}`;

/** Runs `call` as an executor's call of this plugin. */
export async function asExecutorCall<T>(ctx: Home, pluginId: string, call: () => Promise<T>): Promise<T> {
  const entry = key(ctx, pluginId);
  inFlight.set(entry, (inFlight.get(entry) ?? 0) + 1);
  try {
    return await call();
  } finally {
    const left = inFlight.get(entry)! - 1;
    if (left) inFlight.set(entry, left);
    else inFlight.delete(entry);
  }
}

export function assertMayStartWork(ctx: Home, pluginId: string, method: string): void {
  if (WORK_METHODS.includes(method) && inFlight.has(key(ctx, pluginId)))
    throw new CoreError("capability_denied", `plugin ${pluginId} cannot start work while it answers an executor's call`);
}
