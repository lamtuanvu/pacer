import { z } from "zod";
import { classifierConfig } from "../config/classifier";
import { loadStrategy, StrategyError } from "../config/strategy";
import { CoreError } from "../core/errors";
import { enforcementDiagnosticsParts, enforcementExclusion, enforcementExclusionCached } from "../dispatch/enforcement";
import { scheduledRepo } from "../dispatch/certification-schedule";
import { draftSchema } from "../dispatch/explain-input";
import { openReadOnlyStore } from "../dispatch/readonly";
import { executorExclusion } from "../executors/availability";
import { draftStrategy } from "../strategy/service";
import type { Ctx } from "../types";
import { isWorkflowExecutorTask } from "../workflow/step-task";

const runners = z.array(z.string().min(1).max(256)).max(512);
/**
 * Params of the dispatch parts reads. The HTTP `/_internal/dispatch-parts` and stdio `_internal.dispatch.parts`
 * routes are gone (S1.15.8): native `dispatch.preview`, `dispatch.explain` and `dispatch.enforcement*` compute
 * these parts in Rust. This module stays only as the TypeScript oracle that
 * `test/native-dispatch-preview-parity.test.ts` compares the native parts against. Each kind reads what an explain
 * or preview needs, for the active strategy or an explain's `draft`.
 * - `dispatch.executor-guards`: `executorExclusion` for each runner and whether the classifier is configured,
 *   read-only.
 * - `dispatch.enforcement-exclusions`: native-control enforcement for each runner in `repo`. `cached: true` is
 *   explain's read-only `enforcementExclusionCached`; `false` is preview's `enforcementExclusion`, which may run
 *   `--version` and fills the version cache. A `draft` is read only, so it requires `cached: true`.
 * - `dispatch.enforcement-diagnostics`: the per-runner pieces of `enforcementDiagnostics` only TypeScript computes
 *   (version, unsupported reason, the requested- and scheduled-repo certificates, the enforcement key) and the
 *   scheduled repository's path and label, for native `dispatch.enforcement`.
 */
const params = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("dispatch.executor-guards"), runners, draft: draftSchema.optional() }).strict(),
  z.object({ kind: z.literal("dispatch.enforcement-exclusions"), repo: z.string().min(1).max(4096), runners,
    cached: z.boolean(), draft: draftSchema.optional(), task: z.string().min(1).max(128).optional() }).strict()
    .refine(p => !p.draft || p.cached, { path: ["draft"], message: "requires cached: true" }),
  z.object({ kind: z.literal("dispatch.enforcement-diagnostics"), repo: z.string().min(1).max(4096), runners }).strict(),
]);

function draft(ctx: Ctx, input: z.output<typeof draftSchema>) {
  try { return draftStrategy(ctx, input); }
  catch (e) { throw new CoreError("invalid_input", "Invalid strategy draft", e instanceof StrategyError ? e.problems.join("; ") : String((e as Error).message)); }
}

export async function dispatchPartsFor(ctx: Ctx, input: unknown) {
  const parsed = params.safeParse(input);
  if (!parsed.success) throw new CoreError("invalid_input", parsed.error.issues.map(i => `${i.path.join(".") || "params"}: ${i.message}`).join("; "));
  const p = parsed.data;
  const ro = { ...ctx, readOnly: true };
  // Only the routes with a `draft` field can be drafted; the
  // `dispatch.enforcement-diagnostics` route has none and always reads the live strategy.
  const strategy = p.kind !== "dispatch.enforcement-diagnostics" && p.draft ? draft(ro, p.draft) : loadStrategy(ctx);
  if (p.kind === "dispatch.executor-guards") {
    let admissionHooks = false;
    try { admissionHooks = classifierConfig(strategy).configured; } catch { /* no classifier config */ }
    return { guards: p.runners.map(runner => ({ runner, reason: executorExclusion(ro, strategy, runner) ?? null })), admissionHooks };
  }
  if (p.kind === "dispatch.enforcement-diagnostics") {
    return enforcementDiagnosticsParts(ro, strategy, p.repo);
  }
  // `denied` names its task: a workflow step task is judged by the headless launch it makes.
  const target = { headless: !!p.task && isWorkflowExecutorTask(ctx, p.task) };
  if (!p.cached) return Promise.all(p.runners.map(async runner => ({ runner, reason: await enforcementExclusion(ctx, strategy, runner, p.repo, false, target), unverified: null })));
  const store = openReadOnlyStore(ro);
  try {
    return await Promise.all(p.runners.map(async runner => ({ runner, ...await enforcementExclusionCached(ro, strategy, runner, p.repo, store, false, target) })));
  } finally { store.close(); }
}
