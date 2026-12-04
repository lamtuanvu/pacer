// Operation schemas for src/api/ops-msg (A1b). Verbatim from the registry; handlers stay in src.
import { schema, type OpSchema } from "./types";
import { MSG_KINDS, participantSchema, ruleSchema } from "../params/messaging-types";
import { z } from "zod";

export const taskId = z.string().regex(/^t-\d{8}-\d{6}-[0-9a-f]{4}$/);

export const liveness = z.object({ interval_s: z.number().int().min(10).optional(), backoff_max_s: z.number().int().min(10).optional(),
  max_nudges: z.number().int().nonnegative().optional(),
  nudge_in_modes: z.array(z.enum(["relaxed", "normal", "strict", "emergency"])).optional(),
  caller_wake_in_modes: z.array(z.enum(["relaxed", "normal", "strict", "emergency"])).optional() }).strict();

export const msgOps = {
  "project.messaging.get": schema({ description: "Read a repository messaging policy and revision.", params: z.object({ repo: z.string().min(1).max(4096) }).strict() }),
  "project.messaging.set": schema({ description: "Set repository messaging rules with a revision check.", params: z.object({ repo: z.string().min(1).max(4096), expect_rev: z.number().int().nonnegative().safe(),
      rules: z.array(ruleSchema).max(50), max_turns: z.number().int().positive().max(10000).optional(), liveness: liveness.optional() }).strict() }),
  "project.messaging.remove": schema({ description: "Remove repository messaging rules with a revision check.", params: z.object({ repo: z.string().min(1).max(4096), expect_rev: z.number().int().nonnegative().safe() }).strict() }),
  "msg.send": schema({ description: "Send a message to another participant. A message to a settled task starts a turn that resumes its native session once project policy admits it (delegate, then route); another admitted executor replays the thread when policy excludes the prior one. A veto or no admitted executor returns delivery held with hold { reason, plugin? }, and the message stays pending.", params: z.object({ to: participantSchema, body: z.string().min(1).max(1 << 20), kind: z.enum(MSG_KINDS).optional(), reply_to: z.string().max(64).optional(), request_id: z.string().min(1).max(128).optional() }).strict() }),
  "msg.inbox": schema({ description: "Messages addressed to the caller.", params: z.object({ unread_only: z.boolean().optional(), limit: z.number().int().min(1).max(1000).optional() }).strict() }),
  "msg.wait": schema({ description: "Block until a message for the caller arrives, or a reply to reply_to, or timeout_s passes (max 3000).", params: z.object({ reply_to: z.string().max(64).optional(), timeout_s: z.number().int().min(1).max(3000).optional() }).strict() }),
  "msg.log": schema({ description: "A task's message thread.", params: z.object({ task: taskId, after: z.string().max(64).optional(), limit: z.number().int().min(1).max(1000).optional() }).strict() }),
  "msg.read": schema({ description: "Mark the caller's messages read.", params: z.object({ ids: z.array(z.string().max(64)).min(1).max(500) }).strict() }),
  "msg.confirm": schema({ description: "Release a message that a guardrail held for human confirmation.", params: z.object({ id: z.string().max(64) }).strict() }),
  "msg.close": schema({ description: "Close a task for further messages and release its worktree when it is otherwise cleanable. Records no review verdict.", params: z.object({ task: taskId }).strict() }),
  "msg.policy": schema({ description: "The effective messaging guardrail, or which rule decides a hypothetical send.", params: z.object({ task: taskId.optional(), check: z.object({ from: participantSchema, to: participantSchema, kind: z.enum(MSG_KINDS), grant: z.boolean().optional() }).strict().optional() }).strict() }),
  "tree.status": schema({ description: "Turn state of every node in a task's tree.", params: z.object({ task: taskId }).strict() }),
} as const satisfies Record<string, OpSchema>;
