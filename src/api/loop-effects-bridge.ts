import { CoreError } from "../core/errors";
import { reapLiveWorkers } from "../exec/live";
import { cleanTask } from "../tasks/cleanup";
import { superviseAgentSessionChecks } from "../session/agents-checks";
import { spawnRunner, summarizeTask, superviseTask, type SpawnRunner } from "../tasks/api";
import type { Ctx } from "../types";

/** Private effects the Rust service loops still ask Core to perform.
 *
 * Every kind names the slice that deletes it (docs/testing/m2-ledger.md). The
 * route is bearer-only on serve; there is no stdio method, and no deadline of
 * the caller's is forwarded — the service owns the loop's cadence.
 */
export interface LoopEffectsDeps {
  spawnRunner?: SpawnRunner;
}

export async function loopEffectsBridge(ctx: Ctx, request: unknown, deps: LoopEffectsDeps = {}): Promise<unknown> {
  if (!request || typeof request !== "object" || Array.isArray(request)) {
    throw new CoreError("invalid_input", "request required");
  }
  const kind = (request as { kind?: unknown }).kind;
  if (typeof kind !== "string") throw new CoreError("invalid_input", "kind required");
  switch (kind) {
    // B1.3: remote worktree legs of `cleanTask` still need Core's SSH grants.
    // Deleted by B0c, which lets Rust issue configured-host calls itself.
    case "clean.remote": {
      const ids = (request as { ids?: unknown }).ids;
      if (!Array.isArray(ids) || ids.some(id => typeof id !== "string")) {
        throw new CoreError("invalid_input", "ids required");
      }
      const results = await Promise.all((ids as string[]).map(id => cleanTask(ctx, id)));
      return {
        removed: results.flatMap(result => result.removed),
        kept: results.flatMap(result => result.kept),
      };
    }
    case "supervise.live-workers": {
      const released = ctx.readOnly ? [] : await reapLiveWorkers(ctx);
      return { released };
    }
    case "supervise.agent-session-checks": {
      if (!ctx.readOnly) superviseAgentSessionChecks(ctx);
      return { ok: true };
    }
    case "supervise.stop-reconcile": {
      const id = (request as { id?: unknown }).id;
      if (typeof id !== "string") throw new CoreError("invalid_input", "id required");
      const task = await superviseTask(ctx, id, deps.spawnRunner ?? spawnRunner);
      if (!task) throw new CoreError("unknown_task", `unknown task ${id}`);
      return summarizeTask(task);
    }
    default:
      throw new CoreError("invalid_input", "unknown loop effect");
  }
}
