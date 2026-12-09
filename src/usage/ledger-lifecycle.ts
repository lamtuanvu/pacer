import { existsSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import type { AccountCfg } from "../config/accounts";
import type { HostCfg } from "../config/hosts";
import { validateStrategy } from "../config/strategy";
import type { Ctx } from "../types";
import { EVIDENCE_PRUNE_AFTER_S } from "./freshness";
import { deleteLedger, listLedgerOwners, readLedger, type LedgerAgent } from "./ledger";
import { accountOwners } from "./owner";

const key = (agent: LedgerAgent, id: string) => `${agent}/${id}`;

function ownersOf(ctx: Ctx, accounts: Iterable<AccountCfg>, hosts: Record<string, HostCfg>): Set<string> {
  const keep = new Set<string>();
  for (const account of accounts) for (const { agent, owner } of accountOwners(ctx, account, hosts)) keep.add(key(agent, owner.id));
  return keep;
}

/** Every ledger owner some account of a strategy file under the pacer home (active or not) reads. */
export function ledgerOwnersInHome(ctx: Ctx): Set<string> {
  const keep = new Set<string>();
  const paths = [join(ctx.pacerHome, "strategy.yaml")];
  const dir = join(ctx.pacerHome, "strategies");
  if (existsSync(dir)) for (const name of readdirSync(dir)) if (name.endsWith(".yaml")) paths.push(join(dir, name));
  for (const path of paths) {
    try {
      const strategy = validateStrategy(Bun.YAML.parse(readFileSync(path, "utf8")), path);
      for (const id of ownersOf(ctx, Object.values(strategy.accounts), strategy.hosts)) keep.add(id);
    } catch { /* A missing or invalid strategy does not block removing true orphans. */ }
  }
  return keep;
}

/**
 * Delete ledger files no configured account reads once their reading is a week old: a login
 * that reported usage but is not an account, the owner of a removed account, or one an edit
 * left behind. A reading belongs to its owner, so nothing deletes it earlier. Returns what was removed.
 */
export function pruneLedger(ctx: Ctx, keep: ReadonlySet<string> = ledgerOwnersInHome(ctx)): string[] {
  if (ctx.readOnly) return [];
  const removed: string[] = [];
  for (const agent of ["claude", "codex", "endpoint"] as const) {
    for (const id of listLedgerOwners(ctx, agent)) {
      if (keep.has(key(agent, id))) continue;
      const reading = readLedger(ctx, agent, id);
      if (reading && ctx.now - reading.capturedAt < EVIDENCE_PRUNE_AFTER_S) continue;
      deleteLedger(ctx, agent, id);
      removed.push(key(agent, id));
    }
  }
  return removed;
}

/**
 * The pre-ledger usage files: the usage store, the remote Codex cache and the Claude rate-limit
 * caches. Nothing reads them any more, and the default Claude cache could hold another login's figures.
 */
export function removeLegacyUsageStore(ctx: Pick<Ctx, "pacerHome" | "readOnly">): void {
  if (ctx.readOnly) return;
  rmSync(join(ctx.pacerHome, "state", "usage"), { recursive: true, force: true });
  const cache = join(ctx.pacerHome, "cache");
  rmSync(join(cache, "remote-usage"), { recursive: true, force: true });
  if (!existsSync(cache)) return;
  for (const name of readdirSync(cache)) {
    if (/^claude-rate-limits(\..+)?\.json$/.test(name)) rmSync(join(cache, name), { force: true });
  }
}

/** Ledger owners that hold a reading but belong to no configured account, by agent kind. */
export function unlinkedLedgerOwners(ctx: Ctx, keep: ReadonlySet<string> = ledgerOwnersInHome(ctx)): { agent: LedgerAgent; id: string }[] {
  return (["claude", "codex", "endpoint"] as const).flatMap(agent =>
    listLedgerOwners(ctx, agent).filter(id => !keep.has(key(agent, id))).map(id => ({ agent, id })));
}
