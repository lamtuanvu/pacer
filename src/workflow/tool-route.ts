// D9: a step's `needs` is a routing requirement against each runner's `tools` list.
// One executor must advertise every need. The union across runners is not enough.
import type { EvidenceNeed } from "./schema";
import { unverifiedToolsPrompt } from "./evidence";

/** Trailing host sentence. It is not part of the person's prompt and is rewritten when the route changes. */
const HOST_TOOL_NOTE = /\n\nNo executor advertises [^;\n]+; report those surfaces as unverified\.$/;

/** Stored goal: the person's prompt, plus the unverified sentence only while some need is missing. */
export function goalForToolDecision(goal: string, decision: { missing: readonly string[]; why: string }): string {
  const base = goal.replace(HOST_TOOL_NOTE, "");
  return decision.missing.length > 0 ? `${base}\n\n${decision.why}` : base;
}

export interface RunnerToolSource {
  id: string;
  enabled?: boolean;
  tools?: readonly string[];
}

export interface ToolRouteDecision {
  /** False when `needs` is empty: ordinary routing is unchanged. */
  filtered: boolean;
  /** Enabled runners whose tools include every need, in runner order. */
  qualified: string[];
  /**
   * Empty when the step is unfiltered or some runner qualifies.
   * Otherwise the needs no enabled runner lists, or every need when the tools
   * exist only split across runners.
   */
  missing: EvidenceNeed[];
  /** Empty when unfiltered. The unverified sentence when nobody qualifies. */
  why: string;
}

export function routeByRunnerTools(
  needs: readonly EvidenceNeed[] | undefined,
  runners: readonly RunnerToolSource[],
): ToolRouteDecision {
  const enabled = runners.filter(runner => runner.enabled !== false);
  if (!needs || needs.length === 0) {
    return { filtered: false, qualified: enabled.map(runner => runner.id), missing: [], why: "" };
  }
  const has = (tools: readonly string[] | undefined, need: string) => (tools ?? []).includes(need);
  const qualified = enabled.filter(runner => needs.every(need => has(runner.tools, need))).map(runner => runner.id);
  if (qualified.length > 0) {
    return { filtered: true, qualified, missing: [], why: `advertises ${needs.join(", ")}` };
  }
  const absent = needs.filter(need => !enabled.some(runner => has(runner.tools, need)));
  const missing = (absent.length > 0 ? absent : [...needs]) as EvidenceNeed[];
  return { filtered: true, qualified: [], missing, why: unverifiedToolsPrompt(missing) };
}
