/**
 * One interface over the per-CLI turn runners (ADR 0028, "Harness interface and capabilities").
 * Each harness declares what it can do; the app branches on those capabilities, never on agent names.
 * This is a wrapper: argv, permission decisions and health checks stay in the turn runners.
 */
import type { ChildProcessWithoutNullStreams } from "node:child_process";
import { harness as acpHarness } from "./acp-turn";
import { harness as claudeHarness } from "./claude-control-turn";
import { harness as codexHarness } from "./codex-turn";
import type { AskAdapter } from "./ask-mode";
import type { AssistantUsage } from "./types";

export interface HarnessCapabilities {
  /** The agent called a pacer read tool in its ask-mode check, so turns may use tools. */
  liveTools: boolean;
  /** A stored session handle can continue the conversation. */
  resume: boolean;
  /** The harness reports context-window usage. */
  contextUsage: boolean;
  /** Where the model list comes from. */
  models: "reported" | "configured" | "none";
}

export interface HarnessEvents {
  text(delta: string): void;
  note(text: string): void;
  context(used: number, max: number): void;
}

export interface HarnessResult {
  text: string;
  error: string | null;
  usage: AssistantUsage | null;
  /** Session handle to store for the next turn (the caller adds account and backend). */
  session: string | null;
  /** Pacer tool calls the agent made, with their status. */
  tools: { tool: string; status: string }[];
  toolsHealthy: boolean;
}

export type HarnessId = "pacer" | "claude" | "codex" | "acp";

export interface AssistantHarness<Plan> {
  id: HarnessId;
  capabilities(o: { liveToolsProved: boolean }): HarnessCapabilities;
  parsePlan(stdin: string): Plan | null;
  run(plan: Plan, child: ChildProcessWithoutNullStreams, events: HarnessEvents, signal: AbortSignal, env: Record<string, string>): Promise<HarnessResult>;
}

/** The pacer backend runs in the native reply plugin; it has no child process to drive. */
const pacerHarness: AssistantHarness<never> = {
  id: "pacer",
  capabilities: () => ({ liveTools: true, resume: false, contextUsage: false, models: "configured" }),
  parsePlan: () => null,
  run: async () => { throw new Error("The pacer backend has no child process to drive."); },
};

export type HarnessCli = AskAdapter | "pacer";

/** The harness for an ask-mode adapter (or the pacer backend). */
export function harnessFor(cli: HarnessCli): AssistantHarness<unknown> {
  switch (cli) {
    case "pacer": return pacerHarness as AssistantHarness<unknown>;
    case "claude-code": return claudeHarness as AssistantHarness<unknown>;
    case "codex": return codexHarness as AssistantHarness<unknown>;
    case "opencode": return acpHarness as AssistantHarness<unknown>;
  }
}
