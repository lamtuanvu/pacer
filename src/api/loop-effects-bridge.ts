import { CoreError } from "../core/errors";
import { reapLiveWorkers } from "../exec/live";
import { cleanTask } from "../tasks/cleanup";
import { superviseAgentSessionChecks } from "../session/agents-checks";
import { spawnRunner, summarizeTask, superviseTask, type SpawnRunner } from "../tasks/api";
import { callerWake } from "../serve/caller-wake";
import { brokerTick } from "../messaging/broker";
import { tick as certificationTick } from "../dispatch/certification-schedule";
import { refreshObservations } from "../dispatch/refresh";
import { refreshAccountUsage } from "../usage/refresh";
import { computeStatus } from "../engine/status";
import { loadStrategy } from "../config/strategy";
import { drainQueue } from "../tasks/drain";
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
  /** Rebuild the cached status after an automatic usage refresh, as the worker did. */
  usageDone?: () => Promise<void>;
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
    // B1.4: the four loops below are now scheduled by pacer-service. Their
    // bodies stay here until B2/B8 land native implementations; each kind is
    // deleted together with the body it forwards to.
    case "broker.tick":
      return await brokerTick(ctx, {
        spawnRunner: deps.spawnRunner,
        mode: async () => {
          try { return (await computeStatus(ctx, loadStrategy(ctx))).mode; } catch { return undefined; }
        },
        callerWake,
      });
    case "certification.tick":
      await certificationTick(ctx);
      return { ok: true };
    case "usage.refresh": {
      const account = (request as { account?: unknown }).account;
      if (typeof account !== "string" || !account) throw new CoreError("invalid_input", "account required");
      const result = await refreshAccountUsage(ctx, account, false);
      if (deps.usageDone && result.outcome !== "unchanged") await deps.usageDone();
      return result;
    }
    case "observations.refresh":
      return await refreshObservations(ctx);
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
