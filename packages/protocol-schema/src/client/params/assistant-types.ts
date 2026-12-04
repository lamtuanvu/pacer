// Moved verbatim from src/assistant/types.ts (A1b). The src module re-exports these names.
import { ASSISTANT_BACKENDS } from "../../plugin/protocol";
import { z } from "zod";

export const backendSchema = z.enum(ASSISTANT_BACKENDS);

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
