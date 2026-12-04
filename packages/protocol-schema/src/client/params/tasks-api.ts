// Delegate brief schema (A1b), moved from src/tasks/api.ts. The daemon passes its git-aware `validBase`;
// the package default keeps only the pure shape check. Refinements are not in the JSON Schema output.
import { z } from "zod";
import { KINDS } from "../../shared/kinds";
import { messagingOverrideSchema } from "./messaging-types";

/** Pure shape check for `base`: a 7–40 hex SHA, or a branch name without ref-breaking characters. */
export function validBaseShape(base: string): boolean {
  if (/^[0-9a-f]{7,40}$/i.test(base)) return true;
  return base.length > 0 && !base.includes("\0") && !base.startsWith("-") && !base.includes("@{");
}

export function delegateShape(validBase: (base: string) => boolean = validBaseShape) {
  return {
  difficulty: z.enum(["simple", "standard", "complex"]).optional(),
  model: z.string().min(1).max(256).optional(),
  dispatch: z.unknown().optional(),
  title: z.string().trim().min(1).max(60).describe("Short task title (trimmed, 1–60 characters), stored separately from the full goal. Omitted titles are derived from the first goal clause with paths, URLs and backticked code removed and word-boundary truncation with an ellipsis. Snapshot tasks, task events, task.get, task.list, attention titles and activity text expose this title; older tasks derive it on read.").optional(),
  request_id: z.string().min(1).max(128).optional(),
  base: z.string().min(1).max(4096).refine(validBase, "base must be a branch name or a 7–40 hex SHA").optional(),
  source: z.enum(["planner", "ui", "cli"]).optional(),
  goal: z.string().min(1), repo: z.string().min(1),
  scope: z.string().optional(), acceptance: z.string().optional(), acceptance_pipefail: z.boolean().optional(), acceptance_timeout_min: z.number().int().min(1).max(120).optional(), constraints: z.string().optional(), context: z.string().optional(),
  kind: z.enum(KINDS).optional(), executor: z.string().optional(),
  worktree_base: z.enum(["default", "head"]).optional(),
  worktree: z.enum(["current", "new", "auto"]).optional(), worktree_reason: z.string().max(200).optional(),
  timeout_min: z.number().min(1).max(240).optional(),
  interactive: z.boolean().optional(),
  group: z.string().regex(/^[A-Za-z0-9][A-Za-z0-9_-]{0,39}$/, "group must be 1–40 characters, starting alphanumeric, of letters, digits, - and _").optional(),
  messaging: messagingOverrideSchema.optional(),
  grant: z.boolean().optional(),
};
}

export function delegateParams(validBase: (base: string) => boolean = validBaseShape) {
  return z.object({ ...delegateShape(validBase), repo: z.string().min(1) });
}
