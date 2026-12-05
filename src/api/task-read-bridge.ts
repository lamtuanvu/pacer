import { taskDetailEnrichment } from "../core/task-detail";
import type { Ctx } from "../types";

/** TypeScript-only enrichment for native `task.get` (session probe is native). */
export async function taskReadParts(ctx: Ctx, id: string) {
  return { enrichment: await taskDetailEnrichment(ctx, id) };
}
