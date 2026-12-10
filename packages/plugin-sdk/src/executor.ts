import type { Handler } from "./index";

/** Staged direct-executor availability input. No raw strategy config or secrets cross the wire. */
export interface ExecutorAvailableInput { strategy: { name: string } }
export interface ExecutorAvailableResult { available: boolean; reason?: string }
export type ExecutorAvailableHandler = (input: ExecutorAvailableInput, signal: AbortSignal) =>
  ExecutorAvailableResult | Promise<ExecutorAvailableResult>;

/** Bind a typed availability callback to the generic plugin server. */
export function executorAvailableHandler(available: ExecutorAvailableHandler): Record<"executor.available", Handler> {
  return { "executor.available": (params, _host, signal) => available(params as ExecutorAvailableInput, signal) };
}

/** 1.10.0 Orca terminal-worker attempt. The host issues every Orca effect through the task-owned `capability.orca.*` methods. */
export interface ExecutorOrcaRunInput {
  task: { id: string; rev: number }; attempt: number; runDir: 1;
  orca: { executor: string; model: string | null; timeoutMs: number; session?: "interactive" };
}
/** Before any worker can exist, an Orca provider may hand the attempt back to the host's logged direct route or refuse it. */
export type ExecutorOrcaDisposition = { orca: { fallback: { reason: string } } } | { orca: { refused: { reason: string } } };

/** Prefix of the report line that carries an agent's own error when it exits without reporting. */
export const LAST_ERROR_PREFIX = "Last error: ";
/** The last line of terminal output that reads as an error, without escape codes, for a failed attempt's report. */
export function lastErrorLine(text: string): string | undefined {
  // eslint-disable-next-line no-control-regex
  const lines = text.replace(/\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]/g, "").split(/\r?\n|\r/)
    .map(line => line.replace(/[\x00-\x08\x0b-\x1f\x7f]/g, "").trim()).filter(Boolean);
  const line = lines.findLast(l => /\b(error|fatal|panic)\b/i.test(l) && !l.startsWith("pacer: "));
  return line ? line.slice(0, 300) : undefined;
}
