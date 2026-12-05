import { ASSISTANT_BACKENDS } from "../../plugin/protocol";
import { z } from "zod";

/** Which backend answers: pacer's own agent, or an executor in ask mode. Absent settings read as `pacer`. */
export const backendSchema = z.enum(ASSISTANT_BACKENDS);

/** Limits the host enforces on every turn. All are configurable within these bounds. */
export const assistantLimitsSchema = z.object({
  maxInputTokens: z.number().int().min(1000).max(200_000).default(32_000),
  maxOutputTokens: z.number().int().min(100).max(32_000).default(8_000),
  maxToolRounds: z.number().int().min(0).max(6).default(6),
  turnsPerDay: z.number().int().min(1).max(1000).default(50),
  deadlineMs: z.number().int().min(1000).max(120_000).default(120_000),
});

export const retentionSchema = z.object({ days: z.number().int().min(1).max(365).default(30), conversations: z.number().int().min(1).max(1000).default(200) });

export const scopeSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("dispatch"), days: z.number().int().min(1).max(90).default(7) }),
  z.object({ kind: z.literal("task"), id: z.string().min(1).max(128) }),
  z.object({ kind: z.literal("repo"), repo: z.string().min(1).max(4096) }),
]);

export type AssistantLimits = z.infer<typeof assistantLimitsSchema>;
export type AssistantRetention = z.infer<typeof retentionSchema>;
export type AssistantScope = z.infer<typeof scopeSchema>;
