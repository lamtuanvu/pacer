import { ASSISTANT_BACKENDS } from "../../plugin/protocol";
import { z } from "zod";

/** Which backend answers: pacer's own agent, or an executor in ask mode. Absent settings read as `pacer`. */
export const backendSchema = z.enum(ASSISTANT_BACKENDS);

const limit = {
  maxInputTokens: z.number().int().min(1000).max(200_000),
  maxOutputTokens: z.number().int().min(100).max(32_000),
  maxToolRounds: z.number().int().min(0).max(6),
  turnsPerDay: z.number().int().min(1).max(1000),
  deadlineMs: z.number().int().min(1000).max(120_000),
};
/** Limits the host enforces on every turn. All are configurable within these bounds. */
export const assistantLimitsSchema = z.object({
  maxInputTokens: limit.maxInputTokens.default(32_000),
  maxOutputTokens: limit.maxOutputTokens.default(8_000),
  maxToolRounds: limit.maxToolRounds.default(6),
  turnsPerDay: limit.turnsPerDay.default(50),
  deadlineMs: limit.deadlineMs.default(120_000),
});
/** A change of some limits. Not `assistantLimitsSchema.partial()`: that fills every absent limit with its default and so resets it. */
export const limitsPatchSchema = z.object(limit).partial();

const kept = { days: z.number().int().min(1).max(365), conversations: z.number().int().min(1).max(1000) };
export const retentionSchema = z.object({ days: kept.days.default(30), conversations: kept.conversations.default(200) });
export const retentionPatchSchema = z.object(kept).partial();

export const scopeSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("dispatch"), days: z.number().int().min(1).max(90).default(7) }),
  z.object({ kind: z.literal("task"), id: z.string().min(1).max(128) }),
  z.object({ kind: z.literal("repo"), repo: z.string().min(1).max(4096) }),
]);

export type AssistantLimits = z.infer<typeof assistantLimitsSchema>;
export type AssistantRetention = z.infer<typeof retentionSchema>;
export type AssistantScope = z.infer<typeof scopeSchema>;
/** Something the user pointed at with `@`: a task, an agent (executor account) or a repository. At most five per question. */
export const mentionSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("task"), id: z.string().min(1).max(128) }),
  z.object({ kind: z.literal("executor"), id: z.string().min(1).max(128) }),
  z.object({ kind: z.literal("repo"), repo: z.string().min(1).max(4096) }),
]);
export const MAX_MENTIONS = 5;
/** Optional on the op, so a client that never heard of mentions still validates against the published schema; absent reads as none. */
export const mentionsSchema = z.array(mentionSchema).max(MAX_MENTIONS);
export type Mention = z.infer<typeof mentionSchema>;
