import { mkdirSync } from "node:fs";
import type { AccountCfg } from "../src/config/accounts";
import type { Ctx } from "../src/types";
import { claudeWindows } from "../src/usage/claude";
import { writeLedger } from "../src/usage/ledger";
import { accountOwners, localAccountFolder } from "../src/usage/owner";

/** The default Claude account as a strategy parses it, for tests that have no strategy at hand. */
export const DEFAULT_CLAUDE: AccountCfg = {
  name: "claude-code", model: null, kind: "claude", source: "default", home: null, orcaAccount: null,
  usage: "quota", usageSource: "native", quotaSource: null, provider: null, weeklyUsd: null, weeklyTokens: null,
  cooldownS: 21600, allowPaid: false,
};

/**
 * File a Claude Code rate-limit reading in the usage ledger for an account, as a status line
 * of a session on that account would. `limits` is Claude Code's own shape (`seven_day`, `five_hour`).
 */
export function fileClaudeReading(ctx: Ctx, limits: Record<string, unknown>, account: AccountCfg = DEFAULT_CLAUDE, capturedAt = ctx.now): void {
  const folder = localAccountFolder(ctx, account);
  if (folder) mkdirSync(folder, { recursive: true });
  const [own] = accountOwners(ctx, account);
  if (!own) throw new Error(`no ledger owner for account ${account.name}`);
  const result = writeLedger({ ...ctx, now: Math.max(ctx.now, capturedAt) }, own.agent, own.owner,
    { capturedAt, source: "status-line", windows: claudeWindows(limits) });
  if (result !== "written") throw new Error(`fixture reading for ${account.name} was ${result}`);
}
