import { plannerSessionStatus } from "./role";
import { resolve } from "node:path";
import type { AccountCfg } from "../config/accounts";
import { defaultAccountFolder } from "../exec/account-folder";
import { claudeCacheFile, claudeWindows } from "../usage/claude";
import { writeLedger, type LedgerOwner } from "../usage/ledger";
import { claudeOwner, claudeSessionOwner, localAccountFolder } from "../usage/owner";
import { loadStrategy } from "../config/strategy";
import { writeJsonAtomic } from "../fsutil";
import { renderLine } from "../render/line";
import type { Ctx } from "../types";
import { isObj } from "../util";

/** The config folder of the Claude Code session whose status line this is. */
function sessionFolder(ctx: Ctx): string {
  const folder = ctx.env.CLAUDE_CONFIG_DIR;
  return folder ? resolve(folder) : resolve(ctx.home, ".claude");
}

/** Configured Claude accounts whose folder has the same owner as this session. */
function accountsOwnedBy(ctx: Ctx, owner: LedgerOwner): AccountCfg[] {
  let accounts: AccountCfg[];
  try { accounts = Object.values(loadStrategy(ctx).accounts); }
  // Capture still works before a strategy is installed: the home default folder is the default account.
  catch { return sessionFolder(ctx) === resolve(defaultAccountFolder(ctx, "claude")) ? [DEFAULT_ACCOUNT] : []; }
  return accounts.filter(account => {
    if (account.kind !== "claude") return false;
    const folder = localAccountFolder(ctx, account);
    if (!folder) return false;
    const own = claudeOwner(ctx, folder);
    return own.kind === owner.kind && own.id === owner.id;
  });
}
const DEFAULT_ACCOUNT = { source: "default" } as AccountCfg;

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
  const owner = claudeSessionOwner(ctx);
  // The pre-ledger cache file, read until the readers switch to the ledger.
  for (const account of accountsOwnedBy(ctx, owner)) {
    writeJsonAtomic(claudeCacheFile(ctx, account), { ...input.rate_limits, captured_at: ctx.now });
  }
  // Filing in the ledger must not undo the capture the current readers use.
  try {
    const windows = claudeWindows(input.rate_limits);
    if (windows.length) writeLedger(ctx, "claude", owner, { capturedAt: ctx.now, source: "status-line", windows });
  } catch { /* the next refresh retries */ }
  return true;
}

export async function statusLine(ctx: Ctx, stdin: string): Promise<string> {
  try {
    captureClaudeRateLimits(ctx, stdin);
  } catch { /* Cache persistence must not prevent budget rendering. */ }
  try {
    return renderLine(await plannerSessionStatus(ctx));
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    return `◆ Budget ? (${message.split(/\r?\n/)[0]})`;
  }
}
