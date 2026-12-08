import { expect, test } from "bun:test";
import { validateStrategy } from "../src/config/strategy";
import type { RunnerEvidenceTool } from "../src/config/accounts";
import { writeProjectStrategy } from "../src/config/project-strategies";
import { defaultHooks } from "../src/classify/hooks";
import type { Status } from "../src/engine/status";
import { projectReferences } from "../src/engine/project-routing";
import { resolveRepo } from "../src/core/repos";
import { taskStop } from "../src/tasks/api";
import { drainQueue } from "../src/tasks/drain";
import type { RunnerDeps } from "../src/tasks/runner";
import { runTask } from "../src/tasks/runner";
import { ADMISSION_STEPS, type AdmissionStep } from "../src/tasks/route-admission";
import { readTask, updateTask } from "../src/tasks/store";
import { queueDeps, queueTask } from "./queue-helpers";
import { fakeCtx, gitRepo, realRun } from "./helpers";

/** codex is always present. cursor is a runner the earlier strategy may not have configured. */
function strategyOf(spec: { codex: readonly RunnerEvidenceTool[]; cursor?: readonly RunnerEvidenceTool[] }) {
  const providers: Record<string, object> = { "claude-code": {}, codex: {} };
  const order = ["codex"];
  if (spec.cursor) {
    providers.cursor = {};
    order.push("cursor");
  }
  const parsed = validateStrategy({
    planner: "claude-code", providers, pacing: { policy: "priority" },
    routing: [{ default: order }],
  }, "test");
  parsed.runners.codex = { ...parsed.runners.codex!, tools: [...spec.codex] };
  if (spec.cursor) parsed.runners.cursor = { ...parsed.runners.cursor!, tools: [...spec.cursor] };
  return parsed;
}

function statusFor(strategy: ReturnType<typeof strategyOf>): Status {
  return {
    generatedAt: 0, strategy: "test", planner: "claude-code", mode: "normal", disabled: false,
    paused: null, modeHold: null, calendarPace: true, executors: { ranked: [], excluded: [] },
    providers: Object.keys(strategy.providers).map(id => ({
      id, installed: true, verdict: "ON_PACE", windows: [], binding: null, stale: false, usage: "quota",
    })),
  } as Status;
}

type Change = "strategy" | "tools" | "allowlist" | "brief" | "stop";
const CHANGES: readonly Change[] = ["strategy", "tools", "allowlist", "brief", "stop"];

for (const surface of ["drain", "runner"] as const) {
  for (const change of CHANGES) {
    for (const step of ADMISSION_STEPS) {
      test(`admission ${surface}: ${change} injected at ${step}`, async () => {
        const desktop = { codex: ["browser"] as const, cursor: ["desktop"] as const };
        const swapped = { codex: ["desktop"] as const, cursor: ["browser"] as const };
        const both = { codex: ["desktop"] as const, cursor: ["desktop"] as const };
        const before = change === "strategy" ? strategyOf({ codex: ["desktop"] })
          : change === "tools" ? strategyOf(desktop)
          : change === "stop" ? strategyOf(desktop)
          : change === "brief" ? strategyOf(both)
          : strategyOf(desktop);
        const after = change === "strategy" ? strategyOf({ codex: ["browser"], cursor: ["desktop"] })
          : change === "tools" ? strategyOf(swapped)
          : change === "stop" ? strategyOf({ codex: ["browser"], cursor: ["browser"] })
          : before;
        const needsGit = change === "allowlist";
        const ctx = needsGit ? fakeCtx({ home: gitRepo(), run: realRun }) : fakeCtx();
        const repo = needsGit ? await resolveRepo(ctx, ctx.home) : undefined;
        const goal = "old work";
        const task = queueTask(ctx, goal);
        updateTask(ctx, task.id, t => {
          t.queue = { reason: "no_slot", since: 10, position: 1 };
          t.toolRoute = { needs: ["desktop"], qualified: [], missing: ["desktop"], chosen: null, why: "advertises desktop" };
        });
        let current = before;
        const seen: string[] = [];
        let injected = false;
        const deps: RunnerDeps = {
          ...queueDeps(before),
          loadStrategy: () => current,
          computeStatus: async (_ctx, strategy) => statusFor(strategy),
          hooks: change === "brief" ? {
            ...defaultHooks,
            filterExecutors: async (_ctx, routed, ranked) => {
              seen.push(routed.brief.goal);
              return ranked.filter(id => id === (routed.brief.goal.includes("revised") ? "codex" : "cursor"));
            },
          } : defaultHooks,
          onAdmissionStep: async (at: AdmissionStep) => {
            if (injected || at !== step) return;
            injected = true;
            if (change === "strategy" || change === "tools" || change === "stop") current = after;
            if (change === "allowlist" && repo) {
              await writeProjectStrategy(ctx, repo.key, projectReferences(before, ["codex"]), 0);
            }
            if (change === "brief") updateTask(ctx, task.id, t => { t.brief = { ...t.brief, goal: "revised work" }; });
            if (change === "stop") taskStop(ctx, task.id, { signal: false });
          },
        };
        const launched: string[] = [];
        const attempt = deps.runAttempt!;
        deps.runAttempt = async (attemptCtx, cfg, record, onSpawn) => {
          launched.push(cfg.id);
          return attempt(attemptCtx, cfg, record, onSpawn);
        };
        const spawned: string[] = [];
        if (surface === "drain") await drainQueue(ctx, (_c, id) => { spawned.push(id); return process.pid; }, deps);
        else await runTask(ctx, task.id, deps);
        const settled = readTask(ctx, task.id)!;
        const executor = settled.executor ?? settled.attempts.at(-1)?.executor;
        if (change === "stop") {
          expect(settled.state).toBe("stopped");
          expect(spawned).toEqual([]);
          expect(launched).toEqual([]);
          return;
        }
        if (change === "allowlist") {
          expect(settled.state).toBe(surface === "drain" ? "limit" : "failed");
          expect(spawned).toEqual([]);
          expect(launched).toEqual([]);
          expect(settled.result?.report ?? "").not.toContain("not configured");
          return;
        }
        // strategy: the new cursor identity is the only desktop runner.
        // tools: desktop moved from cursor to codex. brief: the revised goal selects codex.
        const expected = change === "strategy" ? "cursor" : "codex";
        expect(executor).toBe(expected);
        if (surface === "drain") {
          expect(settled.state).toBe("running");
          expect(spawned).toEqual([task.id]);
        } else {
          expect(settled.state).toBe("done");
          expect(launched).toEqual([expected]);
        }
        expect(settled.result?.report ?? "").not.toContain("not configured");
        expect(settled.result?.report ?? "").not.toContain("Policy context changed");
        if (change === "brief") {
          expect(settled.brief.goal).toBe("revised work");
          expect(seen.at(-1)).toContain("revised work");
        }
      }, 20_000);
    }
  }
}
