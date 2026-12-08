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

/** Which parsed parameters a tool's line may show. A tool absent here (or `propose_action`) shows only its fixed fallback. */
const SHOWN: Record<string, ("id" | "repo" | "executor")[]> = {
  task_get: ["id"], task_events: ["id"], tasks_list: ["repo"], analytics: ["repo"], route_explain: ["repo", "executor"],
};
/** Task ids and the like: short, no spaces or prose. Anything else is not drawn. */
const ID_SHAPE = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;
const identity = (s: string): string => s;

/**
 * `args` must already have passed the tool's own parameter validation (callers pass `{}` when it failed).
 * `redact` runs on the name and on the whole target before the 80-character clip, so a secret is never cut below the redactor's match.
 */
export function toolLine(name: string, args: Record<string, unknown>, redact: (text: string) => string = identity): { category: ToolCategory; verb: string; target: string } {
  const row = Object.hasOwn(TABLE, name) ? TABLE[name]! : null;
  if (!row) return { category: "other", verb: "Ran", target: oneLine(redact(name)) };
  const a = args && typeof args === "object" ? args : {};
  const parts: string[] = [];
  for (const key of SHOWN[name] ?? []) {
    const v = scalar(a[key]); if (!v) continue;
    if (key === "id") { if (ID_SHAPE.test(v)) parts.push(`task ${v}`); }
    else parts.push(`${key} ${v}`);
  }
  const target = parts.length ? parts.join(", ") : row.fallback;
  return { category: row.category, verb: row.verb, target: oneLine(redact(target)) };
}
