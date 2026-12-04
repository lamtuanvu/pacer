// Moved verbatim from src/insights/summary.ts (A1b). The src module re-exports these names.
import { z } from "zod";

export const insightsInputSchema = z.object({
  from: z.number().nonnegative(), to: z.number().positive(), repo: z.string().min(1).max(512).optional(), bucket: z.enum(["day", "week"]).default("day"),
}).strict().refine(v => v.to > v.from, "to must be after from").refine(v => v.to - v.from <= 400 * 86400, "period is limited to 400 days");
