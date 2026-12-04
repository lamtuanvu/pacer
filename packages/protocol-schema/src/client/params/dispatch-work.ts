// Moved verbatim from src/dispatch/work.ts (A1b). The src module re-exports these names.
import { preferencesSchema, requirementsSchema } from "../../dispatch/types";
import { z } from "zod";

export const workOptionsSchema = z.object({
  requirements: requirementsSchema.default({}), preferences: preferencesSchema.default({models:[], strengths:[]}), model: z.string().min(1).max(256).optional(),
  kind: z.string().min(1).max(128).optional(), difficulty: z.enum(["simple","standard","complex"]).default("standard"),
  delegationEnforcement: z.enum(["strict","cooperative"]).default("strict"),
  allowDelegation: z.boolean().default(false), maxDepth: z.number().int().min(1).max(10).default(3),
  maxDescendants: z.number().int().min(1).max(1000).default(20), maxConcurrent: z.number().int().min(1).max(64).default(4),
  maxAttempts: z.number().int().min(1).max(20).default(3),
  priority: z.number().int().min(-100).max(100).default(0), expiresAt: z.number().positive().optional(),
  estimatePct: z.number().min(0).max(100).default(0),
}).strict();
