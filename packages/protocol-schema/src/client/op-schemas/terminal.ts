// Operation schemas for src/api/ops-terminal (A1b). Verbatim from the registry; handlers stay in src.
import { schema, type OpSchema } from "./types";
import { z } from "zod";

export const id = z.string().uuid();

export const requestId = z.string().regex(/^[A-Za-z0-9_-]{1,128}$/);

export const terminalOps = {
  "terminal.list": schema({ description: "List the local user's built-in terminal tabs and their live or exited state.", params: z.object({}).strict() }),
  "terminal.create": schema({ description: "Open an idempotent interactive shell terminal in a local folder.", params: z.object({ request_id: requestId, kind: z.literal("shell"), cwd: z.string().min(1).max(4096).optional() }).strict() }),
  "terminal.rename": schema({ description: "Rename a terminal tab when its revision still matches.", params: z.object({ id, title: z.string().min(1).max(80), expect_rev: z.number().int().positive() }).strict() }),
  "terminal.close": schema({ description: "Stop and close a terminal tab when its revision still matches.", params: z.object({ id, expect_rev: z.number().int().positive() }).strict() }),
} as const satisfies Record<string, OpSchema>;
