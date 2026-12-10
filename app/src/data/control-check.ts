/**
 * Whether an agent can run checked (strict) workflow steps in a repository, and the one-time check that makes it able to.
 * Reads `dispatch.enforcement`; verifies with `dispatch.enforcement.probe` and follows its job. Pure data, no UI.
 */
import { verifyFailureWords } from "../../../src/view-model/control-words";
import { executorLabel } from "../../../src/view-model/words";

type Caller = { call<T>(op: string, params?: unknown): Promise<T> };
interface Row { runner: string; state: string; probeSupported?: boolean; unsupportedReason?: string | null; reason?: string | null }

export type Readiness =
  | { state: "ready"; runner: string }
  | { state: "needs-check"; runner: string; text: string }
  | { state: "unavailable"; text: string }
  | { state: "unknown" };

/** What the rows say: one agent already verified is enough; else the first that can be checked; else why none can. */
export function readinessOf(rows: readonly Row[]): Readiness {
  const ready = rows.find(r => r.state === "certified");
  if (ready) return { state: "ready", runner: ready.runner };
  const checkable = rows.find(r => r.probeSupported);
  if (checkable) {
    const expired = checkable.state === "stale";
    return { state: "needs-check", runner: checkable.runner, text: `${executorLabel(checkable.runner)} needs a one-time check${expired ? " again (the last one expired)" : ""} before agents can draw here.` };
  }
  if (!rows.length) return { state: "unknown" };
  return { state: "unavailable", text: `No agent here can run design steps yet: ${rows.map(r => `${executorLabel(r.runner)} can't be checked`).join("; ")}.` };
}

export async function readReadiness(api: Caller, repo: string): Promise<Readiness> {
  try { return readinessOf((await api.call<{ runners: Row[] }>("dispatch.enforcement", { repo })).runners ?? []); }
  catch { return { state: "unknown" }; }
}

export type VerifyResult = { ok: true } | { ok: false; text: string; action: "connect" | "retry"; detail?: string };

/** Runs the check and follows its job until it ends; the job's own error is what the person reads. */
export async function verifyControl(api: Caller, repo: string, runner: string, opts: { pollMs?: number; deadlineMs?: number } = {}): Promise<VerifyResult> {
  try {
    const started = await api.call<{ job: { id: string } }>("dispatch.enforcement.probe", { repo, runner });
    const deadline = Date.now() + (opts.deadlineMs ?? 300_000);
    for (;;) {
      const job = await api.call<{ state: string; error?: { message?: string } }>("job.get", { id: started.job.id });
      if (job.state === "passed") return { ok: true };
      if (job.state !== "running") return { ok: false, ...verifyFailureWords(job.error?.message, runner) };
      if (Date.now() > deadline) return { ok: false, text: `${executorLabel(runner)}'s check is still running. Look again in a minute.`, action: "retry" };
      await new Promise(resolve => setTimeout(resolve, opts.pollMs ?? 1500));
    }
  } catch (error) {
    return { ok: false, ...verifyFailureWords(error instanceof Error ? error.message : String(error), runner) };
  }
}

/** Where the person connects an agent's account and approves its hooks. */
export const CONNECT_HREF = "#/settings/planner";
/** Where the person picks another agent, or sees why none can run checked steps. */
export const DISPATCHER_HREF = "#/settings/dispatcher";
