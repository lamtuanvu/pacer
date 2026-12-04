// Operation schemas for src/api/ops-session (A1b). Verbatim from the registry; handlers stay in src.
import { schema, type OpSchema } from "./types";
import { z } from "zod";

export const id = z.string().regex(/^[A-Za-z0-9_-]{1,128}$/);

export const sessionOps = {
  "session.file.read": schema({ description: "Read a bounded UTF-8 file inside one local session attempt's workspace.", params: z.object({ id, attempt: z.number().int().positive(), reference: z.string().min(1).max(4096) }) }),
  "session.draft.create": schema({ description: "Create a private attachment draft, expiring after 24 hours if unclaimed.", params: z.object({}) }),
  "session.prepare": schema({ description: "Interactive executor capabilities and explicit workspace choices.", params: z.object({
      repo: z.string().min(1),
      executor: z.string().optional(),
    }) }),
  "session.create": schema({ description: "Start an idempotent persistent conversation in an explicit workspace.", params: z.object({
      request_id: id,
      draftId: z.string().uuid(),
      request: z.string().min(1).max(200000),
      repo: z.string().min(1),
      executor: z.string().min(1).max(256),
      workspace: z.discriminatedUnion("mode", [
        z.object({ mode: z.literal("new"), base: z.string().min(1) }),
        z.object({ mode: z.literal("current"), path: z.string().min(1) }),
      ]),
      attachments: z.array(z.string().uuid()).max(20),
    }) }),
  "session.context": schema({ description: "Private attachment draft and metadata for a conversation.", params: z.object({ id }) }),
  "session.end": schema({ description: "End a conversation while retaining its workspace and output.", params: z.object({ id, expect_rev: z.number().int().positive() }) }),
  "session.resume": schema({ description: "Explicitly resume the native conversation with the same agent and account.", params: z.object({ id, expect_rev: z.number().int().positive() }) }),
  "session.attachment.prepare": schema({ description: "Claim a later attachment and prepare explicit delivery without submitting agent input.", params: z.object({ id, attachmentId: z.string().uuid() }) }),
  "task.takeover": schema({ description: "Stop a local headless run and resume its conversation interactively.", params: z.object({ id }) }),
  "task.hand_back": schema({ description: "End a takeover session and hand the task back for verification.", params: z.object({ id }) }),
  "task.session": schema({ description: "Session host, capabilities and available viewers.", params: z.object({ id }) }),
  "task.attach": schema({ description: "Open a task viewer, or return a command when unavailable.", params: z.object({
      id,
      target: z.enum(["app", "orca", "here", "terminal", "tmux"]),
    }) }),
} as const satisfies Record<string, OpSchema>;
