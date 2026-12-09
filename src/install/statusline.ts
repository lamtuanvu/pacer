import { plannerSessionStatus } from "./role";
import { claudeWindows } from "../usage/claude";
import { writeLedger } from "../usage/ledger";
import { claudeSessionOwner } from "../usage/owner";
import { renderLine } from "../render/line";
import type { Ctx } from "../types";
import { isObj } from "../util";

/**
 * Save the limits Claude Code handed to this status line under whoever is signed in to the
 * session's folder. A session whose owner no configured account shares still writes its own
 * ledger file; it is never filed under another account.
 */
export function captureClaudeRateLimits(ctx: Ctx, stdin: string): boolean {
  let input: unknown;
  try {
    input = JSON.parse(stdin);
  } catch {
    return false;
  }
  if (!isObj(input) || !isObj(input.rate_limits) || !isObj(input.rate_limits.seven_day)) {
    return false;
  }
  const windows = claudeWindows(input.rate_limits);
  if (!windows.length) return false;
  const filed = writeLedger(ctx, "claude", claudeSessionOwner(ctx), { capturedAt: ctx.now, source: "status-line", windows });
  return filed !== "skipped" && filed !== "rejected";
}

export async function statusLine(ctx: Ctx, stdin: string): Promise<string> {
  try {
    captureClaudeRateLimits(ctx, stdin);
  } catch { /* Saving the reading must not prevent budget rendering. */ }
  try {
    return renderLine(await plannerSessionStatus(ctx));
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    return `◆ Budget ? (${message.split(/\r?\n/)[0]})`;
  }
}
