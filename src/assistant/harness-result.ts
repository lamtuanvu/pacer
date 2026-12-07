import type { HarnessResult } from "./harness";
import type { AssistantUsage } from "./types";

/** Shared mapping from a turn runner's result to the harness result. */
export function harnessResult(r: { text: string; error?: string; usage: AssistantUsage; session?: string; tools: { tool: string; status: string }[]; toolsHealthy: boolean }): HarnessResult {
  return { text: r.text, error: r.error ?? null, usage: r.usage, session: r.session ?? null, tools: r.tools, toolsHealthy: r.toolsHealthy };
}
