/**
 * Plain words for why a workflow step's task waits on native subagent control (strict managed work), and what a failed
 * verification needs. Shared by the canvas, the run views and Settings › Dispatcher, so every surface says it the same way.
 * The service's own reason is kept in `detail` for a disclosure; the words never show an executor id or a reason code.
 */
import { executorLabel } from "./words";

export interface ControlWait {
  /** "Claude Code needs a one-time check" */
  text: string;
  /** The executor the wait is about, when the reason names one. */
  runner?: string;
  /** What fixes it: verify the executor, or connect its account first. */
  action?: "verify" | "connect";
}

/** `claude-code: Native subagent control has not been verified` → the runner and the reason. */
function split(detail: string): { runner?: string; reason: string } {
  const m = /^([a-z0-9][a-z0-9-]*):\s+(.*)$/s.exec(detail.trim());
  return m ? { runner: m[1]!, reason: m[2]! } : { reason: detail.trim() };
}

/** Why a queued task waits, in words, when the reason is native subagent control; null for any other reason. */
export function controlWaitWords(detail: string | null | undefined): ControlWait | null {
  if (!detail) return null;
  const { runner, reason } = split(detail);
  const who = runner ? executorLabel(runner) : "The agent";
  const at = runner ? { runner } : {};
  if (/has not been verified|is unverified/i.test(reason)) return { text: `${who} needs a one-time check before it can run this step`, ...at, action: "verify" };
  if (/verification expired|configuration changed/i.test(reason)) return { text: `${who}'s check has expired; verify it again`, ...at, action: "verify" };
  if (/not implemented for this CLI version|has not proven|needs a host-observed/i.test(reason)) return { text: `${who} can't run this step: it can't be checked yet. Verify another agent in Settings › Dispatcher`, ...at };
  if (/sign-in is required|not signed in|signed out/i.test(reason)) return { text: `${who} isn't signed in, so it can't start this step`, ...at, action: "connect" };
  if (/certified only for headless/i.test(reason)) return { text: `${who} runs interactively here; checked steps need it to run headless`, ...at };
  return null;
}

/** A failed verification in words, with what to do about it: the service's message, and Connect when the account's hooks are missing. */
export function verifyFailureWords(message: string | null | undefined, runner: string): { text: string; action: "connect" | "retry"; /** The service's own words, for a Details disclosure. */ detail?: string } {
  const who = executorLabel(runner);
  const text = (message ?? "").trim();
  if (/agent guard did not run|connect the selected account|approve its hooks/i.test(text)) {
    return { text: `${who} could not be checked: its account isn't connected to pacer yet. Connect the account and approve its hooks, then verify again.`, action: "connect", ...(text ? { detail: text } : {}) };
  }
  return { text: `${who} could not be checked. Try again, or choose another agent in Settings › Dispatcher.`, action: "retry", ...(text ? { detail: text } : {}) };
}
