import { READ_TOOLS } from "./tools";
import type { ToolCategory } from "./journal";

/**
 * Host-drawn description of a tool call. `verb` and `category` come from a fixed table keyed by tool name,
 * and `target` is built only from the allow-listed argument keys below. No other argument and no model text reaches it.
 */
const TABLE: Record<string, { category: ToolCategory; verb: string; fallback: string }> = {
  snapshot: { category: "read", verb: "Read", fallback: "status" },
  tasks_list: { category: "read", verb: "Listed", fallback: "tasks" },
  task_get: { category: "read", verb: "Read", fallback: "task" },
  task_events: { category: "read", verb: "Read", fallback: "task timeline" },
  budget: { category: "usage", verb: "Checked", fallback: "usage" },
  analytics: { category: "usage", verb: "Read", fallback: "outcomes" },
  activity: { category: "activity", verb: "Read", fallback: "activity" },
  route_explain: { category: "route", verb: "Explained", fallback: "routing" },
  strategies: { category: "read", verb: "Listed", fallback: "strategies" },
  propose_action: { category: "proposal", verb: "Proposed", fallback: "an action" },
};
// Every read tool must be in the table; a new one without a line fails the module load, not a user's turn.
for (const t of READ_TOOLS) if (!TABLE[t.name]) throw new Error(`tool-lines: no line for ${t.name}`);

/** Every tool name with a fixed line; the native twin (crates/store/src/assistant/tool_lines.rs) must list the same ones. */
export const TOOL_LINE_NAMES: string[] = Object.keys(TABLE);

const TARGET_MAX = 80;
/** Model-supplied text becomes one clean line: control characters and whitespace runs collapse to a space, then clip by code point. */
const oneLine = (text: string): string => Array.from(text.replace(/[\u0000-\u001f\u007f\s]+/g, " ").trim()).slice(0, TARGET_MAX).join("");
const scalar = (v: unknown): string | null => typeof v === "string" && v.length > 0 ? v : typeof v === "number" && Number.isFinite(v) ? String(v) : null;

export function toolLine(name: string, args: Record<string, unknown>): { category: ToolCategory; verb: string; target: string } {
  const row = Object.hasOwn(TABLE, name) ? TABLE[name]! : null;
  if (!row) return { category: "other", verb: "Ran", target: oneLine(name) };
  const a = args && typeof args === "object" ? args : {};
  const parts: string[] = [];
  for (const id of new Set([scalar(a.id), scalar(a.task_id)])) if (id) parts.push(`task ${id}`);
  const repo = scalar(a.repo); if (repo) parts.push(`repo ${repo}`);
  const days = scalar(a.days); if (days) parts.push(`${days} days`);
  const executor = scalar(a.executor); if (executor) parts.push(`executor ${executor}`);
  const account = scalar(a.account); if (account) parts.push(`account ${account}`);
  const target = parts.length ? parts.join(", ") : row.fallback;
  return { category: row.category, verb: row.verb, target: oneLine(target) };
}
