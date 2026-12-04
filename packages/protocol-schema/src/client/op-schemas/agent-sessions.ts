// Operation schemas for src/api/ops-agent-sessions (A1b). Verbatim from the registry; handlers stay in src.
import { schema, type OpSchema } from "./types";
import { z } from "zod";

export const task=z.string().regex(/^[A-Za-z0-9_-]{1,128}$/),id=z.string().uuid();

export const change=z.object({task_id:task,id,expect_rev:z.number().int().positive()}).strict();

export const agentSessionsOps = {
  "session.agent.list": schema({ description: 'List independently controlled interactive agents belonging to tasks.', params: z.object({task_id:task.optional()}).strict() }),
  "session.agent.get": schema({ description: 'Read one task-owned interactive agent session and its current attempt.', params: z.object({task_id:task,id}).strict() }),
  "session.agent.create": schema({ description: 'Start an idempotent independent interactive agent in an existing task workspace, without creating another task.', params: z.object({task_id:task,request_id:task,executor:z.string().min(1).max(256),request:z.string().min(1).max(200000)}).strict() }),
  "session.agent.end": schema({ description: 'End only the selected agent session, retaining its output and workspace.', params: change }),
  "session.agent.retry": schema({ description: 'Start a fresh native conversation for an ended agent session, retaining earlier attempts.', params: change }),
  "session.agent.resume": schema({ description: 'Resume the selected native conversation with its original executor and account.', params: change }),
} as const satisfies Record<string, OpSchema>;
