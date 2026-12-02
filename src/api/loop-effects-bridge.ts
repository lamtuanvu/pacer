import { CoreError } from "../core/errors";
import { reapLiveWorkers } from "../exec/live";
import { superviseAgentSessionChecks } from "../session/agents-checks";
import { spawnRunner, summarizeTask, superviseTask, type SpawnRunner } from "../tasks/api";
import { drainQueue } from "../tasks/drain";
import { loadStrategy } from "../config/strategy";
import { probeHosts } from "../remote/eligibility";
import { isLiveTerminal, OrcaClient } from "../exec/orca/client";
import { dispatchNotifications } from "../notify/decide";
import { publish } from "../link/publish";
import type { AttentionItem } from "../attention/types";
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
    case "drain.core": {
      if (ctx.readOnly) return { spawned: [] };
      const spawned = await drainQueue(ctx, deps.spawnRunner ?? spawnRunner);
      return { spawned };
    }
    case "pump.notify": {
      const items = (request as { items?: unknown }).items;
      if (!Array.isArray(items)) throw new CoreError("invalid_input", "items required");
      const events = await dispatchNotifications(ctx, items as AttentionItem[], { publish });
      return { events };
    }
    case "pump.host-probes": {
      if (!ctx.readOnly) await probeHosts(ctx, { strategy: () => loadStrategy(ctx) });
      return { ok: true };
    }
    case "pump.orca-terminals": {
      const handles = (request as { handles?: unknown }).handles;
      if (!Array.isArray(handles) || handles.some(h => typeof h !== "string")) {
        throw new CoreError("invalid_input", "handles required");
      }
      const client = new OrcaClient(ctx.run, ctx.env);
      const live: Record<string, boolean> = {};
      for (const handle of handles as string[]) {
        try {
          live[handle] = isLiveTerminal(await client.terminalShow(handle));
        } catch {
          live[handle] = false;
        }
      }
      return { live };
    }
    default:
      throw new CoreError("invalid_input", "unknown loop effect");
  }
}
