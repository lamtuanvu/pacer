// Moved verbatim from src/messaging/types.ts (A1b). The src module re-exports these names.
import { z } from "zod";

export const MSG_KINDS = ["message", "question", "answer", "report", "nudge", "close"] as const;

export const RELATIONS = ["self", "parent", "child", "sibling", "descendant", "ancestor", "top_peer", "same_tree", "run_peer", "none"] as const;

export const participantSchema = z.string().regex(/^(human|broker|external:[A-Za-z0-9._:-]{1,128}|task:t-\d{8}-\d{6}-[0-9a-f]{4})$/);

export const kindMatch = z.enum(["human", "external", "launched", "broker", "any"]);

export const ruleSchema = z.object({
  effect: z.enum(["allow", "deny"]),
  from_kind: kindMatch.optional(),
  to_kind: kindMatch.optional(),
  from_position: z.enum(["top", "child", "any"]).optional(),
  relation: z.union([z.literal("any"), z.array(z.enum(RELATIONS)).min(1)]).optional(),
  kinds: z.array(z.enum(MSG_KINDS)).min(1).optional(),
  repo: z.string().min(1).optional(),
  executor: z.string().min(1).optional(),
  grant: z.enum(["required", "not_required"]).optional(),
  limits: z.object({
    per_minute: z.number().int().positive().optional(),
    max_bytes: z.number().int().positive().max(1 << 20).optional(),
    confirm: z.boolean().optional(),
  }).strict().optional(),
}).strict();

export const messagingOverrideSchema = z.object({
  rules: z.array(ruleSchema).max(50).optional(),
  max_turns: z.number().int().positive().max(10000).optional(),
  liveness: z.object({
    interval_s: z.number().int().min(10).optional(),
    max_nudges: z.number().int().min(0).optional(),
    escalate_after_s: z.number().int().min(10).optional(),
  }).strict().optional(),
}).strict();
