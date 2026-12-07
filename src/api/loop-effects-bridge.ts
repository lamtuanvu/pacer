import { CoreError } from "../core/errors";
import type { Ctx } from "../types";
import { summarizeTask, superviseTask } from "../tasks/api";
import { reapLiveWorkers } from "../exec/live";
import { superviseAgentSessionChecks } from "../session/agents-checks";

export async function loopEffectsBridge(ctx: Ctx, request: unknown): Promise<unknown> {
  const rec = request && typeof request === "object" && !Array.isArray(request) ? request as { kind?: unknown; id?: unknown } : {};
  const kind = rec.kind;
  if (kind === "supervise.live-workers") {
    const released = await reapLiveWorkers(ctx);
    return { released };
  }
  if (kind === "supervise.agent-session-checks") {
    superviseAgentSessionChecks(ctx);
    return { ok: true };
  }
  if (kind === "supervise.stop-reconcile") {
    const id = typeof rec.id === "string" ? rec.id : "";
    if (!id) throw new CoreError("invalid_input", "id required");
    const task = await superviseTask(ctx, id);
    if (!task) throw new CoreError("unknown_task", `unknown task ${id}`);
    return summarizeTask(task);
  }
  throw new CoreError("invalid_input", "unknown loop effect");
}
