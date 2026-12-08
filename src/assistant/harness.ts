/**
 * One interface over the per-CLI turn runners (ADR 0028, "Harness interface and capabilities").
 * Each harness declares what it can do; the app branches on those capabilities, never on agent names.
 * This is a wrapper: argv, permission decisions and health checks stay in the turn runners.
 */
import type { ChildProcessWithoutNullStreams } from "node:child_process";
import { harness as acpHarness, type AcpPlan } from "./acp-turn";
import { harness as claudeHarness, type ClaudeControlPlan } from "./claude-control-turn";
import { harness as codexHarness, type CodexPlan } from "./codex-turn";
import type { AskAdapter } from "./ask-mode";
import type { AssistantModel } from "./reported";
import type { AssistantUsage } from "./types";

export interface HarnessCapabilities {
  /** The agent called a pacer read tool in its ask-mode check, so turns may use tools. */
  liveTools: boolean;
  /** A stored session handle can continue the conversation. */
  resume: boolean;
  /** The harness reports context-window usage: `events.context` is called after the answer when the CLI gave a figure. */
  contextUsage: boolean;
  /** Where the model list comes from: `reported` means `run` returns the CLI's own list in `models`. */
  models: "reported" | "configured" | "none";
}

export interface HarnessEvents {
  text(delta: string): void;
  note(text: string): void;
  context(used: number, max: number): void;
  /**
   * The outcome is final: nothing the CLI sends later changes it. `answered` marks an answer without an error, after
   * which the turn needs no tools. Returns the milliseconds left for asking the CLI anything more.
   */
  settled(answered: boolean): number;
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
  /** The model list the CLI reported, validated; null when it reported none. */
  models: AssistantModel[] | null;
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
  capabilities: ({ liveToolsProved }) => ({ liveTools: liveToolsProved, resume: false, contextUsage: false, models: "configured" }),
  parsePlan: () => null,
  run: async () => { throw new Error("The pacer backend has no child process to drive."); },
};

export type HarnessCli = AskAdapter | "pacer";

/** The harness for an ask-mode adapter (or the pacer backend); each overload pairs the adapter with its own plan type. */
export function harnessFor(cli: "pacer"): AssistantHarness<never>;
export function harnessFor(cli: "claude-code"): AssistantHarness<ClaudeControlPlan>;
export function harnessFor(cli: "codex"): AssistantHarness<CodexPlan>;
export function harnessFor(cli: "opencode"): AssistantHarness<AcpPlan>;
export function harnessFor(cli: HarnessCli): AssistantHarness<never> | AssistantHarness<ClaudeControlPlan> | AssistantHarness<CodexPlan> | AssistantHarness<AcpPlan>;
export function harnessFor(cli: HarnessCli) {
  switch (cli) {
    case "pacer": return pacerHarness;
    case "claude-code": return claudeHarness;
    case "codex": return codexHarness;
    case "opencode": return acpHarness;
  }
}

/** Parse a host plan and bind it to its harness so the plan and the runner cannot be mismatched. */
export function preparedTurn<Plan extends { turnId?: string }>(harness: AssistantHarness<Plan>, stdin: string) {
  const plan = harness.parsePlan(stdin);
  if (!plan) return null;
  return {
    turnId: plan.turnId,
    run: (child: ChildProcessWithoutNullStreams, events: HarnessEvents, signal: AbortSignal, env: Record<string, string>) => harness.run(plan, child, events, signal, env),
  };
}
